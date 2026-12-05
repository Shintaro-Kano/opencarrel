/* 試験の invoke の偽物の土台 = command 名 → 本物と同じ形の最小の応答の表 1 つ。
   App を丸ごと mount する試験（app / sidebarw / wiki/focus / shelf/shelf）は、これを土台に自分の場面に要る command だけを上書きする:
     const inv = fakeInvoke(calls, { list_items: () => items, ... });  globalThis.__invoke = inv.invoke;  …  inv.done();
   - 表にも上書きにも無い command は、黙って undefined を返さずに投げる（名前を言う）。App が握りつぶして toast にしても、
     試験の最後の inv.done() がそこで落とす = command を足したときに、ここへ足し忘れたことに気づく
   - 値の形は本物（app/src-tauri/src の command の戻り値・app/src/lib/api.ts・wiki/types.ts・shelf/ipc.ts の型）に合わせる。
     中身は「何も無い」状態（空の一覧・OFF・null）。場面の値（蔵書・ページ・棚）は試験の側で上書きする
   - 応答の関数は (args, payload) を受ける。args = payload.args ?? payload ?? {}（wiki_* は { args: {...} } で包む契約・ほかは素の引数）
   node の依存なし（vite からも読める） */

/** command → 応答（本物と同じ形の最小の値） */
export const INVOKE_DEFAULTS = {
  // 設定（ui_*）: 何も保存されていない
  get_ui_pref: () => null,
  set_ui_pref: () => null,
  data_version: () => 1,
  check_update: () => null, // string | null = 新しい版が無い
  // 蔵書: 空
  list_items: () => [],
  collections_tree: () => [],
  list_tags: () => [],
  view_counts: () => ({ all: 0, starred: 0, trash: 0 }),
  item_types: () => [],
  subtypes: () => [],
  set_star: () => null, // ★ の付け外し（main.rs set_star = 戻り値なし）
  membership: () => ({ collections: [], tags: [] }), // 選んだ item の所属の集計（core search::Membership = 0 件の所属先は含まない）
  list_annotations: () => [[], []], // [注釈（AnnotationRow）, メモ（NoteRow）] = core annotate.rs
  attachment_data: () => new ArrayBuffer(0),
  // 引用のスタイル
  cite_prefs: () => ({ style: "vancouver", locale: "", doi_always: false }),
  cite_catalog: () => [],
  cite_installed: () => [],
  cite_style_xml: () => "",
  // ライブラリ移行: job なし・履歴なし
  migration_status: () => null,
  migration_history: () => [],
  // 置き場（OpenCarrel フォルダ・carrel_gui.rs）: 未設定・初回の案内は出さない（蔵書のある利用者の形）・候補なし
  carrel_status: () => ({ root: null, display: null, reachable: false, reason: null, mark: null, pdf_write_mode: "managed", first_run: false, sync_on: false }),
  carrel_candidates: () => [],
  carrel_local: () => null, // 以前の設定の Google Drive から Mac 内へ（戻り値なし）
  // 既にある PDF をまとめる（窓を開くと様子を 1 回読む）: 走っていない
  carrel_consolidate_status: () => ({ running: false, progress: null, report: null, error: null, unseen: false }),
  // 蔵書の同期（dbsync_gui.rs）: 切・置き場は未設定・繋がっている Mac なし
  dbsync_status: () => ({
    carrel: null,
    status: {
      enabled: false, sync_id: null, library: null, reachable: false, stopped: "OpenCarrel フォルダが未設定です", last_ok_at: null, devices_visible: false, devices: [],
      held: 0, held_until: null, conflicts: 0, duplicates: 0, skipped: 0, quarantined: 0, stuck: 0, missing_pdfs: 0, outbox: 0, unpublished: 0, clock_ahead_ms: 0,
      tag_duplicates: [], held_by: {}, waiting: [],
      readonly: false, readonly_chosen: false, readonly_why: null, readonly_format: false, epoch_moved: false, device_name: "", device_name_custom: false, trash: 0,
    },
  }),
  dbsync_preview: () => ({ local: { items: 0, collections: 0, tags: 0, attachments: 0, annotations: 0, notes: 0, searches: 0 }, remote: [], duplicates: [], sync_exists: false, outside_library: null, replace_block: "no_other_mac", rejoin_needed: false, format_ok: false }),
  // 編集の口が閉じている理由（一覧のヘッダーの印）: 開いている
  dbsync_readonly: () => null,
  dbsync_rejoin_preview: () => ({ unsent: 0 }),
  dbsync_enable: () => ({ backup: null }),
  dbsync_enable_replace: () => ({
    backup: null,
    removed: { items: 0, collections: 0, tags: 0, attachments: 0, annotations: 0, notes: 0, searches: 0 },
    run: { outcome: "ok", reason: null, applied: 0, published: 0, log: null, state: "ok" },
    stopped: null,
  }),
  dbsync_disable: () => null,
  dbsync_run_now: () => ({ outcome: "off", reason: null, applied: 0, published: 0, log: null, state: "off" }),
  // 同期の窓の一覧（dbsync::lists）: どれも空
  dbsync_duplicates: () => [],
  dbsync_conflicts: () => [],
  dbsync_restore_conflict: () => null,
  dbsync_dismiss_conflicts: () => 0,
  dbsync_stopped: () => ({ quarantined: [], stuck: [], skipped: [], skipped_total: 0 }),
  // Note・チャット: OFF
  // ワークスペースが未設定のときの形（enabled は常に true・root は null・status は error に未設定の文）
  wiki_settings: () => ({ enabled: true, root: null, show_hidden: false }),
  wiki_status: () => ({ enabled: true, root: null, workspaces: [], error: "ワークスペースのフォルダが未設定です（OpenCarrel の NOTE でフォルダを選ぶ）" }),
  // チャットが無効のときの形（wiki_chat_gui.rs の wiki_chat_status_now の早い return = auth・model は無い・reason はチャットが無効の文）
  wiki_chat_status: () => ({ enabled: false, cli: null, version: null, logged_in: null, mcp: null, reason: "チャットは無効です（設定 › Note › チャット）", state: "off", session_id: null, root: null }),
  wiki_front_root: (a) => ({ root: a.root, restart: false }),
  wiki_list: () => ({ total: 0, count: 0, pages: [], excluded: [] }),
  // 空の md（core wiki/commands.rs の read: 本文のある種類の欄・sha256 = 空のバイト列の物）
  wiki_read_gui: (a) => ({
    path: a.path,
    abs_path: `/v/${a.path}`,
    kind: "md",
    size: 0,
    mtime: 0,
    title: a.path,
    tags: [],
    items: [],
    frontmatter: null,
    links: [],
    sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    chars: 0,
    truncated: false,
    content: "",
  }),
  // 隠しフォルダ（core wiki/hidden.rs の list / read）: 隠しフォルダなし・読みは read と同じ形 + hidden
  wiki_hidden_list: (a) => (a.dir ? { dir: a.dir, entries: [], truncated: false } : { dirs: [] }),
  wiki_read_hidden: (a) => ({ path: a.path, abs_path: `/v/${a.path}`, kind: "other", size: 0, mtime: 0, hidden: true, media: null, title: a.path.slice(a.path.lastIndexOf("/") + 1) }),
  wiki_backlinks: (a) => ({ target: a.path ?? a.key ?? null, total: 0, count: 0, pages: [] }), // target = 渡した path か key
  wiki_tags: () => ({ total: 0, count: 0, tags: [] }),
  wiki_inbox: (a) => ({ dir: `${a.dir ?? "ingest"}/`, total: 0, count: 0, files: [] }),
  wiki_ref_dirs_get: () => ({ dirs: [] }),
  // 本棚: 棚なし
  shelf_status: () => ({ shelves: [] }),
  shelf_front_root: (a) => ({ root: a.root }),
  shelf_tree: (a) => ({
    root: a.root,
    dir: null,
    tree: { id: `f-${a.root}`, name: a.root.slice(a.root.lastIndexOf("/") + 1), path: a.root, books: [], children: [], totalBooks: 0 },
    unreadable: 0,
    used_find: false,
    thumbs_dir: null,
  }),
  shelf_thumb: (a) => ({ path: `/thumbs/${a.id}.png` }),
  shelf_reveal: () => null,
  // 取り寄せ（shelf_gui.rs の本の取り寄せの節）: 既定 = 手元にある本・何も取り寄せていない
  shelf_pull_book: () => ({ dataless: false, size: 1, local: 1 }),
  shelf_pull_close: () => null,
  shelf_keep_local: () => null,
  shelf_pull_status: () => ({ book: null, shelves: [] }),
  shelf_open_external: () => null,
};

/**
 * invoke の偽物を作る。calls = 記録の配列（{ name, args } を積む）・overrides = この試験の場面の応答（表の上書き・追加）。
 * 戻り値: invoke（globalThis.__invoke に入れる）/ unknown（表に無くて呼ばれた command の名前）/ done()（試験の最後に呼ぶ = unknown があれば投げる）
 * @param {{ name: string, args: any }[]} calls
 * @param {Record<string, (args: any, payload: any) => any>} [overrides]
 */
export function fakeInvoke(calls, overrides = {}) {
  const table = { ...INVOKE_DEFAULTS, ...overrides };
  const unknown = new Set();
  const invoke = async (name, payload) => {
    const a = payload?.args ?? payload ?? {};
    calls.push({ name, args: a });
    const h = table[name];
    if (!h) {
      const msg = `偽の invoke に無い command: ${name}（app/src/lib/test-invoke.mjs の INVOKE_DEFAULTS に足すか、試験で上書きする）`;
      // 初回はその場で出す = App が例外を握りつぶして別の表明で先に落ちても、出力に名前が残る
      if (!unknown.has(name)) console.error(msg);
      unknown.add(name);
      throw new Error(msg);
    }
    return h(a, payload);
  };
  const done = () => {
    if (unknown.size) throw new Error(`偽の invoke に無い command が呼ばれた: ${[...unknown].sort().join(", ")}`);
  };
  return { invoke, unknown, done };
}
