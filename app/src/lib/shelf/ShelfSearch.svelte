<script lang="ts">
  /* 本棚の読み手の文書内検索の欄（表示だけ）。読む・探す・ヒットの巡回は親 ShelfViewer（と pdftext.ts）が持つ。
     LIBRARY の SearchPanel と違い、打つたびには探さない = Enter（または「検索」）で初めて全ページの文字を読む。
     読んでいる間は進み具合と中断を出す。見た目の class は SearchPanel と同じ sr-（app.css）・この部品だけの物は sh-s- */
  import { t, tn } from "../i18n.svelte";
  import { composing } from "../input";
  import type { Hit } from "./pdftext";

  let {
    query,
    phase,
    error,
    done,
    total,
    hits,
    matchIdx,
    capped,
    noText,
    failed,
    onInput,
    onEnter,
    onStop,
    onPrev,
    onNext,
    onPick,
    onClear,
    onLeave,
  }: {
    query: string;
    /** idle = まだ探していない（または語を変えた）・running = 読んでいる・done = 読み終えた・stopped = 中断した・error = 読めなくなった */
    phase: "idle" | "running" | "done" | "stopped" | "error";
    error: string;
    done: number;
    total: number;
    hits: Hit[];
    matchIdx: number;
    capped: boolean;
    noText: boolean;
    failed: number;
    onInput: (v: string) => void;
    onEnter: (back: boolean) => void;
    onStop: () => void;
    onPrev: () => void;
    onNext: () => void;
    onPick: (i: number) => void;
    onClear: () => void;
    /** 語が空の Esc = 欄から本文へ（焦点を body へ落とさない = 次の Esc でタブを閉じない） */
    onLeave: () => void;
  } = $props();

  /** 一覧に並べる数（それより後は Enter で順に巡る） */
  const LIST_MAX = 1000;
  const shown = $derived(hits.length > LIST_MAX ? hits.slice(0, LIST_MAX) : hits);
  const num = (n: number) => n.toLocaleString("en-US");

  let inputEl = $state<HTMLInputElement | null>(null);
  let listEl = $state<HTMLDivElement | null>(null);

  /** WKWebView はボタンのクリックで焦点が移らない = 開くたびに明示で入力欄へ */
  export function focusInput() {
    inputEl?.focus();
    inputEl?.select();
  }

  $effect(() => {
    if (matchIdx < 0 || !listEl) return;
    listEl.querySelector<HTMLElement>(`[data-i="${matchIdx}"]`)?.scrollIntoView({ block: "nearest" });
  });
</script>

<div class="sr-panel sh-s">
  <div class="sr-box">
    <input
      bind:this={inputEl}
      class="sr-input"
      placeholder={t("文書内を検索")}
      aria-label={t("文書内を検索")}
      value={query}
      oninput={(e) => onInput(e.currentTarget.value)}
      onkeydown={(e) => {
        if (composing(e)) return; // IME の確定 Enter・取消 Esc は検索 / 消去にしない
        if (e.key === "Enter") {
          e.preventDefault();
          onEnter(e.shiftKey);
        } else if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation(); // 読み手の Esc（タブを閉じる）まで届けない
          if (phase === "running") onStop();
          else if (query) onClear();
          else onLeave();
        }
      }}
    />
    {#if query}
      <button class="sr-clear" title={t("クリア")} aria-label={t("検索をクリア")} onclick={onClear}>×</button>
    {/if}
  </div>
  {#if phase === "running"}
    <div class="sh-s-prog">
      <span>{t("読んでいます")} {num(done)} / {num(total)} {t("ページ::progress")}</span>
      <button class="sr-btn sh-s-stop" onclick={onStop}>{t("中断::stop")}</button>
    </div>
    <div class="sh-s-bar"><div style="width:{total ? (100 * done) / total : 0}%"></div></div>
  {:else if phase === "error"}
    <div class="sh-s-prog sh-s-err">{t("読めなくなりました")}{t("（")}{num(done)} / {num(total)} {t("ページ::progress")}{t("）")}: {error} · {t("Enter でやり直す")}</div>
  {:else if phase === "stopped"}
    <div class="sh-s-prog">{t("中断しました")}{t("（")}{num(done)} / {num(total)} {t("ページ::progress")}{t("）")} · {t("Enter で続きを読む")}</div>
  {:else if phase === "idle" && query}
    <div class="sh-s-prog">{t("Enter で検索（初回は全ページの文字を読みます）")}</div>
  {/if}
  <div class="sr-head">
    <span class="sr-count">
      {#if phase === "idle"}
        &nbsp;
      {:else if phase === "done" && noText}
        <span class="sh-s-none">{t("この本には文字情報がありません")}</span>
      {:else if hits.length === 0}
        {phase === "running" ? t("検索中…") : t("一致なし")}
      {:else}
        {tn(hits.length, "件::hits")}{#if capped}{t("（上限）")}{/if}{#if matchIdx >= 0}{t("（")}{matchIdx + 1} / {hits.length}{t("）")}{/if}
      {/if}
    </span>
    <span class="sr-nav">
      <button class="sr-btn" title={t("前へ (⇧Enter)")} disabled={hits.length === 0} onclick={onPrev}>‹</button>
      <button class="sr-btn" title={t("次へ (Enter)")} disabled={hits.length === 0} onclick={onNext}>›</button>
    </span>
  </div>
  {#if failed > 0}
    <div class="sh-s-prog">{t("読めなかったページ")}: {failed}</div>
  {/if}
  <div class="sr-list" bind:this={listEl}>
    {#each shown as h, i (i)}
      {#if i === 0 || shown[i - 1].page !== h.page}
        <div class="sr-page">{t("ページ")} {h.page}</div>
      {/if}
      <button class="sr-hit" class:current={i === matchIdx} data-i={i} onclick={() => onPick(i)}>
        {h.before}<mark>{h.hit}</mark>{h.after}
      </button>
    {/each}
    {#if hits.length > shown.length}
      <p class="sh-s-more">{t("ほか")} {num(hits.length - shown.length)} {t("件は Enter で順に")}</p>
    {/if}
  </div>
</div>

<style>
  .sh-s-prog { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 12px 6px; font-size: 11.5px; color: var(--dim); }
  .sh-s-stop { width: auto; padding: 0 8px; font-size: 11.5px; }
  .sh-s-bar { height: 3px; margin: 0 12px 8px; border-radius: 2px; background: var(--border); overflow: hidden; }
  .sh-s-bar > div { height: 100%; background: var(--accent); }
  .sh-s-none { color: var(--text); }
  .sh-s-err { color: var(--danger); }
  .sh-s-more { margin: 8px 0 0; font-size: 11.5px; color: var(--dim); }
</style>
