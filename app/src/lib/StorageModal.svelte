<script lang="ts">
  /* 保存先と同期の窓の殻（app.modal === "storage"）。題・タブ（保存先 / 同期・共有）・覆いの骨格と、閉じた後の焦点の戻り（focusReturn）を持ち、
     中身は 2 つのペイン = CarrelPane（保存先・cr-）と SyncPane（同期・共有・sy-）。入口 = 設定 › Library › 保存先と同期…（Rust の
     "carrel-open" → openCarrel = 常に保存先タブ）・ヘッダーの「読むだけ」「繋ぎ直しが必要」の印（openSync = 同期・共有タブ）・
     新しい利用者の最初の 1 回（openCarrel(true) = タブなし・題「PDF の保存先を選ぶ」・候補から・「後で」・覆いの押しで閉じない）。
     タブの列は、両ペインが主の段にいて busy でないときだけ出す（サブ段階は本文を全部使い、ペインの「戻る」で帰る）。列が無い間の
     ペインは tabpanel でなく region + aria-label（指す先の無い aria-labelledby を残さない）。矢印キーでのタブの移動はしない。
     2 つのペインは窓が開いている間ずっと置く（タブを替えても回の中の文が残る）・出ていないペインは hidden（Tab も止まらない）。
     Esc = 前面のペインのサブ段階 → 主の段 → 閉じる（busy の間は閉じない）。焦点: タブが出たらそのペインの最初の物へ（ペインが明示の focus()）・
     閉じたら開く前の要素へ（開く口が覚えた要素 = takeStorageReturn）。class は ss- 接頭辞（app.css は単一グローバル） */
  import { t } from "./i18n.svelte";
  import Modal from "./Modal.svelte";
  import CarrelPane from "./CarrelPane.svelte";
  import SyncPane from "./SyncPane.svelte";
  import { holdFocus } from "./focusReturn";
  import { app, closeStorage, takeStorageReturn } from "./state.svelte";

  const open = $derived(app.modal === "storage");
  const first = $derived(app.carrelFirstRun);
  const tab = $derived(first ? "storage" : app.storageTab);

  let frame = $state<HTMLDivElement | null>(null);
  let carrel = $state<ReturnType<typeof CarrelPane> | null>(null);
  let sync = $state<ReturnType<typeof SyncPane> | null>(null);
  let carrelBusy = $state(false);
  let syncBusy = $state(false);
  let carrelMain = $state(true);
  let syncMain = $state(true);
  const busy = $derived(carrelBusy || syncBusy);
  const tabsShown = $derived(!first && carrelMain && syncMain);

  // 閉じたら開く前の要素へ焦点を戻す（開く口が裏の焦点を外す前に覚えた要素）
  $effect(() => {
    const f = frame;
    if (open && f) return holdFocus(f, takeStorageReturn());
  });

  function close() {
    if (!busy) closeStorage();
  }

  function pick(tabName: "storage" | "sync") {
    app.storageTab = tabName;
  }

  /** 同期・共有タブの [保存先を選ぶ…] = 保存先タブの候補を選ぶ段 */
  function pickFolder() {
    app.storageTab = "storage";
    carrel?.startPick();
  }

  function onEscape(e: KeyboardEvent) {
    e.stopPropagation();
    const pane = tab === "storage" ? carrel : sync;
    if (pane?.escape()) return;
    if (first) void carrel?.later();
    else close();
  }
</script>

<Modal
  {open}
  bind:frame
  cls="ss-modal"
  label={first ? t("PDF の保存先を選ぶ") : t("保存先と同期")}
  stopclicks
  onbackdrop={first || busy ? null : close}
  onescape={onEscape}>
  <div class="modal-head">
    <h3>{first ? t("PDF の保存先を選ぶ") : t("保存先と同期")}</h3>
    <button class="x" aria-label={t("閉じる")} disabled={busy} onclick={() => (first ? void carrel?.later() : close())}>×</button>
  </div>
  {#if tabsShown}
    <div class="ss-tabs" role="tablist" aria-label={t("保存先と同期")}>
      <button id="ss-tab-storage" class="ss-tab" role="tab" aria-selected={tab === "storage"} aria-controls="ss-panel-storage" onclick={() => pick("storage")}>{t("保存先")}</button>
      <button id="ss-tab-sync" class="ss-tab" role="tab" aria-selected={tab === "sync"} aria-controls="ss-panel-sync" onclick={() => pick("sync")}>{t("同期・共有")}</button>
    </div>
  {/if}
  <!-- タブの列が無い間（サブ段階・初回の案内）は aria-labelledby の指す先が無い = 名前を aria-label で直に持つ（初回の案内は役なし） -->
  <div
    id="ss-panel-storage"
    class="cr-pane"
    role={tabsShown ? "tabpanel" : first ? undefined : "region"}
    aria-labelledby={tabsShown ? "ss-tab-storage" : undefined}
    aria-label={tabsShown || first ? undefined : t("保存先")}
    hidden={tab !== "storage"}>
    <CarrelPane bind:this={carrel} {open} active={open && tab === "storage"} onsync={() => pick("sync")} bind:busy={carrelBusy} bind:atMain={carrelMain} />
  </div>
  {#if !first}
    <div
      id="ss-panel-sync"
      class="sy-pane"
      role={tabsShown ? "tabpanel" : "region"}
      aria-labelledby={tabsShown ? "ss-tab-sync" : undefined}
      aria-label={tabsShown ? undefined : t("同期・共有")}
      hidden={tab !== "sync"}>
      <SyncPane bind:this={sync} {open} active={open && tab === "sync"} onpick={pickFolder} bind:busy={syncBusy} bind:atMain={syncMain} />
    </div>
  {/if}
</Modal>

<style>
  :global(.modal.ss-modal) { width: min(560px, 94vw); }
  /* 押せないボタンは窓の中のどこでも同じ見た目（両ペインの本文・確かめの段・足・×）。app.css に共通の決まりは無い = 窓で 1 つ */
  :global(.ss-modal button:disabled) { opacity: 0.5; cursor: default; }
  .ss-tabs { display: flex; gap: 4px; padding: 0 16px; border-bottom: 1px solid var(--border); }
  .ss-tab {
    padding: 5px 12px; margin-bottom: -1px; border: 1px solid transparent; border-bottom: 0;
    border-radius: 6px 6px 0 0; background: none; color: var(--dim); font-size: 13px;
  }
  .ss-tab[aria-selected="true"] { border-color: var(--border); background: var(--bg); color: inherit; font-weight: 600; }
  .ss-tab:hover:not([aria-selected="true"]) { color: inherit; }
</style>
