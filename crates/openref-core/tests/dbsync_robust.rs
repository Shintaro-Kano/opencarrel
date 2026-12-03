//! 蔵書の同期: 外から来た物でパニックしない・表に書けない物の差を出さない・作り主の入れ替えの後の墓標・巻き戻りの検査・
//! 同期前の値の決着・壊れたファイルの待ちと越え方・pack の交換で増えない・展開の上限・印・版が変わったときの読み直し

mod dbsync_common;
use dbsync_common::*;
use openref_core::{dbsync, edit};
use serde_json::json;

fn pair(tag: &str) -> (std::path::PathBuf, Mac, Mac) {
    let b0 = base(tag);
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    (b0, a, b)
}

fn replace_db(m: &mut Mac, src: &std::path::Path) {
    let path = m.app.join("openref.sqlite");
    drop(std::mem::replace(&mut m.db, openref_core::Db::open_in_memory().unwrap()));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{s}", path.display()));
    }
    std::fs::copy(src, &path).unwrap();
    m.reopen();
}

/// `_sync/` の下に非 ASCII の名前があってもパニックしない（名前の途中で字を切らない）
#[test]
fn non_ascii_names_do_not_panic() {
    let (b0, mut a, b) = pair("unicode");
    a.new_item("x");
    settle_all(&[&a, &b]);
    for d in ["log", "pack", "devices", "log/新しいフォルダのコピーのコピーのコピーのコピー"] {
        std::fs::create_dir_all(b.sd().join(d).join("新しいフォルダのコピーのコピーのコピーのコピー")).unwrap();
    }
    std::fs::write(b.sd().join(format!("devices/{}é.json", "a".repeat(31))), b"{}").unwrap();
    let r = dbsync::run(&b.db).unwrap();
    assert!(r.state == "ok" || r.state == "stopped", "{r:?}");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 表に書けなかった物（CHECK に合わない値）は、表に書けるまで手元の差を出さない（表の古い値で相手の変更を巻き戻さない）
#[test]
fn unwritable_object_does_not_push_stale_row() {
    let (b0, _a, b) = pair("stuck");
    b.run();
    std::fs::create_dir_all(b.lib().join("All Papers")).unwrap();
    std::fs::write(b.lib().join("All Papers/x.pdf"), b"%PDF").unwrap();
    let c = clock_hex(now_ms() - 10_000);
    let o = format!("{FAKE}:{c}");
    let mut l1 = vec![];
    for (t, k, f, v) in [
        ("item", "ITEM2345", "$new", json!(null)),
        ("item", "ITEM2345", "date_added", json!("2026-01-01 00:00:00")),
        ("attachment", "ATTA2345", "$new", json!(null)),
        ("attachment", "ATTA2345", "item", json!("ITEM2345")),
        ("attachment", "ATTA2345", "kind", json!("pdf")),
        ("attachment", "ATTA2345", "path", json!("All Papers/x.pdf")),
        ("attachment", "ATTA2345", "date_added", json!("x")),
        ("annotation", "ANNA2345", "$new", json!(null)),
        ("annotation", "ANNA2345", "attachment", json!("ATTA2345")),
        ("annotation", "ANNA2345", "author", json!("me")),
        ("annotation", "ANNA2345", "kind", json!("note")),
        ("annotation", "ANNA2345", "comment", json!("first")),
        ("annotation", "ANNA2345", "date_added", json!("x")),
        ("annotation", "ANNA2345", "date_modified", json!("x")),
    ] {
        l1.push(line(t, k, Some(&o), f, v, &c, FAKE));
    }
    forge_log(&b.sd(), FAKE, 1, &l1);
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM annotations WHERE key = 'ANNA2345'"), 1);
    // 新しい版の値（この版の CHECK に合わない kind）とコメントの直し
    let c2 = clock_hex(now_ms() - 5_000);
    forge_log(
        &b.sd(),
        FAKE,
        2,
        &[line("annotation", "ANNA2345", Some(&o), "kind", json!("sticker"), &c2, FAKE), line("annotation", "ANNA2345", Some(&o), "comment", json!("from new app"), &c2, FAKE)],
    );
    forge_device(&b.sd(), FAKE, 2);
    b.run();
    assert_eq!(b.count("SELECT stuck FROM sync_obj WHERE key = 'ANNA2345'"), 1);
    // 手元でコメントを直す → 差を出さない
    exec(&b, "UPDATE annotations SET comment = 'local edit' WHERE key = 'ANNA2345'");
    b.run();
    let kind: String = b.db.conn.query_row("SELECT value FROM sync_field WHERE key = 'ANNA2345' AND field = 'kind'", [], |r| r.get(0)).unwrap();
    assert_eq!(kind, "\"sticker\"", "表の古い kind で相手の値を巻き戻した");
    let mine: Vec<_> = own_lines(&b).into_iter().filter(|l| l["k"] == "ANNA2345").collect();
    assert!(mine.iter().all(|l| l["f"] != "kind"), "書けなかった項目（表の古い値）を出した");
    assert!(mine.iter().any(|l| l["f"] == "comment" && l["v"] == "local edit"), "書けない間の手元の編集を捨てた");
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 作り主の入れ替えで負けた側の Mac でも、表に行がある物を手元で消すと墓標が出る
#[test]
fn delete_after_creator_swap_emits_tombstone() {
    let (b0, a, b) = pair("swapdel");
    a.run();
    b.run();
    exec(&a, "INSERT INTO items (key, csl) VALUES ('SAME2345', '{\"title\":\"A\"}')");
    std::thread::sleep(std::time::Duration::from_millis(5));
    exec(&b, "INSERT INTO items (key, csl) VALUES ('SAME2345', '{\"title\":\"B\"}')");
    settle_all(&[&a, &b]);
    // 自分の物が負けた Mac（作り主の字の大きい方 = ID の大きい方）
    let (loser, winner) = if a.sync_id() > b.sync_id() { (&a, &b) } else { (&b, &a) };
    assert_eq!(loser.count("SELECT local FROM sync_obj WHERE key = 'SAME2345'"), 1);
    edit::trash(&loser.db, "SAME2345").unwrap();
    edit::purge(&loser.db, "SAME2345").unwrap();
    settle_all(&[&a, &b]);
    assert_eq!(winner.count("SELECT COUNT(*) FROM items WHERE key = 'SAME2345'"), 0, "負けた側で消した物が相手に残る");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 片付けで log が消えた後に DB を古い写しへ戻しても、古い番号を使い直さず、変更を失わない
#[test]
fn restore_after_cleanup_rekeys_and_loses_nothing() {
    let b0 = base("restore-clean");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k1 = a.new_item("k1");
    a.run();
    let snap = b0.join("snap.sqlite");
    a.db.conn.execute("VACUUM INTO ?1", [snap.to_string_lossy()]).unwrap();
    let mut ks = vec![k1];
    for i in 0..4 {
        ks.push(a.new_item(&format!("k{}", i + 2)));
        a.run();
        carry(&a, &b);
        b.run();
        carry(&b, &a);
    }
    a.run();
    dbsync::pack(&a.db).unwrap();
    carry(&a, &b);
    b.run();
    replace_db(&mut a, &snap);
    let k_new = a.new_item("after restore");
    let r = a.run();
    assert!(r.rekeyed.is_some());
    settle_all(&[&a, &b]);
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k_new}'")), 1, "戻した後の新しい item が B に届かない");
    for k in &ks {
        assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")), 1, "A: {k}");
    }
    assert_same(&[&a, &b]);
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// DB の外の印が使えない（書けない）とき: 毎回 ID を採り直さない・置き場の記録の世代が違えば採り直す
#[test]
fn unusable_marker_falls_back_to_device_record() {
    let (b0, mut a, _b) = pair("marker");
    a.new_item("x");
    a.run();
    let marker = a.app.join("dbsync-id-openref.sqlite.json");
    assert!(marker.exists(), "印の名前に DB のファイル名が入る");
    let id = a.sync_id();
    // 印が無く、フォルダに書けない
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::remove_file(&marker).unwrap();
        std::fs::set_permissions(&a.app, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r1 = dbsync::run(&a.db);
        let r2 = dbsync::run(&a.db);
        std::fs::set_permissions(&a.app, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r1.unwrap().rekeyed.is_none() && r2.unwrap().rekeyed.is_none(), "印が書けないだけで ID を採り直した");
    }
    // 印の場所が読めない物（フォルダ）
    std::fs::create_dir_all(&marker).unwrap();
    a.run();
    a.run();
    assert_eq!(a.sync_id(), id, "印が読めないだけで ID を採り直した");
    // 置き場の記録の世代を変える（同じ ID を別の世代の DB が書いた）
    let p = a.sd().join(format!("devices/{id}.json"));
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    v["incarnation"] = json!("someone-else");
    std::fs::write(&p, v.to_string()).unwrap();
    let r = a.run();
    assert!(r.rekeyed.is_some(), "世代の違いで採り直していない");
    assert_marked(&a);
    assert_marked(&_b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同じフォルダに DB が 2 つあっても、印が互いを書き換えて毎回 ID を採り直さない
#[test]
fn marker_is_per_db_file() {
    let (b0, a, _b) = pair("twodb");
    let other = openref_core::Db::open(&a.app.join("other.sqlite")).unwrap();
    other.set_setting(openref_core::carrel_root::KEY_ROOT, &a.root.to_string_lossy()).unwrap();
    dbsync::enable(&other).unwrap();
    for _ in 0..3 {
        assert!(dbsync::run(&a.db).unwrap().rekeyed.is_none());
        assert!(dbsync::run(&other).unwrap().rekeyed.is_none());
    }
    assert_marked(&a);
    assert_marked(&_b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同期より前からある値どうしは、後で編集した写しが勝つ（Mac の ID に依らない）。実際の編集には負ける
#[test]
fn newer_legacy_copy_wins() {
    for round in 0..6 {
        let b0 = base(&format!("legacy2-{round}"));
        let a = Mac::new(&b0, "A");
        exec(&a, "INSERT INTO items (key, csl, date_added, date_modified) VALUES ('LEGA2345', '{\"title\":\"old\"}', '2025-01-01 00:00:00', '2025-01-01 00:00:00')");
        let mut b = Mac::new(&b0, "B");
        let snap = b0.join("copy.sqlite");
        a.db.conn.execute("VACUUM INTO ?1", [snap.to_string_lossy()]).unwrap();
        replace_db(&mut b, &snap);
        b.db.set_setting(openref_core::carrel_root::KEY_ROOT, &b.root.to_string_lossy()).unwrap();
        exec(&b, "UPDATE items SET csl = '{\"title\":\"newer copy\"}', date_modified = '2025-06-01 00:00:00' WHERE key = 'LEGA2345'");
        a.enable();
        b.enable();
        settle_all(&[&a, &b]);
        assert_eq!(a.csl("LEGA2345")["title"], "newer copy", "round {round}");
        assert_eq!(b.csl("LEGA2345")["title"], "newer copy", "round {round}");
        assert_eq!(a.count("SELECT COUNT(*) FROM sync_quarantine"), 0, "同じ DB の写しが衝突になった");
        assert_marked(&a);
        assert_marked(&b);
        let _ = std::fs::remove_dir_all(&b0);
    }
}

/// 起源の違う DB に同期より前からある同じ key は、混ぜずに衝突として止まる（状態に出る）
#[test]
fn same_key_different_origin_is_a_collision() {
    let b0 = base("origin");
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    exec(&a, "INSERT INTO items (key, csl, date_added) VALUES ('ORIG2345', '{\"title\":\"A\"}', '2025-01-01 00:00:00')");
    exec(&b, "INSERT INTO items (key, csl, date_added) VALUES ('ORIG2345', '{\"title\":\"B\"}', '2024-03-03 00:00:00')");
    a.enable();
    b.enable();
    settle_all(&[&a, &b]);
    for m in [&a, &b] {
        assert!(dbsync::status(&m.db).unwrap().quarantined >= 1, "{}", m.name);
    }
    assert_same(&[&a, &b]);
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 末尾の検査の行は付いているが中身が壊れたファイル（sha256・行数が合わない）では進まずに待ち、いつから未着かを状態に出す
#[test]
fn trailered_but_corrupt_log_waits_with_since() {
    use sha2::Digest;
    let (b0, mut a, b) = pair("corrupt");
    a.new_item("x");
    a.run();
    let id = a.sync_id();
    let rel = format!("log/{id}/0000000001.jsonl");
    let good = std::fs::read(a.sd().join(&rel)).unwrap();
    carry_if(&a, &b, |r| r.starts_with("devices/"));
    std::fs::create_dir_all(b.sd().join(format!("log/{id}"))).unwrap();
    // 1) sha256 が合わない（1 字だけ変える）
    let mut bad = good.clone();
    let pos = bad.iter().position(|&c| c == b'x').unwrap();
    bad[pos] = b'y';
    std::fs::write(b.sd().join(&rel), &bad).unwrap();
    b.run();
    let s1 = dbsync::status(&b.db).unwrap();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
    assert_eq!(s1.waiting.len(), 1);
    std::thread::sleep(std::time::Duration::from_millis(20));
    b.run();
    assert_eq!(dbsync::status(&b.db).unwrap().waiting[0].2, s1.waiting[0].2, "いつからを書き換えた");
    // 2) sha256 は合うが行数が合わない
    let text = String::from_utf8(good.clone()).unwrap();
    let mut ls: Vec<&str> = text.lines().collect();
    let end = ls.pop().unwrap();
    let body: String = ls.iter().map(|l| format!("{l}\n")).collect();
    let sha: String = sha2::Sha256::digest(body.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let n: serde_json::Value = serde_json::from_str(end).unwrap();
    let wrong = format!("{body}{}\n", json!({"end": {"lines": n["end"]["lines"].as_u64().unwrap() + 1, "sha256": sha}}));
    std::fs::write(b.sd().join(&rel), wrong).unwrap();
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
    // 届いたら進み、待ちは消える
    std::fs::write(b.sd().join(&rel), &good).unwrap();
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1);
    assert!(dbsync::status(&b.db).unwrap().waiting.is_empty());
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 恒久的に読めない log は、そこを覆う pack で越える。読めなかった pack は覚えて、回のたびに展開し直さない
#[test]
fn bad_files_are_crossed_or_remembered() {
    let (b0, mut a, b) = pair("badfiles");
    for i in 0..3 {
        a.new_item(&format!("x{i}"));
        a.run();
    }
    let id = a.sync_id();
    let lines: Vec<String> = std::fs::read_to_string(a.sd().join(format!("log/{id}/0000000001.jsonl"))).unwrap().lines().skip(1).filter(|l| !l.starts_with("{\"end\"")).map(str::to_string).collect();
    carry(&a, &b);
    dbsync::pack(&a.db).unwrap();
    carry(&a, &b);
    // B の log 1 は頭が名前と合わない（恒久的に読めない）
    let forged = forge_log(&b.sd(), FAKE, 9, &lines);
    std::fs::remove_file(b.sd().join(format!("log/{FAKE}/0000000009.jsonl"))).unwrap();
    std::fs::write(b.sd().join(format!("log/{id}/0000000001.jsonl")), forged).unwrap();
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 3, "読めない log を pack で越えていない");
    // 壊れた pack: 記録して、次の回は開かない
    std::fs::create_dir_all(b.sd().join(format!("pack/{FAKE}"))).unwrap();
    std::fs::write(b.sd().join(format!("pack/{FAKE}/0000000005.jsonl.gz")), b"not gzip").unwrap();
    forge_device(&b.sd(), FAKE, 5);
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_badfile"), 1);
    let r = b.run();
    assert!(r.known_bad_skipped >= 1, "読めないと分かっている pack を開き直した");
    assert!(r.reason.unwrap_or_default().contains("0000000005.jsonl.gz"), "覚えている間に止まっている理由が消えた");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// pack を交換し合っても、飛ばした行と上書きされた変更の記録が増えない
#[test]
fn pack_exchange_does_not_grow_records() {
    let (b0, mut a, mut b) = pair("nogrow");
    a.run();
    let c = clock_hex(now_ms());
    forge_log(&a.sd(), FAKE, 1, &[r#"{"t":"item","k":"BROKEN"}"#.to_string()]);
    forge_device(&a.sd(), FAKE, 1);
    a.run();
    let k = a.new_item("t");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |m| {
        m.insert("title".into(), json!("A says"));
    });
    std::thread::sleep(std::time::Duration::from_millis(5));
    b.set_csl(&k, |m| {
        m.insert("title".into(), json!("B says"));
    });
    settle_all(&[&a, &b]);
    let _ = c;
    let counts = |m: &Mac| (m.count("SELECT COUNT(*) FROM sync_skipped WHERE device <> 'local'"), m.count("SELECT COUNT(*) FROM sync_conflict"));
    let (sa, sb) = (counts(&a), counts(&b));
    for _ in 0..3 {
        a.new_item("more");
        a.run();
        dbsync::pack(&a.db).unwrap();
        b.run();
        dbsync::pack(&b.db).unwrap();
        // pack だけを互いに運ぶ（log は運ばない）
        carry_if(&a, &b, |r| r.starts_with("pack/") || r.starts_with("devices/"));
        carry_if(&b, &a, |r| r.starts_with("pack/") || r.starts_with("devices/"));
        // 読み直させる
        a.db.conn.execute("UPDATE sync_read SET seq = 0", []).unwrap();
        b.db.conn.execute("UPDATE sync_read SET seq = 0", []).unwrap();
        a.run();
        b.run();
    }
    assert_eq!(counts(&a), sa, "A の記録が増えた");
    assert_eq!(counts(&b).0, sb.0.max(1), "B の飛ばした行が増えた");
    assert_eq!(counts(&b).1, sb.1, "B の上書きの記録が増えた");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 小さい gzip が大きく膨らむ pack は、展開しきる前に読まずに記録する
#[test]
fn pack_expansion_limit() {
    use std::io::Write;
    let (b0, _a, b) = pair("bomb");
    b.run();
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let zeros = vec![b'0'; 1 << 20];
    for _ in 0..300 {
        e.write_all(&zeros).unwrap();
    }
    let gz = e.finish().unwrap();
    assert!(gz.len() < 4 << 20);
    std::fs::create_dir_all(b.sd().join(format!("pack/{FAKE}"))).unwrap();
    std::fs::write(b.sd().join(format!("pack/{FAKE}/0000000001.jsonl.gz")), gz).unwrap();
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE reason = '展開後が大きすぎる'"), 1);
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// アプリの版が変わったら、手元の飛ばした行を読み直す
#[test]
fn skipped_lines_are_reread_after_upgrade() {
    let (b0, _a, b) = pair("reread");
    b.run();
    let c = clock_hex(now_ms() - 1000);
    let o = format!("{FAKE}:{c}");
    for (i, l) in [
        line("item", "LATE2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("item", "LATE2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
        line("item", "LATE2345", Some(&o), "csl.title", json!("readable now"), &c, FAKE),
    ]
    .iter()
    .enumerate()
    {
        b.db.conn
            .execute("INSERT INTO sync_skipped (device, file, line, reason, raw) VALUES (?1, 'log/x', ?2, '古い版で読めなかった', ?3)", rusqlite::params![FAKE, i as i64, l])
            .unwrap();
    }
    exec(&b, "UPDATE sync_state SET app_version = '0.0.0'");
    b.run();
    assert_eq!(b.csl("LATE2345")["title"], "readable now");
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE device <> 'local'"), 0);
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// pack の covers の桁外れの値（その Mac の記録の番号を超える）は信じない
#[test]
fn absurd_covers_are_ignored() {
    let (b0, _a, b) = pair("covers");
    b.run();
    let other = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    forge_pack(&b.sd(), FAKE, 1, json!({FAKE: 1, other: 999_999_999}), &[]);
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    let n: i64 = b.count(&format!("SELECT COALESCE((SELECT seq FROM sync_read WHERE device = '{other}'), 0)"));
    assert_eq!(n, 0, "記録の無い Mac の桁外れの covers を信じた");
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 表に書けなかった物は、原因が消えれば次の回に表に出る。書けない間の手元の編集も失わない
#[test]
fn stuck_object_is_retried_once_cause_is_gone() {
    let (b0, _a, b) = pair("stuckretry");
    b.run();
    let c = clock_hex(now_ms() - 10_000);
    let o = format!("{FAKE}:{c}");
    let l1: Vec<String> = [("$new", json!(null)), ("date_added", json!("2026-01-01 00:00:00")), ("csl.title", json!("first"))]
        .iter()
        .map(|(f, v)| line("item", "ITEM2345", Some(&o), f, v.clone(), &c, FAKE))
        .collect();
    forge_log(&b.sd(), FAKE, 1, &l1);
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    exec(&b, "CREATE TRIGGER block_second BEFORE UPDATE ON items WHEN json_extract(NEW.csl, '$.title') = 'second' BEGIN SELECT RAISE(ABORT, 'blocked'); END;");
    let c2 = clock_hex(now_ms() - 5_000);
    forge_log(&b.sd(), FAKE, 2, &[line("item", "ITEM2345", Some(&o), "csl.title", json!("second"), &c2, FAKE)]);
    forge_device(&b.sd(), FAKE, 2);
    b.run();
    assert_eq!(b.count("SELECT stuck FROM sync_obj WHERE key = 'ITEM2345'"), 1);
    // 書けない間に手元で別の項目を直す
    exec(&b, "UPDATE items SET csl = json_set(csl, '$.volume', '9') WHERE key = 'ITEM2345'");
    b.run();
    exec(&b, "DROP TRIGGER block_second");
    b.run();
    assert_eq!(b.count("SELECT stuck FROM sync_obj WHERE key = 'ITEM2345'"), 0, "原因が消えても表に書けないまま");
    let csl = b.csl("ITEM2345");
    assert_eq!(csl["title"], "second");
    assert_eq!(csl["volume"], "9", "書けない間の手元の編集を失った");
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 一時的に読めなかった pack（開けない）は覚えずに、読めるようになった回に読む
#[test]
fn transiently_unreadable_pack_is_retried() {
    use std::os::unix::fs::PermissionsExt;
    let (b0, mut a, b) = pair("transient");
    for i in 0..3 {
        a.new_item(&format!("x{i}"));
        a.run();
    }
    dbsync::pack(&a.db).unwrap();
    carry_if(&a, &b, |r| r.starts_with("pack/") || r.starts_with("devices/"));
    let id = a.sync_id();
    let packs: Vec<_> = std::fs::read_dir(b.sd().join(format!("pack/{id}"))).unwrap().map(|e| e.unwrap().path()).collect();
    for p in &packs {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_badfile"), 0, "開けないだけの pack を壊れた物として覚えた");
    for p in &packs {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 3);
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同期より前からある値の date_modified が今より先なら 0 として扱う（未来の日付の写しが、後で直した写しに勝たない）
#[test]
fn future_legacy_date_does_not_win() {
    let b0 = base("futurelegacy");
    let a = Mac::new(&b0, "A");
    exec(&a, "INSERT INTO items (key, csl, date_added, date_modified) VALUES ('FUTL2345', '{\"title\":\"bogus future\"}', '2025-01-01 00:00:00', '2999-01-01 00:00:00')");
    let mut b = Mac::new(&b0, "B");
    let snap = b0.join("copy.sqlite");
    a.db.conn.execute("VACUUM INTO ?1", [snap.to_string_lossy()]).unwrap();
    replace_db(&mut b, &snap);
    b.db.set_setting(openref_core::carrel_root::KEY_ROOT, &b.root.to_string_lossy()).unwrap();
    exec(&b, "UPDATE items SET csl = '{\"title\":\"fixed\"}', date_modified = '2025-06-01 00:00:00' WHERE key = 'FUTL2345'");
    a.enable();
    b.enable();
    settle_all(&[&a, &b]);
    assert_eq!(a.csl("FUTL2345")["title"], "fixed");
    assert_eq!(b.csl("FUTL2345")["title"], "fixed");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// date_added が長くても、作り主の印が受け手の上限を超えず、物が届く
#[test]
fn long_date_added_still_syncs() {
    let b0 = base("longdate");
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    let long = format!("2025-01-01 {}", "日".repeat(200));
    a.db.conn.execute("INSERT INTO items (key, csl, date_added) VALUES ('LONG2345', '{}', ?1)", [&long]).unwrap();
    a.enable();
    b.enable();
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items WHERE key = 'LONG2345'"), 1, "長い作り主の印で捨てられた");
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 1 台の未読の log は数本ずつ読んで書く（全部を持ってから書かない）
#[test]
fn unread_logs_are_read_in_batches() {
    let (b0, mut a, b) = pair("batches");
    for i in 0..20 {
        a.new_item(&format!("x{i}"));
        a.run();
    }
    carry(&a, &b);
    let r = b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 20);
    assert!(r.read_batches >= 3, "束の数 {}", r.read_batches);
    assert_marked(&a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 書けなかった物は、原因が消えた次の回の最後の試し直しで表に出る（相手の新しい行が届かない回も）
#[test]
fn stuck_object_is_written_on_the_next_run_after_cause_is_gone() {
    let (b0, _a, b) = pair("stuckupgrade");
    b.run();
    let c = clock_hex(now_ms() - 10_000);
    let o = format!("{FAKE}:{c}");
    let l1: Vec<String> = [("$new", json!(null)), ("date_added", json!("2026-01-01 00:00:00")), ("csl.title", json!("first"))]
        .iter()
        .map(|(f, v)| line("item", "UPGR2345", Some(&o), f, v.clone(), &c, FAKE))
        .collect();
    forge_log(&b.sd(), FAKE, 1, &l1);
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    exec(&b, "CREATE TRIGGER block_up BEFORE UPDATE ON items WHEN json_extract(NEW.csl, '$.title') = 'second' BEGIN SELECT RAISE(ABORT, 'blocked'); END;");
    let c2 = clock_hex(now_ms() - 5_000);
    forge_log(&b.sd(), FAKE, 2, &[line("item", "UPGR2345", Some(&o), "csl.title", json!("second"), &c2, FAKE)]);
    forge_device(&b.sd(), FAKE, 2);
    b.run();
    assert_eq!(b.count("SELECT stuck FROM sync_obj WHERE key = 'UPGR2345'"), 1);
    exec(&b, "DROP TRIGGER block_up");
    b.run();
    assert_eq!(b.csl("UPGR2345")["title"], "second");
    assert_eq!(b.count("SELECT stuck FROM sync_obj WHERE key = 'UPGR2345'"), 0);
    assert_marked(&_a);
    assert_marked(&b);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 他の Mac の記録が一時的に開けないだけなら飛ばした行に残さない・既にある同じ種類の行は、次に読めた回に片付ける
#[test]
fn transiently_unreadable_device_record_is_not_kept_as_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let (b0, mut a, b) = pair("transient-dev");
    a.new_item("x");
    a.run();
    carry(&a, &b);
    let id = a.sync_id();
    let file = format!("devices/{id}.json");
    let dev = b.sd().join(&file);
    let skipped = |m: &Mac| m.count(&format!("SELECT COUNT(*) FROM sync_skipped WHERE file = '{file}'"));
    std::fs::set_permissions(&dev, std::fs::Permissions::from_mode(0o000)).unwrap();
    b.run();
    std::fs::set_permissions(&dev, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(skipped(&b), 0, "開けないだけの記録を飛ばした行に残した");
    // 既にある一時的な読めなさの行（reason が「読めません: 」で始まる）は、読めた回に消える
    b.db
        .conn
        .execute(
            "INSERT INTO sync_skipped (device, file, line, reason) VALUES (?1, ?2, NULL, '読めません: 試験の一時的な失敗')",
            rusqlite::params![id, file],
        )
        .unwrap();
    // 片付けの対象でない行（壊れていた時の行・ログの行）は残る
    b.db
        .conn
        .execute(
            "INSERT INTO sync_skipped (device, file, line, reason) VALUES (?1, ?2, NULL, '解釈できない: 前の中身'), (?1, ?3, 1, '読めません: 前のログ')",
            rusqlite::params![id, file, format!("log/{id}/1.jsonl")],
        )
        .unwrap();
    b.run();
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM sync_skipped WHERE file = '{file}' AND reason LIKE '読めません%'")), 0, "読めた後も一時的な読めなさの行が残った");
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM sync_skipped WHERE device = '{id}' AND reason NOT LIKE '読めません: 試験%'")), 2, "片付けが対象でない行まで消した");
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 他の Mac の記録が壊れている（JSON として読めない）なら飛ばした行に残り、読み直しても消えない
#[test]
fn corrupt_device_record_is_kept_as_skipped() {
    let (b0, mut a, b) = pair("corrupt-dev");
    a.new_item("x");
    a.run();
    carry(&a, &b);
    let id = a.sync_id();
    let file = format!("devices/{id}.json");
    std::fs::write(b.sd().join(&file), b"{ not json").unwrap();
    let skipped = |m: &Mac| m.count(&format!("SELECT COUNT(*) FROM sync_skipped WHERE file = '{file}' AND reason LIKE '解釈できない%'"));
    b.run();
    assert_eq!(skipped(&b), 1, "壊れた記録を飛ばした行に残さなかった");
    b.run();
    assert_eq!(skipped(&b), 1);
    let _ = std::fs::remove_dir_all(&b0);
}
