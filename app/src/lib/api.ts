import { invoke } from "@tauri-apps/api/core";

export interface MigrationConfig {
  format: "paperpile" | "zotero";
  path: string;
  roots: string[];
  mode: "copy" | "link";
  source_id: string | null;
  adopt_legacy_ids: boolean;
  decisions?: MigrationDecisions;
}
export interface MigrationDecisions {
  source_id:string; input_sha256:string;
  items:{object_id:string;item_key:string;csl_sha256?:string|null}[];
  files:{object_id:string;attachment_id:string;path:string}[];
}
export interface MigrationPlan {
  input_sha256:string;
  source_id: string;
  managed_storage: string | null;
  /** 置き場の Library（opencarrel_root が見えるとき = コピーの書き先）と画面の形（アカウント名を出さない） */
  library_dir?: string | null;
  library_display?: string | null;
  counts: Record<"new_items" | "existing_items" | "review" | "blocked" | "folders" | "notes" | "tags" | "available_pdfs" | "existing_pdfs" | "missing_pdfs" | "ambiguous_pdfs" | "unsupported_attachments" | "failed_pdfs" | "copy_bytes_upper_bound", number>;
  warnings: string[];
  notices: string[];
  items: {object_id:string; title:string; allow_new:boolean; candidate_details:{key:string;csl_sha256:string;title:string;doi:string|null;pmid:string|null}[]; file_options:{object_id:string;attachment_id:string;path:string}[]; selection:{item_key:string}|null; selected_files:string[]; action:{action:string; item_key?:string; candidates?:string[]; reason?:string}; warnings:string[]; attachments:{id:string; status:string; path?:string; candidates?:string[]; reason?:string}[]}[];
}
export interface MigrationReport {
  run_id:string; source_id:string; state:string; total:number; complete:boolean; fulltext_pending:number; backup_path:string|null; warnings:string[]; notices:string[];
  results:{object_id:string; status:string; item_key:string|null; warnings:string[]; attachments:{id:string;status:string;detail:string|null}[]}[];
}
export interface MigrationStatus {
  id:string; phase:string; progress:{phase:string;completed:number;total:number;bytes:number}|null;
  config:MigrationConfig|null; plan:MigrationPlan|null; report:MigrationReport|null; error:string|null;
}
export interface MigrationHistory {id:string;format:string;source_id:string;state:string;attachment_mode:string;date_added:string;total:number}
export const migrationApi = {
  preview:(config:MigrationConfig)=>invoke<string>("migration_preview",{config}),
  status:()=>invoke<MigrationStatus|null>("migration_status"),
  start:(id:string)=>invoke<void>("migration_start",{id}),
  cancel:(id:string)=>invoke<void>("migration_cancel",{id}),
  index:(id:string)=>invoke<void>("migration_index",{id}),
  selectReport:(run:string)=>invoke<void>("migration_select_report",{run}),
  history:()=>invoke<MigrationHistory[]>("migration_history"),
  save:(id:string,path:string)=>invoke<void>("migration_save_report",{id,path}),
};

// ---- 型: core（crates/openref-core）の行型と 1:1（Rust 側の `#[derive(Serialize)]`・camelCase を手で写す。自動生成はしない）。
//      鍵の並びは Rust の定義順。core に足した列はここにも足す（使わなくても）

/** = core search::ItemSummary（一覧の行。ListedItem::summary が整形した表示用の項目だけ・CSL は持たない） */
export interface ItemSummary {
  key: string;
  title: string;
  firstAuthor: string;
  /** 筆頭著者の given（著者チップのラベルと頭文字絞込用） */
  firstAuthorGiven: string | null;
  year: number | null;
  /** 誌名（short があれば short） */
  container: string;
  starred: boolean;
  hasPdf: boolean;
  retracted: boolean;
  /** メモ（notes）あり — 行のインジケータ用 */
  hasNote: boolean;
  /** 検索語が添付 PDF の本文に一致したときの抜粋（一致箇所は U+E000 … U+E001 で囲まれる） */
  fulltextSnippet: string | null;
  dateAdded: string;
  /** 付いているラベル（行のバッジ・名前順） */
  tags: TagRef[];
}

/** = core search::TagRef（行・詳細に付くラベルの参照） */
export interface TagRef {
  id: number;
  name: string;
  color: string | null;
}

/** = core search::CollectionRef（詳細に付くフォルダの参照） */
export interface CollectionRef {
  id: number;
  name: string;
}

/** = core model::ItemRow（items の 1 行。ItemDetail に平坦に含まれる） */
export interface ItemRow {
  id: number;
  key: string;
  csl: any;
  starred: boolean;
  dateAdded: string;
}

/** = core search::AttachmentRow */
export interface AttachmentRow {
  id: number;
  /** 添付の key（8 桁。MCP の get_item が返すのと同じ） */
  key: string;
  mode: string;
  path: string;
  exists: boolean;
  pageCount: number | null;
  /** 自動取得 PDF の同一性照合: 'match' | 'unknown' | null（未照合） */
  doiCheck: string | null;
}

/** = core search::ItemDetail（item の列は平坦 = ItemRow をそのまま含む。ゴミ箱の item も引ける） */
export interface ItemDetail extends ItemRow {
  /** ゴミ箱にある */
  deleted: boolean;
  attachments: AttachmentRow[];
  collections: CollectionRef[];
  tags: TagRef[];
  retraction: string | null;
  /** item 単位のメモ（user + MCP 経由の Claude） */
  notes: NoteRow[];
}

/** = core tags::TagRow（Manage labels・サイドバーの LABELS） */
export interface TagRow {
  id: number;
  name: string;
  color: string | null;
  nItems: number;
}

/** = core search::CollectionRow（サイドバーのフォルダ） */
export interface CollectionRow {
  id: number;
  /** 不変キー（id は削除後に再利用されうる。UI の永続 = 折畳はこちらで持つ） */
  key: string;
  name: string;
  parentId: number | null;
  /** 直下の論文の数（ゴミ箱は数えない） */
  nItems: number;
}

/** = core edit::Purged（完全削除 1 件の結果・purge_item） */
export interface Purged {
  key: string;
  /** OpenCarrel 管理（storage/）から削除したファイル数 */
  filesRemoved: number;
  /** linked（Drive 等）のため残したファイル数 */
  filesKept: number;
  /** 置き場の PDF だが置き場が見えないため消さずに残したファイル数 */
  filesUnreachable: number;
  /** 削除に失敗した managed ファイル数 */
  filesFailed: number;
}

/** = core search::ViewCounts */
export interface ViewCounts {
  all: number;
  starred: number;
  trash: number;
}

/** = core search::Membership（選択中 item 群の所属集計。各要素は [collection_id または tag_id, keys のうち所属する件数]。
    0 件の所属先は含まれない） */
export interface Membership {
  collections: [number, number][];
  tags: [number, number][];
}

/** = core pdfingest::ImportSummary（PDF 取込 1 件の結果。status の語は Rust 側のコメントと同じ） */
export type ImportStatus =
  | "added"
  | "attached"
  | "attached_additional"
  | "needs_review"
  | "no_id"
  | "duplicate"
  | "error";
export interface ImportSummary {
  status: ImportStatus;
  key: string | null;
  /** 理由（要確認の根拠・Drive → managed 降格）も入る */
  message: string;
}

/** = core search::ListFilter（無い項目は Rust 側の既定値。search と他条件は併用可） */
export interface ListFilter {
  search?: string | null;
  collectionId?: number | null;
  /** ラベルビュー: id で絞る（名前だと改名した瞬間に空になる） */
  tagId?: number | null;
  starredOnly?: boolean;
  trashed?: boolean;
  /** 0 = 既定（200） */
  limit?: number;
  /** 著者チップ: 姓（完全一致・大小無視）+ given 頭文字。著者の位置は問わない。空白だけは未指定扱い */
  authorFamily?: string | null;
  authorInitial?: string | null;
  /** 誌名チップ: container-title / container-title-short の完全一致 */
  journal?: string | null;
  /** true = PDF 本文を検索しない（Word アドイン用。GUI は使わない = 本文も検索） */
  metadataOnly?: boolean;
  /** 並び（検索中もこの並び）。GUI は常に渡す。無ければ core の既定の順（検索なし = 追加日の新しい順・検索あり = 一致度の順） */
  sort?: ListSortKey | null;
  /** true = 降順（sort が無ければ見ない） */
  desc?: boolean;
}

export type ListSortKey = "added" | "published" | "journal";

/** = core types::FieldDef */
export interface FieldDef {
  key: string;
  label: string;
  kind: "text" | "multiline" | "names" | "date";
  core: boolean;
}

/** = core types::TypeDef */
export interface TypeDef {
  id: string;
  label: string;
  desc: string;
  fields: FieldDef[];
}

/** = core annotate::AnnotationRow */
export interface AnnotationRow {
  key: string;
  author: string;
  kind: string;
  color: string | null;
  comment: string | null;
  page: number | null;
  quote: string | null;
  /** TextQuoteSelector の前後文脈（viewer は使わない） */
  prefix: string | null;
  suffix: string | null;
  dateAdded: string;
}

/** = core annotate::NoteRow */
export interface NoteRow {
  key: string;
  author: string;
  contentMd: string;
  dateAdded: string;
  dateModified: string;
}

/// 既存注釈の部分更新パッチ。フィールド省略（undefined）= 不変更。
/// comment / color は `null` を渡すと NULL へ消去、文字列（空文字含む）を渡すとその値に設定。
export interface AnnotationPatch {
  kind?: string;
  comment?: string | null;
  color?: string | null;
}

export const api = {
  itemTypes: () => invoke<TypeDef[]>("item_types"),
  subtypes: () => invoke<string[]>("subtypes"),
  createManual: (csl: any) => invoke<string>("create_manual", { csl }),
  updateItem: (key: string, csl: any) => invoke("update_item", { key, csl }),
  lookup: (input: string) => invoke<any>("lookup", { input }),
  attachmentData: (id: number) => invoke<ArrayBuffer>("attachment_data", { id }), // 生バイト（Rust は tauri::ipc::Response）
  listAnnotations: (key: string) => invoke<[AnnotationRow[], NoteRow[]]>("list_annotations", { key }),
  addAnnotation: (a: {
    key: string;
    quote: string;
    kind?: string | null;
    page?: number | null;
    comment?: string | null;
    color?: string | null;
  }) => invoke<string>("add_annotation", a),
  updateAnnotation: (key: string, patch: AnnotationPatch) => {
    const args: Record<string, unknown> = { key };
    if (patch.kind !== undefined) args.kind = patch.kind;
    if (patch.comment !== undefined) {
      args.comment = patch.comment;
      args.clearComment = patch.comment === null;
    }
    if (patch.color !== undefined) {
      args.color = patch.color;
      args.clearColor = patch.color === null;
    }
    return invoke<void>("update_annotation", args);
  },
  deleteAnnotation: (key: string) => invoke("delete_annotation", { key }),
  addNote: (key: string, contentMd: string) => invoke<string>("add_note", { key, contentMd }),
  deleteNote: (key: string) => invoke("delete_note", { key }),
  listNotes: (key: string) => invoke<NoteRow[]>("list_notes", { key }),
  updateNote: (key: string, contentMd: string) => invoke("update_note", { key, contentMd }),
  listItems: (filter: ListFilter) => invoke<ItemSummary[]>("list_items", { filter }),
  getItem: (key: string) => invoke<ItemDetail | null>("get_item", { key }),
  collectionsTree: () => invoke<CollectionRow[]>("collections_tree"),
  viewCounts: () => invoke<ViewCounts>("view_counts"),
  quickAdd: (input: string) => invoke<ItemSummary & { warnings: string[] }>("quick_add", { input }),
  importPdf: (path: string) => invoke<ImportSummary>("import_pdf", { path }),
  attachPdf: (key: string, path: string) => invoke("attach_pdf", { key, path }),
  fetchPdf: (key: string) => invoke<string>("fetch_pdf", { key }),
  setStar: (key: string, starred: boolean) => invoke("set_star", { key, starred }),
  trashItem: (key: string) => invoke("trash_item", { key }),
  restoreItem: (key: string) => invoke("restore_item", { key }),
  purgeItem: (key: string) => invoke<Purged>("purge_item", { key }),
  listTags: (byCount: boolean) => invoke<TagRow[]>("list_tags", { byCount }),
  createTag: (name: string, color: string | null) => invoke<number>("create_tag", { name, color }),
  updateTag: (id: number, name: string | null, color: string | null) =>
    invoke("update_tag", { id, name, color }),
  deleteTag: (id: number) => invoke("delete_tag", { id }),
  attachTag: (key: string, tagId: number) => invoke("attach_tag", { key, tagId }),
  detachTag: (key: string, tagId: number) => invoke("detach_tag", { key, tagId }),
  addToCollection: (key: string, collectionId: number) =>
    invoke("add_to_collection", { key, collectionId }),
  removeFromCollection: (key: string, collectionId: number) =>
    invoke("remove_from_collection", { key, collectionId }),
  membership: (keys: string[]) => invoke<Membership>("membership", { keys }),
  openAttachment: (id: number) => invoke("open_attachment", { id }),
  openExternal: (url: string) => invoke("open_external", { url }),
  // ---- 引用スタイル（CSL） ----
  citeCatalog: (refresh = false) => invoke<StyleEntry[]>("cite_catalog", { refresh }),
  citeInstalled: () => invoke<StyleEntry[]>("cite_installed"),
  citeStyleXml: (id: string) => invoke<string>("cite_style_xml", { id }),
  citeLocaleXml: (lang: string) => invoke<string>("cite_locale_xml", { lang }),
  citePrefs: () => invoke<CitePrefs>("cite_prefs"),
  /** backend は渡さない項目を今のままにする（MCP の cite_set_prefs と同じ）が、フロントは常に全項目を渡す */
  citeSetPrefs: (style: string, locale: string, doiAlways: boolean) =>
    invoke<CitePrefs>("cite_set_prefs", { style, locale, doiAlways }),
  citeInstallFile: (path: string) => invoke<StyleEntry>("cite_install_file", { path }),
  // ---- ラベル（Manage labels） ----
  mergeTags: (sources: number[], target: number) => invoke<number>("merge_tags", { sources, target }),
  findReplaceTags: (find: string, replace: string, dryRun: boolean) =>
    invoke<RenameOutcome[]>("find_replace_tags", { find, replace, dryRun }),
  bibtexEntries: (keys: string[]) => invoke<BibtexEntry[]>("bibtex_entries", { keys }),
  // ---- フォルダ（New folder / Rename / Delete / Manage folders） ----
  /** parentId = null なら root。同じ親の下に大小無視の同名・`/` を含む名前は拒否（冪等ではない） */
  createCollectionIn: (name: string, parentId: number | null) =>
    invoke<number>("create_collection_in", { name, parentId }),
  renameCollection: (id: number, name: string) => invoke("rename_collection", { id, name }),
  /** サブフォルダごと即時に削除（論文は残る）。戻り値 = 消したフォルダ数 */
  deleteCollection: (id: number) => invoke<number>("delete_collection", { id }),
  findReplaceCollections: (find: string, replace: string, dryRun: boolean) =>
    invoke<RenameOutcome[]>("find_replace_collections", { find, replace, dryRun }),
  // ---- UI の表示設定（settings の ui_* だけ） ----
  getUiPref: (key: string) => invoke<string | null>("get_ui_pref", { key }),
  setUiPref: (key: string, value: string) => invoke("set_ui_pref", { key, value }),
  /** PRAGMA data_version（他のプロセス = MCP・CLI・connectd の書込で増える。app 自身の書込では変わらない） */
  dataVersion: () => invoke<number>("data_version"),
  /** 新版の確認（起動時に 1 回。取りに行くのは 1 日 1 度・Settings › 起動時に新版を確認 で止める）。動いている版より新しい版番号 or null */
  checkUpdate: () => invoke<string | null>("check_update"),
};

// ---- 型: core が serde_json::Value で返すもの（citestyle の JSON。MCP の cite_* と同じ形 = snake_case のまま） ----

/** スタイル索引 / 導入済みの 1 行（id = CSL リポジトリのファイル名） */
export interface StyleEntry {
  id: string;
  title: string;
  short?: string | null;
  /** numeric / author-date / note / author / label */
  format?: string | null;
  /** 索引: dependent（誌名の別名。整形は親スタイル） */
  dep?: boolean;
  fields?: string[];
  /** 導入済み: 親スタイルの id */
  parent?: string | null;
  builtin?: boolean;
  /** 手元の .csl から読み込んだもの */
  custom?: boolean;
}

/** = core citestyle::prefs の JSON（MCP の cite_prefs / cite_set_prefs がそのまま返す契約）。
    GUI 用に camelCase へ変換する層を置かないので、ここだけ snake_case */
export interface CitePrefs {
  style: string;
  /** "" = スタイルの既定言語 */
  locale: string;
  /** 文献リストに DOI（無ければ URL）を常に含める（Paperpile の Always include DOI and URL） */
  doi_always: boolean;
}

/** = core の bibtex::Entry（bibtex::citekey / item_to_bibtex と DOI を束ねたもの。MCP の bibtex_entries と同じ中身） */
export interface BibtexEntry {
  key: string;
  citekey: string;
  bibtex: string;
  doi: string | null;
}

/** = core tags::RenameOutcome（Find and replace の 1 件。status: renamed = 改名（dry run では予定）/ conflict = 同名が既にあり飛ばす /
    empty = 置換後が空 / invalid = 置換後が `/` を含む（フォルダだけ）） */
export interface RenameOutcome {
  id: number;
  old: string;
  new: string;
  status: "renamed" | "conflict" | "empty" | "invalid";
}

// ── 置き場 OpenCarrel/（Rust の carrel_* = core carrel_root）──

/** = carrel_gui::GuiStatus = core carrel_root::Status（root のフルパスは画面に渡さない = display だけ）+ 同期が入か */
export interface CarrelStatus {
  root: null;
  display: string | null;
  reachable: boolean;
  reason: string | null;
  mark: "missing" | "mine" | "other_mac" | "broken" | null;
  pdf_write_mode: string | null;
  first_run: boolean;
  /** 同期が入（保存先タブは保存先を変える口を閉じる・Rust の包みも断る） */
  sync_on: boolean;
}

/** = carrel_gui::GuiCandidate = core carrel_root::Candidate + 今の OpenCarrel フォルダと同じか（画面は今のフルパスを持たない = 包みが付ける） */
export interface CarrelCandidate {
  path: string;
  display: string;
  kind: "default" | "cloud";
  exists: boolean;
  current: boolean;
}

/** = core consolidate::Origin（元の置き場の種類） */
export type ConsolidateOrigin = "internal" | "openref" | "paperpile" | "other";
/** = core consolidate::Skipped（path は画面の形 = フォルダ名まで） */
export interface ConsolidateSkipped { key: string; item_key: string; title: string; path: string; reason: string }
/** = core consolidate::SourceFolder（GUI には path を渡さない = 空。Finder は番号で開く） */
export interface ConsolidateSource { origin: ConsolidateOrigin; path: string; display: string }
/** = core consolidate::Preview */
export interface ConsolidatePreview {
  root: string;
  attachments: number;
  inside: number;
  targets: number;
  bytes: number;
  by_origin: { origin: ConsolidateOrigin; count: number; bytes: number }[];
  missing: ConsolidateSkipped[];
  dataless: number;
  dataless_bytes: number;
  reusable: number;
  need_bytes: number;
  free_bytes: number | null;
  enough_space: boolean;
  sources: ConsolidateSource[];
}
/** = core consolidate::Progress */
export interface ConsolidateProgress { phase: "copy" | "relink" | "done"; done: number; total: number; bytes_done: number; bytes_total: number; title: string }
/** = core consolidate::Report（backup_path はファイル名だけ） */
export interface ConsolidateReport {
  consolidated: number;
  reused: number;
  inside: number;
  skipped: ConsolidateSkipped[];
  /** 登録の md5 と今の中身が違ったが今の中身でまとめた（md5 を更新した） */
  md5_updated: ConsolidateSkipped[];
  /** 置き場に同じ名前の別のファイルがあったので残した（path = 残したファイル） */
  kept_files: ConsolidateSkipped[];
  cancelled: boolean;
  backup_path: string | null;
  sources: ConsolidateSource[];
}
/** = carrel_gui::ConsolidateView */
export interface ConsolidateView { running: boolean; progress: ConsolidateProgress | null; report: ConsolidateReport | null; error: string | null; unseen: boolean }

/** 蔵書の同期（core dbsync）。件数は手元の表の数 */
export type SyncCounts = { items: number; collections: number; tags: number; attachments: number; annotations: number; notes: number; searches: number };
export type SyncDevice = { id: string; name: string; me: boolean; last_seq: number | null; read_by_me: number; updated_at: string | null; sleeping: boolean };
export type SyncStatus = {
  enabled: boolean;
  sync_id: string | null;
  reachable: boolean;
  /** 止まっている・待っている理由（置き場が見えない等） */
  stopped: string | null;
  last_ok_at: string | null;
  devices_visible: boolean;
  devices: SyncDevice[];
  held: number;
  held_until: string | null;
  /** 上書きされた変更（後で揃った行は数えない = 一覧の件数と同じ） */
  conflicts: number;
  /** 重複の候補の組の数（同じ DOI / PMID・ゴミ箱の中は除く） */
  duplicates: number;
  skipped: number;
  quarantined: number;
  stuck: number;
  missing_pdfs: number;
  outbox: number;
  unpublished: number;
  clock_ahead_ms: number;
  tag_duplicates: string[];
  /** 保留の行の出どころ（Mac の ID → [行の数, いちばん先の時刻]） */
  held_by: Record<string, [number, string]>;
  waiting: [string, string, string][];
  /** 今この蔵書が読むだけ（選んだ・置き場が書き込みを拒んだ・置き場の形式が新しい）= 蔵書の編集の口が閉じている */
  readonly: boolean;
  /** 利用者が読むだけを選んでいる（置き場が書き込みを拒んで落とした場合も入る） */
  readonly_chosen: boolean;
  /** 置き場が書き込みを拒んで読むだけに落とした理由 */
  readonly_why: string | null;
  /** 置き場の形式が新しい版なので読むだけ */
  readonly_format: boolean;
  /** 別の Mac が履歴を畳んだ = 繋ぎ直すまで止まっている */
  epoch_moved: boolean;
  /** この Mac の表示名（置き場の共有の相手に見える名前）と、利用者が付けた名前か */
  device_name: string;
  device_name_custom: boolean;
  /** ゴミ箱の文献とフォルダの数（履歴を畳むときに完全に削除する物） */
  trash: number;
};
/** 同期の窓の表示（置き場はフォルダ名から先だけ） */
export type SyncView = { carrel: string | null; status: SyncStatus };
export type SyncPreview = {
  local: SyncCounts;
  /** counted = 件数と組を数えられた（最新の pack・pack が無ければ log を上限まで） */
  remote: { id: string; name: string; pack: number | null; counts: Record<string, number>; counted: boolean }[];
  duplicates: { local_key: string; remote_key: string; by: string; value: string }[];
  /** 置き場に既に _sync/ がある = 既にある蔵書に繋ぐ */
  sync_exists: boolean;
  /** 手元の添付のうち Library/ の外にある物（他の Mac には PDF が出ない）。置き場が見えなければ null */
  outside_library: number | null;
  /** 置き換えて繋ぐを選べない理由の符号（null = 選べる）: enabled / synced_before / no_other_mac / remote_unknown / no_library / no_backup */
  replace_block: string | null;
  /** 置き場の履歴が別の Mac で畳まれた（この Mac は前に同期していた）= 繋ぎ直すだけ選べる */
  rejoin_needed: boolean;
  /** 置き場の同期の蔵書が読める（読むだけで繋げる） */
  format_ok: boolean;
};
/** 置き換えて繋いだ・繋ぎ直した結果 */
export type SyncReplaced = { backup: string | null; removed: SyncCounts; run: SyncCycle | null; stopped: string | null };
/** 履歴を畳んだ結果（写しはファイル名だけ・leftovers = 置き場から消せずに残った前のファイル） */
export type SyncCompacted = { backup: string | null; purged_items: number; purged_collections: number; removed: number; leftovers: string[] };
export type SyncCycle = { outcome: "off" | "waiting" | "ok" | "error"; reason: string | null; applied: number; published: number; state: string };
/** 重複の候補（core dbsync::lists） */
export type SyncDupItem = { key: string; title: string; first_author: string | null; author_count: number; year: number | null; date_added: string; has_pdf: boolean };
export type SyncDupGroup = { by: "doi" | "pmid"; value: string; items: SyncDupItem[] };
/** 上書きされた変更の 1 行。label.kind = csl（name = CSL の鍵）/ field（name = 項目）/ tag・col（name = タグ・フォルダの名前）。
    restore_blocked = 戻せない理由の符号（null = 戻せる） */
export type SyncConflict = {
  id: number;
  kind: string;
  key: string;
  object: string;
  item_key: string | null;
  field: string;
  label: { kind: "csl" | "field" | "tag" | "col"; name: string };
  lost: unknown;
  current: unknown;
  device: string;
  device_me: boolean;
  at: string;
  restore_blocked: string | null;
};
/** 止まった物（見るだけ）。reason / hint は符号 */
export type SyncStoppedObj = { kind: string; key: string; name: string; reason: string; detail: string | null; lines: number | null; hint: string | null };
export type SyncSkipRow = { device: string; device_me: boolean; file: string; line: number | null; reason: string; at: string };
export type SyncSkipGroup = { reason: string; count: number; hint: string | null; rows: SyncSkipRow[] };
export type SyncStopped = { quarantined: SyncStoppedObj[]; stuck: SyncStoppedObj[]; skipped: SyncSkipGroup[]; skipped_total: number };

/** 畳むの失敗が「置き場が書き込みを拒んだ」ときの印（この後ろが理由 = OS の文。dbsync_gui.rs の COMPACT_WRITE_REFUSED と同じ字） */
export const COMPACT_WRITE_REFUSED = "write-refused:";

export const syncApi = {
  status: () => invoke<SyncView>("dbsync_status"),
  /** 始める前の下見（何も書かない） */
  preview: () => invoke<SyncPreview>("dbsync_preview"),
  /** 始める（画面が下見を見せて確かめてから）。readonly = 読むだけで繋ぐ。backup = 始める前の蔵書の写しのファイル名 */
  enable: (readonly: boolean) => invoke<{ backup: string | null }>("dbsync_enable", { readonly }),
  /** この Mac の蔵書を外して置き場の蔵書に置き換えて始める（画面が 2 段で確かめてから）。写し → 外す → 入 → 1 回取り込む。
      reject = 外す前の失敗（何も変えていない）・stopped = 外した後で同期を始められなかった（蔵書は空・同期は切・run は null） */
  enableReplace: (readonly: boolean) => invoke<SyncReplaced>("dbsync_enable_replace", { readonly }),
  /** 繋ぎ方を変える（true = 読むだけ） */
  setReadonly: (readonly: boolean) => invoke<void>("dbsync_set_readonly", { readonly }),
  /** 今この蔵書の編集の口が閉じている理由（軽い = 画面の印と編集の口の守り）。readonly = 読むだけ・epoch = 履歴が畳まれて止まっている */
  readonly: () => invoke<"readonly" | "epoch" | null>("dbsync_readonly"),
  /** 繋ぎ直す前の下見: 置き場に入らなくなる変更のある物の数（何も書かない） */
  rejoinPreview: () => invoke<{ unsent: number }>("dbsync_rejoin_preview"),
  /** 共有用に履歴を畳む（画面が確かめてから）。emptyTrash = ゴミ箱の物を完全に削除してから */
  compact: (emptyTrash: boolean) => invoke<SyncCompacted>("dbsync_compact", { emptyTrash }),
  /** 別の Mac が履歴を畳んだ置き場に繋ぎ直す（画面が確かめてから）。この Mac の蔵書は置き場の蔵書に置き換わる */
  rejoin: () => invoke<SyncReplaced>("dbsync_rejoin"),
  /** この Mac の表示名（null・空 = 既定）。戻り値 = 今の表示名 */
  setName: (name: string | null) => invoke<string>("dbsync_set_name", { name }),
  /** やめる（画面が確かめてから・置き場のファイルは消さない） */
  disable: () => invoke<void>("dbsync_disable"),
  runNow: () => invoke<SyncCycle>("dbsync_run_now"),
  duplicates: () => invoke<SyncDupGroup[]>("dbsync_duplicates"),
  conflicts: () => invoke<SyncConflict[]>("dbsync_conflicts"),
  /** 負けた値に戻す（core がその項目を普段書く口で書く = 普通の編集として相手に届く） */
  restoreConflict: (id: number) => invoke<void>("dbsync_restore_conflict", { id }),
  /** 片付ける（ids = null は全部。記録を消すだけ） */
  dismissConflicts: (ids: number[] | null) => invoke<number>("dbsync_dismiss_conflicts", { ids }),
  stopped: () => invoke<SyncStopped>("dbsync_stopped"),
};

export const carrelApi = {
  status: () => invoke<CarrelStatus>("carrel_status"),
  candidates: () => invoke<CarrelCandidate[]>("carrel_candidates"),
  /** path = null はフォルダの選択ダイアログ（取り消し = null） */
  choose: (path: string | null) =>
    invoke<{ display: string; mark: "missing" | "mine" | "other_mac" | "broken" } | null>("carrel_choose", { path }),
  later: () => invoke<void>("carrel_later"),
  reveal: () => invoke<string | null>("carrel_reveal"),
  /** 置き場の設定を外す（画面が確かめてから）= これからの PDF は置き場を選ぶ前の保存先（未設定なら Mac 内）・既にある PDF は動かない。
      戻り値 = 外した後の保存先 */
  clear: () => invoke<"managed" | "drive">("carrel_clear"),
  /** 以前の設定の Google Drive から Mac 内へ（画面が確かめてから）= これからの PDF は Mac 内・既にある PDF は動かない */
  local: () => invoke<void>("carrel_local"),
  /** 既にある PDF をまとめる: 下見（何も書かない）・始める・様子・止める・元の置き場を Finder で開く */
  consolidatePreview: () => invoke<ConsolidatePreview>("carrel_consolidate_preview"),
  consolidateStart: () => invoke<void>("carrel_consolidate_start"),
  consolidateStatus: () => invoke<ConsolidateView>("carrel_consolidate_status"),
  consolidateCancel: () => invoke<void>("carrel_consolidate_cancel"),
  consolidateReveal: (index: number) => invoke<void>("carrel_consolidate_reveal", { index }),
  /** まとめるの控えが壊れて止まったとき、控えのある場所を Finder で開く */
  consolidateRevealLedger: () => invoke<void>("carrel_consolidate_reveal_ledger"),
};
