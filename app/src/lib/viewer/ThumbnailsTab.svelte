<script lang="ts">
  import { untrack } from "svelte";
  import type { PDFDocumentProxy, RenderTask } from "pdfjs-dist";
  import { i18n, t } from "../i18n.svelte";
  /* ページ（サムネイル）タブ（Acrobat 参照）。
     サイドバー内に独立した IntersectionObserver を張り、可視近傍だけ描画。
     メインの遅延描画とは別の page proxy 経路だが、pdf.js は同一ページの複数 canvas への
     並行 render を許容する（intentState.operatorList を共有）。それでも CPU を抑えるため
     サムネ描画は直列キューで 1 枚ずつ処理する。待ちからは見えている所に最も近い 1 枚を取り、描画帯（400px）を出たページは
     待ちから外す（速く送っても通り過ぎたページを描かない）。保持帯（1200px）を出たページは canvas を返して枠だけに戻す
     （枠の寸法は残す = スクロールの長さは同じ・戻れば描き直す）。page.cleanup は呼ばない（描画命令は本文の描き直しと共有）。 */

  let {
    doc,
    pageCount,
    currentPage,
    baseSizes,
    onJump,
  }: {
    doc: PDFDocumentProxy | null;
    pageCount: number;
    currentPage: number;
    baseSizes: { w: number; h: number }[]; // 1-indexed・intrinsic(scale=1)。親 load() で確定済み
    onJump: (page: number) => void;
  } = $props();

  const TARGET_W = 150; // サムネの目標横幅(px)

  let scroller = $state<HTMLDivElement | null>(null);
  const thumbEls: (HTMLElement[] | null)[] = []; // 1-indexed（[wrap, canvasHolder]）
  const rendered = new Set<number>(); // 描きかけ + 描き済み（ここにいる間は待ちに足さない = 二重に描かない）
  const queued = new Set<number>(); // 描画待ち（挿入順 = 同じ距離のときに先に入った方を取る）
  const inDraw = new Set<number>(); // 描画帯（400px）の中
  const inKeep = new Set<number>(); // 保持帯（1200px）の中
  const keepSeen = new Set<number>(); // 保持帯の IO が 1 度でも知らせたページ（知らせの前は外と見なさない = 最初の知らせは observe の後に遅れて来る）
  let running = false;
  let drawing = 0; // 描きかけのページ（0 = 無し）
  let io: IntersectionObserver | null = null; // 描画帯
  let ioKeep: IntersectionObserver | null = null; // 保持帯
  let built = false;
  let disposed = false; // タブを外した（unmount）後は描かない
  let task: RenderTask | null = null; // 進行中の RenderTask（外すときに打ち切る）
  const canvases = new Set<HTMLCanvasElement>(); // 作った canvas（外すときに bitmap を返す）

  /** canvas の bitmap を返す（WebKit は canvas の GC を待たない） */
  function releaseCanvas(c: HTMLCanvasElement) {
    c.width = 0;
    c.height = 0;
    canvases.delete(c);
  }

  // タブを外す: 監視・待ち・描きかけを止め、描いた canvas の bitmap を返す
  $effect(() => {
    return () => {
      disposed = true;
      io?.disconnect();
      ioKeep?.disconnect();
      queued.clear();
      const t = task;
      task = null;
      try {
        t?.cancel();
      } catch (e) {
        console.warn("thumb cancel failed", e);
      }
      for (const c of [...canvases]) releaseCanvas(c);
    };
  });

  function thumbScale(n: number): number {
    const b = baseSizes[n];
    return b && b.w > 0 ? TARGET_W / b.w : 0.2;
  }

  // 枠を組むのは scroller と文書が揃った 1 回だけ。build が読む currentPage・頁数・言語に effect を結ばない
  // （結ぶと本文の頁が変わるたびに cleanup が IO を外し、次は built で戻る = 以後 IO が何も知らせない）
  $effect(() => {
    if (!scroller || !doc || built) return;
    built = true;
    untrack(build);
    return () => {
      io?.disconnect();
      ioKeep?.disconnect();
    };
  });

  // currentPage が変わったら強調 + 視野内へ
  $effect(() => {
    const n = currentPage;
    for (let i = 1; i <= pageCount; i++) {
      const els = thumbEls[i];
      if (els) els[0].classList.toggle("active", i === n);
    }
    const cur = thumbEls[n]?.[0];
    if (cur && scroller) {
      const cr = scroller.getBoundingClientRect();
      const tr = cur.getBoundingClientRect();
      if (tr.top < cr.top || tr.bottom > cr.bottom) {
        cur.scrollIntoView({ block: "nearest" });
      }
    }
  });

  // サムネイルの title（「ページ n」）は DOM に直接置く → 言語の切替で書き直す
  $effect(() => {
    i18n.lang;
    scroller?.querySelectorAll<HTMLElement>(".th").forEach((w) => (w.title = `${t("ページ")} ${w.dataset.page}`));
  });

  function build() {
    if (!scroller) return;
    scroller.replaceChildren();
    io = new IntersectionObserver(onIntersect, {
      root: scroller,
      rootMargin: "400px 0px 400px 0px",
      threshold: 0,
    });
    // 作る順は描画帯 → 保持帯（WebKit は IO の callback を作った順に同じ task の中で配る = 保持帯の「出た」が描画帯の「出た」より先に来ない）
    ioKeep = new IntersectionObserver(onKeepIntersect, {
      root: scroller,
      rootMargin: "1200px 0px 1200px 0px",
      threshold: 0,
    });
    for (let n = 1; n <= pageCount; n++) {
      const b = baseSizes[n] ?? { w: TARGET_W, h: TARGET_W * 1.3 };
      const s = thumbScale(n);
      const wrap = document.createElement("button");
      wrap.className = "th placeholder";
      wrap.dataset.page = String(n);
      wrap.title = `${t("ページ")} ${n}`;
      wrap.onclick = () => onJump(n);

      const holder = document.createElement("div");
      holder.className = "th-canvas";
      holder.style.width = Math.round(b.w * s) + "px";
      holder.style.height = Math.round(b.h * s) + "px";

      const num = document.createElement("div");
      num.className = "th-num";
      num.textContent = String(n);

      wrap.append(holder, num);
      scroller.appendChild(wrap);
      thumbEls[n] = [wrap, holder];
      io.observe(wrap);
      ioKeep.observe(wrap);
    }
    // 初期状態の currentPage 強調
    thumbEls[currentPage]?.[0].classList.add("active");
  }

  function onIntersect(entries: IntersectionObserverEntry[]) {
    for (const e of entries) {
      const n = Number((e.target as HTMLElement).dataset.page);
      if (!e.isIntersecting) {
        inDraw.delete(n);
        queued.delete(n);
        continue;
      }
      inDraw.add(n);
      if (rendered.has(n) || queued.has(n)) continue;
      queued.add(n);
    }
    void pump();
  }

  /** 保持帯の IO: 出たページは描いた canvas を返して枠だけに戻す（「×」も枠だけに戻す = 戻れば描き直す）。描きかけは描き終えた時に見る。
      入ったページが描画帯の中で描いていなければ待ちへ（同じ callback に [出た, 入った] が積まれても、描画帯の中のページを落とさない） */
  function onKeepIntersect(entries: IntersectionObserverEntry[]) {
    for (const e of entries) {
      const n = Number((e.target as HTMLElement).dataset.page);
      keepSeen.add(n);
      if (e.isIntersecting) {
        inKeep.add(n);
        if (inDraw.has(n) && !rendered.has(n)) queued.add(n);
        continue;
      }
      inKeep.delete(n);
      queued.delete(n);
      const els = thumbEls[n];
      if (!els || n === drawing) continue;
      const [wrap, holder] = els;
      if (!holder.firstChild) continue; // 描いていない枠（最初の知らせで大半のページがここ）は触らない
      for (const c of holder.querySelectorAll("canvas")) releaseCanvas(c);
      holder.replaceChildren();
      wrap.classList.add("placeholder");
      rendered.delete(n);
    }
    void pump();
  }

  /** 両方の帯を出た（保持帯の IO が出たと知らせ、描画帯にもいない） */
  function gone(n: number): boolean {
    return !inDraw.has(n) && keepSeen.has(n) && !inKeep.has(n);
  }

  /** 待ちから見えている所に最も近い 1 枚を取り出す（同じ距離なら先に入った方）。枠の .th の offsetParent はスクロール枠でなく
      ビューア全体なので、スクロール枠と枠の画面上の位置（getBoundingClientRect）の差で比べる。読むのは待ちの数だけ（描画帯の中の数枚） */
  function dequeueClosest(): number | undefined {
    const sr = scroller?.getBoundingClientRect();
    const mid = sr ? sr.top + (scroller?.clientHeight ?? 0) / 2 : 0;
    let best: number | undefined;
    let bestDist = Infinity;
    for (const n of queued) {
      const el = thumbEls[n]?.[0];
      const r = el?.getBoundingClientRect();
      const d = r ? Math.abs(r.top + r.height / 2 - mid) : 0;
      if (best === undefined || d < bestDist) {
        best = n;
        bestDist = d;
      }
    }
    if (best !== undefined) queued.delete(best);
    return best;
  }

  async function pump() {
    if (running) return;
    running = true;
    try {
      while (queued.size && !disposed) {
        const n = dequeueClosest();
        if (n === undefined) break;
        drawing = n;
        try {
          await renderThumb(n);
        } finally {
          drawing = 0;
        }
      }
    } finally {
      running = false;
    }
  }

  async function renderThumb(n: number) {
    const els = thumbEls[n];
    if (!els || disposed) return;
    const [wrap, holder] = els;
    rendered.add(n);
    let canvas: HTMLCanvasElement | null = null;
    try {
      const page = await doc!.getPage(n);
      if (disposed) return;
      const s = thumbScale(n);
      const viewport = page.getViewport({ scale: s });
      const dpr = window.devicePixelRatio || 1;
      canvas = document.createElement("canvas");
      canvases.add(canvas);
      canvas.width = Math.floor(viewport.width * dpr);
      canvas.height = Math.floor(viewport.height * dpr);
      canvas.style.width = viewport.width + "px";
      canvas.style.height = viewport.height + "px";
      const ctx = canvas.getContext("2d")!;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      const t = page.render({ canvasContext: ctx, viewport } as Parameters<typeof page.render>[0]);
      task = t;
      try {
        await t.promise;
      } finally {
        if (task === t) task = null;
      }
      if (disposed) return;
      // 描いている間に両方の帯を出た: 置かずに bitmap を返す（戻れば描き直す）
      if (gone(n)) {
        releaseCanvas(canvas);
        rendered.delete(n);
        return;
      }
      holder.replaceChildren(canvas);
      wrap.classList.remove("placeholder");
    } catch (e) {
      rendered.delete(n); // 再試行余地を残す
      if (canvas) releaseCanvas(canvas);
      // 外したときの打ち切り（RenderingCancelledException）は失敗として出さない
      if (disposed || (e as Error | null)?.name === "RenderingCancelledException") return;
      wrap.classList.remove("placeholder");
      holder.textContent = "×";
      console.error("thumb", n, e);
    }
  }
</script>

<div class="side-scroll thumbs" bind:this={scroller}></div>
