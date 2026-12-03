//! 蔵書の同期: DB の巻き戻り・DB の写し・想定外の名前で、新しい同期用の ID を採り、古い番号に上書きしない

mod dbsync_common;
use dbsync_common::*;
use openref_core::carrel_root;

fn backup_to(m: &Mac, to: &std::path::Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    m.db.conn.execute("VACUUM INTO ?1", [to.to_string_lossy()]).unwrap();
}

/// DB を古い写しに戻すと、新しい ID で繋ぎ直し、古い番号の log を書き換えない。戻す前の変更も失わない
#[test]
fn restored_db_rekeys_without_overwriting() {
    let b0 = base("rollback");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k1 = a.new_item("before");
    a.run();
    let old = a.sync_id();
    let dev_before = carrel_root::device_id(&a.db).unwrap();
    let snap = b0.join("snap.sqlite");
    backup_to(&a, &snap);
    let k2 = a.new_item("after 1");
    a.run();
    let k3 = a.new_item("after 2");
    a.run();
    let logs: Vec<(String, Vec<u8>)> = sync_files(&a)
        .into_iter()
        .filter(|r| r.starts_with(&format!("log/{old}/")))
        .map(|r| {
            let b = std::fs::read(a.sd().join(&r)).unwrap();
            (r, b)
        })
        .collect();
    assert!(logs.len() >= 3);
    // 古い写しに戻す（同じ app_dir = DB の外の印は同じ ID を指したまま）
    let path = a.app.join("openref.sqlite");
    drop(std::mem::replace(&mut a.db, openref_core::Db::open_in_memory().unwrap()));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{s}", path.display()));
    }
    std::fs::copy(&snap, &path).unwrap();
    a.reopen();
    assert_eq!(a.sync_id(), old);
    let k4 = a.new_item("after restore");
    let r = a.run();
    assert!(r.rekeyed.is_some(), "巻き戻りを見つけていない");
    assert_ne!(a.sync_id(), old);
    // 退いた ID の記録に代わりの ID が書かれる（他の Mac の片付けが待たない）
    let dev: serde_json::Value = serde_json::from_slice(&std::fs::read(a.sd().join(format!("devices/{old}.json"))).unwrap()).unwrap();
    assert_eq!(dev["retired_by"], serde_json::json!(a.sync_id()));
    assert_eq!(carrel_root::device_id(&a.db).unwrap(), dev_before, "この Mac の device_id を変えた");
    for (rel, bytes) in &logs {
        assert_eq!(&std::fs::read(a.sd().join(rel)).unwrap(), bytes, "{rel} を書き換えた");
    }
    // 戻す前の変更（古い ID の log）も新しい変更も、A と B の両方にある
    settle_all(&[&a, &b]);
    for m in [&a, &b] {
        for k in [&k1, &k2, &k3, &k4] {
            assert_eq!(m.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")), 1, "{}: {k}", m.name);
        }
    }
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// DB だけを別の app_dir に写した（DB の外の印が無い）→ 最初の回で ID を採り直し、2 つの DB が同じ番号を書き合わない
#[test]
fn copied_db_rekeys_on_first_run() {
    let b0 = base("copy");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.new_item("x");
    a.run();
    let mut c = Mac::new(&b0, "C");
    let path = c.app.join("openref.sqlite");
    drop(std::mem::replace(&mut c.db, openref_core::Db::open_in_memory().unwrap()));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{s}", path.display()));
    }
    backup_to(&a, &path);
    c.reopen();
    c.db.set_setting(carrel_root::KEY_ROOT, &c.root.to_string_lossy()).unwrap();
    assert_eq!(c.sync_id(), a.sync_id());
    carry(&a, &c); // 同じクラウドの置き場が見えている
    let r = c.run();
    assert!(r.rekeyed.is_some());
    assert_ne!(c.sync_id(), a.sync_id());
    a.new_item("y");
    c.new_item("z");
    settle_all(&[&a, &c]);
    assert_same(&[&a, &c]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 置き場の想定外の名前（クラウドの衝突の写しの類）: 他の Mac の物ならその Mac の分を止めて状態に出す・
/// `_sync` の兄弟なら全体を止める・自分の物なら ID を採り直す
#[test]
fn odd_names_stop_that_range() {
    let b0 = base("odd");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    a.new_item("x");
    settle_all(&[&a, &b]);
    let ida = a.sync_id();
    a.new_item("y");
    a.run();
    carry(&a, &b);
    std::fs::write(b.sd().join(format!("log/{ida}/0000000002 (1).jsonl")), b"x").unwrap();
    let r = b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1, "止めた Mac の分を読んだ");
    assert!(r.reason.unwrap_or_default().contains("想定外の名前"));
    std::fs::remove_file(b.sd().join(format!("log/{ida}/0000000002 (1).jsonl"))).unwrap();
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 2);
    // _sync の兄弟
    std::fs::create_dir_all(b.lib().join("_sync (1)")).unwrap();
    let r = openref_core::dbsync::run(&b.db).unwrap();
    assert_eq!(r.state, "stopped");
    std::fs::remove_dir_all(b.lib().join("_sync (1)")).unwrap();
    // 自分の範囲
    let idb = b.sync_id();
    b.new_item("z");
    b.run();
    std::fs::write(b.sd().join(format!("log/{idb}/0000000001 (1).jsonl")), b"x").unwrap();
    let r = b.run();
    assert!(r.rekeyed.is_some());
    assert_ne!(b.sync_id(), idb);
    // 退いた ID の範囲に残る想定外の名前で、止まっている理由が出続けない
    let r = b.run();
    assert_eq!(r.reason, None, "退いた ID の名前で止まり続ける");
    let _ = std::fs::remove_dir_all(&b0);
}
