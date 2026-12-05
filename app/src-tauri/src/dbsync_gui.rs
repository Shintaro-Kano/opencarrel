//! 蔵書の同期（core `dbsync`）の GUI の包みと、アプリが開いている間の周期の糸。Tauri の command 自体は main.rs（parity の検査が main.rs を読む）。
//! 同期は自分の接続で回す（画面の接続を取らない = 画面を止めない・取り込みは他の接続のコミットとして data_version の再読み込みに乗る）。
//! 画面に出す文のパスはフォルダ名まで（置き場と app_dir を `hide_paths` で畳む）。置き場が見えない間はエラーの窓も toast も出さない
//! （状態の窓にだけ理由が出る）

use openref_core::dbsync::cycle::{self, CycleReport, Pace, Ticker};
use openref_core::dbsync::{self, Preview, Status};
use openref_core::{carrel_root, Db};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// 開いている間はこの間隔で回す（connectd が置き場に書けない Mac でも止まらない）
pub(crate) const PERIOD: Duration = Duration::from_secs(60);
/// 起動・前面に戻った・同期を始めたで起こされても、前の周期の始まりからこれだけ空ける
pub(crate) const MIN_GAP: Duration = Duration::from_secs(15);

static WAKE: OnceLock<Sender<()>> = OnceLock::new();

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| "HOME が分かりません".to_string())
}

fn lock(db: &Mutex<Db>) -> Result<std::sync::MutexGuard<'_, Db>, String> {
    db.lock().map_err(|e| e.to_string())
}

/// 画面の文から畳むパス（置き場・app_dir）
fn roots(db: &Db) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = db.app_dir().into_iter().collect();
    if let Ok(Some(r)) = carrel_root::root(db) {
        v.push(r);
    }
    v
}

fn hide(msg: String, roots: &[PathBuf]) -> String {
    let refs: Vec<&Path> = roots.iter().map(|p| p.as_path()).collect();
    crate::hide_paths(msg, &refs)
}

fn log(r: &CycleReport) {
    if let Some(l) = &r.log {
        eprintln!("openref-app: {l}");
    }
}

/// 自分の接続（画面の接続の鍵は、パスと置き場を読む間だけ持つ = 置き場の読みや写しの間も画面の他の command を止めない）
fn own(db: &Mutex<Db>) -> Result<(Db, Vec<PathBuf>), String> {
    let (path, rs) = {
        let d = lock(db)?;
        (d.path.clone().ok_or_else(|| "DB のパスが分かりません".to_string())?, roots(&d))
    };
    let own = cycle::open_existing(&path).map_err(|e| hide(e, &rs))?;
    Ok((own, rs))
}

/// 周期の糸を立てる（起動時に 1 回すぐ回る）。DB のパスは画面の接続から読む
pub(crate) fn start(db: &Mutex<Db>) {
    let Some(path) = db.lock().ok().and_then(|d| d.path.clone()) else { return };
    match cycle::spawn(path, Pace { period: PERIOD, min_gap: MIN_GAP }, log) {
        Ok(tx) => {
            let _ = WAKE.set(tx);
        }
        Err(e) => eprintln!("openref-app: 同期の糸を立てられません: {e}"),
    }
}

/// 早めに 1 回回す（前面に戻った・同期を始めた）
pub(crate) fn wake() {
    if let Some(t) = WAKE.get() {
        let _ = t.send(());
    }
}

/// 今この蔵書の編集の口が閉じているか（理由 = 読むだけ / 履歴が畳まれて止まっている）。画面の接続で 1 行読むだけ =
/// 一覧の印と編集の口の守りに使う
pub(crate) fn edit_block(db: &Mutex<Db>) -> Result<Option<dbsync::EditBlock>, String> {
    dbsync::edit_block(&*lock(db)?).map_err(|e| e.to_string())
}

/// 繋ぎ直す前の下見（置き場に入らなくなる変更の数。写しの場所は画面では「アプリのデータのフォルダ」と言う）
#[derive(serde::Serialize)]
pub(crate) struct RejoinView {
    pub unsent: usize,
}

pub(crate) fn rejoin_preview(db: &Mutex<Db>) -> Result<RejoinView, String> {
    let (d, rs) = own(db)?;
    let p = dbsync::rejoin_preview(&d).map_err(|e| hide(e.to_string(), &rs))?;
    Ok(RejoinView { unsent: p.unsent })
}

/// 同期の窓の表示（置き場はフォルダ名から先だけ）
#[derive(serde::Serialize)]
pub(crate) struct View {
    /// 置き場の表示（未設定なら None）
    pub carrel: Option<String>,
    pub status: Status,
}

pub(crate) fn status(db: &Mutex<Db>) -> Result<View, String> {
    let home = home()?;
    let (d, rs) = own(db)?;
    let carrel = carrel_root::root(&d).map_err(|e| e.to_string())?.map(|r| carrel_root::display_path(&r, &home));
    let mut s = dbsync::status(&d).map_err(|e| hide(e.to_string(), &rs))?;
    s.library = None;
    s.stopped = s.stopped.map(|m| hide(m, &rs));
    s.readonly_why = s.readonly_why.map(|m| hide(m, &rs));
    Ok(View { carrel, status: s })
}

/// 始める前の下見（置き場の各 Mac の最新の pack を読む = 秒単位になりうる。呼び手は spawn_blocking の中）
pub(crate) fn preview(db: &Mutex<Db>) -> Result<Preview, String> {
    let (d, rs) = own(db)?;
    dbsync::preview(&d).map_err(|e| hide(e.to_string(), &rs))
}

/// 始めた結果（写しはファイル名だけ）
#[derive(serde::Serialize)]
pub(crate) struct Enabled {
    pub backup: Option<String>,
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 同期を始める（前に DB の写し = core）。`readonly` = 読むだけで繋ぐ（置き場に書かない）。始めたらすぐ 1 回回す
pub(crate) fn enable(db: &Mutex<Db>, readonly: bool) -> Result<Enabled, String> {
    let r = {
        let (d, rs) = own(db)?;
        dbsync::enable_mode(&d, readonly).map_err(|e| hide(e.to_string(), &rs))?
    };
    wake();
    let backup = r.backup.as_deref().map(file_name);
    Ok(Enabled { backup })
}

/// 置き換えて繋いだ結果（写しはファイル名だけ・外した数・最初の取り込みの結果）。`stopped` = 外した後で同期を始められなかった理由
/// （蔵書は空・同期は切・取り込みは回していない = run は None）。外す前の失敗は Err（何も変えていない）
#[derive(serde::Serialize)]
pub(crate) struct Replaced {
    pub backup: Option<String>,
    pub removed: dbsync::Counts,
    pub run: Option<CycleReport>,
    pub stopped: Option<String>,
}

/// この Mac の蔵書を置き場の蔵書に置き換えて同期を始める（写し → 外す → 入 = core）。`readonly` = 読むだけで繋ぐ。
/// 続けて自分の接続で 1 回回して取り込む（周期の糸を待たない = 一覧が空のまま待たせない。取り込みは他の接続のコミットとして
/// 画面の再読み込みに乗る）
pub(crate) fn enable_replace(db: &Mutex<Db>, readonly: bool) -> Result<Replaced, String> {
    let (d, rs) = own(db)?;
    let r = dbsync::enable_replace_mode(&d, readonly).map_err(|e| hide(e.to_string(), &rs))?;
    replaced(&d, r, &rs)
}

/// 別の Mac が履歴を畳んだ置き場に繋ぎ直す（写し → 外す → 同じ繋ぎ方で入 = core）。続けて 1 回回して取り込む
pub(crate) fn rejoin(db: &Mutex<Db>) -> Result<Replaced, String> {
    let (d, rs) = own(db)?;
    let r = dbsync::rejoin(&d).map_err(|e| hide(e.to_string(), &rs))?;
    replaced(&d, r, &rs)
}

fn replaced(d: &Db, r: dbsync::ReplaceReport, rs: &[PathBuf]) -> Result<Replaced, String> {
    let backup = Some(file_name(&r.backup));
    if let Some(why) = r.stopped {
        return Ok(Replaced { backup, removed: r.removed, run: None, stopped: Some(hide(why, rs)) });
    }
    let mut run = cycle::cycle(d, &mut Ticker::default());
    if run.outcome == "error" {
        log(&run);
    }
    run.reason = run.reason.map(|m| hide(m, rs));
    run.log = None;
    // 別のプロセスが同期中だった回は周期の糸が拾う
    wake();
    Ok(Replaced { backup, removed: r.removed, run: Some(run), stopped: None })
}

/// 繋ぎ方を変える（`true` = 読むだけ）。読み書きに戻したらすぐ 1 回回す（溜まった変更を出す）
pub(crate) fn set_readonly(db: &Mutex<Db>, readonly: bool) -> Result<(), String> {
    {
        let (d, rs) = own(db)?;
        dbsync::set_readonly(&d, readonly).map_err(|e| hide(e.to_string(), &rs))?;
    }
    wake();
    Ok(())
}

/// 履歴を畳んだ結果（写しはファイル名だけ）
#[derive(serde::Serialize)]
pub(crate) struct Compacted {
    pub backup: Option<String>,
    pub purged_items: usize,
    pub purged_collections: usize,
    pub removed: usize,
    pub leftovers: Vec<String>,
}

/// 共有用に履歴を畳む（写し → ゴミ箱を空にする → 揃える → 今の姿だけの pack 1 本 = core）
/// 畳むの失敗が「置き場が書き込みを拒んだ」ときの印（画面がこの後ろの理由を訳した文に差し込む。api.ts と同じ字）
pub(crate) const COMPACT_WRITE_REFUSED: &str = "write-refused:";

pub(crate) fn compact(db: &Mutex<Db>, empty_trash: bool) -> Result<Compacted, String> {
    let (d, rs) = own(db)?;
    let r = dbsync::compact(&d, &dbsync::CompactOptions { empty_trash }).map_err(|e| match dbsync::write_refused_reason(&e) {
        // 置き場が書き込みを拒んだ = 画面が訳した文に理由（OS の文）を差し込む
        Some(why) => format!("{COMPACT_WRITE_REFUSED}{}", hide(why.to_string(), &rs)),
        None => hide(e.to_string(), &rs),
    })?;
    Ok(Compacted {
        backup: r.backup.as_deref().map(file_name),
        purged_items: r.purged_items,
        purged_collections: r.purged_collections,
        removed: r.removed,
        leftovers: r.leftovers,
    })
}

/// この Mac の表示名を付ける（None・空 = 既定）。戻り値 = 今の表示名。置き場には次の回に書く
pub(crate) fn set_name(db: &Mutex<Db>, name: Option<String>) -> Result<String, String> {
    let n = {
        let (d, rs) = own(db)?;
        dbsync::set_device_name(&d, name.as_deref()).map_err(|e| hide(e.to_string(), &rs))?
    };
    wake();
    Ok(n)
}

/// 同期をやめる（置き場のファイルと控えは残す = core）
pub(crate) fn disable(db: &Mutex<Db>) -> Result<(), String> {
    let (d, rs) = own(db)?;
    dbsync::disable(&d).map_err(|e| hide(e.to_string(), &rs))
}

/// 今すぐ 1 回回す（自分の接続で。周期の糸が回している最中なら waiting = 別のプロセスが同期中）
pub(crate) fn run_now(db: &Mutex<Db>) -> Result<CycleReport, String> {
    let (own, rs) = own(db)?;
    let mut r = cycle::cycle(&own, &mut Ticker::default());
    if r.outcome == "error" {
        log(&r);
    }
    r.reason = r.reason.map(|m| hide(m, &rs));
    r.log = None;
    Ok(r)
}

/// 重複の候補（同じ DOI / PMID の文献の組・ゴミ箱の中は除く）
pub(crate) fn duplicates(db: &Mutex<Db>) -> Result<Vec<dbsync::DupGroup>, String> {
    let (d, rs) = own(db)?;
    dbsync::duplicates(&d).map_err(|e| hide(e.to_string(), &rs))
}

/// 上書きされた変更（揃った行は core が片付ける）
pub(crate) fn conflicts(db: &Mutex<Db>) -> Result<Vec<dbsync::ConflictRow>, String> {
    let (d, rs) = own(db)?;
    dbsync::conflicts(&d).map_err(|e| hide(e.to_string(), &rs))
}

/// この値に戻す（既存の書き込み口 = 普通の編集。戻したらすぐ 1 回回す = 相手に早く届く）
pub(crate) fn restore_conflict(db: &Mutex<Db>, id: i64) -> Result<(), String> {
    {
        let (d, rs) = own(db)?;
        dbsync::restore_conflict(&d, id).map_err(|e| hide(e.to_string(), &rs))?;
    }
    wake();
    Ok(())
}

/// 片付ける（ids = None は全部）
pub(crate) fn dismiss_conflicts(db: &Mutex<Db>, ids: Option<Vec<i64>>) -> Result<usize, String> {
    let (d, rs) = own(db)?;
    dbsync::dismiss_conflicts(&d, ids.as_deref()).map_err(|e| hide(e.to_string(), &rs))
}

/// 止まった物（見るだけ）。理由の文のパスは畳む
pub(crate) fn stopped(db: &Mutex<Db>) -> Result<dbsync::Stopped, String> {
    let (d, rs) = own(db)?;
    let mut s = dbsync::stopped(&d).map_err(|e| hide(e.to_string(), &rs))?;
    for o in s.quarantined.iter_mut().chain(s.stuck.iter_mut()) {
        o.reason = hide(std::mem::take(&mut o.reason), &rs);
    }
    for g in s.skipped.iter_mut() {
        g.reason = hide(std::mem::take(&mut g.reason), &rs);
        for r in g.rows.iter_mut() {
            r.reason = hide(std::mem::take(&mut r.reason), &rs);
        }
    }
    Ok(s)
}
