<script lang="ts">
  /* Note のワークスペースのフォルダが未設定のときの画面（wikiUnset）: 左バーはセグメントだけ・中央は「フォルダを選ぶ」だけ。
     木・ページ・右ペインは描かない（読む物が無い = 索引を作らせない）。押す = ワークスペース名のメニューの「別のフォルダを選ぶ…」と同じ
     pickRoot（Rust のダイアログ → 検査・保存・履歴・配信と監視の開始・toast）→ 選べたら前面のタブがその root のホームになり、
     この画面は消える。取り消し = 何も変えない・検査に落ちたフォルダ = Rust が理由を toast に出す（ここは何も変えない） */
  import { t } from "../i18n.svelte";
  import ModeSegment from "../ModeSegment.svelte";
  import { pickRoot } from "./wiki.svelte";

  /** 選択の窓を開いている間（二度押しで窓を 2 回開かない） */
  let picking = $state(false);
  async function pick() {
    if (picking) return;
    picking = true;
    try {
      await pickRoot();
    } finally {
      picking = false;
    }
  }
</script>

<nav class="wk-unset-side sidepane">
  <ModeSegment />
</nav>
<section class="wk-unset">
  <div class="wk-unset-state">
    <p class="wk-unset-lead">{t("Note のフォルダがまだありません")}</p>
    <p class="wk-unset-hint">{t("選んだフォルダの中の Markdown / HTML のページを、ここで読み書きします")}</p>
    <button class="wk-unset-pick" disabled={picking} onclick={() => void pick()}>{t("フォルダを選ぶ…")}</button>
  </div>
</section>

<style>
  /* 左バーの中身の並びは NOTE の木（.wk-sidebar）と同じ・外形は共通の .sidepane（app.css） */
  .wk-unset-side { overflow-y: auto; padding: 8px 6px; display: flex; flex-direction: column; gap: 1px; min-width: 0; }
  .wk-unset { display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow-y: auto; background: var(--panel); }
  /* 本棚の「読めません」等の状態の画面（.sh-state）と同じ型 = 中央寄せ・薄い字・枠のボタン */
  .wk-unset-state { padding: 48px 20px; text-align: center; color: var(--dim); display: flex; flex-direction: column; gap: 8px; align-items: center; }
  .wk-unset-lead { color: var(--text); font-weight: 600; }
  .wk-unset-hint { max-width: 520px; font-size: 12px; }
  .wk-unset-pick { margin-top: 6px; padding: 4px 12px; border: 1px solid var(--border); border-radius: 6px; background: var(--panel); cursor: pointer; }
  .wk-unset-pick:hover:not(:disabled) { border-color: var(--accent); }
  .wk-unset-pick:disabled { opacity: 0.6; cursor: default; }
</style>
