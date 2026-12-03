//! 蔵書の同期: 同期の最中に別の 4 つの実プロセスが書き続けても、変更が 1 つも失われない

mod dbsync_common;
use dbsync_common::*;
use openref_core::{edit, Db};
use serde_json::json;
use std::process::Command;

const WRITERS: usize = 4;
const PER: usize = 150;

/// 子のプロセス（`OPENREF_DBSYNC_CHILD_DB` があるときだけ働く）: item を作り、題を書き換え、タグを付ける
#[test]
fn writer_child() {
    let Some(path) = std::env::var_os("OPENREF_DBSYNC_CHILD_DB") else { return };
    let w: usize = std::env::var("OPENREF_DBSYNC_CHILD_N").unwrap().parse().unwrap();
    let mut db = Db::open(std::path::Path::new(&path)).unwrap();
    for i in 0..PER {
        let k = edit::create_manual(&mut db, &json!({"type": "article-journal", "title": format!("w{w}-{i}")})).unwrap();
        let mut c: serde_json::Value = serde_json::from_str(
            &db.conn.query_row("SELECT csl FROM items WHERE key = ?1", [&k], |r| r.get::<_, String>(0)).unwrap(),
        )
        .unwrap();
        c["title"] = json!(format!("w{w}-{i}-v2"));
        edit::update_csl(&mut db, &k, &c).unwrap();
        edit::add_tag(&db, &k, &format!("writer{w}")).unwrap();
        edit::set_starred(&db, &k, i % 2 == 0).unwrap();
        // 5 件に 1 件は作ってすぐ完全に削除する
        let gone = edit::create_manual(&mut db, &json!({"type": "book", "title": format!("gone{w}-{i}")})).unwrap();
        if i % 5 == 0 {
            edit::trash(&db, &gone).unwrap();
            edit::purge(&db, &gone).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

#[test]
fn concurrent_writer_processes_lose_nothing() {
    let b0 = base("proc");
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let path = a.app.join("openref.sqlite");
    let kids: Vec<_> = (0..WRITERS)
        .map(|w| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "writer_child", "--nocapture"])
                .env("OPENREF_DBSYNC_CHILD_DB", &path)
                .env("OPENREF_DBSYNC_CHILD_N", w.to_string())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut runs = 0;
    let mut max_lock = 0;
    let mut kids = kids;
    let mut b = b;
    let mut b_keys = Vec::new();
    loop {
        let r = a.run();
        max_lock = max_lock.max(r.max_lock_ms);
        runs += 1;
        carry(&a, &b);
        // 受ける側も書く
        b_keys.push(b.new_item(&format!("b{runs}")));
        b.run();
        carry(&b, &a);
        if kids.iter_mut().all(|k| k.try_wait().unwrap().is_some()) {
            break;
        }
    }
    for mut k in kids {
        assert!(k.wait().unwrap().success(), "書き手のプロセスが失敗した");
    }
    settle_all(&[&a, &b]);
    eprintln!("同期の回 {runs}・書きの最長 {max_lock} ms");
    assert!(runs >= 4, "書き手と同期が重なっていない");
    let gone_kept = WRITERS * (PER - PER.div_ceil(5));
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), (WRITERS * PER + gone_kept + b_keys.len()) as i64);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), b.count("SELECT COUNT(*) FROM items"));
    for k in &b_keys {
        assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")), 1, "B の変更が A に届いていない");
    }
    for w in 0..WRITERS {
        for i in (0..PER).step_by(5) {
            assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE title = 'gone{w}-{i}'")), 0, "消した物が B に残る");
        }
    }
    for w in 0..WRITERS {
        for i in 0..PER {
            let n = b.count(&format!(
                "SELECT COUNT(*) FROM items it JOIN item_tags x ON x.item_id = it.id JOIN tags t ON t.id = x.tag_id
                 WHERE it.title = 'w{w}-{i}-v2' AND t.name = 'writer{w}' AND it.starred = {}",
                (i % 2 == 0) as i64
            ));
            assert_eq!(n, 1, "w{w}-{i} の変更が B に届いていない");
        }
    }
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}
