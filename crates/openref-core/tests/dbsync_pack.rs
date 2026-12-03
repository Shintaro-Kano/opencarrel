//! 蔵書の同期: pack・片付け・最初の出し・何も変わらない回・readdir に頼らない読み・書きの長さ

mod dbsync_common;
use dbsync_common::*;
use openref_core::{annotate, collections, dbsync, edit};
use serde_json::json;
use std::collections::BTreeMap;

fn fill(a: &mut Mac) -> Vec<String> {
    let mut ks = Vec::new();
    for i in 0..12 {
        ks.push(a.new_item(&format!("item {i}")));
    }
    a.set_csl(&ks[0], |c| {
        c.insert("DOI".into(), json!("10.1/abc"));
        c.insert("author".into(), json!([{"family": "Sato", "given": "K"}]));
    });
    let c1 = collections::create_collection(&a.db, "Top", None).unwrap();
    let c2 = collections::create_collection(&a.db, "Sub", Some(c1)).unwrap();
    edit::add_to_collection(&a.db, &ks[1], c2).unwrap();
    edit::add_tag(&a.db, &ks[2], "Keep").unwrap();
    annotate::add_note(&a.db, &ks[3], "me", "a note").unwrap();
    std::fs::create_dir_all(a.lib().join("All Papers")).unwrap();
    std::fs::write(a.lib().join("All Papers/in.pdf"), b"%PDF").unwrap();
    insert_attachment(a, &ks[4], "ATTIN234", &a.lib().join("All Papers/in.pdf"));
    insert_attachment(a, &ks[5], "ATTOUT34", std::path::Path::new("/nonexistent/out.pdf"));
    let na = annotate::NewAnnotation { kind: "note".into(), color: None, comment: Some("hi".into()), page: Some(2), quote: None, prefix: None, suffix: None, author: "user".into() };
    annotate::add_annotation(&a.db, &ks[4], &na).unwrap();
    annotate::add_annotation(&a.db, &ks[5], &na).unwrap();
    a.db.conn.execute("INSERT INTO saved_searches (name, query_json) VALUES ('mine', '{}')", []).unwrap();
    edit::trash(&a.db, &ks[6]).unwrap();
    edit::trash(&a.db, &ks[7]).unwrap();
    ks
}

/// pack 1 本から空の DB に読み戻すと、控えと蔵書の表の射影が元と一致する。片付けの後も新しい Mac が繋げる
#[test]
fn pack_alone_rebuilds_library() {
    let b0 = base("pack");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    let ks = fill(&mut a);
    a.run();
    edit::purge(&a.db, &ks[7]).unwrap(); // 墓標
    a.run();
    let r = dbsync::pack(&a.db).unwrap();
    assert_eq!(r.packs.len(), 1);
    let c = Mac::new(&b0, "C");
    c.enable();
    carry_if(&a, &c, |r| r.starts_with("pack/") || r.starts_with("devices/") || r == "format.json");
    c.run();
    assert_eq!(state_projection(&a.db), state_projection(&c.db), "{}", diff_text(&state_projection(&a.db), &state_projection(&c.db)));
    assert_eq!(table_projection(&a.db, &a.lib()), table_projection(&c.db, &c.lib()));
    // Library の外の添付は C の表に無く、控えにある
    assert_eq!(c.count("SELECT COUNT(*) FROM attachments WHERE key = 'ATTOUT34'"), 0);
    assert_eq!(c.count("SELECT COUNT(*) FROM sync_field WHERE kind = 'attachment' AND key = 'ATTOUT34' AND field = 'path' AND value = '\"\"'"), 1);
    // 片付け: A がさらに書いて pack → 全部の Mac が読み終えた log を消す
    for i in 0..3 {
        a.new_item(&format!("more {i}"));
        a.run();
        carry(&a, &c);
        c.run();
        carry(&c, &a);
    }
    a.run();
    dbsync::pack(&a.db).unwrap();
    let id = a.sync_id();
    let logs = std::fs::read_dir(a.sd().join("log").join(&id)).map(|r| r.count()).unwrap_or(0);
    assert_eq!(logs, 0, "読み終えた log が残っている");
    // 新しい Mac は pack から繋がる
    let d = Mac::new(&b0, "D");
    d.enable();
    carry(&a, &d);
    carry(&c, &d);
    d.run();
    settle_all(&[&a, &c, &d]);
    assert_same(&[&a, &c, &d]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 保留・隔離・飛ばした行は pack で運ぶ（覆った事にしても失わない）
#[test]
fn pack_carries_held_and_skipped_lines() {
    let b0 = base("packheld");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    let now = now_ms();
    let c = clock_hex(now + 3600_000);
    forge_log(
        &a.sd(),
        FAKE,
        1,
        &[line("item", "HELD2345", Some(&format!("{FAKE}:{c}")), "$new", json!(null), &c, FAKE), r#"{"t":"item","k":"BAD"}"#.to_string()],
    );
    forge_device(&a.sd(), FAKE, 1);
    let r = a.run();
    assert_eq!((r.merged.held, r.merged.skipped), (1, 1));
    a.new_item("x");
    a.run();
    dbsync::pack(&a.db).unwrap();
    let b = Mac::new(&b0, "B");
    b.enable();
    carry_if(&a, &b, |r| r.starts_with("pack/") || r.starts_with("devices/") || r == "format.json");
    let id = a.sync_id();
    // A の log は無い（pack で繋ぐ）・FAKE の log は運ばない
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_held"), 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE device <> 'local'"), 1);
    let read: i64 = b.db.conn.query_row("SELECT seq FROM sync_read WHERE device = ?1", [FAKE], |r| r.get(0)).unwrap();
    assert_eq!(read, 1, "pack が覆う範囲を読んだ事にした");
    let ra: i64 = b.db.conn.query_row("SELECT seq FROM sync_read WHERE device = ?1", [&id], |r| r.get(0)).unwrap();
    assert!(ra >= 1);
    let _ = std::fs::remove_dir_all(&b0);
}

/// enable の直後の最初の出しは、log 何十本でなく pack 1 本
#[test]
fn first_bulk_emission_is_one_pack() {
    let b0 = base("bulk");
    let a = Mac::new(&b0, "A");
    {
        let tx = a.db.write_tx().unwrap();
        for i in 0..1200 {
            tx.execute("INSERT INTO items (key, csl) VALUES (?1, ?2)", [format!("K{i:07}"), json!({"type": "book", "title": format!("b{i}")}).to_string()]).unwrap();
        }
        tx.commit().unwrap();
    }
    a.enable();
    let r = a.run();
    assert_eq!(r.packs, vec![1]);
    assert!(r.published.is_empty());
    let id = a.sync_id();
    assert!(!a.sd().join(format!("log/{id}/0000000001.jsonl")).exists());
    // 他の Mac は log 1 が無いので pack を読む
    let b = Mac::new(&b0, "B");
    b.enable();
    carry(&a, &b);
    let r = b.run();
    eprintln!("1200 件の繋ぎ: 書きの最長 {} ms", r.max_lock_ms);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1200);
    // 次の変更は log 2
    let mut a = a;
    a.new_item("next");
    let r = a.run();
    assert_eq!(r.published, vec![2]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 数千件を混ぜても、1 つのトランザクションが蔵書の表を掴む時間は busy_timeout（5 秒）より十分短い
#[test]
fn large_join_keeps_transactions_short() {
    let b0 = base("lock");
    let a = Mac::new(&b0, "A");
    {
        let tx = a.db.write_tx().unwrap();
        for i in 0..3000 {
            tx.execute(
                "INSERT INTO items (key, csl) VALUES (?1, ?2)",
                [format!("L{i:07}"), json!({"type": "article-journal", "title": format!("long title number {i}"), "author": [{"family": "F", "given": "G"}], "container-title": "J", "DOI": format!("10.1/{i}"), "volume": "1", "page": "1-2"}).to_string()],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    let t0 = std::time::Instant::now();
    a.enable();
    let ra = a.run();
    let b = Mac::new(&b0, "B");
    b.enable();
    carry(&a, &b);
    let rb = b.run();
    eprintln!("3000 件: A の最初の回 {} ms（書きの最長 {} ms）・B の繋ぎ（書きの最長 {} ms）・計 {:?}", 0, ra.max_lock_ms, rb.max_lock_ms, t0.elapsed());
    assert!(ra.max_lock_ms < 2500 && rb.max_lock_ms < 2500, "書きが長い: {} / {}", ra.max_lock_ms, rb.max_lock_ms);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 3000);
    let _ = std::fs::remove_dir_all(&b0);
}

fn snapshot(m: &Mac) -> BTreeMap<String, std::time::SystemTime> {
    let mut out = BTreeMap::new();
    fn walk(d: &std::path::Path, out: &mut BTreeMap<String, std::time::SystemTime>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else {
                out.insert(e.path().to_string_lossy().into_owned(), e.metadata().unwrap().modified().unwrap());
            }
        }
    }
    walk(&m.sd(), &mut out);
    out
}

/// 何も変わらない回は置き場に 1 バイトも書かない
#[test]
fn idle_run_writes_nothing() {
    let (b0, mut a, b) = {
        let b0 = base("idle");
        let a = Mac::new(&b0, "A");
        let b = Mac::new(&b0, "B");
        a.enable();
        b.enable();
        (b0, a, b)
    };
    a.new_item("x");
    settle_all(&[&a, &b]);
    let before = snapshot(&a);
    std::thread::sleep(std::time::Duration::from_millis(30));
    a.run();
    a.run();
    assert_eq!(snapshot(&a), before, "何も変わらない回が置き場に書いた");
    let _ = std::fs::remove_dir_all(&b0);
}

/// `devices/` の readdir が拒まれても、知っている Mac の log は番号を直に開いて読む。片付けはしない
#[test]
fn reads_without_readdir_and_skips_cleanup() {
    use std::os::unix::fs::PermissionsExt;
    let b0 = base("noreaddir");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    a.new_item("first");
    settle_all(&[&a, &b]);
    for i in 0..3 {
        a.new_item(&format!("x{i}"));
        a.run();
    }
    carry(&a, &b);
    let id = a.sync_id();
    for sub in ["devices", "log", &format!("log/{id}")] {
        std::fs::set_permissions(b.sd().join(sub), std::fs::Permissions::from_mode(0o300)).unwrap();
    }
    let r = b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 4, "{r:?}");
    assert!(!dbsync::status(&b.db).unwrap().devices_visible);
    for sub in ["devices", "log", &format!("log/{id}")] {
        std::fs::set_permissions(b.sd().join(sub), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A の側: devices が読めない間は片付けない
    std::fs::set_permissions(a.sd().join("devices"), std::fs::Permissions::from_mode(0o300)).unwrap();
    let r = dbsync::pack(&a.db).unwrap();
    assert_eq!(r.cleaned, 0);
    std::fs::set_permissions(a.sd().join("devices"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::remove_dir_all(&b0);
}
