<script lang="ts">
  /* 本棚の EPUB の読み手（PDF は ShelfViewer）。新しいタブ・全面・⌘W・Esc。
     - 中身は Rust が 1 項目ずつ返す（shelf_epub_entry）= 本の全量を運ばない。項目は blob URL（epub.ts の EpubResources）
     - 本文は信用しない HTML: 無害化（epub.ts）+ CSP の meta + iframe の sandbox="allow-same-origin"（allow-scripts なし）。
       iframe は押下を受けない（pointer-events: none = 本の中のリンクで iframe が外へ遷移しない・焦点も奪われない）。
       ページ送りは上に重ねた左右の帯・キー・ホイール。親は同じ origin の blob 文書を読める（ページ分けの style を足して測る）
     - 流れる本 = CSS の段組みで 1 画面 = 1 段（縦書きは段が縦に並ぶ = scrollTop）。固定レイアウト = 1 項目 = 1 ページを縮めて載せる
     - 読書位置 = ui_shelf_pos の値に 1 + 章 + 章の中の割合（epub.ts の encodePos）。文字の大きさはこのアプリの起動の間だけ覚える
     - 目次・ページ送り・文字の大きさだけ。注釈・検索・ハイライトは作らない */
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import PaneToggle from "../PaneToggle.svelte";
  import { t } from "../i18n.svelte";
  import { composing } from "../input";
  import { app, modalOpen, toggleDetail } from "../state.svelte";
  import { errText } from "../err";
  import { decodePos, decodeText, encodePos, EpubResources, fixedPageSize, parseSection, sanitizeSection, serializeSection, spineIndex, typeOf, unsafeReason, type EpubInfo, type EpubToc } from "./epub";
  import { shelfIpc } from "./ipc";
  import ShelfInfo from "./ShelfInfo.svelte";
  import { bookPos, epubScale, openExternal, revealBook, saveBookPos, setEpubScale } from "./shelf.svelte";
  import type { ShelfBookTab } from "./tree";

  let { book, front, onClose }: { book: ShelfBookTab; front: boolean; onClose: () => void } = $props();
  const b = untrack(() => $state.snapshot(book)) as ShelfBookTab;

  let status = $state<"loading" | "ready" | "error">("loading");
  let errorMsg = $state("");
  let info = $state.raw<EpubInfo | null>(null);
  let section = $state(0);
  let page = $state(0);
  let pages = $state(1);
  /** 右ペイン（app.detailOpen = 一覧・本棚と共通の開閉・⌘⌥I）の中の切替 = 情報 / 目次（目次を左に出さない）。
      開いたときの既定は情報・保存しない（この本のタブが開いている間だけ覚える） */
  let paneTab = $state<"info" | "toc">("info");
  let paneEl = $state<HTMLElement | null>(null);
  const tocShown = $derived(app.detailOpen && paneTab === "toc");
  /** 右ペインの切替。目次から離れるとき焦点が中なら本文へ（body へ落ちて次の Esc でタブを閉じない = PDF の読み手の setTab と同じ） */
  function setTab(v: "info" | "toc") {
    if (v !== paneTab && paneEl?.contains(document.activeElement)) area?.focus({ preventScroll: true });
    paneTab = v;
  }
  /** 段の「目次」: 右ペインが閉じていれば開いて目次へ・目次を見せている間にもう一度押す = 情報へ戻す（右ペインの開閉は ▣ / ⌘⌥I） */
  function barToc() {
    if (tocShown) setTab("info");
    else {
      if (!app.detailOpen) toggleDetail();
      setTab("toc");
    }
  }
  // 右ペインを閉じる（▣・⌘⌥I）とき、その中に焦点があれば本文へ（body へ落とさない）
  $effect.pre(() => {
    if (app.detailOpen) return;
    untrack(() => {
      if (front && paneEl?.contains(document.activeElement)) void tick().then(() => area?.focus({ preventScroll: true }));
    });
  });
  let scale = $state(epubScale());
  /** ページ送りの向き（rtl = 左が次）。目録の page-progression-direction・無ければ本文の書字方向（縦書き = rtl） */
  let rtl = $state(false);
  let vertical = false;
  /** 横書きの右から左（アラビア語等）= scrollLeft が 0 から負へ */
  let rtlScroll = false;
  /** 章を開けなかった理由（その章だけ・ほかの章へは送れる） */
  let sectionErr = $state("");
  let fixed = $state(false);
  let fixedSize = { w: 0, h: 0 };

  let area = $state<HTMLDivElement | null>(null);
  let frame = $state<HTMLIFrameElement | null>(null);
  /** 今の章の項目の置き場（章を替えたら前の物を返す = 本の全部をメモリに溜めない） */
  let res: EpubResources | null = null;
  /** 読み込み途中の章の置き場（次の章へ移る・閉じるときに返す = 古い章が読み続けない・1 章の上限が同時に走る数だけ掛け算にならない） */
  let loading: EpubResources | null = null;
  let disposed = false;
  /** 章の文書の blob URL（今の章だけ持つ・替えたら返す）・読み込み中の物（閉じたら返す） */
  let docUrl: string | null = null;
  let pendingUrl: string | null = null;
  /** 章の読み込みの世代（速く送ったときに古い章の続きを捨てる） */
  let gen = 0;
  const M = 28; // 頁の余白（px）

  const fail = (e: unknown) => {
    if (disposed) return;
    status = "error";
    errorMsg = errText(e, 300);
  };

  const fetchEntry = (name: string) => shelfIpc.epubEntry(b.root, b.id, name);

  async function load() {
    try {
      const i = await shelfIpc.epubInfo(b.root, b.id);
      if (disposed) return;
      info = i;
      fixed = i.layout === "pre-paginated";
      const p = decodePos(bookPos(b.id), i.spine.length);
      status = "ready";
      await tick();
      await show(p.section, { frac: p.frac });
      if (untrack(() => front)) area?.focus({ preventScroll: true });
    } catch (e) {
      fail(e);
    }
  }

  /** 章 i を出す。at = 最初（既定）/ 最後 / 割合 / 断片（id）。開けない章はその章だけ理由を出す（前後の章へは送れる） */
  async function show(i: number, at: { last?: boolean; frac?: number; frag?: string } = {}) {
    const inf = info;
    if (!inf || !frame) return;
    const mine = ++gen;
    const path = inf.spine[i].href;
    const r = new EpubResources(inf, fetchEntry);
    loading?.dispose();
    loading = r;
    let url: string | null = null;
    try {
      const parsed = parseSection(decodeText(await r.fetch(path)), typeOf(inf, path));
      if (!parsed) throw new Error(t("この章を安全に表示できません（文書の形が読めません）"));
      const [doc, xhtml] = parsed;
      await sanitizeSection(doc, path, r);
      if (disposed || mine !== gen) return r.dispose();
      const { text, type } = serializeSection(doc, xhtml);
      // 載せる前に、書き出した文書を解釈し直して確かめる（CSP の meta が document.head に効く・外へ出る / 動く物が無い。だめなら載せない）
      const why = unsafeReason(text, type);
      if (why) {
        console.warn("shelf epub: section refused:", path, why);
        throw new Error(t("この章を安全に表示できません（文書の形が読めません）"));
      }
      url = URL.createObjectURL(new Blob([text], { type: `${type};charset=utf-8` })); // 文字コードは常に UTF-8（本の宣言に従わない）
      pendingUrl = url;
      const loaded = new Promise<void>((ok) => frame!.addEventListener("load", () => ok(), { once: true }));
      frame.src = url;
      await loaded;
      pendingUrl = null;
      if (disposed || mine !== gen) {
        URL.revokeObjectURL(url);
        return r.dispose();
      }
      if (docUrl) URL.revokeObjectURL(docUrl);
      docUrl = url;
      res?.dispose();
      res = r;
      if (loading === r) loading = null;
      section = i;
      sectionErr = "";
      layout();
      const d = frame.contentDocument;
      // 画像とフォントが来てから測り直す（来る前の高さで段の数を決めない）
      if (d) await Promise.race([d.fonts?.ready, new Promise((ok) => setTimeout(ok, 1500))]).catch(() => {});
      if (disposed || mine !== gen) return;
      layout();
      let target = 0;
      if (at.last) target = pages - 1;
      else if (at.frac !== undefined) target = Math.round(at.frac * pages);
      else if (at.frag) target = pageOfId(at.frag);
      go(Math.min(Math.max(target, 0), pages - 1));
    } catch (e) {
      r.dispose();
      if (loading === r) loading = null;
      if (url) URL.revokeObjectURL(url);
      if (pendingUrl === url) pendingUrl = null;
      if (disposed || mine !== gen) return;
      // その章だけ: 空の文書にして理由を出す（読み手ごと止めない）
      frame.removeAttribute("src");
      if (docUrl) URL.revokeObjectURL(docUrl);
      docUrl = null;
      res?.dispose();
      res = null;
      section = i;
      page = 0;
      pages = 1;
      sectionErr = errText(e, 300);
      remember();
    }
  }

  /** ページ分けの style を足して段の数を測る（大きさ・文字の大きさが変わるたびに） */
  function layout() {
    const d = frame?.contentDocument;
    if (!d || !d.documentElement || !area || !frame) return;
    const W = area.clientWidth;
    const H = area.clientHeight;
    let st = d.getElementById("openref-epub-layout") as HTMLStyleElement | null;
    if (!st) {
      st = d.createElementNS("http://www.w3.org/1999/xhtml", "style") as HTMLStyleElement;
      st.id = "openref-epub-layout";
      (d.head ?? d.documentElement).appendChild(st);
    }
    if (fixed) {
      const img = d.querySelector("img, svg, image") as Element | null;
      // viewport の meta → 最初の画像の大きさ → 1000x1400。どれも長い辺 10000 に縮める（本が書く寸法で巨大な iframe を作らない）
      fixedSize = fixedPageSize(d, img?.getBoundingClientRect());
      st.textContent = `html, body { margin: 0 !important; overflow: hidden !important; }`;
      const k = Math.min(W / fixedSize.w, H / fixedSize.h);
      frame.style.width = `${fixedSize.w}px`;
      frame.style.height = `${fixedSize.h}px`;
      frame.style.transform = `translate(${(W - fixedSize.w * k) / 2}px, ${(H - fixedSize.h * k) / 2}px) scale(${k})`;
      pages = 1;
      rtl = info?.dir === "rtl";
      return;
    }
    frame.style.width = `${W}px`;
    frame.style.height = `${H}px`;
    frame.style.transform = "";
    const wm = d.defaultView?.getComputedStyle(d.body ?? d.documentElement).writingMode ?? "";
    vertical = wm.startsWith("vertical") || wm.startsWith("tb");
    rtlScroll = !vertical && d.defaultView?.getComputedStyle(d.documentElement).direction === "rtl";
    rtl = info?.dir ? info.dir === "rtl" : vertical || rtlScroll;
    const col = vertical ? H - 2 * M : W - 2 * M;
    st.textContent = `
      html { width: ${W}px !important; height: ${H}px !important; max-width: none !important; max-height: none !important; margin: 0 !important;
        padding: ${M}px !important; box-sizing: border-box !important; overflow: hidden !important;
        column-width: ${col}px !important; column-gap: ${2 * M}px !important; column-fill: auto !important; font-size: ${Math.round(scale * 100)}% !important; }
      body { margin: 0 !important; padding: 0 !important; }
      img, svg, video { max-width: 100% !important; max-height: ${vertical ? W - 2 * M - 32 : H - 2 * M - 32}px !important; object-fit: contain; break-inside: avoid; }
    `;
    const se = d.scrollingElement ?? d.documentElement;
    pages = Math.max(1, vertical ? Math.round(se.scrollHeight / H) : Math.round(se.scrollWidth / W));
  }

  /** 断片（id）の要素のある段 */
  function pageOfId(id: string): number {
    const d = frame?.contentDocument;
    const el = d?.getElementById(id);
    if (!d || !el || !area) return 0;
    const se = d.scrollingElement ?? d.documentElement;
    const r = el.getBoundingClientRect();
    if (vertical) return Math.floor((r.top + se.scrollTop) / area.clientHeight);
    // 右から左の横書き = 最初の段が右端・scrollLeft は 0 から負へ
    if (rtlScroll) return Math.floor((area.clientWidth - r.right - se.scrollLeft) / area.clientWidth);
    return Math.floor((r.left + se.scrollLeft) / area.clientWidth);
  }

  function go(p: number) {
    const d = frame?.contentDocument;
    if (!d || !area) return;
    page = p;
    const se = d.scrollingElement ?? d.documentElement;
    if (vertical) se.scrollTop = p * area.clientHeight;
    else se.scrollLeft = (rtlScroll ? -p : p) * area.clientWidth;
    remember();
  }

  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  function remember() {
    clearTimeout(saveTimer);
    const v = encodePos(section, pages > 1 ? page / pages : 0);
    saveTimer = setTimeout(() => saveBookPos(b.id, v), 400);
  }

  function next() {
    if (!info || status !== "ready") return;
    if (page < pages - 1 && !sectionErr) go(page + 1);
    else if (section < info.spine.length - 1) void show(section + 1);
  }
  function prev() {
    if (!info || status !== "ready") return;
    if (page > 0 && !sectionErr) go(page - 1);
    else if (section > 0) void show(section - 1, { last: true });
  }
  /** 画面の左右（rtl の本は左が次） */
  const left = () => (rtl ? next() : prev());
  const right = () => (rtl ? prev() : next());

  function openToc(item: EpubToc) {
    if (!info) return;
    const i = spineIndex(info, item.href);
    if (i < 0) return;
    const frag = item.href.includes("#") ? item.href.slice(item.href.indexOf("#") + 1) : undefined;
    if (i === section && frag) go(Math.min(pageOfId(frag), pages - 1));
    else if (i === section && !frag) go(0);
    else void show(i, { frag });
  }

  function zoom(by: number) {
    if (fixed) return;
    const frac = pages > 1 ? page / pages : 0;
    scale = Math.min(2.4, Math.max(0.6, Math.round((scale + by) * 10) / 10));
    setEpubScale(scale);
    layout();
    go(Math.min(pages - 1, Math.round(frac * pages)));
  }

  /* ホイール / トラックパッド: ひと続きの動き（慣性の続きを含む）で 1 ページ = 250 ms 途切れてからの最初の動きだけ送る */
  let wheelLast = 0;
  function onWheel(e: WheelEvent) {
    const dlt = Math.abs(e.deltaY) > Math.abs(e.deltaX) ? e.deltaY : e.deltaX;
    e.preventDefault();
    const now = performance.now();
    const fresh = now - wheelLast > 250;
    wheelLast = now;
    if (!fresh || Math.abs(dlt) < 4) return;
    if (dlt > 0) next();
    else prev();
  }

  function editable(el: EventTarget | null) {
    const e = el as HTMLElement | null;
    return !!e && (e.tagName === "INPUT" || e.tagName === "TEXTAREA" || e.isContentEditable);
  }

  /* 上に窓があったか（capture 段で控える = ShelfViewer と同じ型。窓の Esc は先に走って閉じる） */
  let coveredAtKey = false;
  function onKeyCapture() {
    coveredAtKey = modalOpen() || app.editorOpen || !!app.importJob;
  }

  function onKey(e: KeyboardEvent) {
    if (!untrack(() => front) || coveredAtKey || modalOpen() || app.editorOpen || app.importJob || composing(e)) return;
    const cmd = e.metaKey || e.ctrlKey;
    if (cmd && (e.key === "=" || e.key === "+")) {
      e.preventDefault();
      zoom(0.1);
    } else if (cmd && e.key === "-") {
      e.preventDefault();
      zoom(-0.1);
    } else if (cmd || e.altKey) {
      return;
    } else if (e.key === "Escape") {
      if (editable(e.target)) (e.target as HTMLElement).blur();
      else if (!(e.target as Element | null)?.closest?.(".wk-ch")) {
        e.preventDefault();
        onClose();
      }
    } else if (editable(e.target) || (e.target as Element | null)?.closest?.(".wk-ch")) {
      return;
    } else if (e.key !== "ArrowLeft" && e.key !== "ArrowRight" && (e.target as Element | null)?.closest?.("button, select, a, .sh-e-pane")) {
      return; // 押せる物・目次・右ペインの上の Space / ↑↓ / PageUp/Down はそちらの物（Space で押す・↑↓ で目次を送る）
    } else if (e.key === "ArrowLeft") {
      e.preventDefault();
      left();
    } else if (e.key === "ArrowRight") {
      e.preventDefault();
      right();
    } else if (e.key === "PageDown" || (e.key === " " && !e.shiftKey) || e.key === "ArrowDown") {
      e.preventDefault();
      next();
    } else if (e.key === "PageUp" || (e.key === " " && e.shiftKey) || e.key === "ArrowUp") {
      e.preventDefault();
      prev();
    }
  }

  // 大きさが変わったら段を測り直す（割合を保つ）。隠れている間は印だけ = 前面に戻ったときに 1 回
  let stale = false;
  let resizeTimer: ReturnType<typeof setTimeout> | undefined;
  function watchSize(el: HTMLDivElement) {
    let lastW = 0;
    let lastH = 0;
    const ro = new ResizeObserver(() => {
      if ((el.clientWidth === lastW && el.clientHeight === lastH) || !el.clientWidth) return;
      lastW = el.clientWidth;
      lastH = el.clientHeight;
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        if (!untrack(() => front)) stale = true;
        else relayout();
      }, 120);
    });
    ro.observe(el);
    return { destroy: () => ro.disconnect() };
  }
  function relayout() {
    if (status !== "ready") return;
    const frac = pages > 1 ? page / pages : 0;
    layout();
    go(Math.min(pages - 1, Math.round(frac * pages)));
  }
  $effect(() => {
    if (!front) return;
    untrack(() => {
      if (stale) {
        stale = false;
        relayout();
      }
      if (status === "ready") area?.focus({ preventScroll: true });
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
      gen++;
      window.removeEventListener("keydown", onKeyCapture, true);
      window.removeEventListener("keydown", onKey);
      clearTimeout(resizeTimer);
      if (saveTimer !== undefined && info) {
        clearTimeout(saveTimer);
        saveBookPos(b.id, encodePos(section, pages > 1 ? page / pages : 0));
      }
      if (docUrl) URL.revokeObjectURL(docUrl);
      if (pendingUrl) URL.revokeObjectURL(pendingUrl);
      res?.dispose();
      loading?.dispose();
    } catch (e) {
      console.error("shelf epub cleanup failed:", e);
    }
  });

  const progress = $derived(info && info.spine.length ? Math.round(((section + (pages > 1 ? page / pages : 0)) / info.spine.length) * 100) : 0);
</script>

{#snippet tocList(items: EpubToc[], depth: number)}
  {#each items as it, i (i)}
    <button class="sh-e-toc-item" style="padding-left:{12 + depth * 14}px" disabled={!it.href} onclick={() => openToc(it)}>{it.label || "—"}</button>
    {#if it.children.length}{@render tocList(it.children, depth + 1)}{/if}
  {/each}
{/snippet}

<div class="viewer-overlay sh-e" class:v-hidden={!front}>
  <div class="sh-e-bar">
    <button class="sh-e-btn" title={t("タブを閉じる（⌘W）")} aria-label={t("タブを閉じる（⌘W）")} onclick={onClose}>×</button>
    {#if status === "ready" && info?.toc.length}
      <button class="sh-e-btn" class:sh-e-on={tocShown} aria-pressed={tocShown} onclick={barToc}>{t("目次")}</button>
    {/if}
    <div class="sh-e-title" title={b.title}>{info?.title || b.title}</div>
    {#if status === "ready"}
      <span class="sh-e-pct" title={t("読んだ割合")}>{progress}%</span>
      {#if !fixed}
        <button class="sh-e-btn" title={t("文字を小さく（⌘-）")} aria-label={t("文字を小さく（⌘-）")} onclick={() => zoom(-0.1)}>A−</button>
        <button class="sh-e-btn" title={t("文字を大きく（⌘+）")} aria-label={t("文字を大きく（⌘+）")} onclick={() => zoom(0.1)}>A+</button>
      {/if}
    {/if}
    <button class="sh-e-btn" onclick={() => revealBook(b.root, b.id)}>{t("Finder で表示")}</button>
    <button class="sh-e-btn" onclick={() => openExternal(b.root, b.id)}>{t("外部で開く")}</button>
    <PaneToggle open={app.detailOpen} ontoggle={toggleDetail} />
  </div>
  <div class="sh-e-main" class:sh-e-noinfo={!app.detailOpen}>
    <div class="sh-e-body">
      <div class="sh-e-area" tabindex="-1" bind:this={area} use:watchSize onwheel={onWheel}>
        {#if status === "loading"}
          <div class="sh-e-center"><div class="spinner"></div><p>{t("開いています…")}</p></div>
        {:else if status === "error"}
          <div class="sh-e-center">
            <p class="sh-e-err">{t("読み込みに失敗しました")}</p>
            <p>{errorMsg}</p>
            <button class="sh-e-btn" onclick={() => openExternal(b.root, b.id)}>{t("外部で開く")}</button>
          </div>
        {/if}
        {#if status === "ready" && sectionErr}
          <div class="sh-e-center sh-e-secterr">
            <p class="sh-e-err">{t("この章を開けません")}</p>
            <p>{sectionErr}</p>
          </div>
        {/if}
        <!-- 本文。sandbox は allow-same-origin だけ（スクリプトは動かない）。押下は受けない（下の帯が受ける） -->
        <iframe class="sh-e-frame" class:sh-e-gone={status !== "ready"} title={b.title} sandbox="allow-same-origin" bind:this={frame}></iframe>
        {#if status === "ready"}
          <button class="sh-e-zone sh-e-zone-l" aria-label={rtl ? t("次のページ") : t("前のページ")} onclick={left}></button>
          <button class="sh-e-zone sh-e-zone-r" aria-label={rtl ? t("前のページ") : t("次のページ")} onclick={right}></button>
        {/if}
      </div>
    </div>
    <!-- 右ペイン = 情報 / 目次の切替（LIBRARY の読み手の右バーと同じ見た目 = app.css の .side-tabs）。隠れている読み手は作らない -->
    {#if front && app.detailOpen}
      <aside class="sh-e-pane" bind:this={paneEl}>
        <div class="side-tabs">
          <button class:active={paneTab === "info"} onclick={() => setTab("info")}>{t("情報")}</button>
          {#if status === "ready" && info?.toc.length}
            <button class:active={paneTab === "toc"} onclick={() => setTab("toc")}>{t("目次")}</button>
          {/if}
        </div>
        {#if paneTab === "toc" && status === "ready" && info?.toc.length}
          <nav class="sh-e-toc" aria-label={t("目次")}>{@render tocList(info.toc, 0)}</nav>
        {:else}
          <ShelfInfo book={b} />
        {/if}
      </aside>
    {/if}
  </div>
</div>

<style>
  .sh-e { display: flex; flex-direction: column; background: var(--bg); }
  .sh-e-bar { flex: none; height: 42px; display: flex; align-items: center; gap: 8px; padding: 0 10px; background: var(--panel); border-bottom: 1px solid var(--border); }
  .sh-e-title { flex: 1 1 0; min-width: 0; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .sh-e-btn { flex: none; height: 26px; padding: 0 9px; font-size: 12px; white-space: nowrap; border: 1px solid var(--border); border-radius: 6px; background: var(--panel); }
  .sh-e-btn:hover { border-color: var(--accent); }
  .sh-e-btn.sh-e-on { color: var(--accent); border-color: var(--accent); }
  .sh-e-pct { flex: none; color: var(--dim); font-size: 11.5px; min-width: 34px; text-align: right; }
  .sh-e-main { flex: 1; min-height: 0; display: grid; grid-template-columns: minmax(0, 1fr) 380px; }
  .sh-e-main.sh-e-noinfo { grid-template-columns: minmax(0, 1fr); }
  .sh-e-body { min-height: 0; display: flex; }
  .sh-e-pane { min-width: 0; min-height: 0; display: flex; flex-direction: column; border-left: 1px solid var(--border); background: var(--panel); }
  .sh-e-toc { flex: 1 1 auto; min-height: 0; overflow-y: auto; padding: 6px 0; }
  .sh-e-toc-item { display: block; width: 100%; text-align: left; border: 0; background: transparent; padding: 5px 12px; font-size: 12.5px; line-height: 1.4; color: var(--text); white-space: normal; }
  .sh-e-toc-item:hover:not(:disabled) { background: var(--accent-soft); }
  .sh-e-toc-item:disabled { color: var(--dim); }
  .sh-e-area { position: relative; flex: 1; min-width: 0; min-height: 0; overflow: hidden; outline: none; background: #fff; }
  .sh-e-frame { position: absolute; left: 0; top: 0; border: 0; background: #fff; pointer-events: none; transform-origin: 0 0; color-scheme: light; }
  .sh-e-frame.sh-e-gone { visibility: hidden; }
  .sh-e-zone { position: absolute; top: 0; bottom: 0; width: 50%; border: 0; padding: 0; background: transparent; cursor: pointer; }
  .sh-e-zone:focus-visible { outline: none; }
  .sh-e-zone-l { left: 0; }
  .sh-e-zone-r { right: 0; }
  .sh-e-center { position: absolute; inset: 0; display: flex; flex-direction: column; gap: 12px; align-items: center; justify-content: center; color: #555; font-size: 12px; text-align: center; padding: 0 24px; background: #fff; z-index: 1; }
  .sh-e-err { color: #c0392b; font-size: 13px; }
  .sh-e-secterr { pointer-events: none; } /* 帯の押下は通す = 前後の章へ送れる */
</style>
