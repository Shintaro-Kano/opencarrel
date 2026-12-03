//! 蔵書の同期: 置き換えて繋ぐ（この Mac の蔵書を外して置き場の蔵書だけにする）。相手に削除が 1 つも出ない・PDF のファイルを消さない・
//! 索引が壊れない・出せない条件では何も外さない・外した後で落ちても繋ぎ直せる

mod dbsync_common;
use dbsync_common::*;
use openref_core::annotate::{self, NewAnnotation};
use openref_core::{collections, dbsync, keys, tags};
use rusqlite::params;
use serde_json::json;
use std::path::{Path, PathBuf};

fn ann() -> NewAnnotation {
    NewAnnotation { kind: "highlight".into(), color: None, comment: Some("c".into()), page: Some(1), quote: None, prefix: None, suffix: None, author: "user".into() }
}

fn new_doi_item(m: &mut Mac, title: &str, doi: &str) -> String {
    openref_core::edit::create_manual(&mut m.db, &json!({"type": "article-journal", "title": title, "DOI": doi, "author": [{"family": "Rivera", "given": "Ana"}]})).unwrap()
}

/// 添付の行と本文（fulltext）を足す
fn attach(m: &Mac, item: &str, mode: &str, path: &Path, body: &str) -> String {
    let k = keys::new_key();
    let id = item_id(m, item);
    m.db.conn
        .execute("INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES (?1, ?2, 'pdf', ?3, ?4, 'abc')", params![k, id, mode, path.to_string_lossy()])
        .unwrap();
    let aid: i64 = m.db.conn.query_row("SELECT id FROM attachments WHERE key = ?1", [&k], |r| r.get(0)).unwrap();
    m.db.conn.execute("INSERT INTO fulltext (attachment_id, text) VALUES (?1, ?2)", params![aid, body]).unwrap();
    k
}

fn write_pdf(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"%PDF-1.4 test").unwrap();
}

/// A = 文献 30 件（フォルダ・タグ・注釈・ノート・置き場の Library の PDF つき）で同期を始めた Mac。PDF は B の置き場にも置く（クラウドが運ぶ）
fn build_a(b0: &Path, b_lib: &Path) -> Mac {
    build_a_with(b0, b_lib, false)
}

/// `hold` = A の置き場に、まだ何も読んでいない Mac の記録を置く（A は自分の log を片付けない = log が 1 番から残る）
fn build_a_with(b0: &Path, b_lib: &Path, hold: bool) -> Mac {
    let mut a = Mac::new(b0, "A");
    if hold {
        forge_device(&a.sd(), FAKE, 0);
    }
    let parent = collections::create_collection(&a.db, "Liver", None).unwrap();
    let child = collections::create_collection(&a.db, "HCC", Some(parent)).unwrap();
    let tag = tags::create_tag(&a.db, "read", Some("#ff0000")).unwrap();
    for i in 0..30 {
        let k = new_doi_item(&mut a, &format!("alphaword study {i}"), &format!("10.1000/r{i}"));
        if i % 3 == 0 {
            openref_core::edit::add_to_collection(&a.db, &k, if i % 2 == 0 { parent } else { child }).unwrap();
        }
        if i % 4 == 0 {
            tags::attach_tag(&a.db, &k, tag).unwrap();
        }
        if i < 6 {
            let name = format!("All Papers/a{i}.pdf");
            write_pdf(&a.lib().join(&name));
            write_pdf(&b_lib.join(&name));
            attach(&a, &k, "linked", &a.lib().join(&name), &format!("alphabody text {i}"));
            annotate::add_annotation(&a.db, &k, &ann()).unwrap();
            annotate::add_note(&a.db, &k, "user", &format!("note {i}")).unwrap();
        }
    }
    a.db.conn.execute("INSERT INTO saved_searches (name, query_json) VALUES ('alpha', '{}')", []).unwrap();
    a.enable();
    a.run();
    a
}

/// B = A と同じ DOI を 20 件含む別の蔵書 25 件（B 自身のフォルダ・タグ・注釈・ノート・3 つの置き方の PDF のファイルつき）
fn build_b(b0: &Path) -> (Mac, Vec<PathBuf>) {
    let mut b = Mac::new(b0, "B");
    let coll = collections::create_collection(&b.db, "Liver", None).unwrap();
    let sub = collections::create_collection(&b.db, "Bravo sub", Some(coll)).unwrap();
    let tag = tags::create_tag(&b.db, "todo", None).unwrap();
    let storage = b.app.join("storage");
    let outside = b0.join("B").join("elsewhere");
    let mut pdfs = Vec::new();
    for i in 0..25 {
        let doi = if i < 20 { format!("10.1000/r{i}") } else { format!("10.2000/b{i}") };
        let k = new_doi_item(&mut b, &format!("bravoword paper {i}"), &doi);
        openref_core::edit::add_to_collection(&b.db, &k, if i % 2 == 0 { coll } else { sub }).unwrap();
        tags::attach_tag(&b.db, &k, tag).unwrap();
        if i < 9 {
            let (mode, p) = match i % 3 {
                0 => ("linked", b.lib().join(format!("All Papers/b{i}.pdf"))),
                1 => ("managed", storage.join(format!("S{i}/b{i}.pdf"))),
                _ => ("linked", outside.join(format!("b{i}.pdf"))),
            };
            write_pdf(&p);
            attach(&b, &k, mode, &p, &format!("bravobody text {i}"));
            annotate::add_annotation(&b.db, &k, &ann()).unwrap();
            annotate::add_note(&b.db, &k, "user", "bravo note").unwrap();
            pdfs.push(p);
        }
    }
    b.db.conn.execute("INSERT INTO saved_searches (name, query_json) VALUES ('bravo', '{}')", []).unwrap();
    b.db.conn.execute("INSERT INTO retraction_flags (item_id, status) SELECT id, 'retracted' FROM items LIMIT 2", []).unwrap();
    (b, pdfs)
}

/// A と B（B はまだ同期していない）を作り、A の置き場のファイルを B の置き場へ運んだ所
fn setup(tag: &str) -> (PathBuf, Mac, Mac, Vec<PathBuf>) {
    let b0 = base(tag);
    let (b, pdfs) = build_b(&b0);
    let a = build_a(&b0, &b.lib());
    carry(&a, &b);
    (b0, a, b, pdfs)
}

const LIBRARY_TABLES: &[&str] = &["items", "collections", "collection_items", "tags", "item_tags", "attachments", "annotations", "notes", "saved_searches"];

fn counts(m: &Mac) -> Vec<i64> {
    LIBRARY_TABLES.iter().map(|t| m.count(&format!("SELECT COUNT(*) FROM {t}"))).collect()
}

fn fts_ok(m: &Mac) {
    m.db.conn.execute("INSERT INTO fulltext_fts(fulltext_fts, rank) VALUES('integrity-check', 1)", []).unwrap();
    m.db.conn.execute("INSERT INTO items_fts(items_fts, rank) VALUES('integrity-check', 1)", []).unwrap();
    let r: String = m.db.conn.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(r, "ok");
}

fn hits(m: &Mac, table: &str, word: &str) -> i64 {
    m.db.conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {table} MATCH ?1"), [word], |r| r.get(0)).unwrap()
}

/// A の置き場の log と pack に墓標・削除が 1 つも無い
fn no_deletes_in(m: &Mac) {
    for l in own_lines(m) {
        let f = l.get("f").and_then(|v| v.as_str()).unwrap_or("");
        assert!(f != "$del", "{}: 墓標が出ている {l}", m.name);
        assert!(!(f == "alive" && l.get("v") == Some(&json!(false))), "{}: 削除が出ている {l}", m.name);
    }
}

/// 置き換えて繋ぎ、外した後に止まっていない事を確かめる
fn replace_ok(m: &Mac) -> dbsync::ReplaceReport {
    let r = dbsync::enable_replace(&m.db).unwrap();
    assert!(r.stopped.is_none(), "外した後で止まった: {:?}", r.stopped);
    r
}

fn on(m: &Mac) -> bool {
    m.count("SELECT enabled FROM sync_gate") == 1
}

fn backups_of(m: &Mac, prefix: &str) -> Vec<PathBuf> {
    std::fs::read_dir(m.app.join("backup"))
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix)).collect())
        .unwrap_or_default()
}

fn backups(m: &Mac) -> Vec<PathBuf> {
    let mut v = backups_of(m, "pre-sync-");
    v.extend(backups_of(m, "pre-replace-"));
    v
}

/// 置き換えて繋ぐ: B は A と同じ 30 件・重複の候補 0・PDF のファイルは全部残る・A は 30 件のまま（削除が 1 つも届かない）・B に写し
#[test]
fn replace_joins_without_touching_the_other_mac() {
    let (b0, a, b, pdfs) = setup("replace");
    let pv = dbsync::preview(&b.db).unwrap();
    assert!(pv.sync_exists);
    assert_eq!(pv.replace_block, None, "置き換えを選べる");
    assert_eq!(pv.duplicates.len(), 20);
    let a_before = counts(&a);
    let a_tables = table_projection(&a.db, &a.lib());

    let r = replace_ok(&b);
    assert_eq!(r.removed.items, 25);
    assert_eq!(r.removed.collections, 2);
    assert_eq!(r.removed.attachments, 9);
    // 外した直後に控えは空のまま（出す物は enable が積む今の表 = 空）
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_obj"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
    // 写し = 外す前の B（25 件）
    let snap = r.backup.clone();
    assert_eq!(r.enable.as_ref().and_then(|e| e.backup.clone()).as_ref(), Some(&snap));
    assert!(snap.starts_with(b.app.join("backup")));
    let c = rusqlite::Connection::open(&snap).unwrap();
    assert_eq!(c.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0)).unwrap(), 25);
    assert!(snap.file_name().unwrap().to_string_lossy().starts_with("pre-replace-"), "{}", snap.display());
    assert_eq!(backups_of(&b, "pre-replace-").len(), 1, "写しは 1 本だけ取る");
    assert!(backups_of(&b, "pre-sync-").is_empty(), "enable が写しを取り直した");

    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 30);
    assert_same(&[&a, &b]);
    assert_eq!(dbsync::duplicates(&b.db).unwrap().len(), 0);
    assert_eq!(dbsync::status(&b.db).unwrap().duplicates, 0);
    // A の側: 30 件のまま・表も控えも変わらない・墓標が無い・B の log にも削除が無い
    assert_eq!(counts(&a), a_before);
    assert_eq!(table_projection(&a.db, &a.lib()), a_tables);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_obj WHERE tomb_clock IS NOT NULL"), 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_field WHERE kind IN ('tag', 'search') AND field = 'alive' AND value = 'false'"), 0);
    no_deletes_in(&a);
    no_deletes_in(&b);
    // PDF のファイルは全部残る
    for p in &pdfs {
        assert!(p.is_file(), "消えた {}", p.display());
    }
    // 索引: 外した文献の語は当たらず、取り込んだ蔵書の語は当たる
    fts_ok(&b);
    assert_eq!(hits(&b, "items_fts", "bravoword"), 0);
    assert_eq!(hits(&b, "fulltext_fts", "bravobody"), 0);
    assert_eq!(hits(&b, "items_fts", "alphaword"), 30);
    assert_eq!(openref_core::search::search(&b.db, "alphaword", 100).unwrap().len(), 30);
    assert!(openref_core::search::search(&b.db, "bravoword", 100).unwrap().is_empty());
    assert_eq!(b.count("SELECT COUNT(*) FROM creators_index"), 30);
    assert_eq!(b.count("SELECT COUNT(*) FROM retraction_flags"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM fulltext"), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

fn packs(m: &Mac) -> usize {
    std::fs::read_dir(m.sd().join("pack").join(m.sync_id())).map(|rd| rd.count()).unwrap_or(0)
}

/// 始めた直後（最初の出しは log だけ・pack は無い）の Mac の件数と同じ DOI の組を、繋ぐ前の下見が log から出す。
/// 何も変わらない回は何も出さない
#[test]
fn preview_counts_right_after_the_other_mac_started() {
    let (b0, a, b, _) = setup("fresh");
    assert_eq!(packs(&a), 0, "最初の出しは log");
    let r = a.run();
    assert!(r.packs.is_empty() && r.published.is_empty(), "何も変わらない回に出した: {:?} {:?}", r.packs, r.published);
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(pv.remote.len(), 1);
    assert!(pv.remote[0].counted);
    assert_eq!(pv.remote[0].pack, None);
    assert_eq!(pv.remote[0].counts.get("item"), Some(&30));
    assert_eq!(pv.duplicates.len(), 20);
    let _ = std::fs::remove_dir_all(&b0);
}

/// pack の無い Mac（log だけを出した）も、下見が log を読んで数える。上限を超えたら数えない
#[test]
fn preview_counts_from_logs_without_a_pack() {
    let b0 = base("logs");
    let (b, _) = build_b(&b0);
    let mut a = build_a_with(&b0, &b.lib(), true);
    let a_id = a.sync_id();
    let drop_packs = || {
        let _ = std::fs::remove_dir_all(b.sd().join("pack").join(&a_id));
    };
    let of_a = |pv: &dbsync::Preview| pv.remote.iter().find(|d| d.id == a_id).map(|d| (d.counted, d.pack, d.counts.get("item").copied())).unwrap();
    // 1 本を消して、手元で変えた分（1 件を外す・DOI を 1 つ変える）も log で運ぶ
    let gone: String = a.db.conn.query_row("SELECT key FROM items WHERE doi = '10.1000/r0'", [], |r| r.get(0)).unwrap();
    a.db.conn.execute("UPDATE items SET deleted_at = datetime('now') WHERE key = ?1", [&gone]).unwrap();
    openref_core::edit::purge(&a.db, &gone).unwrap();
    let k1: String = a.db.conn.query_row("SELECT key FROM items WHERE doi = '10.1000/r1'", [], |r| r.get(0)).unwrap();
    a.set_csl(&k1, |c| {
        c.insert("DOI".into(), json!("10.9999/changed"));
    });
    a.run();
    // もう 1 本（2 番の抜けの先に 3 番がある形を作る）
    a.db.conn.execute("INSERT INTO saved_searches (name, query_json) VALUES ('later', '{}')", []).unwrap();
    a.run();
    carry(&a, &b);
    drop_packs();
    assert!(b.sd().join("log").join(a.sync_id()).join("0000000003.jsonl").is_file());
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(of_a(&pv), (true, None, Some(29)), "log から数えない");
    assert_eq!(pv.duplicates.len(), 18, "外した文献と DOI を変えた文献は組にしない");
    // log の 1 番が無い（片付けた）= 数えない
    let log1 = b.sd().join("log").join(a.sync_id()).join("0000000001.jsonl");
    let saved = std::fs::read(&log1).unwrap();
    std::fs::remove_file(&log1).unwrap();
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(of_a(&pv), (false, None, None));
    assert!(pv.duplicates.is_empty());
    std::fs::write(&log1, saved).unwrap();
    // 抜け（2 番がまだ届いていない・その先はある）= 数えない
    let log2 = b.sd().join("log").join(a.sync_id()).join("0000000002.jsonl");
    let saved2 = std::fs::read(&log2).unwrap();
    std::fs::remove_file(&log2).unwrap();
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(of_a(&pv), (false, None, None), "抜けたまま数えた");
    // 記録が読めなくても、その先の番号が見えれば抜け
    let dev = b.sd().join("devices").join(format!("{}.json", a.sync_id()));
    let saved_dev = std::fs::read(&dev).unwrap();
    std::fs::write(&dev, b"{").unwrap();
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(of_a(&pv).0, false, "記録が読めないときに抜けを終わりと見た");
    std::fs::write(&log2, saved2).unwrap();
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(of_a(&pv), (true, None, Some(29)), "記録が読めなくても全部の log があれば数える");
    std::fs::write(&dev, saved_dev).unwrap();
    // 上限を超えた = 数えない
    for i in 0..dbsync::PREVIEW_LOGS {
        a.set_csl(&k1, |c| {
            c.insert("title".into(), json!(format!("edit {i}")));
        });
        a.run();
    }
    carry(&a, &b);
    drop_packs();
    let pv = dbsync::preview(&b.db).unwrap();
    assert!(!of_a(&pv).0, "上限を超えても数えた");
    assert!(pv.duplicates.is_empty());
    let _ = std::fs::remove_dir_all(&b0);
}

/// 合わせて繋ぐは両方の蔵書を残す: 55 件・重複の候補 20
#[test]
fn merge_join_keeps_both() {
    let (b0, a, b, _) = setup("merge");
    b.enable();
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 55);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 55);
    assert_eq!(dbsync::duplicates(&b.db).unwrap().len(), 20);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 一度同期した DB（やめた後を含む）には出さない・何も外さない
#[test]
fn refused_after_syncing_once() {
    let (b0, a, b, _) = setup("once");
    b.enable();
    settle_all(&[&a, &b]);
    dbsync::disable(&b.db).unwrap();
    let before = counts(&b);
    assert_eq!(dbsync::preview(&b.db).unwrap().replace_block.as_deref(), Some("synced_before"));
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    assert!(!on(&b));
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同期が入の間も出さない
#[test]
fn refused_while_enabled() {
    let (b0, _a, b, _) = setup("on");
    b.enable();
    let before = counts(&b);
    assert_eq!(dbsync::preview(&b.db).unwrap().replace_block.as_deref(), Some("enabled"));
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 置き場に他の Mac の記録が無ければ出さない
#[test]
fn refused_without_another_mac() {
    let b0 = base("alone");
    let (b, _) = build_b(&b0);
    let before = counts(&b);
    assert_eq!(dbsync::preview(&b.db).unwrap().replace_block.as_deref(), Some("no_other_mac"));
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    assert!(backups(&b).is_empty(), "写しも取らない");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 写しが取れなければ何も外さず、同期も切のまま
#[test]
fn refused_when_backup_fails() {
    let (b0, _a, b, _) = setup("nobackup");
    // backup の所にファイルを置く = フォルダを作れない
    std::fs::write(b.app.join("backup"), b"x").unwrap();
    let before = counts(&b);
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    assert!(!on(&b));
    assert_eq!(outbox_len(&b), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 外した直後・enable の前に落ちた → 空の蔵書で同期は切 → もう一度繋ぐと A の 30 件
#[test]
fn stop_after_remove_then_join_again() {
    let (b0, a, b, pdfs) = setup("crash");
    {
        let _g = dbsync::testing::stop_after_remove(b.app.join("openref.sqlite"));
        let r = dbsync::enable_replace(&b.db).expect("外した後の失敗は結果の stopped で返す");
        assert!(r.stopped.is_some() && r.enable.is_none());
        assert_eq!(r.removed.items, 25);
        assert!(r.backup.is_file());
    }
    assert_eq!(counts(&b), vec![0; LIBRARY_TABLES.len()]);
    assert!(!on(&b));
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_obj"), 0);
    assert_eq!(outbox_len(&b), 0);
    fts_ok(&b);
    // 空の蔵書・控えが空 = もう一度置き換えを選べる
    assert_eq!(dbsync::preview(&b.db).unwrap().replace_block, None);
    replace_ok(&b);
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 30);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 30);
    assert_same(&[&a, &b]);
    no_deletes_in(&a);
    for p in &pdfs {
        assert!(p.is_file());
    }
    let _ = std::fs::remove_dir_all(&b0);
}

/// 置き換えの前の写しは自動では消さず、pre-sync- の写しも押し出さない（どちらも、その後の enable の繰り返しでも）
#[test]
fn replace_backups_are_kept() {
    let (b0, _a, b, _) = setup("keepbk");
    let bdir = b.app.join("backup");
    std::fs::create_dir_all(&bdir).unwrap();
    for i in 0..5 {
        std::fs::write(bdir.join(format!("pre-replace-2000010{i}-000000.sqlite")), b"old").unwrap();
    }
    for i in 0..3 {
        std::fs::write(bdir.join(format!("pre-sync-2000010{i}-000000.sqlite")), b"old").unwrap();
    }
    replace_ok(&b);
    assert_eq!(backups_of(&b, "pre-replace-").len(), 6);
    assert_eq!(backups_of(&b, "pre-sync-").len(), 3, "pre-sync- の写しを押し出した・足した");
    for _ in 0..4 {
        dbsync::disable(&b.db).unwrap();
        b.enable();
    }
    assert_eq!(backups_of(&b, "pre-replace-").len(), 6, "入 / 切の繰り返しで置き換えの前の写しが消えた");
    assert_eq!(backups_of(&b, "pre-sync-").len(), 3);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 置き場の他の Mac の蔵書が空 = 選べず、何も外さない
#[test]
fn refused_when_the_other_library_is_empty() {
    let b0 = base("emptyother");
    let (b, _) = build_b(&b0);
    let a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    carry(&a, &b);
    let before = counts(&b);
    let pv = dbsync::preview(&b.db).unwrap();
    assert_eq!(pv.remote.len(), 1);
    assert_eq!(pv.replace_block.as_deref(), Some("remote_unknown"));
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    assert!(!on(&b));
    assert!(backups(&b).is_empty());
    let _ = std::fs::remove_dir_all(&b0);
}

/// 置き場の他の Mac の文献を数えられない（log の抜け・pack なし）= 選べず、何も外さない
#[test]
fn refused_when_the_other_library_cannot_be_counted() {
    let (b0, a, b, _) = setup("uncounted");
    std::fs::remove_file(b.sd().join("log").join(a.sync_id()).join("0000000001.jsonl")).unwrap();
    let before = counts(&b);
    let pv = dbsync::preview(&b.db).unwrap();
    assert!(!pv.remote[0].counted);
    assert_eq!(pv.replace_block.as_deref(), Some("remote_unknown"));
    assert!(dbsync::enable_replace(&b.db).is_err());
    assert_eq!(counts(&b), before);
    assert!(!on(&b));
    assert!(backups(&b).is_empty());
    let _ = std::fs::remove_dir_all(&b0);
}

/// 外した後に同期を始められない（置き場の tmp がファイル）= Err でなく stopped で返る（蔵書は空・同期は切・写しはある）。
/// 外す前の失敗は Err（何も変えていない）。直せばもう一度繋げる
#[test]
fn enable_failure_after_remove_is_reported_as_stopped() {
    let (b0, a, b, _) = setup("enablefail");
    let tmp = b.sd().join("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::write(&tmp, b"x").unwrap();
    assert_eq!(dbsync::preview(&b.db).unwrap().replace_block, None);
    let r = dbsync::enable_replace(&b.db).expect("外した後の失敗は Err にしない");
    let why = r.stopped.clone().expect("外した後で止まった事が分からない");
    assert!(!why.is_empty());
    assert!(r.enable.is_none());
    assert_eq!(r.removed.items, 25);
    assert!(r.backup.is_file() && r.backup.file_name().unwrap().to_string_lossy().starts_with("pre-replace-"));
    assert_eq!(counts(&b), vec![0; LIBRARY_TABLES.len()]);
    assert!(!on(&b));
    assert_eq!(outbox_len(&b), 0);
    // 直してもう一度繋ぐ
    std::fs::remove_file(&tmp).unwrap();
    replace_ok(&b);
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 30);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 移行の記録と settings は残す
#[test]
fn keeps_import_records_and_settings() {
    let (b0, _a, b, _) = setup("keep");
    b.db.conn.execute("INSERT INTO import_sources (id, format) VALUES ('src1', 'zotero')", []).unwrap();
    b.db.set_setting("pdf_write_mode", "managed").unwrap();
    replace_ok(&b);
    assert_eq!(b.count("SELECT COUNT(*) FROM import_sources"), 1);
    assert_eq!(b.db.setting("pdf_write_mode").unwrap().as_deref(), Some("managed"));
    let _ = std::fs::remove_dir_all(&b0);
}

/// 手で回す試験の下ごしらえ: env `OPENREF_REPLACE_FIXTURE_DIR` のフォルダに A（同期を始めた 30 件）と B（まだ同期していない 25 件）を作って残す。
/// B の置き場は A の置き場を指す symlink（同じフォルダを別の絶対パスで）。CLI の `dbsync enable --replace` を B の DB に当てて確かめる
#[test]
#[ignore]
fn manual_replace_fixture() {
    let Some(dir) = std::env::var_os("OPENREF_REPLACE_FIXTURE_DIR").map(PathBuf::from) else { return };
    assert!(!dir.exists(), "空のフォルダを渡す");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let (b, _) = build_b(&dir);
    let a = build_a(&dir, &b.lib());
    // B の置き場を A の置き場への symlink に替える（B の Library の PDF は A の置き場へ移す）
    let shared = dir.join("B").join("OpenCarrel-link");
    std::os::unix::fs::symlink(&a.root, &shared).unwrap();
    for e in std::fs::read_dir(b.lib().join("All Papers")).unwrap().flatten() {
        let to = a.lib().join("All Papers").join(e.file_name());
        if !to.exists() {
            std::fs::rename(e.path(), &to).unwrap();
        }
    }
    let old = b.lib().to_string_lossy().to_string();
    let new = shared.join("Library").to_string_lossy().to_string();
    b.db.conn.execute("UPDATE attachments SET path = replace(path, ?1, ?2)", params![old, new]).unwrap();
    b.db.set_setting(openref_core::carrel_root::KEY_ROOT, &shared.to_string_lossy()).unwrap();
}
