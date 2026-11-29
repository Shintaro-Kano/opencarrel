<script lang="ts">
  /* 本棚のグリッドの右ペイン = 本の情報（中身は ShelfInfo = 読み手の右ペインの「情報」と共用）。開閉は app.detailOpen（⌘⌥I）。
     チャットはアプリ右端の柱（ChatDock）= ここには置かない */
  import ShelfInfo from "./ShelfInfo.svelte";
  import type { ShelfBookTab } from "./tree";

  let { book }: { book: ShelfBookTab | null } = $props();
</script>

<aside class="sh-right"><ShelfInfo {book} /></aside>

<style>
  .sh-right { border-left: 1px solid var(--border); background: var(--panel); min-width: 0; min-height: 0; display: flex; flex-direction: column; }
</style>
