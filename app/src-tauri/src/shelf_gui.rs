//! 本棚の GUI の本体（Tauri の AppHandle に依存する段取り）: 開く / 切替 / 履歴から外す・asset scope・表紙・Finder / 外部で開く。
//! Tauri command の包みと generate_handler!・setup は main.rs（parity test が main.rs だけを走査する）。ここは包みが呼ぶ本体。
//! 設定 shelf_workspaces の鍵を足すのはここだけ（agent が任意のフォルダを本棚にしない）。root の下には何も書かない。
//!
//! asset scope は wiki_allow_dir を通さない: wiki の WikiAllowed に Root として記録すると wiki_root_stale が立ち、Note の
//! 「再起動まで残る」の一言を誤って出す。allow_directory は取り消せない（wiki と同じ）が、本棚は読むだけなので知らせない。
//! toast: 開く / 切替 / 外すの失敗と外した結果は Rust が出す（画面は Err を受けるだけ = wiki_switch_root と同じ）。
//! Db のロックは設定の読み書きの間だけ。走査・表紙・open はロックの外

use crate::wiki_gui::{tr, ui_en, wiki_broken_key, wiki_emit, wiki_now, wiki_pick_folder_titled, wiki_toast};
use crate::{err, hide_paths, hide_roots, lock, open_file, reveal_in_finder, AppState};
use openref_core::shelf::{self, hydrate, thumbs};
use openref_core::wiki::workspaces;
use openref_core::{CoreError, Db};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::Manager;

/// 走査結果の表と asset scope の記録（プロセスに 1 つ）
#[derive(Default)]
pub(crate) struct ShelfRuntime {
    pub(crate) cache: shelf::Cache,
    /// このプロセスで asset scope に足したフォルダ（同じフォルダを 2 度足さない）
    allowed: Mutex<HashSet<PathBuf>>,
    /// 本の取り寄せ（初回に作る = shelf_hydrator）
    pull: std::sync::OnceLock<hydrate::Hydrator>,
}

/// core の失敗 → 画面の文（「入力を解釈できません」等の前置きを重ねない）
/// エージェント向けの手がかり（「root には shelf_status の root をそのまま渡す」等）は外す（CoreError::without_hint）
pub(crate) fn shelf_err(e: CoreError) -> String {
    match e.without_hint() {
        CoreError::BadInput(m) | CoreError::NotFound(m) => m,
        CoreError::Io(e) => err(e),
        e => err(e),
    }
}

/// 画面へ返す Err の root を畳む（crate::hide_paths = フォルダ名まで）。core の文（check_root_as・Ctx::known）は変えない =
/// MCP / CLI の agent は渡した root をそのまま受け取る（畳むのは画面へ出す殻だけ）
fn hidden<T>(r: Result<T, String>, root: &Path) -> Result<T, String> {
    r.map_err(|e| hide_paths(e, &[root]))
}

/// asset scope の足し方（試験は差し替える）
type Allow<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

/// 解釈できない設定 shelf_workspaces を `shelf_workspaces.broken-<UTC>` へ退避して消す。戻り値 = (退避先の鍵, 解釈した設定 =
/// 退避したら空 = 消した後に読み直したときと同じ)
fn shelf_heal(db: &Db, now: i64, en: bool) -> Result<(Option<String>, workspaces::Map), String> {
    let raw = db.setting(shelf::KEY).map_err(err)?;
    let why = match workspaces::parse_for(shelf::KEY, raw.as_deref()) {
        Ok(m) => return Ok((None, m)),
        Err(why) => why,
    };
    let to = wiki_broken_key(shelf::KEY, now);
    db.set_setting(&to, raw.as_deref().unwrap_or("")).map_err(|e| {
        let msg = tr(
            en,
            "解釈できない設定 shelf_workspaces を退避できません（変更しません）",
            "Could not set aside the unreadable shelf_workspaces setting (nothing changed)",
        );
        format!("{msg}: {why}: {e}")
    })?;
    db.delete_setting(shelf::KEY).map_err(err)?;
    eprintln!("openref-app: shelf: 設定 {} を解釈できないので {to} に退避しました: {why}", shelf::KEY);
    Ok((Some(to), workspaces::Map::new()))
}

/// 設定を読む（壊れていれば先に退避）。戻り値 = (Ctx, 退避先の鍵)。ロックはこの間だけ
pub(crate) fn shelf_ctx_db(
    db: &Mutex<Db>,
    now: i64,
    en: bool,
) -> Result<(shelf::Ctx, Option<String>), String> {
    let g = lock(db)?;
    let (set_aside, workspaces) = shelf_heal(&g, now, en)?;
    Ok((shelf::Ctx::from_parsed(&g, workspaces), set_aside))
}

/// shelf_ctx_db を AppState の DB で（退避したら Rust が知らせる）
pub(crate) fn shelf_ctx(app: &tauri::AppHandle) -> Result<shelf::Ctx, String> {
    let en = ui_en(app);
    let st = app.state::<AppState>();
    let (ctx, set_aside) = shelf_ctx_db(&st.db, wiki_now(), en)?;
    if set_aside.is_some() {
        wiki_toast(app, en, false, "解釈できない設定を退避しました", "Set aside an unreadable setting", set_aside);
    }
    Ok(ctx)
}

/// root の走査結果の表を外して、その本棚の本を返す（表に無ければ走査する。フォルダが読めない = None）
fn shelf_take_books(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str) -> Option<std::sync::Arc<shelf::Scanned>> {
    match cache.forget(root) {
        Some(s) => Some(s),
        None => shelf::Scanned::of(ctx, root).ok().map(std::sync::Arc::new),
    }
}

/// 本の id のうち、ほかの本棚（others = 残る本棚の canonical な root）の下に無い物だけ。本棚は入れ子にできる
/// （`~/本` と `~/本/放射線`）= 同じ本は両方で同じ id（パスの sha256）→ 外す本棚の本でも、残る本棚の中の本の表紙と読書位置は残す
fn shelf_own_ids<'a>(s: &'a shelf::Scanned, others: &[&str]) -> Vec<&'a str> {
    // NFC に揃えて比べる（find の退路の走査はフォルダ名を NFC で返す・履歴の鍵は canonicalize の綴り = Drive は NFD）
    s.books.iter().filter(|(_, (p, _))| !others.iter().any(|o| openref_core::wiki::strip_root(Path::new(o), p).is_some())).map(|(id, _)| id.as_str()).collect()
}

/// root の走査結果の表と表紙を消す（履歴は呼び手が）。others = 残る本棚（入れ子の本棚の表紙は残す）。
/// 戻り値 = (消した枚数, 本が分からなかった = 表に無く走査もできない = 表紙が残る)
fn shelf_drop_thumbs(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str, others: &[&str]) -> (usize, bool) {
    let (Some(s), Some(app_dir)) = (shelf_take_books(ctx, cache, root), ctx.app_dir.as_deref()) else {
        return (0, true);
    };
    let ids: HashSet<&str> = shelf_own_ids(&s, others).into_iter().collect();
    (thumbs::remove_for(&thumbs::dir(app_dir), &ids), false)
}

/// 履歴から外した後の片付けの結果（画面は ids / keep で読書位置 ui_shelf_pos を片付ける = 書くのは画面だけ）
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Forgot {
    /// 消した表紙の枚数
    pub(crate) thumbs: usize,
    /// 本が分からず表紙が残った（外した本棚が読めず、残る本棚にも読めない物がある・in-memory の DB）
    pub(crate) unknown: bool,
    /// 外した本棚の本の id（フォルダが読めたとき）
    pub(crate) ids: Option<Vec<String>>,
    /// 残る本棚の本の id の全部（外した本棚が読めず、残る本棚が全部読めたとき = この外に在る表紙・読書位置は孤児）
    pub(crate) keep: Option<Vec<String>>,
}

fn sorted(it: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = it.collect();
    v.sort();
    v
}

/// 外す root の表紙を消す（入れ子の残る本棚の中の本は除く = shelf_own_ids）。フォルダが読めない（改名・移動・未マウント）= 本が分からない →
/// 残る本棚が全部読めて本を全部知っているときだけ、そのどれにも無い表紙を孤児として消す（読めない本棚が 1 つでもあれば何も消さない =
/// 未マウントの外付けや Drive の本棚の表紙を消さない）。本が 0 冊に見える本棚（同期の途中の Drive 等）も「全部は知らない」。
/// roots_now = 今の履歴の root（消す直前に読み直す = 走査の間に開き直した本棚があれば掃除しない）
fn shelf_forget_covers(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str, roots_now: &dyn Fn() -> Option<HashSet<String>>) -> Forgot {
    let dir = ctx.app_dir.as_deref().map(thumbs::dir);
    let others: Vec<&str> = ctx.workspaces.keys().map(String::as_str).filter(|r| *r != root).collect();
    if let Some(s) = shelf_take_books(ctx, cache, root) {
        let own = shelf_own_ids(&s, &others);
        let ids: HashSet<&str> = own.iter().copied().collect();
        let n = dir.as_deref().map(|d| thumbs::remove_for(d, &ids)).unwrap_or(0);
        return Forgot { thumbs: n, unknown: dir.is_none(), ids: Some(sorted(own.into_iter().map(str::to_string))), keep: None };
    }
    let unknown = || Forgot { unknown: true, ..Forgot::default() };
    let mut keep = HashSet::new();
    for r in &others {
        match cache.get_or_scan(ctx, r) {
            // 読めないサブフォルダがある・0 冊に見える = 本を全部は知らない
            Ok(s) if s.unreadable == 0 && s.tree.total_books > 0 => keep.extend(s.books.keys().cloned()),
            _ => return unknown(),
        }
    }
    let scanned: HashSet<String> = others.iter().map(|r| r.to_string()).collect();
    match roots_now() {
        Some(mut now) => {
            now.remove(root);
            if now != scanned {
                return unknown();
            }
        }
        None => return unknown(),
    }
    let n = dir.as_deref().map(|d| thumbs::remove_except(d, &keep)).unwrap_or(0);
    Forgot { thumbs: n, unknown: dir.is_none(), ids: None, keep: Some(sorted(keep.into_iter())) }
}

/// 今の履歴の root（DB を読み直す。読めない・解釈できない = None）
fn shelf_roots_now(db: &Mutex<Db>) -> Option<HashSet<String>> {
    let g = lock(db).ok()?;
    let raw = g.setting(shelf::KEY).ok()?;
    workspaces::parse_for(shelf::KEY, raw.as_deref()).ok().map(|m| m.keys().cloned().collect())
}

/// 開く・切替の共通の段: 走査（読めないフォルダは履歴に残さない）→ 履歴の last_used → asset scope → 表へ →
/// 上限で落ちた root の表と表紙を消す（ctx は touch の前の設定 = 落ちた root をまだ知っている）
fn shelf_enter(
    db: &Mutex<Db>,
    cache: &shelf::Cache,
    ctx: &shelf::Ctx,
    root: &str,
    canon: &Path,
    now: i64,
    allow: Allow,
) -> Result<(), String> {
    let s = shelf::Scanned::at(canon, &ctx.opts(root)).map_err(shelf_err)?;
    let auto = ctx.auto_roots(); // Shelf/ の readdir（クラウドでは遅いことがある）は DB のロックの外で
    let evicted = {
        let g = lock(db)?;
        shelf::with_workspaces(&g, |m| Ok(shelf::touch_with(m, root, now, &auto))).map_err(shelf_err)?
    }; // ここでロックを外す
    allow(canon)?;
    cache.put(root, s);
    let mut left: Vec<&str> = ctx.workspaces.keys().map(String::as_str).filter(|r| !evicted.iter().any(|e| e == r)).collect();
    left.push(root);
    for r in &evicted {
        shelf_drop_thumbs(ctx, cache, r, &left);
    }
    Ok(())
}

/// フォルダを本棚として開く（AppHandle 無し）: canonical（場所の規則は wiki::check_root）→ shelf_enter。戻り値 = 履歴の鍵 = canonical な root
pub(crate) fn shelf_open_steps(
    db: &Mutex<Db>,
    cache: &shelf::Cache,
    ctx: &shelf::Ctx,
    given: &Path,
    now: i64,
    allow: Allow,
) -> Result<String, String> {
    hidden(
        (|| {
            let canon = shelf::check_root(given, ctx).map_err(shelf_err)?;
            let root = canon.to_string_lossy().into_owned();
            shelf_enter(db, cache, ctx, &root, &canon, now, allow)?;
            Ok(root)
        })(),
        given,
    )
}

/// 履歴の本棚へ切り替える（AppHandle 無し）: 履歴にある物だけ・走査し直す
pub(crate) fn shelf_switch_steps(
    db: &Mutex<Db>,
    cache: &shelf::Cache,
    ctx: &shelf::Ctx,
    root: &str,
    now: i64,
    allow: Allow,
) -> Result<(), String> {
    hidden(ctx.ready(root).map_err(shelf_err).and_then(|canon| shelf_enter(db, cache, ctx, root, &canon, now, allow)), Path::new(root))
}

/// 履歴から外す（AppHandle 無し）: 履歴の項目・走査結果の表・表紙を消す。戻り値 = shelf_forget_covers の値。
/// 無くなったフォルダも外せる（表紙は孤児の掃除で消す・残る本棚に読めない物があれば残る）
pub(crate) fn shelf_forget_steps(
    db: &Mutex<Db>,
    cache: &shelf::Cache,
    ctx: &shelf::Ctx,
    root: &str,
) -> Result<Forgot, String> {
    ctx.known(root).map_err(|e| hide_roots(shelf_err(e), &[root.to_string()]))?;
    let dropped = shelf_forget_covers(ctx, cache, root, &|| shelf_roots_now(db));
    {
        let g = lock(db)?;
        shelf::with_workspaces(&g, |m| {
            workspaces::remove(m, root);
            Ok(())
        })
        .map_err(shelf_err)?;
    } // ここでロックを外す
    Ok(dropped)
}

/// asset scope に足す（まだなら）。wiki_allow_dir を通さない（節の説明）
fn shelf_allow_dir(app: &tauri::AppHandle, d: &Path) -> Result<(), String> {
    let rt = app.state::<ShelfRuntime>();
    let mut allowed = rt.allowed.lock().map_err(err)?;
    if !allowed.contains(d) {
        app.asset_protocol_scope().allow_directory(d, true).map_err(err)?;
        allowed.insert(d.to_path_buf());
    }
    Ok(())
}

/// 表紙の置き場を作って canonical を返す（asset scope の照合は canonical）
fn shelf_thumbs_ready(app_dir: &Path) -> std::io::Result<PathBuf> {
    let d = thumbs::dir(app_dir);
    std::fs::create_dir_all(&d)?;
    std::fs::canonicalize(&d)
}

/// 起動時: 表紙の置き場を asset scope へ（main thread の外で 1 回）。失敗は stderr だけ（起動は止めない・本棚の表紙が出ないだけ）
pub(crate) fn shelf_startup(app: &tauri::AppHandle) {
    let st = app.state::<AppState>();
    let app_dir = match lock(&st.db) {
        Ok(db) => db.app_dir(),
        Err(_) => None,
    };
    let Some(app_dir) = app_dir else { return };
    let r = shelf_thumbs_ready(&app_dir).map_err(err).and_then(|d| shelf_allow_dir(app, &d));
    if let Err(e) = r {
        eprintln!("openref-app: shelf: 表紙の置き場を配信できません: {e}");
    }
    shelf_keep_resume(app);
}

/// 失敗の toast + Err（画面は Err を受けるだけ）
fn shelf_failed<T>(app: &tauri::AppHandle, en: bool, ja: &str, en_s: &str, e: String) -> Result<T, String> {
    wiki_toast(app, en, false, ja, en_s, Some(e.clone()));
    Err(e)
}

/// フォルダを本棚として開く（GUI 専用 command shelf_open_root の本体）。native のフォルダの選択ダイアログだけ（取り消し = {root: null}）。→ {root}。
/// パスを受けない = 本棚のフォルダは利用者の選択だけが決める（wiki_pick_root と同じ）
pub(crate) fn shelf_open(app: &tauri::AppHandle) -> Result<Value, String> {
    let en = ui_en(app);
    let title = if en { "Choose a folder to open as a bookshelf" } else { "本棚として開くフォルダを選ぶ" };
    let Some(given) = wiki_pick_folder_titled(app, title) else {
        return Ok(json!({"root": null}));
    };
    let ctx = shelf_ctx(app)?;
    let st = app.state::<AppState>();
    let rt = app.state::<ShelfRuntime>();
    match shelf_open_steps(&st.db, &rt.cache, &ctx, &given, wiki_now(), &|d| shelf_allow_dir(app, d)) {
        Ok(root) => Ok(json!({"root": root})),
        Err(e) => shelf_failed(app, en, "このフォルダは本棚にできません", "This folder cannot be opened as a bookshelf", e),
    }
}

/// 履歴の本棚へ切り替える（GUI 専用 command shelf_switch_root の本体）。走査し直す = 画面の読み直しもこれ。→ {root}
pub(crate) fn shelf_switch(app: &tauri::AppHandle, root: &str) -> Result<Value, String> {
    let en = ui_en(app);
    let ctx = shelf_ctx(app)?;
    let st = app.state::<AppState>();
    let rt = app.state::<ShelfRuntime>();
    match shelf_switch_steps(&st.db, &rt.cache, &ctx, root, wiki_now(), &|d| shelf_allow_dir(app, d)) {
        Ok(()) => Ok(json!({"root": root})),
        Err(e) => shelf_failed(app, en, "本棚を開けません", "Could not open the bookshelf", e),
    }
}

/// 履歴から外す（GUI 専用 command shelf_forget_root の本体）。→ {thumbs, unknown, ids, keep}（Forgot の各項目・ids / keep は null か id の列）
pub(crate) fn shelf_forget(app: &tauri::AppHandle, root: &str) -> Result<Value, String> {
    let en = ui_en(app);
    let ctx = shelf_ctx(app)?;
    let st = app.state::<AppState>();
    let rt = app.state::<ShelfRuntime>();
    match shelf_forget_steps(&st.db, &rt.cache, &ctx, root) {
        Ok(f) => {
            shelf_hydrator(app).unkeep(root);
            let name = ctx.opts(root).display_name(Path::new(root));
            wiki_toast(app, en, true, "本棚を履歴から外しました", "Removed the bookshelf from the history", Some(name));
            Ok(json!({"thumbs": f.thumbs, "unknown": f.unknown, "ids": f.ids, "keep": f.keep}))
        }
        Err(e) => shelf_failed(app, en, "履歴から外せません", "Could not remove from the history", e),
    }
}

/// 履歴の本棚を画面が読めるようにする（走査しない・last_used を変えない）= 再起動で戻したタブ（読み手は走査なしで戻す）。→ {root}
pub(crate) fn shelf_front(app: &tauri::AppHandle, root: &str) -> Result<Value, String> {
    hidden(
        (|| {
            let canon = shelf_ctx(app)?.ready(root).map_err(shelf_err)?;
            shelf_allow_dir(app, &canon)
        })(),
        Path::new(root),
    )?;
    Ok(json!({"root": root}))
}

/// 走査結果の JSON + 表紙の置き場（AppHandle 無し）。thumbs_dir = canonical（asset scope は canonical で足してある = app_dir が symlink を
/// 含むと、綴りのままではまだ無い表紙が 404 でなく 403 になり、画面の「404 → shelf_thumb」が組めない）
fn shelf_tree_steps(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str) -> Result<Value, String> {
    let s = hidden(cache.get_or_scan(ctx, root).map_err(shelf_err), Path::new(root))?;
    let mut v = shelf::commands::tree_json(root, &s, None).map_err(shelf_err)?;
    v["scanned_at"] = json!(s.at_ms); // 走査した時刻（表の結果は古い走査のことがある = 画面が取り寄せの時刻と比べる）
    v["thumbs_dir"] = match ctx.app_dir.as_deref() {
        Some(d) => json!(shelf_thumbs_ready(d).map_err(err)?),
        None => Value::Null,
    };
    Ok(v)
}

/// 走査結果（GUI 専用 command shelf_tree の本体）。表に無い・設定が変わっていれば 1 回走査する。asset scope も足す（再起動で戻したタブ）。
/// thumbs_dir = 表紙の置き場（画面は `<thumbs_dir>/<id>-<mtime>.png` を asset:// で描き、404 なら shelf_thumb で作る）
pub(crate) fn shelf_tree_of(app: &tauri::AppHandle, root: &str) -> Result<Value, String> {
    let ctx = shelf_ctx(app)?;
    let canon = hidden(ctx.ready(root).map_err(shelf_err), Path::new(root))?;
    hidden(shelf_allow_dir(app, &canon), Path::new(root))?;
    let rt = app.state::<ShelfRuntime>();
    shelf_tree_steps(&ctx, &rt.cache, root)
}

/// 本の実体（canonical）= core の shelf::book_path
fn shelf_book(app: &tauri::AppHandle, root: &str, id: &str) -> Result<PathBuf, String> {
    let ctx = shelf_ctx(app)?;
    let rt = app.state::<ShelfRuntime>();
    Ok(hidden(shelf::book_path(&ctx, &rt.cache, root, id).map_err(shelf_err), Path::new(root))?.0)
}

/// 表紙の png（AppHandle 無し）。無ければ作る。戻り値は canonical（thumbs_dir と同じ綴り）
fn shelf_thumb_steps(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str, id: &str, en: bool) -> Result<PathBuf, String> {
    let (pdf, mtime) = hidden(shelf::book_path(ctx, cache, root, id).map_err(shelf_err), Path::new(root))?;
    let app_dir = ctx.app_dir.as_deref().ok_or_else(|| tr(en, "表紙の置き場がありません（in-memory の DB）", "No place for covers (in-memory DB)"))?;
    let dir = shelf_thumbs_ready(app_dir).map_err(err)?;
    thumbs::ensure_thumb(&dir, &pdf, id, mtime).map_err(shelf_err)
}

/// 表紙（GUI 専用 command shelf_thumb の本体）。無ければ作る。→ {path}（png の絶対パス・asset URL は画面が組む）
pub(crate) fn shelf_thumb_of(app: &tauri::AppHandle, root: &str, id: &str) -> Result<Value, String> {
    let ctx = shelf_ctx(app)?;
    let rt = app.state::<ShelfRuntime>();
    let p = shelf_thumb_steps(&ctx, &rt.cache, root, id, ui_en(app))?;
    Ok(json!({"path": p.to_string_lossy()}))
}

/// shelf_reveal の `args.id`: 無い・null = 本棚のフォルダ自身（見出しのメニュー）。文字列でなければ Err（空文字は本の id として渡る = 本棚に無い本）
pub(crate) fn shelf_reveal_id(args: &Value) -> Result<Option<String>, String> {
    match args.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err("shelf_reveal: id は文字列です".to_string()),
    }
}

/// Finder で表示する先（AppHandle 無し）: id なし = 本棚のフォルダ自身（履歴にある root だけ）・あり = 本の実体
fn shelf_reveal_steps(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str, id: Option<&str>) -> Result<PathBuf, String> {
    let r = match id {
        Some(id) => shelf::book_path(ctx, cache, root, id).map(|(p, _)| p),
        None => ctx.ready(root),
    };
    hidden(r.map_err(shelf_err), Path::new(root))
}

/// Finder で表示（GUI 専用 command shelf_reveal の本体）。失敗の文からパスを落とす
pub(crate) fn shelf_reveal_book(app: &tauri::AppHandle, root: &str, id: Option<&str>) -> Result<(), String> {
    let ctx = shelf_ctx(app)?;
    let rt = app.state::<ShelfRuntime>();
    let p = shelf_reveal_steps(&ctx, &rt.cache, root, id)?;
    reveal_in_finder(&p)
}

/// EPUB の実体（AppHandle 無し）= 本の実体のうち拡張子が epub の物
fn shelf_epub_steps(ctx: &shelf::Ctx, cache: &shelf::Cache, root: &str, id: &str) -> Result<std::sync::Arc<shelf::epub::Zip>, String> {
    let (p, _) = hidden(shelf::book_path(ctx, cache, root, id).map_err(shelf_err), Path::new(root))?;
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("epub")) {
        return Err(format!("{} は EPUB ではありません", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    }
    shelf::epub::zip_of(&p).map_err(shelf_err)
}

/// EPUB の目録（GUI 専用 command shelf_epub_info の本体）
pub(crate) fn shelf_epub_info_of(app: &tauri::AppHandle, root: &str, id: &str) -> Result<Value, String> {
    let ctx = shelf_ctx(app)?;
    let rt = app.state::<ShelfRuntime>();
    let z = shelf_epub_steps(&ctx, &rt.cache, root, id)?;
    serde_json::to_value(shelf::epub::info(&z).map_err(shelf_err)?).map_err(err)
}

/// EPUB の 1 項目（GUI 専用 command shelf_epub_entry の本体）。name は zip の中の名前と文字列で照合するだけ（ファイルに展開しない）
pub(crate) fn shelf_epub_entry_of(app: &tauri::AppHandle, root: &str, id: &str, name: &str) -> Result<Vec<u8>, String> {
    let ctx = shelf_ctx(app)?;
    let rt = app.state::<ShelfRuntime>();
    let z = shelf_epub_steps(&ctx, &rt.cache, root, id)?;
    z.read(name, shelf::epub::ENTRY_MAX).map_err(shelf_err)
}

/// 既定のアプリで開く（GUI 専用 command shelf_open_external の本体）。失敗の文からパスを落とす = open_file
pub(crate) fn shelf_open_book(app: &tauri::AppHandle, root: &str, id: &str) -> Result<(), String> {
    open_file(&shelf_book(app, root, id)?.to_string_lossy())
}

// ---------- 本の取り寄せ（core shelf::hydrate）: 開いた本・「この Mac に全部置く」 ----------
// 知らせ = event "shelf-pull"（hydrate::Event の JSON）+ stderr（状態が変わったときだけ・ファイル名まで）

/// 取り寄せの持ち主（プロセスに 1 つ・初回に作る）
pub(crate) fn shelf_hydrator(app: &tauri::AppHandle) -> hydrate::Hydrator {
    let rt = app.state::<ShelfRuntime>();
    rt.pull
        .get_or_init(|| {
            let h = app.clone();
            hydrate::Hydrator::new(
                std::sync::Arc::new(hydrate::RealFs),
                std::sync::Arc::new(move |e: hydrate::Event| {
                    shelf_pull_log(&e);
                    wiki_emit(&h, "shelf-pull", &e);
                }),
            )
        })
        .clone()
}

/// 取り寄せの stderr（進み具合の刻みは出さない）
fn shelf_pull_log(e: &hydrate::Event) {
    match e {
        hydrate::Event::Book { id, state, local, size, .. } if *state != hydrate::BookState::Pulling => {
            eprintln!("openref-app: shelf: 取り寄せ（開いた本 {id}）: {state:?} {local}/{size}");
        }
        hydrate::Event::Shelf(p) => {
            // 冊数か状態が変わったときだけ（進み具合の刻みは出さない）
            static LAST: Mutex<Option<HashMap<String, (usize, hydrate::ShelfState)>>> = Mutex::new(None);
            let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
            let now = (p.done, p.state);
            if g.get_or_insert_with(HashMap::new).insert(p.root.clone(), now) != Some(now) {
                eprintln!("openref-app: shelf: 取り寄せ（棚 {}）: {:?} {}/{} 残り {} byte", p.root, p.state, p.done, p.total, p.left);
            }
        }
        _ => {}
    }
}

/// 棚の本のうち未ダウンロードの物（木の順）と全冊数
fn shelf_keep_items(s: &shelf::Scanned) -> (usize, Vec<hydrate::Item>) {
    fn walk(f: &shelf::scan::ShelfFolder, out: &mut Vec<hydrate::Item>, n: &mut usize) {
        for b in &f.books {
            *n += 1;
            if b.dataless {
                out.push(hydrate::Item { id: b.id.clone(), path: PathBuf::from(&b.path), size: b.size });
            }
        }
        for c in &f.children {
            walk(c, out, n);
        }
    }
    let (mut v, mut n) = (Vec::new(), 0);
    walk(&s.tree, &mut v, &mut n);
    (n, v)
}

/// 棚を取り寄せの列へ（走査し直す = 今の印で数える）
/// 始める直前（取り寄せの鍵の中）に設定を読み直し、切なら始めない（走査の間に切を押した・起動時の再開の間に切になった）= None
fn shelf_keep_start(
    h: &hydrate::Hydrator,
    db: &Mutex<Db>,
    ctx: &shelf::Ctx,
    cache: &shelf::Cache,
    root: &str,
) -> Result<Option<hydrate::ShelfProgress>, String> {
    let s = hidden(cache.rescan(ctx, root).map_err(shelf_err), Path::new(root))?;
    let (total, items) = shelf_keep_items(&s);
    Ok(h.keep_if(root, total, items, &|| shelf_keep_on(db, root)))
}

/// 設定の「全部置く」が今も入か（DB を読み直す・読めない = 切）
fn shelf_keep_on(db: &Mutex<Db>, root: &str) -> bool {
    let Ok(g) = lock(db) else { return false };
    let raw = g.setting(shelf::KEY).ok().flatten();
    workspaces::parse_for(shelf::KEY, raw.as_deref()).is_ok_and(|m| shelf::Opts::of(m.get(root)).keep_local)
}

/// 起動時: 「この Mac に全部置く」の棚の足りない分を続ける（OS が手放した本も未ダウンロードの印で同じ扱い）。見えない棚は飛ばす
fn shelf_keep_resume(app: &tauri::AppHandle) {
    let Ok(ctx) = shelf_ctx(app) else { return };
    let rt = app.state::<ShelfRuntime>();
    let h = shelf_hydrator(app);
    for (root, _) in workspaces::order(&ctx.workspaces) {
        if !ctx.opts(&root).keep_local || ctx.ready(&root).is_err() {
            continue;
        }
        let st = app.state::<AppState>();
        if let Err(e) = shelf_keep_start(&h, &st.db, &ctx, &rt.cache, &root) {
            eprintln!("openref-app: shelf: 取り寄せを続けられません: {e}");
        }
    }
}

/// 本を開いた（GUI 専用 command shelf_pull_book の本体）: 今の状態 {dataless, size, local}。start なら未ダウンロードの本を取り寄せ始める
pub(crate) fn shelf_pull_book_of(app: &tauri::AppHandle, root: &str, id: &str, start: bool, front: bool, seq: Option<u64>) -> Result<Value, String> {
    let path = shelf_book(app, root, id)?;
    let p = shelf_hydrator(app).open_book_seq(root, id, &path, start, front, seq).map_err(|e| hide_paths(err(e), &[Path::new(root)]))?;
    Ok(json!({"dataless": p.dataless, "size": p.size, "local": p.local}))
}

/// 本を閉じた（GUI 専用 command shelf_pull_close の本体）: その本を読んでいれば止める
pub(crate) fn shelf_pull_close_of(app: &tauri::AppHandle, root: &str, id: &str, seq: Option<u64>) {
    shelf_hydrator(app).close_book_seq(root, id, seq);
}

/// 「この Mac に全部置く」（GUI 専用 command shelf_keep_local の本体）: 設定を書いて始める / 止める。→ 進み具合（切 = null）
pub(crate) fn shelf_keep_local_of(app: &tauri::AppHandle, root: &str, on: bool) -> Result<Value, String> {
    let ctx = shelf_ctx(app)?;
    let st = app.state::<AppState>();
    let rt = app.state::<ShelfRuntime>();
    {
        let g = lock(&st.db)?;
        hidden(shelf::commands::set_keep_local(&g, &ctx, root, on).map_err(shelf_err), Path::new(root))?;
    } // ここでロックを外す
    let h = shelf_hydrator(app);
    if !on {
        h.unkeep(root);
        return Ok(Value::Null);
    }
    let p = shelf_keep_start(&h, &st.db, &ctx, &rt.cache, root)?;
    serde_json::to_value(p).map_err(err)
}

/// 取り寄せの今（GUI 専用 command shelf_pull_status の本体）: {book: [root, id] | null, shelves: [進み具合]}
pub(crate) fn shelf_pull_status_of(app: &tauri::AppHandle) -> Value {
    let h = shelf_hydrator(app);
    json!({"book": h.current_book(), "shelves": h.progress()})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 試験の場（home・app_dir = DB の隣・DB はファイル）
    struct Fix {
        base: PathBuf,
        db: Mutex<Db>,
        cache: shelf::Cache,
        home: PathBuf,
    }
    impl Drop for Fix {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn fix(tag: &str) -> Fix {
        let base = std::env::temp_dir().join(format!("openref-shelf-gui-{tag}-{}-{}", std::process::id(), openref_core::keys::new_key()));
        std::fs::create_dir_all(base.join("home/app")).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        let home = base.join("home");
        let db = Db::open(&home.join("app/openref.sqlite")).unwrap();
        Fix { base, db: Mutex::new(db), cache: shelf::Cache::default(), home }
    }

    impl Fix {
        fn ctx(&self) -> shelf::Ctx {
            let (mut c, _) = shelf_ctx_db(&self.db, 1, false).unwrap();
            c.home = Some(self.home.clone());
            c
        }
        fn shelf(&self, name: &str) -> PathBuf {
            let r = self.home.join(name);
            std::fs::create_dir_all(r.join("sub")).unwrap();
            std::fs::write(r.join("a.pdf"), "%PDF-1.4").unwrap();
            std::fs::write(r.join("sub/b.pdf"), "%PDF-1.4").unwrap();
            r
        }
        fn thumb_dir(&self) -> PathBuf {
            let d = thumbs::dir(&self.home.join("app"));
            std::fs::create_dir_all(&d).unwrap();
            d
        }
        fn open(&self, p: &Path, now: i64) -> Result<String, String> {
            shelf_open_steps(&self.db, &self.cache, &self.ctx(), p, now, &|_| Ok(()))
        }
        fn setting(&self) -> Value {
            let raw = self.db.lock().unwrap().setting(shelf::KEY).unwrap();
            raw.map(|s| serde_json::from_str(&s).unwrap()).unwrap_or(json!({}))
        }
    }

    /// Finder の先: id なし = 本棚のフォルダ自身・あり = 本の実体。履歴に無い root は id の有無によらず通さない（任意のフォルダを Finder に出さない）
    #[test]
    fn reveal_target_is_root_or_book() {
        let f = fix("reveal");
        let root = f.open(&f.shelf("教科書"), 1).unwrap();
        let ctx = f.ctx();
        assert_eq!(shelf_reveal_steps(&ctx, &f.cache, &root, None).unwrap(), PathBuf::from(&root));
        let id = shelf::id_for(&Path::new(&root).join("a.pdf"));
        assert_eq!(shelf_reveal_steps(&ctx, &f.cache, &root, Some(&id)).unwrap(), Path::new(&root).join("a.pdf"));
        assert!(shelf_reveal_steps(&ctx, &f.cache, &root, Some("../../x")).is_err());
        assert!(shelf_reveal_steps(&ctx, &f.cache, &root, Some("")).is_err(), "空文字が本棚のフォルダになった");
        let other = f.home.to_string_lossy().into_owned();
        assert!(shelf_reveal_steps(&ctx, &f.cache, &other, None).is_err());
    }

    /// shelf_reveal の id の取り出し: あり = 本・無い / null = 本棚のフォルダ・空文字は本の id のまま（上の試験で通らない）・文字列でなければ Err
    #[test]
    fn reveal_id_from_args() {
        assert_eq!(shelf_reveal_id(&json!({"root": "/r", "id": "abc"})).unwrap().as_deref(), Some("abc"));
        assert_eq!(shelf_reveal_id(&json!({"root": "/r"})).unwrap(), None);
        assert_eq!(shelf_reveal_id(&json!({"root": "/r", "id": null})).unwrap(), None);
        assert_eq!(shelf_reveal_id(&json!({"root": "/r", "id": ""})).unwrap().as_deref(), Some(""));
        assert!(shelf_reveal_id(&json!({"root": "/r", "id": 1})).is_err());
    }

    /// 開く: canonical の root を履歴に・asset scope は canonical に 1 回・表に載る・開き直しても設定は保つ
    #[test]
    fn open_steps_record_canonical_root() {
        let f = fix("open");
        let real = f.shelf("教科書");
        let link = f.home.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let allowed = RefCell::new(Vec::new());
        let ctx = f.ctx();
        let root = shelf_open_steps(&f.db, &f.cache, &ctx, &link, 50, &|d| {
            allowed.borrow_mut().push(d.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(root, real.to_string_lossy());
        assert_eq!(*allowed.borrow(), vec![real.clone()]);
        assert_eq!(f.setting(), json!({root.clone(): {"last_used": 50, "collapse_single": false}}));
        let s = f.cache.get_or_scan(&f.ctx(), &root).unwrap();
        assert_eq!(s.tree.total_books, 2);
        // 別の綴りで開き直す = 同じ項目（設定は保つ）
        {
            let g = f.db.lock().unwrap();
            shelf::commands::set_opts(&g, &json!({"root": root, "collapse_single": true})).unwrap();
        }
        f.open(&real, 60).unwrap();
        assert_eq!(f.setting(), json!({root.clone(): {"last_used": 60, "collapse_single": true}}));
    }

    /// 場所の規則に落ちるフォルダ = 履歴に載らず asset scope にも足さない
    #[test]
    fn open_steps_reject_bad_places() {
        let f = fix("reject");
        let dot = f.home.join(".ssh");
        std::fs::create_dir_all(&dot).unwrap();
        let hit = RefCell::new(0);
        let allow = |_: &Path| {
            *hit.borrow_mut() += 1;
            Ok(())
        };
        let ctx = f.ctx();
        for (p, want) in [
            (dot.as_path(), "隠しフォルダ"),
            (f.home.as_path(), "ホーム"),
            (f.home.join("app").as_path(), "OpenCarrel のデータのフォルダと重なります"),
            (f.home.join("nope").as_path(), "見つかりません"),
        ] {
            let e = shelf_open_steps(&f.db, &f.cache, &ctx, p, 1, &allow).unwrap_err();
            assert!(e.contains("本棚のフォルダに") && e.contains(want) && !e.contains("入力を解釈できません"), "{e}");
        }
        assert_eq!(*hit.borrow(), 0);
        assert_eq!(f.setting(), json!({}));
    }

    /// 読めないフォルダ = 走査の失敗を返し、履歴に残さず asset scope にも足さない（履歴に残ると [外す] の無い壊れた行になる）
    #[test]
    fn open_steps_keep_unreadable_folder_out_of_history() {
        use std::os::unix::fs::PermissionsExt;
        let f = fix("unread");
        let r = f.shelf("locked");
        std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o000)).unwrap();
        let hit = RefCell::new(0);
        let ctx = f.ctx();
        let e = shelf_open_steps(&f.db, &f.cache, &ctx, &r, 1, &|_| {
            *hit.borrow_mut() += 1;
            Ok(())
        });
        std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(e.unwrap_err().contains("本棚 locked を読めません"));
        assert_eq!(*hit.borrow(), 0);
        assert_eq!(f.setting(), json!({}));
    }

    /// 切替: 履歴にある物だけ・走査し直す（足したファイルが見える）・last_used を更新・無くなったフォルダは Err で履歴は変えない
    #[test]
    fn switch_steps_rescan_history_roots() {
        let f = fix("switch");
        let real = f.shelf("教科書");
        let root = f.open(&real, 10).unwrap();
        std::fs::write(real.join("c.pdf"), "%PDF-1.4").unwrap();
        assert_eq!(f.cache.get_or_scan(&f.ctx(), &root).unwrap().tree.total_books, 2, "表のまま");
        shelf_switch_steps(&f.db, &f.cache, &f.ctx(), &root, 20, &|_| Ok(())).unwrap();
        assert_eq!(f.cache.get_or_scan(&f.ctx(), &root).unwrap().tree.total_books, 3);
        assert_eq!(f.setting()[&root]["last_used"], 20);
        let e = shelf_switch_steps(&f.db, &f.cache, &f.ctx(), &format!("{root}/"), 30, &|_| panic!("足さない")).unwrap_err();
        assert!(e.contains("履歴に無い本棚"), "{e}");
        std::fs::remove_dir_all(&real).unwrap();
        let e = shelf_switch_steps(&f.db, &f.cache, &f.ctx(), &root, 30, &|_| panic!("足さない")).unwrap_err();
        assert!(e.contains("見つかりません"), "{e}");
        assert_eq!(f.setting()[&root]["last_used"], 20);
    }

    /// 外す: 履歴・表・その本棚の表紙が消える（他の本棚の表紙は残る）・履歴に無い root は Err
    #[test]
    fn forget_steps_remove_history_table_and_covers() {
        let f = fix("forget");
        let a = f.open(&f.shelf("A"), 1).unwrap();
        let b = f.open(&f.shelf("B"), 2).unwrap();
        let cache_dir = f.thumb_dir();
        let cover = |root: &str, rel: &str| cache_dir.join(format!("{}-1.png", shelf::id_for(&Path::new(root).join(rel))));
        for p in [cover(&a, "a.pdf"), cover(&a, "sub/b.pdf"), cover(&b, "a.pdf")] {
            std::fs::write(p, b"png").unwrap();
        }
        let ids = sorted(["a.pdf", "sub/b.pdf"].iter().map(|r| shelf::id_for(&Path::new(&a).join(r))));
        assert_eq!(shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &a).unwrap(), Forgot { thumbs: 2, unknown: false, ids: Some(ids), keep: None });
        assert_eq!(f.setting().as_object().unwrap().keys().collect::<Vec<_>>(), vec![&b]);
        assert!(f.cache.forget(&a).is_none(), "表も消えた");
        assert!(!cover(&a, "a.pdf").exists() && !cover(&a, "sub/b.pdf").exists());
        assert!(cover(&b, "a.pdf").exists());
        let e = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &a).unwrap_err();
        assert!(e.contains("履歴に無い本棚"), "{e}");
    }

    /// 外す: 表に無ければ走査して本を知る（再起動の後）
    #[test]
    fn forget_steps_without_table() {
        let f = fix("forget2");
        let r = f.shelf("A");
        let root = f.open(&r, 1).unwrap();
        f.cache.forget(&root);
        let cache_dir = f.thumb_dir();
        let c = cache_dir.join(format!("{}-1.png", shelf::id_for(&r.join("a.pdf"))));
        std::fs::write(&c, b"png").unwrap();
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &root).unwrap();
        assert_eq!((got.thumbs, got.unknown, got.ids.map(|v| v.len()), got.keep), (1, false, Some(2), None));
        assert!(!c.exists());
    }

    /// 外す: フォルダが無い（改名・移動）= 本が分からない → 残る本棚が全部読めれば、そのどれにも無い表紙を孤児として消す（keep = 残る本の id）。
    /// 残る本棚に読めない物（未マウント）があれば何も消さない = unknown。どちらでも履歴からは外れる
    #[test]
    fn forget_missing_folder_sweeps_orphans_only_when_the_rest_is_readable() {
        let f = fix("forget3");
        let cache_dir = f.thumb_dir();
        let a = f.open(&f.shelf("A"), 1).unwrap();
        let b = f.open(&f.shelf("B"), 2).unwrap();
        let c = f.open(&f.shelf("C"), 3).unwrap();
        let cover = |root: &str, rel: &str| cache_dir.join(format!("{}-1.png", shelf::id_for(&Path::new(root).join(rel))));
        for p in [cover(&a, "a.pdf"), cover(&a, "sub/b.pdf"), cover(&b, "a.pdf"), cover(&c, "a.pdf")] {
            std::fs::write(p, b"png").unwrap();
        }
        // A と C が見つからない（C は未マウントの外付けの役）= A を外しても、C が読めないので何も消さない
        std::fs::rename(&a, f.home.join("A-改名")).unwrap();
        let c_away = f.home.join("C-外した");
        std::fs::rename(&c, &c_away).unwrap();
        f.cache.forget(&a);
        f.cache.forget(&c);
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &a).unwrap();
        assert_eq!(got, Forgot { thumbs: 0, unknown: true, ids: None, keep: None });
        assert!(f.setting().get(&a).is_none(), "履歴からは外れる");
        assert!(cover(&a, "a.pdf").exists() && cover(&c, "a.pdf").exists() && cover(&b, "a.pdf").exists());
        // C が戻った（マウントした）後に、別の見つからない本棚を外す = 孤児（A の 2 枚）だけ消える
        std::fs::rename(&c_away, &c).unwrap();
        let d = f.open(&f.shelf("D"), 4).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        f.cache.forget(&d);
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &d).unwrap();
        let mut keep: Vec<String> = [&b, &c].iter().flat_map(|r| ["a.pdf", "sub/b.pdf"].map(|x| shelf::id_for(&Path::new(r).join(x)))).collect();
        keep.sort();
        assert_eq!(got, Forgot { thumbs: 2, unknown: false, ids: None, keep: Some(keep) });
        assert!(!cover(&a, "a.pdf").exists() && !cover(&a, "sub/b.pdf").exists());
        assert!(cover(&b, "a.pdf").exists() && cover(&c, "a.pdf").exists());
        // 残る本棚に読めないサブフォルダがある = 本を全部は知らない → 消さない（root の権限では 0o000 も読めるので飛ばす）
        std::fs::write(cover(&a, "a.pdf"), b"png").unwrap();
        let e = f.open(&f.shelf("E"), 5).unwrap();
        std::fs::remove_dir_all(&e).unwrap();
        f.cache.forget(&e);
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            /// 落ちても権限を戻す（戻さないと試験の場を消せない）
            struct Unlock(PathBuf);
            impl Drop for Unlock {
                fn drop(&mut self) {
                    let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
                }
            }
            let locked = Unlock(Path::new(&b).join("sub"));
            std::fs::set_permissions(&locked.0, std::fs::Permissions::from_mode(0o000)).unwrap();
            f.cache.forget(&b);
            let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &e);
            drop(locked);
            assert_eq!(got.unwrap(), Forgot { thumbs: 0, unknown: true, ids: None, keep: None });
            assert!(cover(&a, "a.pdf").exists());
            f.cache.forget(&b);
        } else {
            shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &e).unwrap();
            std::fs::write(cover(&a, "a.pdf"), b"png").unwrap();
        }
        // 残る本棚が 0 冊に見える（同期の途中の Drive の役）= 全部は知らない → 消さない
        let g = f.open(&f.shelf("G"), 6).unwrap();
        std::fs::remove_dir_all(&g).unwrap();
        f.cache.forget(&g);
        let empty_pdfs: Vec<PathBuf> = ["a.pdf", "sub/b.pdf"].iter().map(|x| Path::new(&c).join(x)).collect();
        let saved: Vec<Vec<u8>> = empty_pdfs.iter().map(|p| std::fs::read(p).unwrap()).collect();
        for p in &empty_pdfs {
            std::fs::remove_file(p).unwrap();
        }
        f.cache.forget(&c);
        assert_eq!(shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &g).unwrap(), Forgot { thumbs: 0, unknown: true, ids: None, keep: None });
        assert!(cover(&a, "a.pdf").exists() && cover(&c, "a.pdf").exists());
        for (p, d) in empty_pdfs.iter().zip(saved) {
            std::fs::write(p, d).unwrap();
        }
        f.cache.forget(&c);
        // 在る本棚を外した後、最後の 1 つが見つからない = 残る本棚が無い = 置き場の表紙は全部孤児（keep = []）
        for r in [&b] {
            shelf_forget_steps(&f.db, &f.cache, &f.ctx(), r).unwrap();
        }
        std::fs::remove_dir_all(&c).unwrap();
        f.cache.forget(&c);
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &c).unwrap();
        assert_eq!((got.unknown, got.ids, got.keep), (false, None, Some(vec![])));
        assert!(got.thumbs >= 1);
        assert_eq!(thumbs::remove_except(&cache_dir, &HashSet::new()), 0, "孤児が残った");
        assert_eq!(f.setting(), json!({}));
    }

    /// 入れ子の本棚（`本` と `本/放射線`）: 外す本棚の本でも、残る本棚の中にある本の id は返さず表紙も消さない（読書位置を失わない）。
    /// 上限での押し出しも同じ
    #[test]
    fn forget_keeps_books_of_a_nested_shelf() {
        let f = fix("nested");
        let cache_dir = f.thumb_dir();
        let outer_dir = f.shelf("本");
        let inner_dir = outer_dir.join("sub");
        let outer = f.open(&outer_dir, 1).unwrap();
        let inner = f.open(&inner_dir, 2).unwrap();
        let id = |p: &Path| shelf::id_for(p);
        let (top, deep) = (outer_dir.join("a.pdf"), inner_dir.join("b.pdf"));
        for p in [&top, &deep] {
            std::fs::write(cache_dir.join(format!("{}-1.png", id(p))), b"png").unwrap();
        }
        // 外側を外す = 内側の本（sub/b.pdf）は残す
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &outer).unwrap();
        assert_eq!(got.ids, Some(vec![id(&top)]));
        assert_eq!(got.thumbs, 1);
        assert!(cache_dir.join(format!("{}-1.png", id(&deep))).exists());
        // 外側を開き直して内側を外す = 内側の本は外側にもある = 何も返さない
        let outer = f.open(&outer_dir, 3).unwrap();
        let got = shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &inner).unwrap();
        assert_eq!((got.ids, got.thumbs), (Some(vec![]), 0));
        assert!(cache_dir.join(format!("{}-1.png", id(&deep))).exists());
        // 押し出し: 内側が落ちても外側に残る本の表紙は消さない
        let inner = f.open(&inner_dir, 0).unwrap();
        for i in 0..(shelf::MAX - 2) {
            f.open(&f.shelf(&format!("s{i}")), 10 + i as i64).unwrap();
        }
        f.open(&f.shelf("最後"), 100).unwrap();
        assert!(f.setting().get(&inner).is_none() && f.setting().get(&outer).is_some(), "前提: 内側が押し出された");
        assert!(cache_dir.join(format!("{}-1.png", id(&deep))).exists(), "押し出しで入れ子の本の表紙を消した");
    }

    /// EPUB: 本棚の EPUB だけを開く（PDF の id・本棚に無い id・壊れた EPUB は理由の文）・項目は名前の照合だけ（zip の外へ出ない）
    #[test]
    fn epub_steps_open_only_epub_books() {
        let f = fix("epub");
        let r = f.shelf("本");
        let opf = r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata/><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="a"/></spine></package>"#;
        let container = r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#;
        openref_core::shelf::epub::tests_support::make_zip(&r.join("小説.epub"), &[("META-INF/container.xml", container.as_bytes()), ("OEBPS/content.opf", opf.as_bytes()), ("OEBPS/a.xhtml", b"<html/>")]);
        std::fs::write(r.join("壊れた.epub"), b"PK not a zip").unwrap();
        let root = f.open(&r, 1).unwrap();
        let ctx = f.ctx();
        let id = |n: &str| shelf::id_for(&Path::new(&root).join(n));
        let z = shelf_epub_steps(&ctx, &f.cache, &root, &id("小説.epub")).unwrap();
        assert_eq!(shelf::epub::info(&z).unwrap().spine[0].href, "OEBPS/a.xhtml");
        assert_eq!(z.read("OEBPS/a.xhtml", 100).unwrap(), b"<html/>");
        assert!(z.read("../a.pdf", 100).is_err() && z.read("/etc/passwd", 100).is_err());
        assert_eq!(shelf_epub_steps(&ctx, &f.cache, &root, &id("a.pdf")).unwrap_err(), "a.pdf は EPUB ではありません");
        let e = shelf_epub_steps(&ctx, &f.cache, &root, &id("壊れた.epub")).unwrap_err();
        assert!(e.starts_with("EPUB を読めません") && !e.contains("入力を解釈できません"), "{e}");
        assert!(shelf_epub_steps(&ctx, &f.cache, &root, "0000000000000000").unwrap_err().contains("本棚に無い本"));
    }

    /// 掃除の直前に履歴を読み直す: 走査の間に別の本棚が開かれた（履歴が変わった）・読めない = 何も消さない
    #[test]
    fn sweep_rechecks_the_history_before_deleting() {
        let f = fix("recheck");
        let cache_dir = f.thumb_dir();
        let b = f.open(&f.shelf("B"), 1).unwrap();
        let gone = f.open(&f.shelf("消えた"), 2).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        f.cache.forget(&gone);
        let orphan = cache_dir.join("0123456789abcdef-1.png");
        std::fs::write(&orphan, b"png").unwrap();
        let ctx = f.ctx();
        for now in [Some(HashSet::from([b.clone(), gone.clone(), "/r/新しく開いた".to_string()])), None] {
            let got = shelf_forget_covers(&ctx, &f.cache, &gone, &|| now.clone());
            assert_eq!(got, Forgot { thumbs: 0, unknown: true, ids: None, keep: None }, "{now:?}");
            assert!(orphan.exists());
        }
        let got = shelf_forget_covers(&ctx, &f.cache, &gone, &|| Some(HashSet::from([b.clone(), gone.clone()])));
        assert_eq!((got.thumbs, got.unknown), (1, false));
        assert!(!orphan.exists());
    }

    /// 入れ子の判定は NFC で（履歴の鍵が NFD・本のパスが NFC = find の退路）
    #[test]
    fn own_ids_compare_in_nfc() {
        let nfd = "/r/カ\u{3099}イト\u{3099}ライン"; // ガイドライン の NFD
        let mut books = std::collections::HashMap::new();
        books.insert("in".to_string(), (PathBuf::from("/r/ガイドライン/a.pdf"), 1));
        books.insert("out".to_string(), (PathBuf::from("/r/b.pdf"), 1));
        let s = shelf::Scanned { root: PathBuf::from("/r"), tree: shelf::scan::ShelfFolder { id: String::new(), name: String::new(), path: "/r".into(), children: vec![], books: vec![], total_books: 2 }, unreadable: 0, used_find: true, books, opts: Default::default(), at_ms: 0 };
        assert_eq!(shelf_own_ids(&s, &[nfd]), vec!["out"]);
    }

    /// 上限 10: 11 冊目の本棚を開くと最も古い root が落ち、その表と表紙も消える
    #[test]
    fn eviction_drops_table_and_covers() {
        let f = fix("evict");
        let roots: Vec<String> = (0..shelf::MAX).map(|i| f.open(&f.shelf(&format!("s{i}")), 10 + i as i64).unwrap()).collect();
        let cache_dir = f.thumb_dir();
        let c = cache_dir.join(format!("{}-1.png", shelf::id_for(&Path::new(&roots[0]).join("a.pdf"))));
        std::fs::write(&c, b"png").unwrap();
        f.open(&f.shelf("new"), 100).unwrap();
        let m = f.setting();
        assert_eq!(m.as_object().unwrap().len(), shelf::MAX);
        assert!(m.get(&roots[0]).is_none());
        assert!(!c.exists());
        assert!(f.cache.forget(&roots[0]).is_none());
    }

    /// OpenCarrel/Shelf/ の自動の棚: 開く（切替）と履歴に項目ができるが上限 10 に数えない = 履歴を押し出さない・自分も押し出されない
    #[test]
    fn auto_shelf_does_not_evict_history() {
        let f = fix("autoevict");
        let roots: Vec<String> = (0..shelf::MAX).map(|i| f.open(&f.shelf(&format!("s{i}")), 10 + i as i64).unwrap()).collect();
        let oc = f.home.join("OpenCarrel");
        let auto = oc.join("Shelf/教科書");
        std::fs::create_dir_all(&auto).unwrap();
        std::fs::write(auto.join("x.pdf"), "%PDF-1.4").unwrap();
        f.db.lock().unwrap().set_setting(shelf::OPENCARREL_ROOT, &oc.to_string_lossy()).unwrap();
        let ctx = f.ctx();
        let key = std::fs::canonicalize(&auto).unwrap().to_string_lossy().into_owned();
        assert_eq!(ctx.auto_roots(), vec![key.clone()]);
        shelf_switch_steps(&f.db, &f.cache, &ctx, &key, 500, &|_| Ok(())).unwrap();
        let m = f.setting();
        assert_eq!(m.as_object().unwrap().len(), shelf::MAX + 1, "自動の棚が履歴を押し出した");
        assert!(roots.iter().all(|r| m.get(r).is_some()));
        assert_eq!(m[&key]["last_used"], 500);
        f.open(&f.shelf("new"), 600).unwrap();
        let m = f.setting();
        assert!(m.get(&key).is_some(), "自動の棚が押し出された");
        assert!(m.get(&roots[0]).is_none(), "履歴の最も古い物が落ちる");
        // 自動の一覧は切替の前から走査できる（履歴に無くても known）
        assert_eq!(f.cache.get_or_scan(&ctx, &key).unwrap().tree.total_books, 1);
    }

    /// 「全部置く」を始める直前に設定を読み直す: 走査の間に切になっていたら始めない（入なら始める）
    #[test]
    fn keep_start_rereads_the_setting() {
        let f = fix("keeprace");
        let root = f.open(&f.shelf("教科書"), 1).unwrap();
        let ctx = f.ctx();
        let h = hydrate::Hydrator::new(std::sync::Arc::new(hydrate::RealFs), std::sync::Arc::new(|_| {}));
        assert!(shelf_keep_start(&h, &f.db, &ctx, &f.cache, &root).unwrap().is_none(), "切なのに始めた");
        shelf::commands::set_keep_local(&f.db.lock().unwrap(), &ctx, &root, true).unwrap();
        let p = shelf_keep_start(&h, &f.db, &ctx, &f.cache, &root).unwrap().expect("入なのに始めない");
        assert_eq!((p.done, p.total), (2, 2), "手元のファイルだけ = 全部揃っている");
    }

    /// 棚の取り寄せの列: 全冊数と未ダウンロードの本（手元のファイルは列に入らない）
    #[test]
    fn keep_items_count_all_books() {
        let f = fix("keepitems");
        let root = f.open(&f.shelf("教科書"), 1).unwrap();
        let s = f.cache.get_or_scan(&f.ctx(), &root).unwrap();
        let (total, items) = shelf_keep_items(&s);
        assert_eq!((total, items.len()), (2, 0));
    }

    /// 壊れていない設定: shelf_ctx_db の Ctx は core の Ctx::from_db と同じ（解釈は 1 回 = heal の結果を使い回す）
    #[test]
    fn healthy_setting_gives_the_same_ctx() {
        let f = fix("healthy");
        let g = f.db.lock().unwrap();
        g.set_setting(shelf::KEY, r#"{"/a": {"last_used": 3}, "/b": {"last_used": 1, "sort": "name"}, "bad": 1}"#).unwrap();
        drop(g);
        let (ctx, to) = shelf_ctx_db(&f.db, 0, false).unwrap();
        assert_eq!(to, None);
        let want = shelf::Ctx::from_db(&f.db.lock().unwrap()).unwrap();
        assert_eq!((ctx.workspaces, ctx.app_dir, ctx.home), (want.workspaces, want.app_dir, want.home));
    }

    /// 壊れた設定: 退避して空から（値は `.broken-<UTC>` に残る）・その後の開くは通る・wiki の設定には触らない
    #[test]
    fn broken_setting_is_set_aside() {
        let f = fix("broken");
        {
            let g = f.db.lock().unwrap();
            g.set_setting(shelf::KEY, "not json").unwrap();
            g.set_setting(workspaces::KEY, r#"{"/w": {"last_used": 1}}"#).unwrap();
        }
        let (ctx, to) = shelf_ctx_db(&f.db, 0, false).unwrap();
        assert_eq!(to.as_deref(), Some("shelf_workspaces.broken-19700101T000000Z"));
        assert!(ctx.workspaces.is_empty());
        {
            let g = f.db.lock().unwrap();
            assert_eq!(g.setting(to.as_deref().unwrap()).unwrap().as_deref(), Some("not json"));
            assert_eq!(g.setting(shelf::KEY).unwrap(), None);
        }
        assert_eq!(shelf_ctx_db(&f.db, 0, false).unwrap().1, None, "2 度目は退避しない");
        let root = f.open(&f.shelf("A"), 5).unwrap();
        assert_eq!(f.setting()[&root]["last_used"], 5);
        assert_eq!(f.db.lock().unwrap().setting(workspaces::KEY).unwrap().as_deref(), Some(r#"{"/w": {"last_used": 1}}"#));
    }

    /// 本棚の asset scope は wiki の記録を通さない（通すと wiki_root_stale が立ち Note の toast を誤って出す）。
    /// 走査が root の下に何も足さない（表紙の置き場は app_dir）
    #[test]
    fn scope_stays_out_of_wiki_and_root_stays_clean() {
        let src = include_str!("shelf_gui.rs");
        let code: Vec<&str> = src.lines().take_while(|l| !l.starts_with("#[cfg(test)]")).filter(|l| !l.trim_start().starts_with("//")).collect();
        assert!(code.iter().any(|l| l.contains("allow_directory")));
        assert!(!code.iter().any(|l| l.contains("wiki_allow_dir") || l.contains("WikiAllowed")));
        let f = fix("clean");
        let r = f.shelf("A");
        let list = |p: &Path| -> Vec<String> {
            let mut v: Vec<String> = walk(p).into_iter().map(|e| e.to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        let before = list(&r);
        let root = f.open(&r, 1).unwrap();
        shelf_switch_steps(&f.db, &f.cache, &f.ctx(), &root, 2, &|_| Ok(())).unwrap();
        shelf_forget_steps(&f.db, &f.cache, &f.ctx(), &root).unwrap();
        assert_eq!(list(&r), before);
    }

    fn walk(p: &Path) -> Vec<PathBuf> {
        let mut out = vec![p.to_path_buf()];
        if p.is_dir() {
            for e in std::fs::read_dir(p).unwrap().flatten() {
                out.extend(walk(&e.path()));
            }
        }
        out
    }

    /// app_dir が symlink を含んでも thumbs_dir と shelf_thumb の戻り値は canonical（asset scope の綴り）。画面が組む URL に、まだ無い表紙は
    /// 404（= shelf_thumb で作る）を返す。綴りのままだと 403 になり「404 → shelf_thumb」が組めない
    #[test]
    fn covers_are_reported_canonical() {
        let f = fix("canon");
        let r = f.shelf("A");
        let root = f.open(&r, 1).unwrap();
        let link = f.home.join("applink");
        std::os::unix::fs::symlink(f.home.join("app"), &link).unwrap();
        let ctx = shelf::Ctx { app_dir: Some(link.clone()), ..f.ctx() };
        let real = f.home.join("app/shelf-thumbs");
        let v = shelf_tree_steps(&ctx, &f.cache, &root).unwrap();
        assert_eq!(v["thumbs_dir"], json!(real.to_string_lossy()));
        assert_eq!(v["tree"]["totalBooks"], 2);
        let id = shelf::id_for(&r.join("a.pdf"));
        let (_, mtime) = shelf::book_path(&ctx, &f.cache, &root, &id).unwrap();
        std::fs::write(real.join(format!("{id}-{mtime}.png")), b"png").unwrap();
        assert_eq!(shelf_thumb_steps(&ctx, &f.cache, &root, &id, false).unwrap(), real.join(format!("{id}-{mtime}.png")));
        let scope = |p: &Path| p.starts_with(&real);
        let ask = |dir: &Path| {
            let uri = format!("asset://localhost/{}", dir.join("none-1.png").display());
            let req = tauri::http::Request::builder().uri(uri).body(Vec::new()).unwrap();
            crate::wiki_asset::asset_reply("main", &scope, &req).status().as_u16()
        };
        assert_eq!(ask(Path::new(v["thumbs_dir"].as_str().unwrap())), 404);
        assert_eq!(ask(&thumbs::dir(&link)), 403, "綴りのままだと scope の外");
        // in-memory（app_dir 無し）= thumbs_dir は null・表紙は Err
        let none = shelf::Ctx { app_dir: None, ..f.ctx() };
        assert_eq!(shelf_tree_steps(&none, &f.cache, &root).unwrap()["thumbs_dir"], Value::Null);
        assert!(shelf_thumb_steps(&none, &f.cache, &root, &id, false).unwrap_err().contains("in-memory"));
    }

    /// 読み手の読み方（rangeTransport.ts）を本物の asset_reply に当てる: 終わりを書いた 1,024,000 byte の区間は欠けずに 206 で返り
    /// （中身も合う）・終わりの無い区間は 1,024,000 byte で切られる・最後の端数の区間も合う
    #[test]
    fn asset_reply_serves_the_reader_ranges_whole() {
        let f = fix("range");
        let p = f.home.join("big.pdf");
        let size = 3 * 1024 * 1024 + 123;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let scope = |q: &Path| q == p.as_path();
        let ask = |range: &str| {
            let uri = format!("asset://localhost/{}", p.display());
            let req = tauri::http::Request::builder().uri(uri).header("range", range).body(Vec::new()).unwrap();
            crate::wiki_asset::asset_reply("main", &scope, &req)
        };
        const PART: usize = 1000 * 1024; // tree.ts の ASSET_MAX
        let mut b = 0;
        while b < size {
            let e = (b + PART).min(size);
            let r = ask(&format!("bytes={b}-{}", e - 1));
            assert_eq!(r.status().as_u16(), 206);
            assert_eq!(r.headers()["content-range"], format!("bytes {b}-{}/{size}", e - 1).as_str());
            assert_eq!(r.body().as_slice(), &data[b..e], "区間 {b}-{e} が欠けた / 違う");
            b = e;
        }
        let r = ask("bytes=0-");
        assert_eq!((r.status().as_u16(), r.body().len()), (206, PART), "終わりの無い区間の上限が変わった（読み手の 1 区間と結ぶ値）");
    }

    #[test]
    fn thumbs_ready_makes_the_folder() {
        let f = fix("ready");
        let d = shelf_thumbs_ready(&f.home.join("app")).unwrap();
        assert!(d.is_dir() && d.ends_with("shelf-thumbs"));
        assert_eq!(shelf_thumbs_ready(&f.home.join("app")).unwrap(), d);
    }

    /// 実フォルダでの手動試験: 実フォルダと scratch DB で 開く → 木 → 表紙 → 2 回目 → 外す を通す（`OPENREF_SHELF_DB` = scratch の DB・`OPENREF_SHELF_ROOT` = 本棚のフォルダ・
    /// `OPENREF_SHELF_THUMBS` = 表紙を作る冊数）。利用中の DB を指さない: pdf_write_mode は見ないが DB の名前で止める
    #[test]
    #[ignore]
    fn real_folder() {
        let db_path = PathBuf::from(std::env::var("OPENREF_SHELF_DB").expect("OPENREF_SHELF_DB"));
        assert!(db_path.to_string_lossy().contains("scratch"), "scratch の DB だけ");
        let root = PathBuf::from(std::env::var("OPENREF_SHELF_ROOT").expect("OPENREF_SHELF_ROOT"));
        let n: usize = std::env::var("OPENREF_SHELF_THUMBS").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
        let db = Mutex::new(Db::open(&db_path).unwrap());
        let cache = shelf::Cache::default();
        let (ctx, _) = shelf_ctx_db(&db, wiki_now(), false).unwrap();
        let t0 = std::time::Instant::now();
        let key = shelf_open_steps(&db, &cache, &ctx, &root, wiki_now(), &|_| Ok(())).unwrap();
        println!("open: {:?} root={key}", t0.elapsed());
        let (ctx, _) = shelf_ctx_db(&db, wiki_now(), false).unwrap();
        let s = cache.get_or_scan(&ctx, &key).unwrap();
        println!("books={} unreadable={} used_find={} table={}", s.tree.total_books, s.unreadable, s.used_find, s.books.len());
        let dir = thumbs::dir(&ctx.app_dir.clone().unwrap());
        let ids: Vec<String> = s.books.keys().take(n).cloned().collect();
        let t1 = std::time::Instant::now();
        let mut made = 0;
        for id in &ids {
            let (p, m) = shelf::book_path(&ctx, &cache, &key, id).unwrap();
            if thumbs::ensure_thumb(&dir, &p, id, m).is_ok() {
                made += 1;
            }
        }
        println!("thumbs 1st: {made}/{} in {:?}", ids.len(), t1.elapsed());
        let t2 = std::time::Instant::now();
        for id in &ids {
            let (p, m) = shelf::book_path(&ctx, &cache, &key, id).unwrap();
            thumbs::ensure_thumb(&dir, &p, id, m).unwrap();
        }
        println!("thumbs 2nd: {:?}", t2.elapsed());
        println!("files in shelf-thumbs: {}", std::fs::read_dir(&dir).unwrap().count());
    }

    /// 失敗の文の root → フォルダ名（境界の 13 通り = 画面の tree.ts hideRootParents と同じ規則）。理由の文（`/` を含む物も）は欠けない
    #[test]
    fn hide_roots_keeps_name_and_reason() {
        let h = |msg: &str, roots: &[&str]| hide_roots(msg.to_string(), &roots.iter().map(|r| r.to_string()).collect::<Vec<_>>());
        let cloud = "iCloud Drive / CloudStorage の最上位です。その中のフォルダを選んでください";
        for (msg, roots, want) in [
            // 1. 普通のフォルダ
            ("本棚のフォルダに /Users/me/本棚 は使えません（見つかりません）", &["/Users/me/本棚"][..], "本棚のフォルダに 本棚 は使えません（見つかりません）".to_string()),
            // 2. 末尾の /
            ("履歴に無い本棚です: /Users/me/books/（root には shelf_status の root をそのまま渡す）", &["/Users/me/books/"], "履歴に無い本棚です: books（root には shelf_status の root をそのまま渡す）".into()),
            // 3. 日本語と空白
            ("本棚のフォルダに /Users/me/My Books 教科書 は使えません（見つかりません）", &["/Users/me/My Books 教科書"], "本棚のフォルダに My Books 教科書 は使えません（見つかりません）".into()),
            // 4. / に似た字（全角の ／・除算の ∕）は区切りにしない
            ("x /Users/me/A／B∕C y", &["/Users/me/A／B∕C"], "x A／B∕C y".into()),
            // 5. 2 回出る
            ("/Users/me/b と /Users/me/b", &["/Users/me/b"], "b と b".into()),
            // 6. 文に root が無い = そのまま
            ("本棚 b を読めません: Permission denied", &["/Users/me/b"], "本棚 b を読めません: Permission denied".into()),
            // 7. 空の root = そのまま
            ("本棚のフォルダに /x は使えません（見つかりません）", &[""], "本棚のフォルダに /x は使えません（見つかりません）".into()),
            // 8. root が / そのもの = 隠す親が無い（理由の文の / を壊さない）
            (&*format!("本棚のフォルダに / は使えません（{cloud}）"), &["/"], format!("本棚のフォルダに / は使えません（{cloud}）")),
            // 9. 理由の文の / は残る
            (&*format!("本棚のフォルダに /Users/me/Library/CloudStorage は使えません（{cloud}）"), &["/Users/me/Library/CloudStorage"], format!("本棚のフォルダに CloudStorage は使えません（{cloud}）")),
            // 10. Drive のパス = アカウント名（メールアドレス）が消える
            ("本棚のフォルダに /Users/me/Library/CloudStorage/GoogleDrive-user@example.com/マイドライブ/本 は使えません（見つかりません）",
             &["/Users/me/Library/CloudStorage/GoogleDrive-user@example.com/マイドライブ/本"], "本棚のフォルダに 本 は使えません（見つかりません）".into()),
            // 11. 2 つの綴り（渡した物と canonical）がどちらも出る
            ("/Users/me/link → /Users/me/real/books", &["/Users/me/link", "/Users/me/real/books"], "link → books".into()),
            // 12. 一方の綴りが他方の接頭辞 = 長い方から畳む = 長い方もその名前まで（短い方から畳むと「b/c」になる）
            ("/Users/me/b/c と /Users/me/b", &["/Users/me/b", "/Users/me/b/c"], "c と b".into()),
            // 13. root が別のパスの接頭辞（/books と /books2）= 親は残らない
            ("/Users/me/books2/x.pdf", &["/Users/me/books"], "books2/x.pdf".into()),
            // 14. パスの途中から始まる一致は置き換えない（canonical を取れない `/var/x/vault` が文の `/private/var/x/vault` の中に
            // ある = 崩して `/privatevault` にしない。canonical の綴りが渡れば畳む = 15）
            ("ワークスペースに /private/var/x/vault は使えません", &["/var/x/vault"], "ワークスペースに /private/var/x/vault は使えません".into()),
            ("ワークスペースに /private/var/x/vault は使えません", &["/var/x/vault", "/private/var/x/vault"], "ワークスペースに vault は使えません".into()),
        ] {
            assert_eq!(h(msg, roots), want, "{msg:?} / {roots:?}");
            assert_eq!(h(&want, roots), want, "二重に畳むと変わる: {want:?}");
            assert!(!h(msg, roots).contains("/Users/me/") || roots.iter().all(|r| r.is_empty()), "親が残る: {msg:?}");
            assert!(!h(msg, roots).contains("/privatevault"), "崩れる: {msg:?}");
        }
    }

    /// 本棚の道の失敗（開く・切替・外す・木・表紙・Finder の先）の文に、本棚のフォルダの親のパスが出ない。フォルダ名と理由は残る
    #[test]
    fn failures_hide_root_parents() {
        let f = fix("x21");
        let base = f.base.to_string_lossy().into_owned();
        let ok = |e: &str, name: &str, why: &str| {
            assert!(!e.contains(&base), "親のパスが残る: {e}");
            assert!(e.contains(name) && e.contains(why), "名前 {name} / 理由 {why} が欠ける: {e}");
        };
        let ctx = f.ctx();
        let allow_ok = |_: &Path| Ok(());
        // 開く: 見つからない・隠し・iCloud / CloudStorage の最上位（理由に / を含む）
        let e = shelf_open_steps(&f.db, &f.cache, &ctx, &f.home.join("無い 本棚"), 1, &allow_ok).unwrap_err();
        ok(&e, "本棚のフォルダに 無い 本棚 は使えません", "見つかりません");
        std::fs::create_dir_all(f.home.join(".秘密/x")).unwrap();
        let e = shelf_open_steps(&f.db, &f.cache, &ctx, &f.home.join(".秘密/x"), 1, &allow_ok).unwrap_err();
        ok(&e, "本棚のフォルダに x は使えません", "隠しフォルダ");
        std::fs::create_dir_all(f.home.join("Library/CloudStorage")).unwrap();
        let e = shelf_open_steps(&f.db, &f.cache, &ctx, &f.home.join("Library/CloudStorage"), 1, &allow_ok).unwrap_err();
        ok(&e, "本棚のフォルダに CloudStorage は使えません", "iCloud Drive / CloudStorage の最上位です");
        // 開く: symlink 越し = canonical の綴りが文に出る（asset scope の失敗）も畳む
        let real = f.shelf("実体");
        std::os::unix::fs::symlink(&real, f.home.join("近道")).unwrap();
        let e = shelf_open_steps(&f.db, &f.cache, &ctx, &f.home.join("近道"), 1, &|d| Err(format!("{} を配信できません", d.display()))).unwrap_err();
        ok(&e, "実体 を配信できません", "配信できません");
        // 切替・外す・木・表紙・Finder の先: 履歴に無い / 無くなった本棚
        let root = f.open(&real, 2).unwrap();
        let ctx = f.ctx();
        let id = shelf::id_for(&Path::new(&root).join("a.pdf"));
        // エージェント向けの手がかり（shelf_status の root をそのまま渡す）は画面の文に出さない = 文はここで終わる
        let e = shelf_switch_steps(&f.db, &f.cache, &ctx, &format!("{root}/"), 3, &allow_ok).unwrap_err();
        assert_eq!(e, "履歴に無い本棚です: 実体");
        let e = shelf_forget_steps(&f.db, &f.cache, &ctx, &format!("{root}/")).unwrap_err();
        assert_eq!(e, "履歴に無い本棚です: 実体");
        // 表示の設定（main.rs の command shelf_set_opts = core set_opts → shelf_err）も手がかりを外す・core の文（MCP）は持つ
        // 表示の設定の失敗の root も名前まで（切替 / 外すと同じ・command shelf_set_opts の shelf_hide_arg_root）
        let args = json!({"root": format!("{base}/消えた 本棚"), "collapse_single": true});
        let core = shelf::commands::set_opts(&f.db.lock().unwrap(), &args).unwrap_err();
        assert!(core.to_string().ends_with(&format!("（{}）", shelf::ROOT_HINT)) && core.to_string().contains(&base), "{core}");
        assert_eq!(crate::shelf_hide_arg_root(shelf_err(core), &args), "履歴に無い本棚です: 消えた 本棚");
        std::fs::remove_dir_all(&real).unwrap();
        let e = shelf_switch_steps(&f.db, &f.cache, &ctx, &root, 3, &allow_ok).unwrap_err();
        ok(&e, "本棚のフォルダに 実体 は使えません", "見つかりません");
        f.cache.forget(&root);
        let e = shelf_tree_steps(&ctx, &f.cache, &root).unwrap_err();
        ok(&e, "本棚のフォルダに 実体 は使えません", "見つかりません");
        let e = shelf_thumb_steps(&ctx, &f.cache, &root, &id, false).unwrap_err();
        ok(&e, "本棚のフォルダに 実体 は使えません", "見つかりません");
        for id in [None, Some(id.as_str())] {
            let e = shelf_reveal_steps(&ctx, &f.cache, &root, id).unwrap_err();
            ok(&e, "本棚のフォルダに 実体 は使えません", "見つかりません");
        }
    }

    /// 実フォルダでの手動試験: real_folder の本棚を履歴から外す（表紙も消える）
    #[test]
    #[ignore]
    fn real_forget() {
        let db_path = PathBuf::from(std::env::var("OPENREF_SHELF_DB").expect("OPENREF_SHELF_DB"));
        assert!(db_path.to_string_lossy().contains("scratch"), "scratch の DB だけ");
        let root = std::env::var("OPENREF_SHELF_ROOT").expect("OPENREF_SHELF_ROOT");
        let db = Mutex::new(Db::open(&db_path).unwrap());
        let cache = shelf::Cache::default();
        let (ctx, _) = shelf_ctx_db(&db, wiki_now(), false).unwrap();
        let dir = thumbs::dir(&ctx.app_dir.clone().unwrap());
        let before = std::fs::read_dir(&dir).unwrap().count();
        let r = shelf_forget_steps(&db, &cache, &ctx, &root).unwrap();
        let after = std::fs::read_dir(&dir).unwrap().count();
        println!("forget: {r:?} files {before} -> {after}");
    }
}
