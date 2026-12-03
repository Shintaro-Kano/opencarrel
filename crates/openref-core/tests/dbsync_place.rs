//! 置き場へ出すときの鍵: 置き場が遅くても同期の回は DB の書きの鍵を持たない（他の接続の普通の編集が待たされない）・
//! 回の最後の書きの後、置き場へ出す前（log・devices・pack・ID の採り直し）に同期をやめると、置き場へ何も出さない

mod dbsync_common;
use dbsync_common::*;
use openref_core::{dbsync, edit, Db};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// 置き場への書き 1 回を遅らせる時間（DB の busy_timeout = 5 秒より長い）
const SLOW: Duration = Duration::from_secs(6);

fn db_path(m: &Mac) -> PathBuf {
    m.app.join("openref.sqlite")
}

/// tmp に書きかけが残っていない
fn no_parts(m: &Mac) -> bool {
    let mut left = Vec::new();
    for e in walkdir(&m.sd().join("tmp")) {
        if e.to_string_lossy().ends_with(".part") {
            left.push(e);
        }
    }
    left.is_empty()
}

fn walkdir(d: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(d) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                out.extend(walkdir(&e.path()));
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

fn state(m: &Mac, col: &str) -> i64 {
    m.count(&format!("SELECT {col} FROM sync_state WHERE id = 1"))
}

/// 置き場への書きが遅い（1 回 6 秒）間も、別の接続の普通の編集が busy_timeout に掛からず通る
#[test]
fn a_slow_place_does_not_block_other_writers() {
    let b0 = base("place-slow");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    // 普通の置き場で同じ形の回（log 1 本・devices/）
    let key = a.new_item("ローカルの変更");
    let normal = a.run();
    assert_eq!(normal.published.len(), 1, "{normal:?}");
    edit::set_starred(&a.db, &key, true).unwrap();
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let tx = Mutex::new(tx);
    let _hook = dbsync::testing::on_stage(&a.sd(), move |dest| {
        let _ = tx.lock().unwrap().send(dest.to_path_buf());
        std::thread::sleep(SLOW);
    });
    let path = db_path(&a);
    let runner = std::thread::spawn(move || dbsync::run(&Db::open(&path).unwrap()).unwrap());
    let mut slowed = Vec::new();
    let mut flip = false;
    // 遅い書きのそれぞれの最中に、普通の編集（write_tx）を 1 回ずつ
    let t_all = Instant::now();
    while !runner.is_finished() {
        assert!(t_all.elapsed() < Duration::from_secs(120), "回が終わらない");
        let Ok(dest) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
        std::thread::sleep(Duration::from_millis(200));
        let t0 = Instant::now();
        let r = edit::set_starred(&a.db, &key, flip);
        let took = t0.elapsed();
        assert!(r.is_ok(), "置き場への書きの最中に普通の編集が失敗した（{}）: {:?}", dest.display(), r.err());
        assert!(took < Duration::from_secs(2), "置き場への書きの最中に普通の編集が {took:?} 待たされた（{}）", dest.display());
        flip = !flip;
        slowed.push(dest);
    }
    let rep = runner.join().unwrap();
    assert_eq!(rep.state, "ok", "{rep:?}");
    assert_eq!(rep.published.len(), 1, "前提: log を 1 本出す回: {rep:?}");
    assert!(slowed.iter().any(|p| p.starts_with(a.sd().join("log"))), "前提: log の書きを遅らせていない: {slowed:?}");
    assert!(slowed.iter().any(|p| p.starts_with(a.sd().join("devices"))), "前提: devices の書きを遅らせていない: {slowed:?}");
    assert!(rep.max_lock_ms < 1000, "遅い置き場の回が書きの鍵を {} ms 持った", rep.max_lock_ms);
    eprintln!("書きの鍵を持った最長: 普通の置き場 {} ms・遅い置き場（1 回 {SLOW:?}）{} ms", normal.max_lock_ms, rep.max_lock_ms);
    let _ = std::fs::remove_dir_all(&b0);
}

/// `prefix` の下へ置くファイルを書き始めたら、別の接続で同期をやめる（1 回だけ）
fn disable_on_stage(m: &Mac, prefix: &Path) -> dbsync::testing::StageHookGuard {
    let other = Mutex::new(Some(Db::open(&db_path(m)).unwrap()));
    dbsync::testing::on_stage(prefix, move |_| {
        if let Some(db) = other.lock().unwrap().take() {
            dbsync::disable(&db).expect("書いている最中に同期をやめられない（DB の書きの鍵を持ったまま置き場に書いている）");
        }
    })
}

/// 回の最後の書きの後、log を置く前にやめる → log を出さない（出す行は DB に残る = 入にし直すと同じ番号で出る）
#[test]
fn disable_before_the_log_is_placed_publishes_nothing() {
    let b0 = base("place-halt-log");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    a.new_item("ローカルの変更");
    let before = sync_files(&a);
    let next = state(&a, "next_seq");
    let hook = disable_on_stage(&a, &a.sd().join("log"));
    let rep = dbsync::run(&a.db).unwrap();
    drop(hook);
    assert_eq!(rep.state, "off", "{rep:?}");
    assert_eq!(sync_files(&a), before, "同期をやめた後に置き場のファイルが増えた");
    assert!(no_parts(&a), "書きかけが残った");
    assert!(a.count("SELECT COUNT(*) FROM sync_out WHERE seq > 0") > 0, "出す行を捨てた");
    // 入にし直すと同じ番号で出る
    a.enable();
    let rep = a.run();
    assert!(rep.published.contains(&next), "入にし直した回が同じ番号で出さない: {rep:?}");
    let _ = std::fs::remove_dir_all(&b0);
}

/// log を出した後、devices/ を置く前にやめる → devices/ を書き換えない
#[test]
fn disable_before_the_device_record_is_placed_keeps_it() {
    let b0 = base("place-halt-dev");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    a.new_item("ローカルの変更");
    let dev = a.sd().join("devices").join(format!("{}.json", a.sync_id()));
    let old = std::fs::read(&dev).unwrap();
    let hook = disable_on_stage(&a, &a.sd().join("devices"));
    let rep = dbsync::run(&a.db).unwrap();
    drop(hook);
    assert_eq!(rep.state, "off", "{rep:?}");
    assert_eq!(std::fs::read(&dev).unwrap(), old, "同期をやめた後に devices/ を書き換えた");
    assert!(no_parts(&a), "書きかけが残った");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 自分の log が溜まって出す pack を置く前にやめる → pack も devices/ も出さない
#[test]
fn disable_before_a_periodic_pack_is_placed_publishes_nothing() {
    let b0 = base("place-halt-pack");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    let mut i = 0;
    // 次の回で pack を出す所まで log を積む
    while state(&a, "published_seq") + 1 - state(&a, "pack_seq") < 32 {
        a.new_item(&format!("変更 {i}"));
        a.run();
        i += 1;
        assert!(i < 100, "pack を出す所まで進まない");
    }
    a.new_item("最後の変更");
    let packs_before: Vec<String> = sync_files(&a).into_iter().filter(|f| f.starts_with("pack/")).collect();
    let dev = a.sd().join("devices").join(format!("{}.json", a.sync_id()));
    let dev_before = std::fs::read(&dev).unwrap();
    let hook = disable_on_stage(&a, &a.sd().join("pack"));
    let rep = dbsync::run(&a.db).unwrap();
    drop(hook);
    assert_eq!(rep.state, "off", "{rep:?}");
    let packs_after: Vec<String> = sync_files(&a).into_iter().filter(|f| f.starts_with("pack/")).collect();
    assert_eq!(packs_after, packs_before, "同期をやめた後に pack を出した");
    assert_eq!(std::fs::read(&dev).unwrap(), dev_before, "同期をやめた後に devices/ を書き換えた");
    assert!(no_parts(&a), "書きかけが残った");
    let _ = std::fs::remove_dir_all(&b0);
}

/// ID を採り直した後、退いた ID の記録・新しい ID の pack（出し残しの pack と同じ道）を置く前にやめる → どちらも出さない
#[test]
fn disable_during_rekey_publishes_nothing() {
    for target in ["devices", "pack"] {
        let b0 = base("place-halt-rekey");
        let mut a = Mac::new(&b0, "A");
        a.enable();
        a.run();
        a.new_item("ローカルの変更");
        a.run();
        let old = a.sync_id();
        // DB の外の印を別の物にする = DB が写されたと見て ID を採り直す
        std::fs::write(a.app.join("dbsync-id-openref.sqlite.json"), r#"{"sync_id":"x","incarnation":"y"}"#).unwrap();
        let old_dev = a.sd().join("devices").join(format!("{old}.json"));
        let old_body = std::fs::read(&old_dev).unwrap();
        let before = sync_files(&a);
        let hook = disable_on_stage(&a, &a.sd().join(target));
        let rep = dbsync::run(&a.db).unwrap();
        drop(hook);
        assert_eq!(rep.state, "off", "{target}: {rep:?}");
        assert_ne!(a.sync_id(), old, "{target}: 前提: ID を採り直していない");
        if target == "devices" {
            assert_eq!(std::fs::read(&old_dev).unwrap(), old_body, "同期をやめた後に退いた ID の記録を書き換えた");
        }
        assert_eq!(sync_files(&a), before, "{target}: 同期をやめた後に置き場のファイルが増えた");
        assert!(no_parts(&a), "{target}: 書きかけが残った");
        let _ = std::fs::remove_dir_all(&b0);
    }
}

/// 同期をやめる操作は、置き場へ置いている最中（手元の鍵 `dbsync-place-<DB>.lock` を持つ間）は、置き終わるまで戻らない
#[test]
fn disable_waits_for_a_placement_in_progress() {
    let b0 = base("place-barrier");
    let a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(a.app.join("dbsync-place-openref.sqlite.lock")).unwrap();
    f.lock().unwrap();
    let path = db_path(&a);
    let t0 = Instant::now();
    let h = std::thread::spawn(move || dbsync::disable(&Db::open(&path).unwrap()).map(|_| Instant::now()));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!h.is_finished(), "置いている最中に同期をやめる操作が戻った");
    // 切は先に COMMIT 済み（置く側はこの後の確かめで切を見る）
    assert_eq!(a.count("SELECT enabled FROM sync_gate"), 0, "置き終わるのを待つ前に切にしていない");
    let released = Instant::now();
    f.unlock().unwrap();
    let done = h.join().unwrap().unwrap();
    assert!(done >= released && done - t0 >= Duration::from_millis(500));
    let _ = std::fs::remove_dir_all(&b0);
}

fn place_lock(m: &Mac) -> std::fs::File {
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(m.app.join("dbsync-place-openref.sqlite.lock")).unwrap()
}

/// 置くの手元の鍵を別の者が持つ間、同期の回は log を書き切っても置かずに待ち、鍵が離れたら置く
#[test]
fn placing_waits_for_the_place_lock() {
    let b0 = base("place-lock-held");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    a.new_item("ローカルの変更");
    let logs = |m: &Mac| sync_files(m).into_iter().filter(|f| f.starts_with("log/")).count();
    let before = logs(&a);
    let f = place_lock(&a);
    f.lock().unwrap();
    let (tx, rx) = mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    let _hook = dbsync::testing::on_stage(&a.sd().join("log"), move |_| {
        let _ = tx.lock().unwrap().send(());
    });
    let path = db_path(&a);
    let runner = std::thread::spawn(move || dbsync::run(&Db::open(&path).unwrap()).unwrap());
    rx.recv_timeout(Duration::from_secs(30)).expect("前提: log を書き始めない");
    std::thread::sleep(Duration::from_millis(800));
    let waited = !runner.is_finished();
    let placed_while_held = logs(&a) - before;
    f.unlock().unwrap();
    let rep = runner.join().unwrap();
    assert!(waited, "置くの鍵を別の者が持つ間に回が終わった");
    assert_eq!(placed_while_held, 0, "置くの鍵を別の者が持つ間に log を置いた");
    assert_eq!(rep.state, "ok", "{rep:?}");
    assert_eq!(rep.published.len(), 1, "鍵が離れた後に log を置かない: {rep:?}");
    assert_eq!(logs(&a), before + 1);
    assert!(no_parts(&a), "書きかけが残った");
    let _ = std::fs::remove_dir_all(&b0);
}

/// tmp に書いている間に同期をやめると、置くの鍵を待たずに書きかけを消して止まる（やめた後に置き場へ残す物は無い）
#[test]
fn disable_while_staging_stops_before_the_place_lock() {
    let b0 = base("place-halt-staged");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    a.new_item("ローカルの変更");
    let before = sync_files(&a);
    let held: std::sync::Arc<Mutex<Option<std::fs::File>>> = Default::default();
    let other = Mutex::new(Some(Db::open(&db_path(&a)).unwrap()));
    let (held2, lock_file) = (held.clone(), a.app.join("dbsync-place-openref.sqlite.lock"));
    let hook = dbsync::testing::on_stage(&a.sd().join("log"), move |_| {
        if let Some(db) = other.lock().unwrap().take() {
            dbsync::disable(&db).unwrap();
            // やめた後に、別の者が置くの鍵を持つ（回がこの鍵を取りに行くと待つ）
            let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_file).unwrap();
            f.lock().unwrap();
            *held2.lock().unwrap() = Some(f);
        }
    });
    let path = db_path(&a);
    let runner = std::thread::spawn(move || dbsync::run(&Db::open(&path).unwrap()).unwrap());
    let t0 = Instant::now();
    while !runner.is_finished() && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let finished = runner.is_finished();
    drop(held.lock().unwrap().take());
    let rep = runner.join().unwrap();
    drop(hook);
    assert!(finished, "同期をやめた後の書きかけで、置くの鍵を待った");
    assert_eq!(rep.state, "off", "{rep:?}");
    assert_eq!(sync_files(&a), before, "同期をやめた後に置き場のファイルが増えた");
    assert!(no_parts(&a), "書きかけが残った");
    let _ = std::fs::remove_dir_all(&b0);
}
