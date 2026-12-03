//! 蔵書の同期: 往復・混ざり方・待ち・飛ばし・保留・衝突・巻き戻り・上限・切の間

mod dbsync_common;
use dbsync_common::*;
use openref_core::{dbsync, edit, tags};
use serde_json::json;

fn pair(tag: &str) -> (std::path::PathBuf, Mac, Mac) {
    let b0 = base(tag);
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    (b0, a, b)
}

/// A の変更が B に・B の変更が A に届き、控えと表が揃う
#[test]
fn roundtrip_two_macs() {
    let b0 = base("rt");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    let ka = a.new_item("from A");
    a.enable();
    b.enable();
    a.run();
    b.run();
    carry_all(&[&a, &b]);
    b.run();
    a.run();
    assert_eq!(b.csl(&ka)["title"], "from A");
    let kb = b.new_item("from B");
    b.run();
    carry(&b, &a);
    a.run();
    assert_eq!(a.csl(&kb)["title"], "from B");
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同じ item の別々の項目（DOI と volume）の変更が両方残る
#[test]
fn separate_fields_merge() {
    let (b0, mut a, mut b) = pair("fields");
    let k = a.new_item("t");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |c| {
        c.insert("DOI".into(), json!("10.1/x"));
    });
    b.set_csl(&k, |c| {
        c.insert("volume".into(), json!("12"));
    });
    settle_all(&[&a, &b]);
    for m in [&a, &b] {
        let c = m.csl(&k);
        assert_eq!(c["DOI"], "10.1/x", "{}", m.name);
        assert_eq!(c["volume"], "12", "{}", m.name);
    }
    assert_same(&[&a, &b]);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_conflict") + b.count("SELECT COUNT(*) FROM sync_conflict"), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同じ項目は新しい方が残り、負けた値は上書きされた変更に残る
#[test]
fn same_field_newer_wins_and_loser_recorded() {
    let (b0, mut a, mut b) = pair("lww");
    let k = a.new_item("t0");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("old A"));
    });
    std::thread::sleep(std::time::Duration::from_millis(20));
    b.set_csl(&k, |c| {
        c.insert("title".into(), json!("new B"));
    });
    settle_all(&[&a, &b]);
    assert_eq!(a.csl(&k)["title"], "new B");
    assert_eq!(b.csl(&k)["title"], "new B");
    let lost: String = a.db.conn.query_row("SELECT lost_value FROM sync_conflict WHERE field = 'csl.title'", [], |r| r.get(0)).unwrap();
    assert_eq!(lost, "\"old A\"");
    assert!(b.count("SELECT COUNT(*) FROM sync_conflict WHERE field = 'csl.title'") >= 1, "B にも負けた値が残る");
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 取り込んだ変更は自分の log に出て行かない（受けただけの回は何も出さない）
#[test]
fn imported_changes_are_not_republished() {
    let (b0, mut a, b) = pair("noecho");
    for i in 0..5 {
        a.new_item(&format!("t{i}"));
    }
    a.run();
    carry(&a, &b);
    let seq0 = outbox_seq(&b);
    let r = b.run();
    assert!(r.merged.applied > 0);
    assert_eq!(outbox_seq(&b), seq0, "取り込みで書いた行がトリガーで outbox に積まれた");
    assert!(r.published.is_empty() && r.packs.is_empty(), "取り込みだけの回が出した: {:?} {:?}", r.published, r.packs);
    assert_eq!(outbox_len(&b), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_out"), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 末尾の欠けたファイルで待ち、届いたら進む。番号の抜けで待ち、埋まったら進む
#[test]
fn waits_on_incomplete_and_gaps() {
    let (b0, mut a, b) = pair("wait");
    a.run();
    let mut keys = Vec::new();
    for i in 0..3 {
        keys.push(a.new_item(&format!("t{i}")));
        a.run();
    }
    let id = a.sync_id();
    let read = |m: &Mac| m.db.conn.query_row("SELECT COALESCE((SELECT seq FROM sync_read WHERE device = ?1), 0)", [&id], |r| r.get::<_, i64>(0)).unwrap();
    // 末尾の検査の行を欠いた log 1
    let l1 = std::fs::read(a.sd().join(format!("log/{id}/0000000001.jsonl"))).unwrap();
    let cut = &l1[..l1.len() - 10];
    std::fs::create_dir_all(b.sd().join(format!("log/{id}"))).unwrap();
    std::fs::write(b.sd().join(format!("log/{id}/0000000001.jsonl")), cut).unwrap();
    carry_if(&a, &b, |r| r.starts_with("devices/"));
    b.run();
    assert_eq!(read(&b), 0, "欠けたファイルで進んだ");
    std::fs::write(b.sd().join(format!("log/{id}/0000000001.jsonl")), &l1).unwrap();
    // 3 だけ届いて 2 が抜けている
    carry_if(&a, &b, |r| r.ends_with("0000000003.jsonl"));
    b.run();
    assert_eq!(read(&b), 1, "1 まで読み、2 の抜けで待つ");
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{}'", keys[2])), 0);
    carry(&a, &b);
    b.run();
    assert_eq!(read(&b), 3);
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{}'", keys[2])), 1);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 検査は通ったのに型の合わない行だけ飛ばして記録し、残りは混ぜる。CHECK に合わない値の物も飛ばして記録する
#[test]
fn bad_lines_are_skipped_and_recorded() {
    let (b0, _a, b) = pair("badline");
    b.run();
    let c = clock_hex(now_ms() - 1000);
    let o = format!("{FAKE}:{c}");
    let lines = vec![
        line("item", "GOOD2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("item", "GOOD2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
        line("item", "GOOD2345", Some(&o), "csl.title", json!("ok"), &c, FAKE),
        line("item", "GOOD2345", Some(&o), "starred", json!("yes"), &c, FAKE), // 型が違う
        "{not json".to_string(),
        line("item", "GOOD2345", Some(&o), "csl.volume", json!("3"), &c, FAKE),
        // 注釈の kind が CHECK に合わない
        line("attachment", "ATTX2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "$new", json!(null), &c, FAKE),
    ];
    forge_log(&b.sd(), FAKE, 1, &lines);
    forge_device(&b.sd(), FAKE, 1);
    let r = b.run();
    assert_eq!(r.merged.skipped, 2);
    let csl = b.csl("GOOD2345");
    assert_eq!(csl["title"], "ok");
    assert_eq!(csl["volume"], "3");
    assert!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE device = 'ffffffffffffffffffffffffffffffff'") >= 2);
    // 次の log: 添付（Library の中）と、kind の壊れた注釈
    std::fs::create_dir_all(b.lib().join("All Papers")).unwrap();
    std::fs::write(b.lib().join("All Papers/x.pdf"), b"%PDF").unwrap();
    let lines2 = vec![
        line("attachment", "ATTX2345", Some(&o), "item", json!("GOOD2345"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "kind", json!("pdf"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "path", json!("All Papers/x.pdf"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "attachment", json!("ATTX2345"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "author", json!("me"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "kind", json!("weird"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "date_added", json!("x"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "date_modified", json!("x"), &c, FAKE),
    ];
    forge_log(&b.sd(), FAKE, 2, &lines2);
    forge_device(&b.sd(), FAKE, 2);
    let r = b.run();
    assert_eq!(r.state, "ok");
    assert_eq!(b.count("SELECT COUNT(*) FROM attachments WHERE key = 'ATTX2345'"), 1, "添付は表に出る");
    assert_eq!(b.count("SELECT COUNT(*) FROM annotations"), 0, "CHECK に合わない注釈は表に出ない");
    assert!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE file = 'annotation:ANNX2345'") == 1);
    // 次の回も同じ所で全体が止まらない
    let r = b.run();
    assert_eq!(r.state, "ok");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 未来の時刻の行は保留され、時刻が来ると反映される。自分の時計が先に進んでいれば状態に出す
#[test]
fn future_lines_are_held_until_due() {
    let (b0, _a, b) = pair("future");
    b.run();
    let now = now_ms();
    let c = clock_hex(now + 3600 * 1000);
    let o = format!("{FAKE}:{c}");
    forge_log(
        &b.sd(),
        FAKE,
        1,
        &[
            line("item", "FUTR2345", Some(&o), "$new", json!(null), &c, FAKE),
            line("item", "FUTR2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
            line("item", "FUTR2345", Some(&o), "csl.title", json!("later"), &c, FAKE),
        ],
    );
    forge_device(&b.sd(), FAKE, 1);
    let r = b.run();
    assert_eq!(r.merged.held, 3);
    assert_eq!(b.count("SELECT COUNT(*) FROM items WHERE key = 'FUTR2345'"), 0);
    let s = dbsync::status(&b.db).unwrap();
    assert_eq!(s.held, 3);
    assert_eq!(s.held_by.get(FAKE).map(|x| x.0), Some(3), "時計がずれている Mac が状態に出ない");
    assert_eq!(s.clock_ahead_ms, 0, "保留した行で自分の時計を進めない");
    let r = b.run_at(now + 2 * 3600 * 1000);
    assert_eq!(r.state, "ok");
    assert_eq!(b.csl("FUTR2345")["title"], "later");
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_held"), 0);
    // 自分の時計が壁時計より先
    b.db.conn.execute("UPDATE sync_state SET hlc = ?1", [clock_hex(now + 3600 * 1000)]).unwrap();
    assert!(dbsync::status(&b.db).unwrap().clock_ahead_ms > 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同じ key で作り主の違う物: 作り主の字の小さい方が残り、他方は隔離。届く順に依らない
#[test]
fn key_collision_is_order_independent() {
    let b0 = base("collide");
    let macs: Vec<Mac> = ["A", "B", "C", "D"].iter().map(|n| Mac::new(&b0, n)).collect();
    for m in &macs {
        m.enable();
        m.run();
    }
    let (a, b, c, d) = (&macs[0], &macs[1], &macs[2], &macs[3]);
    exec(a, "INSERT INTO items (key, csl) VALUES ('SAME2345', '{\"title\":\"from A\"}')");
    std::thread::sleep(std::time::Duration::from_millis(5));
    exec(b, "INSERT INTO items (key, csl) VALUES ('SAME2345', '{\"title\":\"from B\"}')");
    a.run();
    b.run();
    // C は A → B の順、D は B → A の順
    carry(a, c);
    c.run();
    carry(b, c);
    c.run();
    carry(b, d);
    d.run();
    carry(a, d);
    d.run();
    let all: Vec<&Mac> = macs.iter().collect();
    settle_all(&all);
    assert_same(&all);
    let title = c.csl("SAME2345")["title"].clone();
    for m in &all {
        assert_eq!(m.csl("SAME2345")["title"], title, "{}", m.name);
        assert!(m.count("SELECT COUNT(*) FROM sync_quarantine WHERE key = 'SAME2345'") > 0, "{} に隔離が無い", m.name);
        assert_eq!(dbsync::status(&m.db).unwrap().quarantined, 1, "{}: 状態に止めた物が出ない", m.name);
    }
    let _ = std::fs::remove_dir_all(&b0);
}

/// 上限を超えたファイル（大きすぎる log・長すぎる行）は読まずに記録し、そこで待つ
#[test]
fn oversized_files_are_not_read() {
    let (b0, _a, b) = pair("limits");
    b.run();
    let big = "x".repeat(17 << 20);
    let p = b.sd().join(format!("log/{FAKE}/0000000001.jsonl"));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, &big).unwrap();
    forge_device(&b.sd(), FAKE, 1);
    b.run();
    assert!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE reason LIKE '大きすぎる%'") == 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_read WHERE device = 'ffffffffffffffffffffffffffffffff' AND seq > 0"), 0);
    // 長すぎる行（ファイルは上限の内）
    let c = clock_hex(now_ms());
    let long = line("item", "LONG2345", Some(&format!("{FAKE}:{c}")), "csl.title", json!("y".repeat(5 << 20)), &c, FAKE);
    forge_log(&b.sd(), FAKE, 1, &[long]);
    b.run();
    assert!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE reason LIKE '行が長すぎる%'") == 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_read WHERE device = 'ffffffffffffffffffffffffffffffff' AND seq > 0"), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// settings を変えても log に何も出ない。同期が切なら置き場にも outbox にも何も書かない
#[test]
fn settings_and_off_write_nothing() {
    let b0 = base("off");
    let mut off = Mac::new(&b0, "OFF");
    off.new_item("x");
    off.db.set_setting("ui_tabs", "[]").unwrap();
    assert_eq!(outbox_len(&off), 0);
    let r = dbsync::run(&off.db).unwrap();
    assert_eq!(r.state, "off");
    assert!(!off.sd().exists(), "切なのに置き場に _sync/ を作った");
    // 入の Mac: settings だけを変えた回は何も出さない
    let (b1, mut a, _b) = pair("settings");
    a.new_item("y");
    a.run();
    a.db.set_setting("ui_tabs", "[1]").unwrap();
    a.db.set_setting("update_last", "now").unwrap();
    assert_eq!(outbox_len(&a), 0);
    let r = a.run();
    assert!(r.published.is_empty() && r.packs.is_empty());
    let _ = std::fs::remove_dir_all(&b0);
    let _ = std::fs::remove_dir_all(&b1);
}

/// タグの改名と統合・所属の足す / 外す・ゴミ箱と戻すが届く
#[test]
fn tags_and_trash_roundtrip() {
    let (b0, mut a, b) = pair("tags");
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, "Alpha").unwrap();
    edit::add_tag(&a.db, &k, "Beta").unwrap();
    settle_all(&[&a, &b]);
    let alpha: i64 = a.db.conn.query_row("SELECT id FROM tags WHERE name = 'Alpha'", [], |r| r.get(0)).unwrap();
    let beta: i64 = a.db.conn.query_row("SELECT id FROM tags WHERE name = 'Beta'", [], |r| r.get(0)).unwrap();
    tags::update_tag(&a.db, alpha, Some("Gamma"), Some("#ff0000")).unwrap();
    tags::merge_tags(&a.db, &[beta], alpha).unwrap();
    edit::trash(&a.db, &k).unwrap();
    settle_all(&[&a, &b]);
    let names: Vec<String> = b.db.conn.prepare("SELECT name FROM tags").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    assert_eq!(names, vec!["Gamma"]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items WHERE deleted_at IS NOT NULL"), 1);
    edit::restore(&b.db, &k).unwrap();
    edit::remove_tag(&b.db, &k, "Gamma").unwrap();
    settle_all(&[&a, &b]);
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE deleted_at IS NULL"), 1);
    assert_eq!(a.count("SELECT COUNT(*) FROM item_tags"), 0);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 蔵書の表を `INSERT OR REPLACE` で書く口が無い（DELETE のトリガーが走らず同期の控えから漏れる）
#[test]
fn no_insert_or_replace_into_library_tables() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();
    fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else if e.path().extension().is_some_and(|x| x == "rs") {
                out.push(e.path());
            }
        }
    }
    let mut files = Vec::new();
    walk(&src, &mut files);
    let re_tables = dbsync::SYNCED_TABLES;
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        for t in re_tables {
            for pat in [format!("or replace into {t} "), format!("or replace into {t}("), format!("replace into {t} ")] {
                if text.contains(&pat) {
                    bad.push(format!("{}: {pat}", f.display()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
