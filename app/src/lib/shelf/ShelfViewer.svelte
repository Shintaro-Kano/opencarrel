<script lang="ts">
  /* 本棚の読み手。PDF のタブと同じく新しいタブ・全面・⌘W。
     - 読み方 = asset:// + PDFDataRangeTransport（rangeTransport.ts）。全量を読まない・素の GET を出さない
     - 描くのは描画帯（120%）に入ったページだけ・保持帯（220%）を出たページは canvas の bitmap を返して page.cleanup()（無いと 4.2 GB → 有ると約 2 GB）。
       待ちから見えている所に近い順に同時 2 枚まで。隠れて 30 秒で描いたページを全部捨てる。大判の canvas は総ピクセルと 1 辺に上限
     - 開いている間は生かす（タブを切り替えても位置・倍率を失わない）。隠れている間は描かず・キーを取らない
     - 落とし穴: onDestroy の例外は {#if} の effect ツリーを壊して次が開けなくなる = 後始末は全部 try の中（実際に起きる）。
       props は親の state を読む getter = 親が null にした後の await の続き・onDestroy で読むと TypeError = 最初の値を控える（実際に起きる）。
       page.render に canvas を渡すと canvasContext が無視される = canvasContext を渡す
     - 文字・目次・検索: 開いた時点では全ページの文字を読まない。文字の層は描いたページだけ・canvas の後に作り、
       ページを捨てるときに一緒に捨てる（文字の無いページは今と同じ）。目次と検索は右ペインの切替（情報 / 目次 / 検索）。目次は 1 ページ目を描いた後に getOutline を 1 回 = 空でない本だけ入口を出す。
       検索は Enter で初めて全ページを 1 ページずつ読む（pdftext.ts）。読むのは検索だけの別の文書（searchdoc.ts = 画像まで読む pdf.js の
       chunk を読み手の worker に溜めない）。読んだ文字は開いている間だけ持つ（書かない・索引を作らない） */
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import * as pdfjs from "pdfjs-dist";
  import "../viewer/pdf-layers.css"; // 文字の層は公式 CSS（使う規則の抜粋）+ --total-scale-factor が前提（PdfViewer も読む = 全体に 1 回）
  import { convertFileSrc } from "@tauri-apps/api/core";
  import PaneToggle from "../PaneToggle.svelte";
  import { t } from "../i18n.svelte";
  import { composing } from "../input";
  import { app, modalOpen, toast, toggleDetail } from "../state.svelte";
  import OutlineTab from "../viewer/OutlineTab.svelte";
  import { openPdf } from "../viewer/pdfdoc";
  import { calibrateTextLayer, glyphMeasure, readTextContent } from "../viewer/textlayer";
  import { buildGeom, canvasBackingScale, fragmentRects, makePageText, type GeomIndex } from "../viewer/util";
  import { entryBytes, foldQuery, pageEntry, searchBook, type Hit, type PageEntry } from "./pdftext";
  import { SearchReader } from "./searchdoc";
  import { SelectionGuard } from "./selguard";
  import ShelfSearch from "./ShelfSearch.svelte";
  import { AssetRangeTransport, CHUNK, probeLength, StallError } from "./rangeTransport";
  import ShelfInfo from "./ShelfInfo.svelte";
  import { shelfIpc } from "./ipc";
  import { bookPos, openExternal, pullClosed, pullReopened, revealBook, saveBookPos, sh, takeGoto } from "./shelf.svelte";
  import { bookPlace, type ShelfBookTab } from "./tree";

  let { book, front, onClose }: { book: ShelfBookTab; front: boolean; onClose: () => void } = $props();
  const b = untrack(() => $state.snapshot(book)) as ShelfBookTab;

  let scroller = $state<HTMLDivElement | null>(null);
  let doc: pdfjs.PDFDocumentProxy | null = null;
  let loadingTask: ReturnType<typeof pdfjs.getDocument> | null = null;
  const ac = new AbortController();
  let disposed = false;

  let pageCount = $state(0);
  let currentPage = $state(1);
  let pageInput = $state("1");
  let status = $state<"loading" | "ready" | "error">("loading");
  /** 開いた後の最初の位置（リンクの頁 / 読書位置）へ移り終えた。それまでのリンクの頁は load が使う（枠の寸法が決まる前に移らない） */
  let placed = $state(false);
  let errorMsg = $state("");
  /** 開く途中で 503 を待った・未ダウンロードの本 = クラウド（Google Drive 等）から取り寄せている（開いている間の文を替える） */
  let fetching = $state(false);
  /** 取り寄せ（Rust の shelf::hydrate）: 未ダウンロードの本を裏で最後まで 1 回読む = 頁送りを手元の速さに。前面の本だけ（同時に 1 冊）・閉じたら止める。
      始めるのは最初のページを描いた後（実測・Google Drive）: Drive は区間の頼みを 1 本ずつ順に返す = 開いた瞬間から読むと最初のページの区間が
      温めの読みの後ろに並ぶ。読み手の区間読みが Drive の「全体の取り寄せ」を起こす本（冷えた 498 / 529 / 643 MB の 3 冊とも）は最初のページの時点で
      もう揃っている = 後から始めて失う物が無い。起こさない本（1 区間読んだ 422 MB）は最初のページ 0.2 秒の後に順読みで揃えた（82 秒） */
  const pull = $derived(sh.pullBook[b.id]);
  const pullPct = $derived(pull && pull.size > 0 ? Math.min(99, Math.floor((pull.local / pull.size) * 100)) : null);
  /** 取り寄せを頼んでよい（最初のページを描いた） */
  let pullArmed = false;
  /** 本の状態を問う（start = 取り寄せも始める）。未ダウンロードなら開いている間の文を「クラウドから取り寄せています…」に（503 を待たずに） */
  function askPull(start: boolean) {
    pullReopened(b.id); // 開いている本 = 閉じた印を外す（前に閉じた同じ本の印を持ち越さない）
    // front = 前面のタブの本か（Rust は前面の未ダウンロードの本だけ棚の取り寄せを待たせる = 後ろのタブは棚を止めない）
    shelfIpc.pullBook(b.root, b.id, start, untrack(() => front)).then(
      (r) => {
        if (!disposed && r?.dataless && status === "loading") fetching = true;
      },
      (e) => console.warn("shelf pull", e),
    );
  }
  /** 前の front（前面と後ろの切り替わりだけで問う）。最初は load() が問う */
  let wasFront = untrack(() => front);
  function pullStart() {
    if (pullArmed) return;
    pullArmed = true;
    if (untrack(() => front)) askPull(true);
  }
  /** 開く試みの番号（再試行で増える）。前の試みの遅れて来た失敗・続きを捨てる（失敗の画面を出した試みの続きも捨てる） */
  let attempt = 0;
  /** fit = 幅合わせ。数値は指定の倍率（CSS px / PDF pt） */
  let zoomMode = $state<"fit" | number>("fit");
  let effectiveScale = $state(1);
  /** 基準の寸法（pt）。1 ページ目を全ページに仮定し、描くときに実寸へ直す */
  let baseW = 595;
  let baseH = 842;
  const placeW = $derived(Math.floor(baseW * effectiveScale));
  const placeH = $derived(Math.floor(baseH * effectiveScale));

  const wrappers: (HTMLDivElement | null)[] = [];
  let observer: IntersectionObserver | null = null; // 描画帯（入ったら待ちへ・出たら待ちから外す）
  let keeper: IntersectionObserver | null = null; // 保持帯（出たら打ち切って捨てる）
  /** 描いたページ。layer / geom = 文字の層とヒットの帯の幾何（文字のあるページだけ・canvas の後に付く） */
  const rendered = new Map<number, { canvas: HTMLCanvasElement; scale: number; layer?: HTMLElement; geom?: GeomIndex }>();
  /** 描いている途中の印（呼び出しごと）。帯を出ると外す = 入り直したページは古い呼び出しの終わりを待たずに頼める（同じ callback に [出た, 入った] が積まれて来る） */
  const rendering = new Map<number, symbol>();
  /** 描いている途中のページ。worker は頼まれた順に処理する = 保持帯を出たページを打ち切らないと、止まったページは通り過ぎた全部の後に回る */
  const tasks = new Map<number, ReturnType<pdfjs.PDFPageProxy["render"]>>();
  const visible = new Set<number>(); // 描画帯の中
  const kept = new Set<number>(); // 保持帯の中
  const keepSeen = new Set<number>(); // 保持帯の IO が 1 度でも知らせたページ（知らせの前は外と見なさない = 最初の知らせは observe の後に遅れて来る）
  /** 描画の待ち（挿入順 = 同じ距離のときに先に入った方）と、走っている renderPage の枠（1 呼び出しに 1 つ・同時 RENDER_CONCURRENCY 枚まで） */
  const pending = new Set<number>();
  /** 枠。waiting = getPage を待っている（まだ描き始めていない = 待ちと同じ）。getPage は返らないことがある（読めない区間・畳んだ文書）=
      要らなくなったら releaseWaiting がその場で枠を返す。返した呼び出しの終わりは何もしない（Set から 2 度は消えない） */
  type Slot = { n: number; mark?: symbol; waiting: boolean };
  const slots = new Set<Slot>();
  const RENDER_CONCURRENCY = 2;
  const guard = new SelectionGuard(() => untrack(() => front));

  // ---- 文字（検索の持ち物）・目次・検索 ----
  /** 読んだページの文字（pdftext.ts の PageEntry）。描いたページの分と検索で読んだ分。本を閉じたら捨てる */
  const texts: (PageEntry | undefined)[] = [];
  let textBytes = 0;
  function remember(n: number, e: PageEntry) {
    if (texts[n - 1]) return;
    texts[n - 1] = e;
    textBytes += entryBytes(e);
  }
  /** 右ペイン（app.detailOpen = 一覧・本棚と共通の開閉・⌘⌥I）の中の切替。開いたときの既定は情報・保存しない（この本のタブが開いている間だけ覚える） */
  let paneTab = $state<"info" | "toc" | "search">("info");
  let hasOutline = $state(false);
  let outlineDoc = $state<pdfjs.PDFDocumentProxy | null>(null);
  let outlineAsked = false;
  let sq = $state("");
  /** 最後に読み始めた語（foldQuery 済み） */
  let ranQ = "";
  let phase = $state<"idle" | "running" | "done" | "stopped" | "error">("idle");
  let searchErr = $state("");
  /** 本の asset URL と長さ（検索の文書が同じ物を開く） */
  let assetUrl = "";
  let assetLen = 0;
  let reader: SearchReader | null = null;
  let sDone = $state(0);
  let hits = $state.raw<Hit[]>([]);
  let matchIdx = $state(-1);
  let capped = $state(false);
  let noText = $state(false);
  let failedN = $state(0);
  let searchAC: AbortController | null = null;
  /** 今の検索の番号。progress と終わりの処理は自分の番号が今のときだけ書く（中断は番号を変えない = 中断の時点の最後の進みとヒットを捨てない。
      語を変えた・新しく読み始めた・閉じた = 番号が変わる） */
  let runSeq = 0;
  let searchPanel = $state<{ focusInput: () => void } | null>(null);
  /** 今のヒットのページが描けたら、そのヒットを見える所へ（ページを描く前に巡った） */
  let revealPending = false;

  function pageEl(el: HTMLDivElement, n: number) {
    wrappers[n - 1] = el;
    observer?.observe(el);
    keeper?.observe(el);
    return {
      destroy() {
        observer?.unobserve(el);
        keeper?.unobserve(el);
        wrappers[n - 1] = null;
      },
    };
  }

  function computeScale(): number {
    if (typeof zoomMode === "number") return zoomMode;
    const w = scroller ? scroller.clientWidth : 900;
    return Math.max(0.1, Math.min((w - 96) / baseW, 1.6)); // 左右の余白を除いた幅に合わせる（上限 1.6 倍・下限 0.1 = 狭い窓に右ペインとチャットの柱で本文が狭くなっても負にしない）
  }

  function fail(e: unknown) {
    if (disposed) return;
    status = "error";
    takeGoto(b.id); // 読めなかった = リンクの頁の頼みを残さない（再試行・後で開き直したときに飛ばない）
    // 検索を止めて右ペインを情報へ戻すのは下の $effect.pre（status = error を見る）。失敗の画面から全ページを読み直さない・目次は ready の間だけ
    errorMsg =
      e instanceof StallError
        ? t("クラウドからの取り寄せが進みません。ネットワークと Google Drive などの同期の状態を確かめてから再試行してください")
        : e instanceof Error
          ? e.message
          : String(e);
  }

  async function load() {
    // 本の状態を問う（未ダウンロードなら文を替える）。取り寄せは最初のページを描いた後（pullStart）・再試行では前の試みで始めていれば頼み直す
    askPull(pullArmed && untrack(() => front));
    const my = ++attempt;
    const live = () => !disposed && my === attempt && status !== "error";
    const onWait = () => {
      if (live()) fetching = true;
    };
    try {
      const url = convertFileSrc(b.path);
      const length = await probeLength(url, ac.signal, onWait);
      if (!live()) return;
      assetUrl = url;
      assetLen = length;
      const range = new AssetRangeTransport(url, length, (e) => live() && fail(e), onWait);
      // worker・補助データ・useWorkerFetch: false は viewer/pdfdoc.ts（PdfViewer と共通）。読み方（range）はこの読み手の物
      loadingTask = openPdf({ range, rangeChunkSize: CHUNK, disableAutoFetch: true, disableStream: true });
      const d = await loadingTask.promise;
      if (!live()) return;
      doc = d;
      const p1 = await d.getPage(1);
      if (!live()) return;
      const vp = p1.getViewport({ scale: 1 });
      baseW = vp.width;
      baseH = vp.height;
      pageCount = d.numPages;
      status = "ready";
      await tick(); // 枠を DOM に生やす
      effectiveScale = computeScale();
      await tick();
      setupObserver();
      // リンクで頼まれた頁が先（範囲の外なら知らせて読書位置から）
      const want = takeGoto(b.id);
      if (want === null || !gotoPage(want)) {
        const page = bookPos(b.id);
        if (page > 1 && page <= pageCount) scrollToPage(page);
      }
      placed = true;
      if (untrack(() => front)) scroller?.focus({ preventScroll: true });
    } catch (e) {
      if (live()) fail(e);
    }
  }

  /** 失敗の画面の「再試行」= 開き直す。開いた後に失敗した本は、今の文書に結んだ物を全部畳む（描いたページ・文字の層・選択の控え・
      目次・検索・左の欄）。読書位置は先に書く（onScroll は ready の間だけ数える = 失敗の画面で枠が消えたときの位置を書かない） */
  function retry() {
    clearTimeout(saveTimer);
    if (pageCount) saveBookPos(b.id, currentPage);
    clearTimeout(resizeTimer);
    clearTimeout(textTimer);
    textTimer = undefined;
    textQueue.clear();
    textBusy = false; // 前の文書の readTextContent が返らないまま閉じても、新しい文書の文字の層を止めない
    fitStale = false;
    clearSearch();
    if (paneTab !== "info") setTab("info"); // 失敗の画面で $effect.pre が戻しているはず = 念のため（目次・検索は開き直した文書で出し直す）
    observer?.disconnect();
    observer = null;
    keeper?.disconnect();
    keeper = null;
    pending.clear();
    slots.clear(); // 前の文書の描きかけ（getPage を待ったまま・打ち切った描画）の枠を、新しい文書の同時の数に残さない
    for (const n of [...tasks.keys()]) cancelRender(n);
    for (const r of rendered.values()) {
      if (r.layer) guard.forget(r.layer);
      releaseCanvas(r.canvas);
    }
    rendered.clear();
    rendering.clear();
    visible.clear();
    kept.clear();
    keepSeen.clear();
    selKeep = null;
    texts.length = 0;
    textBytes = 0;
    outlineAsked = false;
    outlineDoc = null;
    hasOutline = false;
    const task = loadingTask;
    loadingTask = null;
    doc = null;
    void task?.destroy().catch(() => {});
    pageCount = 0;
    placed = false;
    currentPage = 1;
    pageInput = "1";
    fetching = false;
    errorMsg = "";
    status = "loading";
    void load();
  }

  function setupObserver() {
    observer?.disconnect();
    keeper?.disconnect();
    // 描画帯: 入ったら待ちへ・出たら待ちから外す（getPage の待ちも枠を返す。描いている途中なら打ち切らない = 保持帯を出るまで続ける）
    observer = new IntersectionObserver(
      (entries) => {
        for (const en of entries) {
          const n = Number((en.target as HTMLElement).dataset.page);
          if (en.isIntersecting) {
            visible.add(n);
            pending.add(n);
          } else {
            visible.delete(n);
            pending.delete(n);
            releaseWaiting(n);
          }
        }
        pump();
      },
      { root: scroller, rootMargin: "120% 0px 120% 0px" },
    );
    // 保持帯: 出たら打ち切って捨てる。入ったページが描画帯の中なら待ちへ（同じ callback に [出た, 入った] = 出たで打ち切った描画を頼み直す）
    keeper = new IntersectionObserver(
      (entries) => {
        for (const en of entries) {
          const n = Number((en.target as HTMLElement).dataset.page);
          keepSeen.add(n);
          if (en.isIntersecting) {
            kept.add(n);
            if (visible.has(n)) pending.add(n);
          } else {
            kept.delete(n);
            pending.delete(n);
            cancelRender(n);
            dropPage(n);
          }
        }
        pump();
      },
      { root: scroller, rootMargin: "220% 0px 220% 0px" },
    );
    for (const w of wrappers) {
      if (!w) continue;
      observer.observe(w);
      keeper.observe(w);
    }
  }

  /** 保持帯を出た（保持帯の IO が出たと知らせた。知らせの前は外と見なさない） */
  const outOfKeep = (n: number) => keepSeen.has(n) && !kept.has(n);

  /** 待ちから見えている所の中ほどに最も近いページを取り出す（同じ距離なら先に入った方。文字の層の順番待ちと同じ測り方） */
  function dequeueClosest(): number | undefined {
    const mid = scroller ? scroller.scrollTop + scroller.clientHeight / 2 : 0;
    let best: number | undefined;
    let bestD = Infinity;
    for (const n of pending) {
      const w = wrappers[n - 1];
      const d = w ? Math.abs(w.offsetTop + w.offsetHeight / 2 - mid) : 0;
      if (best === undefined || d < bestD) {
        best = n;
        bestD = d;
      }
    }
    if (best !== undefined) pending.delete(best);
    return best;
  }

  /** 待ちを同時 RENDER_CONCURRENCY 枚まで描く。隠れている間・開く前は何もしない（待ちは残る）。描画帯を出た・描いている途中・
      今の倍率で描き済みのページは飛ばす。renderPage は async = 例外も Promise に畳まれる → finally で必ず枠を返して次へ（返した枠は何もしない） */
  function pump() {
    if (disposed || !doc || status !== "ready" || !untrack(() => front)) return;
    while (slots.size < RENDER_CONCURRENCY && pending.size) {
      const n = dequeueClosest();
      if (n === undefined) break;
      if (!visible.has(n) || rendering.has(n) || rendered.get(n)?.scale === effectiveScale) continue;
      const slot: Slot = { n, waiting: false };
      slots.add(slot);
      void renderPage(n, slot).finally(() => {
        if (slots.delete(slot)) pump();
      });
    }
  }

  /** getPage を待っている描きかけ（ページ n・省くと全部）の枠を返し、その印を外す = getPage が後から返っても描かない・
      入り直したページは新しい呼び出しで頼める。pump は呼ばない（呼ぶ側が後で pump する） */
  function releaseWaiting(n?: number) {
    for (const s of slots) {
      if (!s.waiting || (n !== undefined && s.n !== n)) continue;
      slots.delete(s);
      if (rendering.get(s.n) === s.mark) rendering.delete(s.n);
    }
  }

  /** 描画帯の中で描いていないページを全部待ちへ（倍率の変更・前面に戻った） */
  function queueVisible() {
    for (const n of visible) pending.add(n);
    pump();
  }

  async function renderPage(n: number, slot: Slot) {
    if (!doc || status !== "ready" || !untrack(() => front)) return;
    const existing = rendered.get(n);
    if (existing && existing.scale === effectiveScale) return;
    if (rendering.has(n)) return;
    const mine = Symbol();
    rendering.set(n, mine);
    slot.mark = mine;
    const live = () => rendering.get(n) === mine;
    const scale = effectiveScale;
    let task: ReturnType<pdfjs.PDFPageProxy["render"]> | null = null;
    /** まだ枠に入っていない canvas（打ち切り・失敗のときに bitmap を返す） */
    let loose: HTMLCanvasElement | null = null;
    try {
      slot.waiting = true;
      const page = await doc.getPage(n);
      slot.waiting = false;
      if (!live()) return; // 待つ間に帯を出た・倍率が変わった = 描かない
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      // CSS の寸法 = dpr の viewport ÷ dpr（大判でも変えない）。描く viewport は canvas の上限まで倍率を下げる（ふだんは dpr = 同じ viewport）。
      // ctx に変換は掛けない = pdf.js の白い下塗り（ctx の変換のまま canvas の全面）は恒等で全面を覆う
      const css = page.getViewport({ scale: scale * dpr });
      const px = canvasBackingScale(css.width / dpr, css.height / dpr, dpr);
      const vp = px < dpr ? page.getViewport({ scale: scale * px }) : css;
      const canvas = (loose = document.createElement("canvas"));
      canvas.width = Math.floor(vp.width);
      canvas.height = Math.floor(vp.height);
      canvas.style.width = `${Math.floor(css.width / dpr)}px`;
      canvas.style.height = `${Math.floor(css.height / dpr)}px`;
      const ctx = canvas.getContext("2d", { alpha: false });
      if (!ctx) throw new Error("no 2d context");
      task = page.render({ canvasContext: ctx, viewport: vp } as Parameters<typeof page.render>[0]);
      tasks.set(n, task);
      await task.promise;
      const wrapper = wrappers[n - 1];
      if (!live() || !wrapper) return;
      // 実寸へ（基準と違う判型のページ）
      wrapper.style.width = `${Math.floor(css.width / dpr)}px`;
      wrapper.style.height = `${Math.floor(css.height / dpr)}px`;
      wrapper.replaceChildren(canvas);
      loose = null;
      wrapper.classList.remove("sh-v-failed");
      rendered.set(n, { canvas, scale });
      if (outOfKeep(n)) dropPage(n); // 安全網: 保持帯の外の canvas を残さない
      else queueText(n, page, scale, canvas); // 文字の層は絵の後・スクロールが止まってから（開く速さとスクロールの軽さに入れない）
      askOutline();
      pullStart();
    } catch (e) {
      if (e instanceof Error && e.name === "RenderingCancelledException") {
        cleanupPage(n); // 途中まで読んだ画像を worker に残さない
        return;
      }
      if (disposed) return;
      const wrapper = wrappers[n - 1];
      if (wrapper && !rendered.has(n)) wrapper.classList.add("sh-v-failed");
    } finally {
      if (loose) releaseCanvas(loose);
      if (task && tasks.get(n) === task) tasks.delete(n);
      if (live()) rendering.delete(n);
    }
  }

  /* 文字の層の順番待ち。スクロール中は作らない（実測: 文字の多い本で速いスクロールのフレームの p95 が 18 → 29 ms に悪化した =
     TextLayer の span の計測と幅の引き直しが main thread を使う）。止まって 150ms 経ったら、見えている所に近いページから 1 枚ずつ */
  const textQueue = new Map<number, { page: pdfjs.PDFPageProxy; scale: number; canvas: HTMLCanvasElement }>();
  let textTimer: ReturnType<typeof setTimeout> | undefined;
  let textBusy = false;
  let lastScrollAt = 0;
  const TEXT_IDLE = 150;

  function queueText(n: number, page: pdfjs.PDFPageProxy, scale: number, canvas: HTMLCanvasElement) {
    textQueue.set(n, { page, scale, canvas });
    kickText();
  }

  function kickText() {
    if (textTimer || textBusy || !textQueue.size || disposed) return;
    textTimer = setTimeout(pumpText, Math.max(0, lastScrollAt + TEXT_IDLE - performance.now()));
  }

  async function pumpText() {
    textTimer = undefined;
    if (disposed) return;
    if (performance.now() - lastScrollAt < TEXT_IDLE || !untrack(() => front)) {
      if (untrack(() => front)) kickText(); // 隠れている間は待つ（前面に戻ったときに kickText）
      return;
    }
    // 見えている所の中ほどに近いページから
    const mid = scroller ? scroller.scrollTop + scroller.clientHeight / 2 : 0;
    let best = -1;
    let bestD = Infinity;
    for (const n of textQueue.keys()) {
      const w = wrappers[n - 1];
      const d = w ? Math.abs(w.offsetTop + w.offsetHeight / 2 - mid) : 0;
      if (d < bestD) {
        best = n;
        bestD = d;
      }
    }
    const job = textQueue.get(best);
    textQueue.delete(best);
    if (job && rendered.get(best)?.canvas === job.canvas) {
      textBusy = true;
      try {
        await addText(best, job.page, job.scale, job.canvas);
      } finally {
        textBusy = false;
      }
    }
    kickText();
  }

  /** 描いたページに文字の層を付ける（文字の無いページは何もしない = 今と同じ見え方）。待つ間にページを捨てた・描き直した = 付けない */
  async function addText(n: number, page: pdfjs.PDFPageProxy, scale: number, canvas: HTMLCanvasElement) {
    const mine = () => !disposed && rendered.get(n)?.canvas === canvas;
    let content: any;
    try {
      content = await readTextContent(page);
    } catch (e) {
      if (mine()) console.warn("shelf text", n, e);
      return;
    }
    if (!mine()) return;
    remember(n, pageEntry(content.items));
    const wrapper = wrappers[n - 1];
    if (!wrapper || !(content.items as { str?: string }[]).some((it) => it.str)) return;
    const vp = page.getViewport({ scale });
    wrapper.style.setProperty("--total-scale-factor", String(scale));
    wrapper.style.setProperty("--scale-round-x", "1px");
    wrapper.style.setProperty("--scale-round-y", "1px");
    const layer = document.createElement("div");
    layer.className = "textLayer";
    // canvas より前に置く（描く順は z-index = 文字の層が上のまま）。ページの外（右や下の灰色）へドラッグしたとき、WebKit は選択の端を
    // ページの枠の子の位置に置く = canvas の後ろ・層の前だと選択がページの先頭へ逆向きに伸びた（WKWebView で確かめた）。前に置くと先へ伸びる
    wrapper.prepend(layer);
    try {
      await new pdfjs.TextLayer({ textContentSource: content, container: layer, viewport: vp }).render();
    } catch (e) {
      layer.remove();
      if (mine()) console.warn("shelf text layer", n, e);
      return;
    }
    if (!mine()) {
      layer.remove();
      return;
    }
    const geom = buildGeom(makePageText(content), vp);
    calibrateTextLayer(layer, geom);
    guard.attach(layer);
    const r = rendered.get(n)!;
    r.layer = layer;
    r.geom = geom;
    drawHits(n);
    restoreSelection();
  }

  /** 目次があるか（1 回だけ・1 ページ目を描いた後 = 開く速さに入れない）。空でない本だけ入口を出す */
  function askOutline() {
    if (outlineAsked || !doc) return;
    outlineAsked = true;
    const d = doc;
    try {
      d.getOutline().then(
        (o) => {
          if (!disposed && doc === d && o?.length) {
            hasOutline = true;
            outlineDoc = d;
          }
        },
        (e) => console.warn("shelf outline", e),
      );
    } catch (e) {
      console.warn("shelf outline", e);
    }
  }

  function releaseCanvas(c: HTMLCanvasElement) {
    // 消す前に canvas の裏の bitmap を返す（WebKit は canvas の GC を待たない）
    c.width = 0;
    c.height = 0;
  }

  function cleanupPage(n: number) {
    void doc?.getPage(n).then(
      (p) => p.cleanup(),
      () => {},
    );
  }

  function dropPage(n: number) {
    const r = rendered.get(n);
    if (!r) return;
    rendered.delete(n);
    textQueue.delete(n);
    if (revealPending && hits[matchIdx]?.page === n) revealPending = false; // ヒットのページを見ないまま離れた = 戻ってきたときに勝手に飛ばない
    if (r.layer) guard.forget(r.layer);
    releaseCanvas(r.canvas);
    wrappers[n - 1]?.replaceChildren();
    cleanupPage(n);
  }

  function cancelRender(n: number) {
    releaseWaiting(n);
    rendering.delete(n);
    const task = tasks.get(n);
    if (!task) return;
    tasks.delete(n);
    try {
      task.cancel();
    } catch (e) {
      console.warn("shelf render cancel failed", n, e);
    }
  }

  function rerenderAll() {
    releaseWaiting();
    for (const n of [...tasks.keys()]) cancelRender(n);
    for (const r of rendered.values()) {
      if (r.layer) guard.forget(r.layer);
      releaseCanvas(r.canvas);
    }
    rendered.clear();
    rendering.clear();
    textQueue.clear();
    for (const w of wrappers) {
      if (!w) continue;
      w.replaceChildren();
      // 描いたときの実寸を基準へ戻す。倍率が変わらないとき（幅合わせの再押下）テンプレートの style は書き直されない = 空にすると枠が潰れる
      w.style.width = `${placeW}px`;
      w.style.height = `${placeH}px`;
    }
  }

  async function setZoom(mode: "fit" | number) {
    // 読んでいた所を保つ = 見えている上端のページとその中の割合（欄の開閉・幅の変化で読んでいた行がページの先頭へ飛ばない）・選択も控えて描き直した層に戻す
    const at = anchorOf();
    keepSelection();
    zoomMode = mode;
    effectiveScale = computeScale();
    rerenderAll();
    await tick();
    const w = wrappers[at.n - 1];
    if (w && scroller) scroller.scrollTop = w.offsetTop + at.f * (w.offsetHeight + 12);
    else scrollToPage(at.n);
    queueVisible();
  }

  /** 見えている上端のページ n と、その中の割合 f（0 = ページの上端。ページの下の 12px の隙間も含む） */
  function anchorOf(): { n: number; f: number } {
    if (!scroller || !pageCount) return { n: currentPage, f: 0 };
    const top = scroller.scrollTop;
    const n = pageAt(top);
    const w = wrappers[n - 1];
    return { n, f: w && w.offsetHeight ? Math.min(1, Math.max(0, (top - w.offsetTop) / (w.offsetHeight + 12))) : 0 };
  }

  /* 描き直しをまたいで選択を保つ: 層の中の文字の位置（ページ・層の先頭からの字数）で控え、そのページの層ができたら戻す。
     戻すのは 5 秒以内・その間に別の選択を始めていない（今の選択が空）ときだけ */
  let selKeep: { a: [number, number]; b: [number, number]; until: number } | null = null;
  function layerPos(node: Node, off: number): [number, number] | null {
    const el = node.nodeType === Node.ELEMENT_NODE ? (node as Element) : node.parentElement;
    const layer = el?.closest(".textLayer");
    const page = Number(layer?.closest<HTMLElement>(".sh-v-page")?.dataset.page);
    if (!layer || !page || rendered.get(page)?.layer !== layer) return null;
    const r = document.createRange();
    r.setStart(layer, 0);
    r.setEnd(node, off);
    return [page, r.toString().length];
  }
  function keepSelection() {
    const sel = document.getSelection();
    if (!sel || !sel.rangeCount || sel.isCollapsed) return;
    const r = sel.getRangeAt(0);
    const a = layerPos(r.startContainer, r.startOffset);
    const z = layerPos(r.endContainer, r.endOffset);
    selKeep = a && z ? { a, b: z, until: performance.now() + 5000 } : null;
  }
  function nodeAt(layer: HTMLElement, k: number): [Node, number] | null {
    const walk = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT);
    for (let t = walk.nextNode(); t; t = walk.nextNode()) {
      const len = (t.nodeValue ?? "").length;
      if (k <= len) return [t, k];
      k -= len;
    }
    return null;
  }
  function restoreSelection() {
    if (!selKeep) return;
    if (performance.now() > selKeep.until) {
      selKeep = null;
      return;
    }
    const la = rendered.get(selKeep.a[0])?.layer;
    const lb = rendered.get(selKeep.b[0])?.layer;
    if (!la || !lb) return; // 両端の層がまだ = 次の層で
    const sel = document.getSelection();
    const a = nodeAt(la, selKeep.a[1]);
    const z = nodeAt(lb, selKeep.b[1]);
    selKeep = null;
    // 入力欄に焦点がある（⌘F の検索欄）= 戻さない（文書の選択は 1 つ = 戻すと入力欄の caret を奪う。⌘F の時点で選択は入力欄へ移っている）
    if (!sel || !a || !z || (sel.rangeCount && !sel.isCollapsed) || editable(document.activeElement)) return;
    const r = document.createRange();
    r.setStart(a[0], a[1]);
    r.setEnd(z[0], z[1]);
    sel.removeAllRanges();
    sel.addRange(r);
  }

  const zoomBy = (f: number) => void setZoom(Math.min(4, Math.max(0.3, effectiveScale * f)));

  function scrollToPage(n: number) {
    const w = wrappers[n - 1];
    if (w && scroller) scroller.scrollTo({ top: w.offsetTop - 12, behavior: "auto" });
  }

  /** 読んでいるページ = 枠の上端が見える範囲の 4 割の位置より上にある最後のページ（offsetTop は増える一方 = 2 分探索） */
  function pageAt(mid: number): number {
    let lo = 0;
    let hi = pageCount - 1;
    while (lo < hi) {
      const m = (lo + hi + 1) >> 1;
      if ((wrappers[m]?.offsetTop ?? 0) <= mid) lo = m;
      else hi = m - 1;
    }
    return lo + 1;
  }

  // ---- 検索（Enter で初めて全ページを読む・pdftext.ts） ----
  /** ページ n の文字を検索の文書（searchdoc.ts）で読んで持つ */
  async function readPageText(n: number, r: SearchReader): Promise<PageEntry> {
    const content = await r.read(n);
    const e = pageEntry(content.items);
    if (!disposed) remember(n, e);
    return e;
  }

  async function runSearch(q: string) {
    // 同じ語の続き（中断・失敗の後）は巡った位置を保つ（最初のヒットへ戻さない）
    const keep = q === ranQ && (phase === "stopped" || phase === "error") ? matchIdx : -1;
    searchAC?.abort();
    reader?.close();
    const me = ++runSeq;
    revealPending = false; // 前の巡りの「描けたら見せる」を持ち越さない（続きは動かさない）
    const ac = (searchAC = new AbortController());
    const r = (reader = new SearchReader(assetUrl, assetLen));
    searchErr = "";
    ranQ = q;
    phase = "running";
    sDone = 0;
    hits = [];
    matchIdx = -1;
    capped = false;
    noText = false;
    failedN = 0;
    drawAllHits();
    const t0 = performance.now();
    const res = await searchBook({
      total: pageCount,
      q,
      signal: ac.signal,
      get: (n) => texts[n - 1],
      read: (n) => readPageText(n, r),
      progress: (h, d) => {
        if (me !== runSeq || disposed) return;
        sDone = d;
        if (h.length === hits.length) return;
        hits = h.slice();
        if (matchIdx < 0 && keep >= 0 && hits.length > keep) {
          matchIdx = keep; // 続き: 位置だけ戻す（動かさない）
          drawAllHits();
        } else if (matchIdx < 0 && keep < 0) goToHit(0); // 最初の一致が出たらそこへ（Enter を押した = 動いてよい）
        else drawAllHits();
      },
    });
    r.close(); // 読み終えた・止めた = 検索の文書（と読んだ chunk）を捨てる
    if (reader === r) reader = null;
    if (me !== runSeq || disposed) return;
    if (searchAC === ac) searchAC = null;
    searchErr = res.error ?? "";
    failedN = res.failed.length;
    capped = res.capped;
    noText = res.state === "done" && res.chars === 0 && !res.failed.length; // 読めなかったページがあれば「文字が無い」とは言わない
    phase = res.state;
    // 計測の印（開発者向け・画面には出さない = dev か、計測のハーネスが __shelfMeasure を立てたときだけ）: 読んだ時間と持っている文字の量
    if (import.meta.env?.DEV || (window as any).__shelfMeasure) (window as any).__shelfSearch = { ms: Math.round(performance.now() - t0), pages: res.state === "done" ? pageCount : sDone, textMB: +(textBytes / 1e6).toFixed(1), hits: hits.length, chars: res.chars, failed: failedN, opens: r.opens, readMB: Math.round(r.bytes / 1e6), state: res.state };
  }

  function stopSearch() {
    searchAC?.abort(); // 番号は変えない = searchBook が中断の時点の進みを渡し、終わりの処理が数を書く
    searchAC = null;
    reader?.close();
    reader = null;
    revealPending = false;
    if (phase === "running") phase = "stopped";
  }

  function onSearchInput(v: string) {
    sq = v;
    if (foldQuery(v) === ranQ) return;
    // 語が変わった = 前の結果を消す（読み終えた文字は残る = 次の Enter は速い）
    stopSearch();
    runSeq++; // 前の語の進みと終わりの処理を捨てる
    ranQ = "";
    phase = "idle";
    hits = [];
    matchIdx = -1;
    capped = false;
    noText = false;
    failedN = 0;
    drawAllHits();
  }

  /** Enter: 同じ語で読み終えた（読んでいる）なら次 / 前のヒット。そうでなければ読み始める（中断の後は続き = 読んだ分は持っている） */
  function onSearchEnter(back: boolean) {
    const q = foldQuery(sq);
    if (!q) return;
    if (q === ranQ && (phase === "done" || phase === "running")) {
      if (hits.length) goToHit(matchIdx + (back ? -1 : 1));
      return;
    }
    void runSearch(q);
  }

  function clearSearch() {
    onSearchInput("");
  }

  function goToHit(i: number) {
    if (!hits.length) return;
    matchIdx = ((i % hits.length) + hits.length) % hits.length;
    drawAllHits();
    revealPending = true;
    if (!revealHit()) scrollToPage(hits[matchIdx].page);
  }

  /** 今のヒットの帯を見える所へ（ページを描いていなければ false = 描いた後に drawHits から） */
  function revealHit(): boolean {
    const h = hits[matchIdx];
    const w = h ? wrappers[h.page - 1] : null;
    const el = w?.querySelector<HTMLElement>(".sh-v-hit.sh-v-cur");
    if (!h || !w || !el || !scroller) return false;
    revealPending = false;
    const top = w.offsetTop + el.offsetTop;
    const left = w.offsetLeft + el.offsetLeft;
    const vTop = scroller.scrollTop;
    const vLeft = scroller.scrollLeft;
    const y = top < vTop + 40 || top > vTop + scroller.clientHeight - 60 ? top - scroller.clientHeight * 0.4 : vTop;
    const x = left < vLeft || left + el.offsetWidth > vLeft + scroller.clientWidth ? left - scroller.clientWidth * 0.3 : vLeft;
    scroller.scrollTo({ top: Math.max(0, y), left: Math.max(0, x), behavior: "auto" });
    return true;
  }

  /** hits（ページ順）の中で page が始まる位置（2 分探索） */
  function firstHitOf(page: number): number {
    let lo = 0;
    let hi = hits.length;
    while (lo < hi) {
      const m = (lo + hi) >> 1;
      if (hits[m].page < page) lo = m + 1;
      else hi = m;
    }
    return lo;
  }

  /** ページ n のヒットの帯を描き直す（文字の層のあるページだけ。幾何は PdfViewer の検索と同じ fragmentRects + glyphMeasure） */
  function drawHits(n: number) {
    const r = rendered.get(n);
    const w = wrappers[n - 1];
    if (!r?.geom || !w) return;
    let layer = w.querySelector<HTMLElement>(":scope > .sh-v-hits");
    const from = firstHitOf(n);
    if (from >= hits.length || hits[from].page !== n) {
      layer?.remove();
      return;
    }
    if (!layer) {
      layer = document.createElement("div");
      layer.className = "sh-v-hits";
      w.append(layer);
    }
    layer.replaceChildren();
    for (let i = from; i < hits.length && hits[i].page === n; i++) {
      for (const rc of fragmentRects(r.geom.items, hits[i].rs, hits[i].re, glyphMeasure)) {
        const d = document.createElement("div");
        d.className = i === matchIdx ? "sh-v-hit sh-v-cur" : "sh-v-hit";
        d.style.left = `${rc.left}px`;
        d.style.top = `${rc.top}px`;
        d.style.width = `${rc.width}px`;
        d.style.height = `${rc.height}px`;
        layer.append(d);
      }
    }
    if (revealPending && hits[matchIdx]?.page === n) revealHit();
  }

  function drawAllHits() {
    for (const n of rendered.keys()) drawHits(n);
  }

  /** 右ペインの切替。検索の欄から離れるとき焦点が欄の中なら本文へ戻す（body へ落とさない）。検索は切替・右ペインの開閉では止めない
      （LIBRARY の読み手と同じ = 右バーを閉じても検索は続き、開き直せば進みと結果が見える）。止まるのは中断・語を変えた・タブが隠れた・閉じた */
  function setTab(v: "info" | "toc" | "search") {
    if (v !== "search" && sideEl?.contains(document.activeElement)) scroller?.focus({ preventScroll: true });
    paneTab = v;
    if (v === "search") void tick().then(() => searchPanel?.focusInput());
  }
  /** 段の「目次」「検索」・⌘F: 右ペインが閉じていれば開いてその切替へ */
  function openPane(v: "toc" | "search") {
    if (!app.detailOpen) toggleDetail();
    setTab(v);
  }
  /** 段のボタン: その切替を見せている間にもう一度押す = 情報へ戻す（LIBRARY の ⌕ が注釈へ戻すのと同じ。右ペインの開閉は ▣ / ⌘⌥I） */
  const shows = (v: "toc" | "search") => app.detailOpen && paneTab === v;
  const barTab = (v: "toc" | "search") => (shows(v) ? setTab("info") : openPane(v));
  let sideEl = $state<HTMLElement | null>(null);
  // 読めなくなった（開いた後の range の失敗 = status が error）: 検索の切替は消える = 検索を止めて情報へ（焦点は setTab が本文へ）。
  // $effect.pre = 検索欄が DOM から外れる前に焦点の在りかを見る（後だと焦点は body に落ちている）
  $effect.pre(() => {
    if (status !== "error") return;
    untrack(() => {
      stopSearch();
      if (paneTab !== "info") setTab("info"); // 検索も目次も失敗した文書の物（目次の入口は ready の間だけ = 再試行で問い直す）
    });
  });
  // 右ペインを閉じる（▣・⌘⌥I）とき、その中に焦点があれば本文へ（PdfViewer の右バーと同じ。$effect.pre = aside が外れる前に見る）
  $effect.pre(() => {
    if (app.detailOpen) return;
    untrack(() => {
      if (front && sideEl?.contains(document.activeElement)) void tick().then(() => scroller?.focus({ preventScroll: true }));
    });
  });

  function jumpTo(page: number) {
    scrollToPage(Math.min(pageCount, Math.max(1, page)));
  }

  /** リンクで頼まれた頁へ移り、そこを読書位置に。範囲の外なら移らずに知らせる（false） */
  function gotoPage(n: number): boolean {
    if (n > pageCount) {
      toast(`⚠ ${t("この本は {n} 頁までです").replace("{n}", String(pageCount))}`);
      return false;
    }
    scrollToPage(n);
    currentPage = n;
    pageInput = String(n);
    clearTimeout(saveTimer);
    saveBookPos(b.id, n);
    return true;
  }

  // 開いているタブへのリンク: 前面に来て、最初の位置へ移り終えていれば頼まれた頁へ（読み込み中なら load が使う）
  $effect(() => {
    const want = sh.goto[b.id];
    if (want === undefined || !front || !placed || status !== "ready") return;
    untrack(() => {
      takeGoto(b.id);
      gotoPage(want);
    });
  });

  /** 寿命の診断（試験が読む）: 守っている層の数・検索の文書が生きているか・持っているページの文字の数 */
  export function debugState() {
    return { guardLayers: guard.size, reader: !!reader, texts: texts.filter(Boolean).length, phase };
  }

  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  function onScroll() {
    lastScrollAt = performance.now();
    // ready の間だけ数える: 失敗の画面で枠が消えると scrollTop が縮んで scroll が来る（枠の無い pageAt = 最後のページ）= 読書位置を壊す
    if (!scroller || !pageCount || status !== "ready") return;
    currentPage = pageAt(scroller.scrollTop + scroller.clientHeight * 0.4);
    pageInput = String(currentPage);
    clearTimeout(saveTimer);
    saveTimer = setTimeout(() => saveBookPos(b.id, currentPage), 400);
  }

  function jump() {
    const n = Math.min(pageCount, Math.max(1, parseInt(pageInput, 10) || 1));
    pageInput = String(n);
    scrollToPage(n);
  }

  function editable(el: EventTarget | null) {
    const e = el as HTMLElement | null;
    return !!e && (e.tagName === "INPUT" || e.tagName === "TEXTAREA" || e.isContentEditable);
  }

  /* 上にエディタ / モーダル / 取込があったか（capture 段で控える = PdfViewer の coveredAtKey と同じ型）。モーダルの window keydown
     （例: Settings から開いた MigrationModal の Esc）は onKey より先に走って閉じるので、onKey の時点の状態を見ると同じ Esc で本のタブまで閉じる */
  let coveredAtKey = false;
  function onKeyCapture() {
    coveredAtKey = modalOpen() || app.editorOpen || !!app.importJob;
  }

  function onKey(e: KeyboardEvent) {
    if (!untrack(() => front) || coveredAtKey || modalOpen() || app.editorOpen || app.importJob || composing(e)) return;
    const cmd = e.metaKey || e.ctrlKey;
    if (cmd && (e.key === "=" || e.key === "+")) {
      e.preventDefault();
      zoomBy(1.15);
    } else if (cmd && e.key === "-") {
      e.preventDefault();
      zoomBy(1 / 1.15);
    } else if (cmd && e.key === "0") {
      e.preventDefault();
      void setZoom("fit");
    } else if (cmd && !e.shiftKey && (e.key === "a" || e.key === "A") && status === "ready" && !editable(e.target)) {
      // ⌘A = 今のページの文字だけ（既定のままだとアプリ全体 = 段・ヒットの一覧まで選んでコピーに入る）。描いていない / 文字の無いページは何も選ばない
      e.preventDefault();
      const layer = rendered.get(currentPage)?.layer;
      const sel = document.getSelection();
      sel?.removeAllRanges();
      if (layer && sel) {
        const r = document.createRange();
        r.selectNodeContents(layer);
        sel.addRange(r);
      }
    } else if (cmd && !e.shiftKey && (e.key === "f" || e.key === "F") && status === "ready") {
      e.preventDefault();
      openPane("search");
    } else if (cmd || e.altKey) {
      return;
    } else if (e.key === "Escape") {
      if (editable(e.target)) (e.target as HTMLElement).blur(); // 入力欄から抜ける・チャットの入力欄でタブを閉じない
      else if (!(e.target as Element | null)?.closest?.(".wk-ch")) {
        e.preventDefault();
        onClose();
      }
    } else if (editable(e.target)) {
      return;
    } else if (e.key === "ArrowRight" || e.key === "PageDown") {
      e.preventDefault();
      scrollToPage(Math.min(pageCount, currentPage + 1));
    } else if (e.key === "ArrowLeft" || e.key === "PageUp") {
      e.preventDefault();
      scrollToPage(Math.max(1, currentPage - 1));
    }
  }

  /** 隠れたまま HIDDEN_RELEASE_MS 経ったら、描いたページを全部捨てる・待ちを空に・描きかけを止める（枠の寸法とスクロール位置は残る =
      前面に戻ったら下の effect が帯を描き直す）。⌘1 ⌘2 の往復を描き直しで待たせないため即時ではなく遅延（PdfViewer と同じ間合い） */
  const HIDDEN_RELEASE_MS = 30_000;
  function releaseHidden() {
    if (disposed) return;
    pending.clear();
    for (const n of [...tasks.keys()]) cancelRender(n);
    releaseWaiting();
    rendering.clear(); // getPage を待っている呼び出しも描かない
    for (const n of [...rendered.keys()]) dropPage(n);
  }

  // 前面に戻った = 隠れている間に描かなかった帯を描く・ページにフォーカス。隠れている間に幅が変わっていたら 1 回だけ合わせ直す
  // （setZoom が帯を描く = 帯の描き直しを二重に頼まない）。隠れた = 30 秒で描いたページを捨てる（戻れば effect の cleanup がタイマーを消す）
  $effect(() => {
    if (!front) {
      untrack(stopSearch); // 隠れたタブは読まない（1.5 GB を裏で読み続けない・裏の本のスクロール位置を動かさない）。Enter で続き
      const t = setTimeout(() => untrack(releaseHidden), HIDDEN_RELEASE_MS);
      return () => clearTimeout(t);
    }
    untrack(() => {
      if (fitStale) {
        fitStale = false;
        void setZoom("fit");
      } else queueVisible();
      kickText();
      if (status === "ready") scroller?.focus({ preventScroll: true });
    });
  });

  // 幅合わせのときだけ、幅が変わったら描き直す（窓のリサイズ・右ペインの開閉・チャットの柱の開閉）。
  // 隠れている（前面でない）間は合わせ直さない = 描き直さない。印（fitStale）だけ付け、前面に戻ったときに 1 回合わせる
  // （PdfViewer の fitStale と同じ形。読み手は全部 .tabs-page の幅に追従する = 柱の開閉 1 回で開いている本が全部描き直さない）
  let resizeTimer: ReturnType<typeof setTimeout> | undefined;
  let lastW = 0;
  let fitStale = false;
  function watchSize(el: HTMLDivElement) {
    const ro = new ResizeObserver(() => {
      if (el.clientWidth === lastW) return;
      lastW = el.clientWidth;
      if (zoomMode !== "fit" || status !== "ready" || !el.clientWidth) return;
      clearTimeout(resizeTimer);
      if (!untrack(() => front)) {
        fitStale = true;
        return;
      }
      // 待つ間に隠れた（タブを切り替えた）= 合わせ直さずに印だけ
      resizeTimer = setTimeout(() => {
        if (untrack(() => front)) void setZoom("fit");
        else fitStale = true;
      }, 150);
    });
    ro.observe(el);
    return { destroy: () => ro.disconnect() };
  }

  // 前面に戻った本を取り寄せの 1 冊に（別の本を開いて切り替わっていた）。既に手元にある本では Rust が何もしない
  $effect(() => {
    const f = front;
    untrack(() => {
      if (f === wasFront) return;
      wasFront = f;
      if (f && pullArmed) askPull(true);
      else if (!f) askPull(false); // 後ろへ回った = 棚の取り寄せを待たせる印を外す（状態だけ問う）
    });
  });

  onMount(() => {
    void load();
    window.addEventListener("keydown", onKeyCapture, true);
    window.addEventListener("keydown", onKey);
  });

  onDestroy(() => {
    try {
      disposed = true;
      window.removeEventListener("keydown", onKeyCapture, true);
      window.removeEventListener("keydown", onKey);
      clearTimeout(saveTimer);
      clearTimeout(resizeTimer);
      clearTimeout(textTimer);
      textQueue.clear();
      pullClosed(b.root, b.id);
      takeGoto(b.id); // 閉じた = 使わなかったリンクの頁の頼みを残さない
      if (pageCount) saveBookPos(b.id, currentPage);
      observer?.disconnect();
      keeper?.disconnect();
      pending.clear();
      searchAC?.abort();
      reader?.close();
      guard.destroy();
      texts.length = 0;
      releaseWaiting();
      rendering.clear();
      for (const n of [...tasks.keys()]) cancelRender(n);
      for (const r of rendered.values()) releaseCanvas(r.canvas);
      rendered.clear();
      ac.abort();
      const task = loadingTask;
      doc = null;
      // pdf.js v6: 後始末は loadingTask.destroy()（通信の中断 + worker の破棄）。閉じたものの失敗は握る
      void task?.destroy().catch(() => {});
    } catch (e) {
      console.error("shelf viewer cleanup failed:", e);
    }
  });
</script>

<div class="viewer-overlay sh-v" class:v-hidden={!front}>
  <div class="sh-v-bar">
    <button class="sh-v-btn" title={t("タブを閉じる（⌘W）")} aria-label={t("タブを閉じる（⌘W）")} onclick={onClose}>×</button>
    <div class="sh-v-title" title={bookPlace(b.root, b.path)}>{b.title}</div>
    {#if status === "ready"}
      <div class="sh-v-pager">
        <input aria-label={t("ページ番号")} bind:value={pageInput} onchange={jump} onkeydown={(e) => e.key === "Enter" && !composing(e) && jump()} />
        <span>/ {pageCount}</span>
      </div>
      <div class="sh-v-zoom">
        <button class="sh-v-btn" title={t("縮小（⌘-）")} aria-label={t("縮小（⌘-）")} onclick={() => zoomBy(1 / 1.15)}>−</button>
        <span class="sh-v-pct">{Math.round(effectiveScale * 100)}%</span>
        <button class="sh-v-btn" title={t("拡大（⌘+）")} aria-label={t("拡大（⌘+）")} onclick={() => zoomBy(1.15)}>{t("＋")}</button>
        <button class="sh-v-btn" class:sh-v-on={zoomMode === "fit"} title={t("幅に合わせる（⌘0）")} onclick={() => void setZoom("fit")}>{t("幅")}</button>
      </div>
    {/if}
    {#if hasOutline && status === "ready"}
      <button class="sh-v-btn" class:sh-v-on={shows("toc")} aria-pressed={shows("toc")} onclick={() => barTab("toc")}>{t("目次")}</button>
    {/if}
    {#if status === "ready"}
      <button class="sh-v-btn" class:sh-v-on={shows("search")} aria-pressed={shows("search")} title={t("文書内検索 (⌘F)")} onclick={() => barTab("search")}>{t("検索")}</button>
    {/if}
    {#if status === "ready" && pullPct !== null}
      <span class="sh-v-pull" role="status" title={t("この本をクラウドから取り寄せています（読み終えると頁送りが速くなります）")}>{t("取り寄せ中")} {pullPct}%</span>
    {/if}
    <button class="sh-v-btn" onclick={() => revealBook(b.root, b.id)}>{t("Finder で表示")}</button>
    <button class="sh-v-btn" onclick={() => openExternal(b.root, b.id)}>{t("外部で開く")}</button>
    <PaneToggle open={app.detailOpen} ontoggle={toggleDetail} />
  </div>
  <div class="sh-v-main" class:sh-v-noinfo={!app.detailOpen}>
    <div class="sh-v-body" tabindex="-1" bind:this={scroller} onscroll={onScroll} use:watchSize>
      {#if status === "loading"}
        <div class="sh-v-center">
          <div class="spinner"></div>
          {#if fetching}
            <p>{t("クラウドから取り寄せています…")}{#if pullPct !== null}<span class="sh-v-pullpct">{` ${pullPct}%`}</span>{/if}</p>
            <p class="sh-v-note">{t("手元に無い本（Google Drive などの）を初めて開くときは時間がかかります。大きい本は数分")}</p>
          {:else}
            <p>{t("開いています…")}</p>
          {/if}
        </div>
      {:else if status === "error"}
        <div class="sh-v-center">
          <p class="sh-v-err">{t("読み込みに失敗しました")}</p>
          <p>{errorMsg}</p>
          <div class="sh-v-acts">
            <button class="sh-v-btn" onclick={retry}>{t("再試行")}</button>
            <button class="sh-v-btn" onclick={() => openExternal(b.root, b.id)}>{t("外部で開く")}</button>
          </div>
        </div>
      {:else}
        {#each { length: pageCount } as _, i (i)}
          <div class="sh-v-page" data-page={i + 1} style="width:{placeW}px;height:{placeH}px" use:pageEl={i + 1}></div>
        {/each}
      {/if}
    </div>
    <!-- 右ペイン = 情報 / 目次 / 検索の切替（LIBRARY の読み手の右バーと同じ見た目 = app.css の .side-tabs）。隠れている読み手は作らない -->
    {#if front && app.detailOpen}
      <aside class="sh-v-pane" bind:this={sideEl}>
        <div class="side-tabs">
          <button class:active={paneTab === "info"} onclick={() => setTab("info")}>{t("情報")}</button>
          {#if hasOutline && status === "ready"}
            <button class:active={paneTab === "toc"} onclick={() => setTab("toc")}>{t("目次")}</button>
          {/if}
          {#if status === "ready"}
            <button class:active={paneTab === "search"} title={t("文書内検索 (⌘F)")} onclick={() => setTab("search")}>
              {t("検索")}{#if hits.length} <span class="dim">{hits.length}</span>{/if}
            </button>
          {/if}
        </div>
        {#if paneTab === "toc" && hasOutline && status === "ready"}
          <OutlineTab doc={outlineDoc} onJump={jumpTo} />
        {:else if paneTab === "search" && status === "ready"}
          <ShelfSearch
            bind:this={searchPanel}
            query={sq}
            {phase}
            error={searchErr}
            done={sDone}
            total={pageCount}
            {hits}
            {matchIdx}
            {capped}
            {noText}
            failed={failedN}
            onInput={onSearchInput}
            onEnter={onSearchEnter}
            onStop={stopSearch}
            onPrev={() => goToHit(matchIdx - 1)}
            onNext={() => goToHit(matchIdx + 1)}
            onPick={goToHit}
            onClear={clearSearch}
            onLeave={() => scroller?.focus({ preventScroll: true })}
          />
        {:else}
          <ShelfInfo book={b} />
        {/if}
      </aside>
    {/if}
  </div>
</div>

<style>
  .sh-v { display: flex; flex-direction: column; background: var(--bg); }
  .sh-v-bar { flex: none; height: 42px; display: flex; align-items: center; gap: 8px; padding: 0 10px; background: var(--panel); border-bottom: 1px solid var(--border); }
  .sh-v-title { flex: 1 1 0; min-width: 0; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .sh-v-btn { flex: none; height: 26px; padding: 0 9px; font-size: 12px; white-space: nowrap; border: 1px solid var(--border); border-radius: 6px; background: var(--panel); }
  .sh-v-btn:hover { border-color: var(--accent); }
  .sh-v-btn.sh-v-on { color: var(--accent); border-color: var(--accent); }
  .sh-v-pager { flex: none; display: flex; align-items: center; gap: 5px; color: var(--dim); font-size: 12px; }
  .sh-v-pager input { width: 52px; height: 26px; padding: 0 4px; text-align: center; border: 1px solid var(--border); border-radius: 6px; background: var(--bg); }
  .sh-v-zoom { flex: none; display: flex; align-items: center; gap: 4px; }
  .sh-v-pct { width: 42px; text-align: center; color: var(--dim); font-size: 11.5px; }
  .sh-v-pull { flex: none; color: var(--dim); font-size: 11.5px; white-space: nowrap; }
  .sh-v-pullpct { color: var(--dim); }
  .sh-v-main { flex: 1; min-height: 0; display: grid; grid-template-columns: minmax(0, 1fr) 380px; }
  .sh-v-main.sh-v-noinfo { grid-template-columns: minmax(0, 1fr); }
  .sh-v-pane { min-width: 0; min-height: 0; display: flex; flex-direction: column; border-left: 1px solid var(--border); background: var(--panel); }
  .sh-v-body { position: relative; min-height: 0; overflow: auto; padding: 16px 0 60px; outline: none; background: #3c4047; }
  .sh-v-page { position: relative; margin: 0 auto 12px; background: #fff; box-shadow: 0 2px 10px rgba(0, 0, 0, 0.35); }
  /* 文字の層（viewer/pdf-layers.css の .textLayer）の上に重ねるヒットの帯。canvas は選択に入れない（ページをまたぐ選択でページ全体が青く染まる） */
  .sh-v-page :global(canvas) { display: block; -webkit-user-select: none; user-select: none; }
  /* 選択の守り（selguard.ts）: .endOfContent を常にページ全面に（本家は選択中だけ）= 隙間で押したヒット先をこの div にして始点を最寄りの行に置く。
     z-index は viewer/pdf-layers.css のまま（0 = span の 1 より下）。隙間の上でも I ビーム */
  .sh-v-page :global(.textLayer .endOfContent) { top: 0; cursor: text; -webkit-user-select: text; user-select: text; }
  /* 選択の色は明示する = LIBRARY の選択帯（app.css の .selband）と同じ色。pdf.js の CSS の既定（AccentColor の color-mix）には頼らない
     （画面の外の WKWebView の snapshot は素の文字の選択も塗らない = 選択の見え方は実機で見る） */
  .sh-v-page :global(.textLayer ::selection) { background: rgba(26, 115, 232, 0.32); color: transparent; }
  .sh-v-page :global(.sh-v-hits) { position: absolute; inset: 0; z-index: 2; pointer-events: none; }
  .sh-v-page :global(.sh-v-hit) { position: absolute; background: rgba(255, 213, 79, 0.42); border-radius: 1px; }
  .sh-v-page :global(.sh-v-hit.sh-v-cur) { background: rgba(255, 138, 0, 0.5); outline: 1px solid #ff8a00; }
  .sh-v-page:global(.sh-v-failed)::after { content: "✕"; position: absolute; inset: 0; display: grid; place-items: center; color: #999; font-size: 20px; }
  .sh-v-center { height: 100%; display: flex; flex-direction: column; gap: 12px; align-items: center; justify-content: center; color: #d5dbe3; font-size: 12px; text-align: center; padding: 0 24px; }
  .sh-v-err { color: #ff9a8c; font-size: 13px; }
  .sh-v-note { max-width: 420px; color: #9aa3ad; line-height: 1.5; }
  .sh-v-acts { display: flex; gap: 8px; }
  .sh-v-acts .sh-v-btn { color: var(--text); } /* .sh-v-center の淡い字を継がない（白い地のボタンで読めない） */
</style>
