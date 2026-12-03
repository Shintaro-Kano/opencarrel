//! 蔵書の同期: 表に書けない物（印のある物）が多くても、1 回の同期の 1 つのトランザクションを短く保つ（分けて試し直す）

mod dbsync_common;
use dbsync_common::*;
use serde_json::json;

/// 相手が作った `n` 件の文献を、この Mac の表には書けない形で受ける（題が blk で始まる文献を作れない）
fn receive_unwritable(b: &Mac, n: usize) {
    exec(b, "CREATE TRIGGER block_blk BEFORE INSERT ON items WHEN json_extract(NEW.csl, '$.title') LIKE 'blk%' BEGIN SELECT RAISE(ABORT, 'blocked'); END;");
    let c = clock_hex(now_ms() - 60_000);
    let o = format!("{FAKE}:{c}");
    let mut lines = Vec::new();
    let mut seq = 0;
    for i in 0..n {
        let k = format!("M{i:07}");
        lines.push(line("item", &k, Some(&o), "$new", json!(null), &c, FAKE));
        // 題を date_added より先に置く（束の切れ目で題の無いまま表に出ない）
        lines.push(line("item", &k, Some(&o), "csl.title", json!(format!("blk{i}")), &c, FAKE));
        lines.push(line("item", &k, Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE));
        if lines.len() >= 4998 || i + 1 == n {
            seq += 1;
            forge_log(&b.sd(), FAKE, seq, &lines);
            lines.clear();
        }
    }
    forge_device(&b.sd(), FAKE, seq);
}

static TRACE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn trace(s: &str) {
    if s.starts_with("BEGIN") || s.starts_with("COMMIT") || s.trim() == "ROLLBACK" || s.starts_with("SELECT stuck FROM sync_obj WHERE kind") {
        TRACE.lock().unwrap().push(s.to_string());
    }
}

fn marked(m: &Mac) -> i64 {
    m.count("SELECT COUNT(*) FROM sync_obj WHERE stuck = 1")
}

/// 印のある物は分けて試し直す: 1 つのトランザクションで扱う物の数は上限まで（全部を 1 つで試さない）
#[test]
fn many_marks_are_retried_in_chunks() {
    let b0 = base("marks-chunk");
    let mut b = Mac::new(&b0, "B");
    b.enable();
    b.run();
    let n = openref_core::dbsync::RETRY_CHUNK * 2 + 7;
    receive_unwritable(&b, n);
    b.run();
    assert_eq!(marked(&b), n as i64, "前提: 書けない物の印");
    // 試し直しの問い合わせを、トランザクションの区切り（何も変えなかった回は ROLLBACK）ごとに数える（SQL の trace）
    TRACE.lock().unwrap().clear();
    b.db.conn.trace(Some(trace));
    let rep = b.run();
    b.db.conn.trace(None);
    assert_eq!(marked(&b), n as i64);
    let mut per_tx = Vec::new();
    let mut cur = 0usize;
    for s in TRACE.lock().unwrap().iter() {
        if s.starts_with("BEGIN") {
            cur = 0;
        } else if s.starts_with("SELECT stuck FROM sync_obj WHERE kind") {
            cur += 1;
        } else if (s.starts_with("COMMIT") || s.trim() == "ROLLBACK") && cur > 0 {
            per_tx.push(cur);
        }
    }
    assert_eq!(per_tx.iter().sum::<usize>(), n, "全部の印を試し直していない: {per_tx:?}");
    assert!(per_tx.iter().all(|x| *x <= openref_core::dbsync::RETRY_CHUNK), "1 つのトランザクションで試し直す数が上限を超えた: {per_tx:?}");
    assert!(rep.max_lock_ms < 60_000);
    // 原因が消えれば全部の印が外れる
    exec(&b, "DROP TRIGGER block_blk");
    b.run();
    assert_eq!(marked(&b), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM items WHERE key LIKE 'M%'"), n as i64);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 印が 1 万あるときの 1 回の同期の、いちばん長い IMMEDIATE（手で回す: `cargo test --release --test dbsync_marks -- --ignored --nocapture`）
#[test]
#[ignore]
fn ten_thousand_marks_lock_time() {
    let b0 = base("marks-10k");
    let b = Mac::new(&b0, "B");
    b.enable();
    b.run();
    receive_unwritable(&b, 10_000);
    let first = b.run();
    assert_eq!(marked(&b), 10_000);
    let mut worst = 0;
    for _ in 0..3 {
        let r = b.run();
        worst = worst.max(r.max_lock_ms);
    }
    eprintln!("印 10000: 受けた回の最長 IMMEDIATE {} ms・何も変わらない回の最長 IMMEDIATE {} ms", first.max_lock_ms, worst);
    let _ = std::fs::remove_dir_all(&b0);
}
