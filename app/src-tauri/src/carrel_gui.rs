//! 置き場 `OpenCarrel/`（core `carrel_root`）の GUI の包み。Tauri の command 自体は main.rs（parity の検査が main.rs を読む）。
//! 画面に出す文のパスはフォルダ名まで（アカウント名を含む親を出さない = `hide_paths`・表示は core の `display_path`）。置き場を変える口は GUI だけ

use openref_core::carrel_root::{self, Candidate, MarkState, Status};
use openref_core::Db;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| "HOME が分かりません".to_string())
}

fn core_lock(m: &Mutex<Db>) -> openref_core::Result<std::sync::MutexGuard<'_, Db>> {
    m.lock().map_err(|e| openref_core::CoreError::BadInput(format!("DB lock failed: {e}")))
}

/// 設定 › Library › 置き場 と初回の案内が読む様子（root のフルパスは渡さない = 画面は display だけ）
pub(crate) fn status(db: &Mutex<Db>) -> Result<Status, String> {
    let mut s = carrel_root::status(|| core_lock(db), &home()?).map_err(|e| e.to_string())?;
    s.root = None;
    Ok(s)
}

/// 候補（既定の ~/OpenCarrel と見つけたクラウドの同期フォルダの中）
pub(crate) fn candidates() -> Result<Vec<Candidate>, String> {
    Ok(carrel_root::candidates(&home()?))
}

/// 選んだ結果（画面用）
#[derive(serde::Serialize)]
pub(crate) struct Chosen {
    pub display: String,
    /// "mine" / "other_mac" / "broken"（"other_mac" と "broken" は画面が警告を出す）
    pub mark: &'static str,
}

/// 置き場を選ぶ（検査・作る・印・保存は core）。失敗の文からはパスを畳む（フルパスは stderr）
pub(crate) fn choose(db: &Mutex<Db>, picked: &Path) -> Result<Chosen, String> {
    let home = home()?;
    match carrel_root::choose(|| core_lock(db), picked, &home) {
        Ok(c) => {
            if let MarkState::Broken(why) = &c.mark {
                eprintln!("openref-app: 置き場の印が読めません（{}）: {why}", c.root.display());
            }
            Ok(Chosen { display: carrel_root::display_path(&c.root, &home), mark: c.mark.code() })
        }
        Err(e) => {
            let msg = e.to_string();
            eprintln!("openref-app: 置き場を選べません: {msg}");
            let resolved = carrel_root::resolve_pick(picked, &home);
            Err(crate::hide_paths(msg, &[&resolved, picked]))
        }
    }
}

/// 初回の案内の「後で」= 今の managed のまま（pdf_write_mode を managed と書く = 次から案内を出さない）。既に値があれば触らない
pub(crate) fn later(db: &Mutex<Db>) -> Result<(), String> {
    let db = db.lock().map_err(|e| e.to_string())?;
    if db.setting("pdf_write_mode").map_err(|e| e.to_string())?.is_none() {
        db.set_setting("pdf_write_mode", "managed").map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// メニューの PDF の保存先 › ローカル (Mac 内) の判断
#[derive(Debug, PartialEq)]
pub(crate) enum Local {
    /// 置き場がある = 置き場の窓を開くだけ（設定は書かない = 黙って外さない）
    OpenCarrel,
    /// 置き場が無い = managed に切り替えた
    SwitchedToManaged,
}

/// ローカル (Mac 内) を押したとき: 置き場があれば何も書かずに `OpenCarrel`・無ければ pdf_write_mode = managed にして `SwitchedToManaged`
pub(crate) fn local(db: &Mutex<Db>) -> openref_core::Result<Local> {
    let db = core_lock(db)?;
    if carrel_root::root(&db)?.is_some() {
        return Ok(Local::OpenCarrel);
    }
    openref_core::mount::disable_drive_mode(&db)?;
    Ok(Local::SwitchedToManaged)
}

/// 置き場の窓の「置き場の設定を外す」: 置き場の設定を消し、これからの PDF は置き場を選ぶ前の保存先へ戻す（置き場を選んでいる間も
/// pdf_write_mode は元の値のまま = drive だった利用者は drive・managed は managed）。pdf_write_mode が未設定のときだけ managed を
/// 書く（初回の案内を出し直さない = `later` と同じ）。既にある PDF と置き場のフォルダには触らない。読む・書くは同じ IMMEDIATE の中。
/// 戻り値 = 外した後の保存先（"managed" / "drive"）
pub(crate) fn clear(db: &Mutex<Db>) -> Result<String, String> {
    let db = db.lock().map_err(|e| e.to_string())?;
    let tx = db.write_tx().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM settings WHERE key = ?1", [carrel_root::KEY_ROOT]).map_err(|e| e.to_string())?;
    // 行が無ければ NULL（= 未設定）
    let mode: Option<String> = tx
        .query_row("SELECT (SELECT value FROM settings WHERE key = 'pdf_write_mode')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mode = match mode {
        Some(m) => m,
        None => {
            tx.execute("INSERT INTO settings (key, value) VALUES ('pdf_write_mode', 'managed')", []).map_err(|e| e.to_string())?;
            "managed".to_string()
        }
    };
    tx.commit().map_err(|e| e.to_string())?;
    Ok(mode)
}

// ── 既にある PDF をまとめる（core consolidate）。ジョブはプロセスに 1 つ（画面を閉じても続く・開き直すと様子を読む） ──

use openref_core::consolidate::{self, Preview, Progress, Report};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// 画面が読むジョブの様子（元の置き場のフルパスは渡さない = display と番号だけ）
#[derive(Debug, Clone, Default, serde::Serialize)]
pub(crate) struct ConsolidateView {
    pub running: bool,
    pub progress: Option<Progress>,
    pub report: Option<Report>,
    pub error: Option<String>,
    /// 終わってから画面がまだ読んでいない（窓を閉じている間に終わった = 開き直したら結果を出す）
    pub unseen: bool,
}

#[derive(Default)]
struct Job {
    view: ConsolidateView,
    /// 元の置き場のフルパス（Finder で開く口 = 番号で引く）
    sources: Vec<PathBuf>,
}

fn job() -> &'static (Mutex<Job>, AtomicBool) {
    static J: OnceLock<(Mutex<Job>, AtomicBool)> = OnceLock::new();
    J.get_or_init(|| (Mutex::new(Job::default()), AtomicBool::new(false)))
}

/// 下見（書かない）。元の置き場のパスは display だけ（path は空）
pub(crate) fn consolidate_preview(db: &Mutex<Db>) -> Result<Preview, String> {
    let home = home()?;
    let app_dir = core_lock(db).map_err(|e| e.to_string())?.app_dir();
    let mut pv = consolidate::preview(|| core_lock(db), &home).map_err(|e| hide_app_dir(e.to_string(), app_dir.as_deref()))?;
    for s in &mut pv.sources {
        s.path = String::new();
    }
    Ok(pv)
}

/// 始める（裏のスレッド）。走っている間は断る
pub(crate) fn consolidate_start(db: Arc<Mutex<Db>>) -> Result<(), String> {
    let home = home()?; // 失敗しうる物は running を立てる前に（立てた後に戻ると「まとめている最中」で固まる）
    let app_dir = core_lock(&db).map_err(|e| e.to_string())?.app_dir();
    let (m, cancel) = job();
    {
        let mut j = m.lock().map_err(|e| e.to_string())?;
        if j.view.running {
            return Err("まとめている最中です".into());
        }
        *j = Job { view: ConsolidateView { running: true, ..Default::default() }, sources: Vec::new() };
    }
    cancel.store(false, Ordering::Relaxed);
    std::thread::spawn(move || {
        let (m, cancel) = job();
        let res = consolidate::run(
            || core_lock(&db),
            &home,
            cancel,
            |p| {
                if let Ok(mut j) = m.lock() {
                    j.view.progress = Some(p.clone());
                }
            },
        );
        let Ok(mut j) = m.lock() else { return };
        j.view.running = false;
        j.view.unseen = true;
        match res {
            Ok(mut r) => {
                j.sources = r.sources.iter().map(|s| PathBuf::from(&s.path)).collect();
                for s in &mut r.sources {
                    s.path = String::new();
                }
                eprintln!(
                    "openref-app: まとめる: {} 件（再利用 {}）・飛ばした {}・止めた {}・写し {:?}",
                    r.consolidated,
                    r.reused,
                    r.skipped.len(),
                    r.cancelled,
                    r.backup_path
                );
                r.backup_path = r.backup_path.map(|b| Path::new(&b).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(b));
                j.view.report = Some(r);
            }
            Err(e) => {
                eprintln!("openref-app: まとめる: {e}");
                j.view.error = Some(hide_app_dir(e.to_string(), app_dir.as_deref()));
            }
        }
    });
    Ok(())
}

/// 様子（終わった後に 1 回読まれたら unseen を下ろす = 返す値には立ったまま）
pub(crate) fn consolidate_status() -> Result<ConsolidateView, String> {
    let mut j = job().0.lock().map_err(|e| e.to_string())?;
    let v = j.view.clone();
    if !j.view.running {
        j.view.unseen = false;
    }
    Ok(v)
}

pub(crate) fn consolidate_cancel() {
    job().1.store(true, Ordering::Relaxed);
}

/// 画面に出す文から app_dir（アカウント名を含みうる絶対パス）を畳む（画面の文のパスはフォルダ名まで）。フルパスは stderr
fn hide_app_dir(msg: String, app_dir: Option<&Path>) -> String {
    match app_dir {
        Some(d) => crate::hide_paths(msg, &[d]),
        None => msg,
    }
}

/// まとめるの控え（壊れて止まったとき画面から確かめる口）: Finder でその場所を開く（控えがあれば選んだ形）
pub(crate) fn consolidate_ledger_path(db: &Mutex<Db>) -> Result<PathBuf, String> {
    let dir = core_lock(db).map_err(|e| e.to_string())?.app_dir().ok_or("in-memory DB には控えがありません")?;
    Ok(dir.join("consolidate-ledger.jsonl"))
}

/// 結果の元の置き場（番号）を Finder で開く
pub(crate) fn consolidate_source(index: usize) -> Result<PathBuf, String> {
    job().0.lock().map_err(|e| e.to_string())?.sources.get(index).cloned().ok_or_else(|| "元の置き場が見つかりません".to_string())
}

#[cfg(test)]
mod tests {
    /// 置き場の設定を外す: opencarrel_root が消え、PDF の保存先は置き場を選ぶ前の値に戻る（drive → drive・managed → managed・
    /// 未設定 → managed を書く = 初回の案内を出し直さない）。戻り値 = 外した後の保存先・置き場のフォルダには触らない
    #[test]
    fn clear_removes_root_and_keeps_previous_mode() {
        for (before, after) in [(Some("drive"), "drive"), (Some("managed"), "managed"), (None, "managed")] {
            let dir = std::env::temp_dir().join(format!("openref-carrel-clear-{}-{}", std::process::id(), openref_core::keys::new_key()));
            let root = dir.join("OpenCarrel");
            openref_core::carrel_root::ensure_layout(&root, "dev").unwrap();
            let db = openref_core::Db::open(&dir.join("app/openref.sqlite")).unwrap();
            if let Some(b) = before {
                db.set_setting("pdf_write_mode", b).unwrap();
            }
            let m = std::sync::Mutex::new(db);
            // 選ぶ（core の本物の入口・home = 試験のフォルダ = 置き場がホームの中）→ 外す
            openref_core::carrel_root::choose(|| super::core_lock(&m), &root, &dir).unwrap();
            assert_eq!(m.lock().unwrap().setting("pdf_write_mode").unwrap().as_deref(), before, "{before:?}: 選んだときに保存先を書き換えた");
            assert_eq!(super::clear(&m).unwrap(), after, "{before:?}: 戻り値");
            let db = m.into_inner().unwrap();
            assert_eq!(openref_core::carrel_root::root(&db).unwrap(), None);
            assert_eq!(db.setting("pdf_write_mode").unwrap().as_deref(), Some(after), "{before:?}: 外した後の保存先が選ぶ前と違う");
            assert!(!openref_core::carrel_root::status(|| Ok::<_, openref_core::CoreError>(&db), &dir).unwrap().first_run, "{before:?}: 初回の案内を出し直す");
            assert!(root.join("Library/library.json").is_file(), "置き場のフォルダに触らない");
            drop(db);
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    /// 実 DB の写しで 1 回: 選ぶ → 外す → 設定の値（OPENREF_CARREL_SCRATCH_DB = 写しの DB・置き場は隣の `<写しのフォルダ>-carrel/OpenCarrel`（データの置き場と重ねない・入れ物 `<写しのフォルダ>-carrel` は先に作る）= 写しは ~/Library（本物のデータ領域と Google Drive）の外だけ）。
    /// 写しの pdf_write_mode が drive でも PDF は書かない（置き場の設定を書いて消すだけ）
    #[test]
    #[ignore]
    fn real_db_clear_keeps_previous_mode() {
        let db_path = std::path::PathBuf::from(std::env::var_os("OPENREF_CARREL_SCRATCH_DB").expect("OPENREF_CARREL_SCRATCH_DB"));
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let dir = db_path.canonicalize().unwrap().parent().unwrap().to_path_buf();
        assert!(!dir.starts_with(home.join("Library").canonicalize().unwrap()), "写しは ~/Library（本物のデータ領域 Application Support/OpenRef・CloudStorage）の外だけ: {}", dir.display());
        let db = openref_core::Db::open(&db_path).unwrap();
        let before = db.setting("pdf_write_mode").unwrap();
        assert!(openref_core::carrel_root::root(&db).unwrap().is_none(), "写しの置き場の設定を先に消すこと（本物の置き場を指さない）");
        let m = std::sync::Mutex::new(db);
        let root = dir.with_file_name(format!("{}-carrel", dir.file_name().unwrap().to_string_lossy())).join("OpenCarrel");
        let c = openref_core::carrel_root::choose(|| super::core_lock(&m), &root, &home).unwrap();
        let during = m.lock().unwrap().setting("pdf_write_mode").unwrap();
        let ret = super::clear(&m).unwrap();
        let db = m.into_inner().unwrap();
        let after = db.setting("pdf_write_mode").unwrap();
        eprintln!("REAL before={before:?} chose={} during={during:?} returned={ret} after={after:?} root_after={:?}", c.root.display(), openref_core::carrel_root::root(&db).unwrap());
        assert_eq!(during, before);
        assert_eq!(after.as_deref(), Some(before.as_deref().unwrap_or("managed")));
        assert_eq!(ret, before.unwrap_or_else(|| "managed".into()));
    }

    /// 画面が呼ぶまとめるの包み: 下見 → 始める → 様子（終わるまで）→ 結果。画面に元の置き場のフルパスを渡さない（番号で Finder の口）
    #[test]
    fn consolidate_job_roundtrip_hides_paths() {
        let dir = std::env::temp_dir().join(format!("openref-carrel-cons-{}-{}", std::process::id(), openref_core::keys::new_key()));
        let root = dir.join("OpenCarrel");
        openref_core::carrel_root::ensure_layout(&root, "dev").unwrap();
        let db = openref_core::Db::open(&dir.join("app/openref.sqlite")).unwrap();
        db.set_setting(openref_core::carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        let src = dir.join("elsewhere/a.pdf");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, b"%PDF gui").unwrap();
        db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{\"title\":\"T\"}')", []).unwrap();
        db.conn
            .execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATT00001', 1, 'linked', ?1)", [src.to_string_lossy()])
            .unwrap();
        let m = std::sync::Arc::new(std::sync::Mutex::new(db));
        let pv = super::consolidate_preview(&m).unwrap();
        assert_eq!(pv.targets, 1);
        assert!(pv.sources.iter().all(|s| s.path.is_empty() && !s.display.is_empty()));
        super::consolidate_start(m.clone()).unwrap();
        let t0 = std::time::Instant::now();
        let v = loop {
            let v = super::consolidate_status().unwrap();
            if !v.running {
                break v;
            }
            assert!(t0.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(v.unseen, "終わった直後の 1 回目は unseen");
        assert!(!super::consolidate_status().unwrap().unseen, "読んだ後は下ろす（開き直しで同じ結果を出し続けない）");
        let r = v.report.expect("結果");
        assert_eq!((r.consolidated, r.skipped.len()), (1, 0));
        assert!(r.sources.iter().all(|s| s.path.is_empty()));
        assert!(r.backup_path.as_deref().is_some_and(|b| !b.contains('/') && b.starts_with("pre-consolidate-")));
        assert_eq!(super::consolidate_source(0).unwrap(), dir.join("elsewhere"));
        let p: String = m.lock().unwrap().conn.query_row("SELECT path FROM attachments", [], |r| r.get(0)).unwrap();
        assert!(p.starts_with(&*root.join("Library/All Papers").to_string_lossy()), "{p}");
        assert!(src.is_file(), "元のファイルを消した");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 壊れた控えの文から app_dir の絶対パスを畳み、控えのファイル名（画面の Finder の口の合図）は残す
    #[test]
    fn ledger_error_hides_app_dir() {
        let d = std::path::Path::new("/Users/someone/Library/Application Support/OpenRef");
        let msg = format!("まとめるの控え（{}/consolidate-ledger.jsonl）が壊れているため始めません", d.display());
        let shown = super::hide_app_dir(msg, Some(d));
        assert!(shown.contains("consolidate-ledger") && !shown.contains("/Users/someone"), "{shown}");
    }

    /// ローカル (Mac 内): 置き場がある → 窓を開くだけで設定を 1 つも書かない / 無い → managed に切り替える（drive だった利用者も）
    #[test]
    fn local_opens_window_when_root_else_switches() {
        let db = openref_core::Db::open_in_memory().unwrap();
        db.set_setting("pdf_write_mode", "drive").unwrap();
        db.set_setting(openref_core::carrel_root::KEY_ROOT, "/x/OpenCarrel").unwrap();
        let m = std::sync::Mutex::new(db);
        let dump = |m: &std::sync::Mutex<openref_core::Db>| -> Vec<(String, String)> {
            let db = m.lock().unwrap();
            let mut st = db.conn.prepare("SELECT key, value FROM settings ORDER BY key").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
        };
        let before = dump(&m);
        assert_eq!(super::local(&m).unwrap(), super::Local::OpenCarrel);
        assert_eq!(dump(&m), before, "置き場があるときに設定を書いた");
        m.lock().unwrap().delete_setting(openref_core::carrel_root::KEY_ROOT).unwrap();
        assert_eq!(super::local(&m).unwrap(), super::Local::SwitchedToManaged);
        assert_eq!(m.lock().unwrap().pdf_write_mode().unwrap(), "managed");
    }
}
