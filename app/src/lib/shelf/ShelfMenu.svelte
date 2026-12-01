<script lang="ts">
  /* 本棚の左バーの見出しのメニュー（本棚の選択）: 本棚の履歴 / 別のフォルダを本棚として開く… / 今の本棚の collapse・Finder・履歴から外す。
     文献へ戻るのは最上段のセグメント（✓ 文献 の行は無い）。見つからないフォルダ（改名・移動・未マウント）は灰色で押せず、行の × で
     その本棚だけを履歴から外す（自動では外さない = 外付け・Drive の未マウントも見つからないに見える）。在る本棚を外すのは
     切り替えてから下の「この本棚を履歴から外す」の 1 つ */
  import { onDestroy, untrack } from "svelte";
  import { t } from "../i18n.svelte";
  import { app, frontShelf } from "../state.svelte";
  import { forgetShelf, pickShelf, pullLine, revealBook, setCollapse, setKeepLocal, sh, switchShelf } from "./shelf.svelte";

  const s = $derived(frontShelf());
  const cur = $derived(s ? sh.shelves.find((x) => x.root === s.root) : undefined);

  // タブが変わったら閉じる（他のメニューは switchTab が閉じる。state は shelf.svelte を import できない = 循環）。
  // 残すと PDF のタブの上にメニューが残り、そのタブの中身に本棚を足す操作になる
  $effect(() => {
    app.tab;
    untrack(() => (sh.menu = null));
  });
  // 本棚の左バーごと外れる（同じタブで別のモードへ・本棚でないタブへ）= 閉じる（メニューは本棚の左バーにしか無い =
  // 開いたまま外れると、次に本棚へ戻ったときに古い位置で開いて出る）
  onDestroy(() => (sh.menu = null));

  function onKey(e: KeyboardEvent) {
    if (e.key !== "Escape") return;
    e.preventDefault();
    e.stopPropagation(); // App の Esc（チェックの解除等）に渡さない
    sh.menu = null;
  }
</script>

<svelte:window onclick={() => (sh.menu = null)} onkeydowncapture={(e) => sh.menu && onKey(e)} />

{#if sh.menu}
  <div class="lmenu sh-menu" style="top:{sh.menu.y}px;left:{sh.menu.x}px" role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="sh-menu-label">{t("本棚")}</div>
    {#each sh.shelves as r (r.root)}
      <div class="sh-menu-row">
        <button
          class="lmenu-item"
          class:sh-menu-gone={!r.exists}
          role="menuitemradio"
          aria-checked={s?.root === r.root}
          title={r.exists ? r.root : `${r.root} — ${t("見つかりません")}`}
          disabled={!r.exists}
          onclick={() => void switchShelf(r.root)}>
          <span class="sh-menu-name"><span class="lmenu-check">{s?.root === r.root ? "✓" : ""}</span>{r.name}</span>
        </button>
        {#if !r.exists}
          <button
            class="sh-menu-x"
            role="menuitem"
            aria-label={`${t("見つからない本棚を履歴から外す（読書位置の記録も消えます・フォルダには触れません）")}: ${r.name}`}
            title={t("見つからない本棚を履歴から外す（読書位置の記録も消えます・フォルダには触れません）")}
            onclick={() => void forgetShelf(r.root)}>×</button>
        {/if}
      </div>
    {/each}
    <button class="lmenu-item" onclick={() => void pickShelf()}>
      <span><span class="lmenu-check"></span>{t("別のフォルダを本棚として開く…")}</span>
    </button>
    {#if s && cur}
      {@const root = s.root}
      <div class="lmenu-sep"></div>
      <button class="lmenu-item" role="menuitemcheckbox" aria-checked={cur.collapse_single} onclick={() => void setCollapse(root, !cur.collapse_single)}>
        <span><span class="lmenu-check">{cur.collapse_single ? "✓" : ""}</span>{t("PDF が 1 つだけのフォルダを 1 冊として表示")}</span>
      </button>
      <button class="lmenu-item" role="menuitemcheckbox" aria-checked={!!cur.keep_local} onclick={() => void setKeepLocal(root, !cur.keep_local)}>
        <span><span class="lmenu-check">{cur.keep_local ? "✓" : ""}</span>{t("この Mac に全部置く")}</span>
      </button>
      {#if cur.keep_local && pullLine(sh.pullShelf[root])}
        <div class="sh-menu-note" role="status">{pullLine(sh.pullShelf[root])}</div>
      {/if}
      <div class="sh-menu-note">{t("クラウドの本を手元に読み込みます（Mac が空きのために手放したら次の起動で読み直します）。確実に残すには、Finder でフォルダを「オフラインで使用可能にする」など、クラウドのアプリの設定を使ってください")}</div>
      <button class="lmenu-item" onclick={() => revealBook(root)}>
        <span><span class="lmenu-check"></span>{t("Finder で表示")}</span>
      </button>
      {#if !cur.auto}
        <button class="lmenu-item lmenu-danger" title={t("読書位置の記録も消えます・フォルダには触れません")} onclick={() => void forgetShelf(root)}>
          <span><span class="lmenu-check"></span>{t("この本棚を履歴から外す")}</span>
        </button>
      {/if}
    {/if}
  </div>
{/if}

<style>
  .lmenu.sh-menu { width: 330px; max-height: calc(100vh - 80px); overflow-y: auto; }
  .sh-menu-label { padding: 2px 8px 2px 30px; font-size: 11px; color: var(--dim); }
  .sh-menu-note { padding: 0 10px 4px 30px; font-size: 11px; line-height: 1.45; color: var(--dim); }
  .sh-menu-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .lmenu-item.sh-menu-gone { color: var(--dim); opacity: 0.55; cursor: default; }
  .lmenu-item.sh-menu-gone:hover { background: transparent; }
  .sh-menu-row { display: flex; align-items: stretch; }
  .sh-menu-row > .lmenu-item { flex: 1; min-width: 0; }
  .sh-menu-x { flex: none; width: 28px; border: 0; background: transparent; color: var(--dim); font-size: 15px; line-height: 1; cursor: pointer; border-radius: 4px; }
  .sh-menu-x:hover { background: var(--accent-soft); color: var(--text, inherit); }
</style>
