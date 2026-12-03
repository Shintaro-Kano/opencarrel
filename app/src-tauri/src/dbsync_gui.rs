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

/// 同期を始める（前に DB の写し = core）。始めたらすぐ 1 回回す
pub(crate) fn enable(db: &Mutex<Db>) -> Result<Enabled, String> {
    let r = {
        let (d, rs) = own(db)?;
        dbsync::enable(&d).map_err(|e| hide(e.to_string(), &rs))?
    };
    wake();
    let backup = r.backup.map(|b| b.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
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

/// この Mac の蔵書を置き場の蔵書に置き換えて同期を始める（写し → 外す → 入 = core）。続けて自分の接続で 1 回回して取り込む
/// （周期の糸を待たない = 一覧が空のまま待たせない。取り込みは他の接続のコミットとして画面の再読み込みに乗る）
pub(crate) fn enable_replace(db: &Mutex<Db>) -> Result<Replaced, String> {
    let (d, rs) = own(db)?;
    let r = dbsync::enable_replace(&d).map_err(|e| hide(e.to_string(), &rs))?;
    let backup = r.backup.file_name().map(|n| n.to_string_lossy().into_owned());
    if let Some(why) = r.stopped {
        return Ok(Replaced { backup, removed: r.removed, run: None, stopped: Some(hide(why, &rs)) });
    }
    let mut run = cycle::cycle(&d, &mut Ticker::default());
    if run.outcome == "error" {
        log(&run);
    }
    run.reason = run.reason.map(|m| hide(m, &rs));
    run.log = None;
    // 別のプロセスが同期中だった回は周期の糸が拾う
    wake();
    Ok(Replaced { backup, removed: r.removed, run: Some(run), stopped: None })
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
