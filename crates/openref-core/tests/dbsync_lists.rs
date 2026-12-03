//! 蔵書の同期の窓の一覧: 上書きされた変更を既存の書き込み口で戻すと相手に届く・重複の候補を片方ゴミ箱へ・
//! 止まった物の理由・一覧の件数が状態の件数と合う・走っている最中の回は同期をやめた後に置き場へ出さない

mod dbsync_common;
use dbsync_common::*;
use openref_core::{annotate, collections, dbsync, edit, tags};
use serde_json::{json, Value};
use std::time::Duration;

fn gap() {
    std::thread::sleep(Duration::from_millis(15));
}

/// a と b に同じ項目を別々に変えさせ（b が後）、揃える。戻り値 = a の上書きされた変更のうち `field` の行
fn race(a: &Mac, b: &Mac, field: &str, edit_a: impl FnOnce(&Mac), edit_b: impl FnOnce(&Mac)) -> dbsync::ConflictRow {
    race3(a, b, field, |_| {}, edit_a, edit_b)
}

/// 真偽の項目は値が 2 つしかない = b が先に 1 回変えて出し（a には届けない）、a が変え、b がもう 1 回変える
/// （a から見て b の 2 回目は a の値を上書きした変更）
fn race3(a: &Mac, b: &Mac, field: &str, b_first: impl FnOnce(&Mac), edit_a: impl FnOnce(&Mac), edit_b: impl FnOnce(&Mac)) -> dbsync::ConflictRow {
    settle_all(&[a, b]);
    b_first(b);
    b.run();
    gap();
    edit_a(a);
    gap();
    edit_b(b);
    a.run();
    b.run();
    settle_all(&[a, b]);
    let rows = dbsync::conflicts(&a.db).unwrap();
    let hit: Vec<_> = rows.into_iter().filter(|r| r.field == field).collect();
    assert_eq!(hit.len(), 1, "負けた側に上書きされた変更が 1 行ない: {field}");
    hit.into_iter().next().unwrap()
}

/// 戻して揃え、b に負けた値が届いたこと・どちらの一覧からも消えたこと
fn restore_and_check(a: &Mac, b: &Mac, row: &dbsync::ConflictRow) {
    assert!(row.restore_blocked.is_none(), "戻せるはずの項目が戻せない: {:?}", row.restore_blocked);
    assert_eq!(dbsync::status(&a.db).unwrap().conflicts as usize, dbsync::conflicts(&a.db).unwrap().len(), "一覧の件数が状態の件数と合わない");
    dbsync::restore_conflict(&a.db, row.id).unwrap();
    assert!(dbsync::conflicts(&a.db).unwrap().iter().all(|r| r.id != row.id), "戻した行が片付かない");
    settle_all(&[a, b]);
    assert!(dbsync::conflicts(&a.db).unwrap().iter().all(|r| r.field != row.field), "a に同じ項目の行が残った");
    assert!(dbsync::conflicts(&b.db).unwrap().iter().all(|r| r.field != row.field), "揃った後も b に行が残った");
    assert_same(&[a, b]);
}

#[test]
fn restoring_a_title_reaches_the_other_mac() {
    let b0 = base("lists-title");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("original");
    let row = race(
        &a,
        &b,
        "csl.title",
        |m| {
            let mut c = m.csl(&k);
            c["title"] = json!("from A");
            c["volume"] = json!("7");
            openref_core::edit::update_csl(&mut conn2(m), &k, &c).unwrap();
        },
        |m| {
            let mut c = m.csl(&k);
            c["title"] = json!("from B");
            openref_core::edit::update_csl(&mut conn2(m), &k, &c).unwrap();
        },
    );
    assert_eq!(row.lost, json!("from A"));
    assert_eq!(row.current, json!("from B"));
    assert_eq!(row.object, "from B");
    assert_eq!(row.label.kind, "csl");
    assert_eq!(row.label.name, "title");
    assert_eq!(row.item_key.as_deref(), Some(k.as_str()));
    assert!(row.device_me, "負けた値を書いたのは a 自身");
    // b の側の行は、相手（a）の値が負けた行 = Mac の表示名が出る
    let rb = dbsync::conflicts(&b.db).unwrap();
    assert!(rb.iter().any(|r| r.field == "csl.title" && !r.device_me && r.device.starts_with("Mac ")), "{rb:?}");
    restore_and_check(&a, &b, &row);
    assert_eq!(b.csl(&k)["title"], "from A", "戻した値が相手に届かない");
    // 1 つの鍵だけを戻す = 他の鍵（a が同時に変えて勝った巻 = 7）を巻き戻さない
    assert_eq!(b.csl(&k)["volume"], "7");
    assert_eq!(a.csl(&k)["volume"], "7");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同じ DB の別の接続（`update_csl` は `&mut Db` を取る）
fn conn2(m: &Mac) -> openref_core::Db {
    openref_core::Db::open(&m.app.join("openref.sqlite")).unwrap()
}

#[test]
fn restoring_tag_membership_reaches_the_other_mac() {
    let b0 = base("lists-tag");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, "Review").unwrap();
    let row = race3(
        &a,
        &b,
        "tag:review",
        |m| edit::remove_tag(&m.db, &k, "Review").unwrap(),
        |m| edit::remove_tag(&m.db, &k, "Review").unwrap(),
        |m| edit::add_tag(&m.db, &k, "Review").unwrap(),
    );
    assert_eq!(row.lost, json!(false));
    assert_eq!(row.current, json!(true));
    assert_eq!(row.label.kind, "tag");
    assert_eq!(row.label.name, "Review");
    restore_and_check(&a, &b, &row);
    let n = |m: &Mac| m.count(&format!("SELECT COUNT(*) FROM item_tags it JOIN items i ON i.id = it.item_id WHERE i.key = '{k}'"));
    assert_eq!(n(&b), 0, "戻した所属（外す）が相手に届かない");
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn restoring_folder_membership_reaches_the_other_mac() {
    let b0 = base("lists-col");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    let cid = collections::create_collection(&a.db, "Reading", None).unwrap();
    edit::add_to_collection(&a.db, &k, cid).unwrap();
    let ck = coll_key(&a, cid);
    settle_all(&[&a, &b]);
    let row = race3(
        &a,
        &b,
        &format!("col:{ck}"),
        |m| edit::remove_from_collection(&m.db, &k, coll_id(m, &ck).unwrap()).unwrap(),
        |m| edit::remove_from_collection(&m.db, &k, coll_id(m, &ck).unwrap()).unwrap(),
        |m| edit::add_to_collection(&m.db, &k, coll_id(m, &ck).unwrap()).unwrap(),
    );
    assert_eq!(row.label.kind, "col");
    assert_eq!(row.label.name, "Reading");
    restore_and_check(&a, &b, &row);
    let n = |m: &Mac| m.count(&format!("SELECT COUNT(*) FROM collection_items ci JOIN items i ON i.id = ci.item_id WHERE i.key = '{k}'"));
    assert_eq!(n(&b), 0, "戻した所属（外す）が相手に届かない");
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn restoring_star_reaches_the_other_mac() {
    let b0 = base("lists-star");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    let row = race3(
        &a,
        &b,
        "starred",
        |m| edit::set_starred(&m.db, &k, true).unwrap(),
        |m| edit::set_starred(&m.db, &k, true).unwrap(),
        |m| edit::set_starred(&m.db, &k, false).unwrap(),
    );
    assert_eq!(row.lost, json!(true));
    restore_and_check(&a, &b, &row);
    assert_eq!(b.count(&format!("SELECT starred FROM items WHERE key = '{k}'")), 1, "戻した星が相手に届かない");
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn restoring_note_body_reaches_the_other_mac() {
    let b0 = base("lists-note");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    let nk = annotate::add_note(&a.db, &k, "me", "first").unwrap();
    let long = "A の本文。".repeat(200);
    let long2 = long.clone();
    let row = race(&a, &b, "content_md", move |m| annotate::update_note(&m.db, &nk, &long2).unwrap(), |m| {
        let nk: String = m.db.conn.query_row("SELECT key FROM notes", [], |r| r.get(0)).unwrap();
        annotate::update_note(&m.db, &nk, "B の本文").unwrap();
    });
    assert_eq!(row.kind, "note");
    assert_eq!(row.object, "t", "ノートの物の名前が文献の題名でない");
    assert_eq!(row.item_key.as_deref(), Some(k.as_str()));
    restore_and_check(&a, &b, &row);
    let body: String = b.db.conn.query_row("SELECT content_md FROM notes", [], |r| r.get(0)).unwrap();
    assert_eq!(body, long, "戻したノートの本文が相手に届かない");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 戻せない項目はボタンを出さない理由を持つ・物が消えたら「もう蔵書にありません」・片付けるは行を消すだけ
#[test]
fn unrestorable_rows_say_why_and_dismiss_only_deletes_rows() {
    let b0 = base("lists-blocked");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    let tid = tags::create_tag(&a.db, "Color", Some("#ff0000")).unwrap();
    edit::add_tag(&a.db, &k, "Color").unwrap();
    settle_all(&[&a, &b]);
    // 保存した検索 = 戻す口が無い項目（表に直に置く）
    exec(&a, "INSERT INTO saved_searches (name, query_json) VALUES ('S', '{\"q\":\"a\"}')");
    settle_all(&[&a, &b]);
    exec(&a, "UPDATE saved_searches SET query_json = '{\"q\":\"from A\"}' WHERE name = 'S'");
    tags::update_tag(&a.db, tid, None, Some("#00ff00")).unwrap();
    gap();
    exec(&b, "UPDATE saved_searches SET query_json = '{\"q\":\"from B\"}' WHERE name = 'S'");
    let tb: i64 = b.count("SELECT id FROM tags WHERE name = 'Color'");
    tags::update_tag(&b.db, tb, None, Some("#0000ff")).unwrap();
    a.run();
    b.run();
    settle_all(&[&a, &b]);
    let rows = dbsync::conflicts(&a.db).unwrap();
    let s = rows.iter().find(|r| r.kind == "search").expect("保存した検索の行が無い");
    assert_eq!(s.restore_blocked.as_deref(), Some("no_way"));
    assert!(dbsync::restore_conflict(&a.db, s.id).is_err(), "戻す口の無い項目を戻した");
    let c = rows.iter().find(|r| r.kind == "tag" && r.field == "color").expect("タグの色の行が無い");
    assert!(c.restore_blocked.is_none());
    // タグを消す → 物が消えた行は戻せない
    tags::delete_tag(&a.db, tid).unwrap();
    let rows = dbsync::conflicts(&a.db).unwrap();
    let c = rows.iter().find(|r| r.kind == "tag" && r.field == "color").unwrap();
    assert_eq!(c.restore_blocked.as_deref(), Some("gone"));
    // 片付ける（1 行）→ 行だけが消える（表は変わらない）
    let before = b.count("SELECT COUNT(*) FROM saved_searches");
    assert_eq!(dbsync::dismiss_conflicts(&a.db, Some(&[s.id])).unwrap(), 1);
    assert!(dbsync::conflicts(&a.db).unwrap().iter().all(|r| r.id != s.id));
    // 全部
    dbsync::dismiss_conflicts(&a.db, None).unwrap();
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_conflict"), 0);
    assert_eq!(dbsync::status(&a.db).unwrap().conflicts, 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM saved_searches"), before);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 読めない・項目の型に合わない負けた値は戻せない（`bad_value`）。戻すを断り、CSL の鍵も表も変えない。件数は一覧と合う。
/// 蔵書に入りうる形（ISSN・ISBN・keyword の字の配列・EDTF の字の日付）は戻せる
#[test]
fn unreadable_or_mistyped_lost_values_cannot_be_restored() {
    let b0 = base("lists-badvalue");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    let k = a.new_item("今の題名");
    a.run();
    let dev = "f".repeat(32);
    let put = |field: &str, lost: &str| -> i64 {
        a.db.conn
            .execute(
                "INSERT INTO sync_conflict (kind, key, field, lost_value, lost_clock, lost_device, won_clock, won_device)
                 VALUES ('item', ?1, ?2, ?3, '0000000000000001', ?4, '0000000000000002', ?4)",
                rusqlite::params![k, field, lost, dev],
            )
            .unwrap();
        a.db.conn.last_insert_rowid()
    };
    let bad = [
        put("csl.title", "{読めない"),
        put("csl.title", r#"["配列の", "題名"]"#),
        put("csl.author", r#""字の著者""#),
        put("csl.title", r#"{"物の":"題名"}"#),
        put("csl.volume", r#"["1", "2"]"#),
        put("csl.ISSN", r#"[{"物の":"ISSN"}]"#),
        put("csl.keyword", r#"{"物の":"キーワード"}"#),
        put("csl.issued", "2020"),
        put("csl.issued", "[2020]"),
        put("starred", r#""yes""#),
        put("deleted_at", r#""あした""#),
        put("deleted_at", "123"),
        put("deleted_at", r#""123""#),
    ];
    let good = [
        put("csl.title", r#""古い題名""#),
        put("deleted_at", r#""2026-01-02 03:04:05""#),
        put("csl.volume", "12"),
        put("csl.ISSN", r#"["1234-5678", "8765-4321"]"#),
        put("csl.ISSN", r#""1234-5678""#),
        put("csl.ISBN", r#"["9784000000000"]"#),
        put("csl.keyword", r#"["肝", "胆道"]"#),
        put("csl.issued", r#""2020-05""#),
        put("csl.issued", r#"{"literal": "2020 年春"}"#),
        put("csl.issued", r#"{"date-parts": [[2020, 5]]}"#),
    ];
    let rows = dbsync::conflicts(&a.db).unwrap();
    for id in bad {
        let r = rows.iter().find(|r| r.id == id).expect("行が一覧に無い");
        assert_eq!(r.restore_blocked.as_deref(), Some("bad_value"), "{} = {} を戻せる物にした", r.field, r.lost);
    }
    let unreadable = rows.iter().find(|r| r.id == bad[0]).unwrap();
    assert_eq!(unreadable.lost, json!("{読めない"), "読めない値を記録の字のまま出さない");
    for id in good {
        let r = rows.iter().find(|r| r.id == id).expect("行が一覧に無い");
        assert!(r.restore_blocked.is_none(), "{} = {} を戻せない物にした: {:?}", r.field, r.lost, r.restore_blocked);
    }
    assert_eq!(dbsync::status(&a.db).unwrap().conflicts, rows.len() as i64, "状態の件数が一覧と合わない");
    let csl = a.csl(&k);
    for id in bad {
        let e = dbsync::restore_conflict(&a.db, id).expect_err("読めない・型の合わない値を戻した");
        assert!(e.to_string().contains("上書きされた値が読めないか"), "理由が違う: {e}");
    }
    assert_eq!(a.csl(&k), csl, "戻すを断ったのに CSL が変わった");
    assert_eq!(a.count("SELECT starred FROM items"), 0);
    assert_eq!(a.count("SELECT deleted_at IS NULL FROM items"), 1);
    dbsync::restore_conflict(&a.db, good[0]).unwrap();
    assert_eq!(a.csl(&k)["title"], json!("古い題名"));
    dbsync::restore_conflict(&a.db, good[3]).unwrap();
    assert_eq!(a.csl(&k)["ISSN"], json!(["1234-5678", "8765-4321"]), "字の配列の ISSN に戻らない");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 同期が切の間は、一覧を読んでも控えの表（sync_conflict）を書かず、戻す・片付けるは断る
#[test]
fn lists_write_nothing_while_off() {
    let b0 = base("lists-off");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    let row = race3(
        &a,
        &b,
        "starred",
        |m| edit::set_starred(&m.db, &k, true).unwrap(),
        |m| edit::set_starred(&m.db, &k, true).unwrap(),
        |m| edit::set_starred(&m.db, &k, false).unwrap(),
    );
    dbsync::disable(&a.db).unwrap();
    // 揃った行（今の値が負けた値と同じ）を作る
    edit::set_starred(&a.db, &k, true).unwrap();
    let n = a.count("SELECT COUNT(*) FROM sync_conflict");
    assert!(dbsync::conflicts(&a.db).unwrap().is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_conflict"), n, "切の間に控えの表を書いた");
    assert!(dbsync::restore_conflict(&a.db, row.id).is_err());
    assert!(dbsync::dismiss_conflicts(&a.db, None).is_err());
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn duplicate_candidates_and_trashing_one_side() {
    let b0 = base("lists-dup");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    settle_all(&[&a, &b]);
    let ka = openref_core::edit::create_manual(&mut a.db, &json!({"type": "article-journal", "title": "Same paper", "DOI": "10.5555/Dup.Test"})).unwrap();
    let kb = openref_core::edit::create_manual(&mut b.db, &json!({"type": "article-journal", "title": "Same paper (B)", "DOI": "10.5555/dup.test"})).unwrap();
    settle_all(&[&a, &b]);
    for m in [&a, &b] {
        let g = dbsync::duplicates(&m.db).unwrap();
        assert_eq!(g.len(), 1, "{}: 重複の候補が 1 組でない", m.name);
        assert_eq!(g[0].by, "doi");
        assert_eq!(g[0].value, "10.5555/dup.test");
        let keys: Vec<&str> = g[0].items.iter().map(|i| i.key.as_str()).collect();
        assert!(keys.contains(&ka.as_str()) && keys.contains(&kb.as_str()));
        assert_eq!(dbsync::status(&m.db).unwrap().duplicates, 1, "{}: 状態の件数が一覧と合わない", m.name);
        assert_eq!(m.count("SELECT COUNT(*) FROM items WHERE deleted_at IS NULL"), 2, "自動で統合した");
    }
    // 片方をゴミ箱へ（既存のゴミ箱の操作）→ 一覧から消え、相手にも届く
    edit::trash(&a.db, &kb).unwrap();
    assert!(dbsync::duplicates(&a.db).unwrap().is_empty());
    settle_all(&[&a, &b]);
    assert!(dbsync::duplicates(&b.db).unwrap().is_empty(), "ゴミ箱へ移したのが相手に届かない");
    assert_eq!(dbsync::status(&b.db).unwrap().duplicates, 0);
    assert_eq!(b.count(&format!("SELECT deleted_at IS NOT NULL FROM items WHERE key = '{kb}'")), 1);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 止まった物: key の衝突（隔離）・表に書けない物・飛ばした行が、理由つきで一覧に出て、件数が状態と合う
#[test]
fn stopped_lists_quarantine_stuck_and_skipped_with_reasons() {
    let b0 = base("lists-stopped");
    let a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    exec(&a, "INSERT INTO items (key, csl) VALUES ('SAME2345', '{\"title\":\"mine\"}')");
    a.run();
    let o = format!("{FAKE}:{}", clock_hex(1));
    let c = clock_hex(now_ms() - 1000);
    let oz = format!("{FAKE}:{}", clock_hex(now_ms() - 2000));
    let lines = vec![
        // key の衝突: 作り主の字が大きい = 隔離される側
        line("item", "SAME2345", Some(&oz), "$new", json!(null), &c, FAKE),
        line("item", "SAME2345", Some(&oz), "csl.title", json!("theirs"), &c, FAKE),
        // 表に書けない物: CHECK に合わない注釈
        line("item", "GOOD2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("item", "GOOD2345", Some(&o), "csl.title", json!("ok"), &c, FAKE),
        line("item", "GOOD2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
        // 飛ばす行: 型が違う・字が JSON でない
        line("item", "GOOD2345", Some(&o), "starred", json!("yes"), &c, FAKE),
        "{not json".to_string(),
    ];
    forge_log(&a.sd(), FAKE, 1, &lines);
    std::fs::create_dir_all(a.lib().join("All Papers")).unwrap();
    std::fs::write(a.lib().join("All Papers/x.pdf"), b"%PDF").unwrap();
    let lines2 = vec![
        line("attachment", "ATTX2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "item", json!("GOOD2345"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "kind", json!("pdf"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "path", json!("All Papers/x.pdf"), &c, FAKE),
        line("attachment", "ATTX2345", Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "$new", json!(null), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "attachment", json!("ATTX2345"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "author", json!("me"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "kind", json!("weird"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "date_added", json!("x"), &c, FAKE),
        line("annotation", "ANNX2345", Some(&o), "date_modified", json!("x"), &c, FAKE),
    ];
    forge_log(&a.sd(), FAKE, 2, &lines2);
    forge_device(&a.sd(), FAKE, 2);
    a.run();
    a.run();
    let st = dbsync::status(&a.db).unwrap();
    let s = dbsync::stopped(&a.db).unwrap();
    assert_eq!(s.quarantined.len() as i64, st.quarantined, "隔離の件数が状態と合わない");
    assert_eq!(s.stuck.len() as i64, st.stuck, "表に書けない物の件数が状態と合わない");
    assert_eq!(s.skipped_total, st.skipped, "飛ばした行の件数が状態と合わない");
    assert_eq!(s.skipped.iter().map(|g| g.count).sum::<i64>(), st.skipped);
    let q = s.quarantined.iter().find(|x| x.key == "SAME2345").expect("key の衝突が一覧に無い");
    assert_eq!(q.reason, "collision");
    assert_eq!(q.lines, Some(2));
    assert_eq!(q.name, "theirs");
    let k = s.stuck.iter().find(|x| x.key == "ANNX2345").expect("表に書けない注釈が一覧に無い");
    assert_eq!(k.reason, "unwritable");
    assert!(k.detail.as_deref().is_some_and(|d| d.contains("CHECK")), "{:?}", k.detail);
    assert_eq!(k.name, "ok", "注釈の物の名前が文献の題名でない");
    assert_eq!(k.hint.as_deref(), Some("retry"));
    let parse = s.skipped.iter().find(|g| g.reason == "行を解釈できない").expect("解釈できない行のまとまりが無い");
    assert_eq!(parse.hint.as_deref(), Some("newer"));
    assert!(parse.rows.iter().all(|r| r.device == "Mac F" && !r.device_me), "{:?}", parse.rows);
    assert!(s.skipped.iter().any(|g| g.reason.contains("starred")), "型の違う行が無い: {:?}", s.skipped.iter().map(|g| &g.reason).collect::<Vec<_>>());
    // 一覧は見るだけ（DB に書かない）
    let v0: i64 = a.count("PRAGMA data_version");
    let t0 = a.count("SELECT total_changes()");
    let _ = dbsync::stopped(&a.db).unwrap();
    let _ = dbsync::duplicates(&a.db).unwrap();
    assert_eq!(a.count("SELECT total_changes()"), t0, "止まった物の一覧が DB を書いた");
    assert_eq!(a.count("PRAGMA data_version"), v0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 走っている最中の回（大きい取り込み）の途中で別の接続が同期をやめると、その回はやめた後に置き場へ何も出さない
#[test]
fn a_running_cycle_publishes_nothing_after_disable() {
    let b0 = base("lists-halt");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.run();
    // 手元の変更（この回の終わりに log として出るはずの物）
    for i in 0..20 {
        a.new_item(&format!("local {i}"));
    }
    // 他の Mac の大きい pack（取り込みが 2000 行ごとの多くのトランザクションになる）
    let c = clock_hex(now_ms() - 1000);
    let mut lines: Vec<String> = Vec::new();
    for i in 0..30_000 {
        let k = format!("P{:07}", i);
        let o = format!("{FAKE}:{}", clock_hex(1));
        lines.push(line("item", &k, Some(&o), "$new", Value::Null, &c, FAKE));
        lines.push(line("item", &k, Some(&o), "csl.title", json!(format!("remote {i}")), &c, FAKE));
        lines.push(line("item", &k, Some(&o), "date_added", json!("2026-01-01 00:00:00"), &c, FAKE));
    }
    forge_pack(&a.sd(), FAKE, 40, json!({ FAKE: 40 }), &lines);
    forge_device(&a.sd(), FAKE, 40);
    let path = a.app.join("openref.sqlite");
    let runner = std::thread::spawn(move || {
        let db = openref_core::Db::open(&path).unwrap();
        let r = dbsync::run(&db).unwrap();
        (r.state, r.reason, r.merged.applied)
    });
    // 取り込みが始まる（items が増え始める）のを待ってからやめる
    let t0 = std::time::Instant::now();
    while a.count("SELECT COUNT(*) FROM sync_obj WHERE key LIKE 'P%'") == 0 {
        assert!(!runner.is_finished(), "取り込みが始まる前に回が終わった: {:?}", runner.join().unwrap());
        assert!(t0.elapsed() < Duration::from_secs(60), "取り込みが始まらない");
        std::thread::sleep(Duration::from_millis(5));
    }
    // 取り込みの 1 束（2000 行）が書きの鍵を持つ間は待つ（試験の build は遅い = busy_timeout を超えうる）
    while let Err(e) = dbsync::disable(&a.db) {
        assert!(t0.elapsed() < Duration::from_secs(120), "やめられない: {e}");
    }
    let after_disable = sync_files(&a);
    let rep = runner.join().unwrap();
    assert_eq!(rep.0, "off", "やめた後も回が最後まで走った: {rep:?}");
    assert!(a.count("SELECT COUNT(*) FROM sync_obj WHERE key LIKE 'P%'") < 30_000, "前提: 取り込みの途中でやめていない");
    assert_eq!(sync_files(&a), after_disable, "同期をやめた後に置き場のファイルが増えた");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 実際の 2 つの DB で照合する（手で回す）: 2 つの DB（`OPENREF_DBSYNC_REAL_A` / `_B`）が 1 つの置き場のフォルダを別の絶対パス
/// （`OPENREF_DBSYNC_REAL_ROOT_A` / `_B`）で使い、運び手なしで同期する。負けた側で題名・タグ・フォルダ・星・ノートの本文を
/// 戻すと相手に届く・同じ DOI の組を片方ゴミ箱へ移すと相手の候補からも消える
#[test]
#[ignore]
fn real_two_sets_restore_and_trash() {
    use openref_core::{carrel_root, Db};
    let env = |k: &str| std::path::PathBuf::from(std::env::var(k).unwrap());
    let prod = std::path::Path::new(&std::env::var("HOME").unwrap()).join("Library/Application Support/OpenRef");
    let open = |p: std::path::PathBuf, root: std::path::PathBuf| {
        assert!(!p.starts_with(&prod), "本番の場所の DB は開きません: {}", p.display());
        let db = Db::open(&p).unwrap();
        db.set_setting("pdf_write_mode", "managed").unwrap();
        if carrel_root::root(&db).unwrap().is_none() {
            if !root.join("Library").is_dir() {
                let dev = carrel_root::device_id(&db).unwrap();
                carrel_root::ensure_layout(&root, &dev).unwrap();
            }
            db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        }
        if !dbsync::status(&db).unwrap().enabled {
            dbsync::enable(&db).unwrap();
        }
        db
    };
    let mut a = open(env("OPENREF_DBSYNC_REAL_A"), env("OPENREF_DBSYNC_REAL_ROOT_A"));
    let mut b = open(env("OPENREF_DBSYNC_REAL_B"), env("OPENREF_DBSYNC_REAL_ROOT_B"));
    let sync = |a: &Db, b: &Db| {
        for _ in 0..3 {
            for d in [a, b] {
                let r = dbsync::run(d).unwrap();
                assert_eq!(r.state, "ok", "{:?}", r.reason);
            }
        }
    };
    let k = openref_core::edit::create_manual(&mut a, &json!({"type": "article-journal", "title": "real original"})).unwrap();
    let nk = annotate::add_note(&a, &k, "me", "note first").unwrap();
    edit::add_tag(&a, &k, "Real").unwrap();
    let cid = collections::create_collection(&a, "RealFolder", None).unwrap();
    edit::add_to_collection(&a, &k, cid).unwrap();
    let ck: String = a.conn.query_row("SELECT key FROM collections WHERE id = ?1", [cid], |r| r.get(0)).unwrap();
    sync(&a, &b);
    let bcid = |b: &Db| -> i64 { b.conn.query_row("SELECT id FROM collections WHERE key = ?1", [&ck], |r| r.get(0)).unwrap() };
    let csl = |d: &Db| -> Value { serde_json::from_str(&d.conn.query_row("SELECT csl FROM items WHERE key = ?1", [&k], |r| r.get::<_, String>(0)).unwrap()).unwrap() };
    let restore = |a: &Db, field: &str| {
        let row = dbsync::conflicts(a).unwrap().into_iter().find(|r| r.field == field).unwrap_or_else(|| panic!("上書きされた変更に {field} が無い"));
        eprintln!("戻す: {} {} 上書きされた値 {} / 今の値 {} / {}", row.kind, row.field, row.lost, row.current, if row.device_me { "この Mac" } else { &row.device });
        dbsync::restore_conflict(a, row.id).unwrap();
    };
    // 題名（a が先・b が後 = a の値が負ける）
    let mut c = csl(&a);
    c["title"] = json!("real from A");
    openref_core::edit::update_csl(&mut a, &k, &c).unwrap();
    gap();
    let mut c = csl(&b);
    c["title"] = json!("real from B");
    openref_core::edit::update_csl(&mut b, &k, &c).unwrap();
    sync(&a, &b);
    restore(&a, "csl.title");
    sync(&a, &b);
    assert_eq!(csl(&b)["title"], "real from A");
    eprintln!("題名: b = {}", csl(&b)["title"]);
    // 真偽の項目: b が先に 1 回変えて出し、a が変え、b がもう 1 回変える
    let race3 = |a: &Db, b: &Db, b1: &dyn Fn(&Db), ea: &dyn Fn(&Db), b2: &dyn Fn(&Db)| {
        b1(b);
        dbsync::run(b).unwrap();
        gap();
        ea(a);
        gap();
        b2(b);
        dbsync::run(a).unwrap();
        sync(a, b);
    };
    race3(&a, &b, &|d| edit::remove_tag(d, &k, "Real").unwrap(), &|d| edit::remove_tag(d, &k, "Real").unwrap(), &|d| edit::add_tag(d, &k, "Real").unwrap());
    restore(&a, "tag:real");
    sync(&a, &b);
    let tagged = |d: &Db| d.conn.query_row("SELECT COUNT(*) FROM item_tags it JOIN items i ON i.id = it.item_id WHERE i.key = ?1", [&k], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(tagged(&b), 0);
    eprintln!("タグ: b の所属 {}", tagged(&b));
    let field = format!("col:{ck}");
    race3(
        &a,
        &b,
        &|d| edit::remove_from_collection(d, &k, bcid(d)).unwrap(),
        &|d| edit::remove_from_collection(d, &k, bcid(d)).unwrap(),
        &|d| edit::add_to_collection(d, &k, bcid(d)).unwrap(),
    );
    restore(&a, &field);
    sync(&a, &b);
    let filed = |d: &Db| d.conn.query_row("SELECT COUNT(*) FROM collection_items ci JOIN items i ON i.id = ci.item_id WHERE i.key = ?1", [&k], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(filed(&b), 0);
    eprintln!("フォルダ: b の所属 {}", filed(&b));
    race3(&a, &b, &|d| edit::set_starred(d, &k, true).unwrap(), &|d| edit::set_starred(d, &k, true).unwrap(), &|d| edit::set_starred(d, &k, false).unwrap());
    restore(&a, "starred");
    sync(&a, &b);
    let star = |d: &Db| d.conn.query_row("SELECT starred FROM items WHERE key = ?1", [&k], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(star(&b), 1);
    eprintln!("星: b = {}", star(&b));
    annotate::update_note(&a, &nk, "note from A").unwrap();
    gap();
    annotate::update_note(&b, &nk, "note from B").unwrap();
    sync(&a, &b);
    restore(&a, "content_md");
    sync(&a, &b);
    let body = |d: &Db| d.conn.query_row("SELECT content_md FROM notes WHERE key = ?1", [&nk], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(body(&b), "note from A");
    eprintln!("ノート: b = {}", body(&b));
    // 重複の候補
    let ka = openref_core::edit::create_manual(&mut a, &json!({"type": "article-journal", "title": "real dup", "DOI": "10.5555/Real.Dup"})).unwrap();
    let kb = openref_core::edit::create_manual(&mut b, &json!({"type": "article-journal", "title": "real dup (B)", "DOI": "10.5555/real.dup"})).unwrap();
    sync(&a, &b);
    let ga = dbsync::duplicates(&a).unwrap();
    eprintln!("重複の候補（a）: {} 組 = {:?}", ga.len(), ga.iter().map(|g| (&g.value, g.items.iter().map(|i| &i.key).collect::<Vec<_>>())).collect::<Vec<_>>());
    assert!(ga.iter().any(|g| g.items.iter().any(|i| i.key == ka) && g.items.iter().any(|i| i.key == kb)));
    edit::trash(&a, &kb).unwrap();
    sync(&a, &b);
    let gb = dbsync::duplicates(&b).unwrap();
    assert!(gb.iter().all(|g| g.value != "10.5555/real.dup"), "ゴミ箱へ移したのが相手に届かない");
    eprintln!("重複の候補（b・ゴミ箱へ移した後）: {} 組", gb.len());
    for (n, d) in [("a", &a), ("b", &b)] {
        let s = dbsync::status(d).unwrap();
        assert_eq!(s.conflicts as usize, dbsync::conflicts(d).unwrap().len());
        assert_eq!(s.duplicates as usize, dbsync::duplicates(d).unwrap().len());
        eprintln!("{n}: 状態 上書きされた変更 {} / 重複の候補 {} / 止まった物 {} / 飛ばした行 {}", s.conflicts, s.duplicates, s.stuck + s.quarantined, s.skipped);
    }
}

/// 文献 n 件（`dup` 組は同じ DOI の 2 件・別に PMID も同じ組を混ぜる）と、上書きされた変更 `rows` 行（`settled` 行は今の値と同じ）
fn seed_status_load(a: &Mac, n: usize, dup: usize, rows: usize, settled: usize) {
    let tx = a.db.write_tx().unwrap();
    for i in 0..n {
        let doi = if i < dup * 2 { format!("10.5555/d{}", i / 2) } else { format!("10.5555/u{i}") };
        let pmid = if i < dup * 2 && i % 4 < 2 { format!("9{}", i / 2) } else { format!("1{i}") };
        let csl = json!({ "type": "article-journal", "title": format!("題名 {i}"), "DOI": doi, "PMID": pmid, "author": [{ "family": "A" }] });
        tx.execute("INSERT INTO items (key, csl) VALUES (?1, ?2)", rusqlite::params![format!("L{i:07}"), csl.to_string()]).unwrap();
    }
    let dev = "f".repeat(32);
    for i in 0..rows {
        let lost = if i < settled { json!(format!("題名 {i}")) } else { json!(format!("負けた題名 {i}")) };
        tx.execute(
            "INSERT INTO sync_conflict (kind, key, field, lost_value, lost_clock, lost_device, won_clock, won_device)
             VALUES ('item', ?1, 'csl.title', ?2, '0000000000000001', ?3, '0000000000000002', ?3)",
            rusqlite::params![format!("L{:07}", i % n), lost.to_string(), dev],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

/// 状態の件数（上書きされた変更・重複の候補）は一覧の件数と合う（今の値と同じ行・ゴミ箱の中・DOI と PMID の両方で重なる組）
#[test]
fn status_counts_match_the_lists() {
    let b0 = base("lists-status-count");
    let a = Mac::new(&b0, "A");
    seed_status_load(&a, 200, 30, 120, 40);
    // ゴミ箱の中の 1 件（その組は 1 件だけになる = 候補にならない）・墓標の物・表に無い物の行
    exec(&a, "UPDATE items SET deleted_at = '2026-01-01 00:00:00' WHERE key = 'L0000000'");
    exec(&a, "INSERT INTO sync_conflict (kind, key, field, lost_value, lost_clock, lost_device, won_clock, won_device)
              VALUES ('item', 'ZZZZZZZZ', 'csl.title', '\"消えた\"', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000005', 'starred', 'false', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000006', 'starred', 'true', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000007', 'csl.note', 'null', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000008', 'csl.title', '{読めない', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('tag', 'nothing', 'color', '\"#ff0000\"', '0000000000000001', 'x', '0000000000000002', 'x')");
    // 墓標の物（今の値と同じでも無い物として数える）・引用符の入った鍵・字の書き方の違う同じ値（\u の字・1.0）・CSL が物でない文献
    exec(&a, "INSERT INTO sync_obj (kind, key, tomb_clock, tomb_device) VALUES ('item', 'L0000009', '0000000000000003', 'x')");
    exec(&a, r#"UPDATE items SET csl = '{"title":"\u984c","volume":1.0,"note":null}' WHERE key = 'L0000011'"#);
    exec(&a, r#"UPDATE items SET csl = '["配列"]' WHERE key = 'L0000012'"#);
    exec(&a, r#"INSERT INTO sync_conflict (kind, key, field, lost_value, lost_clock, lost_device, won_clock, won_device)
              VALUES ('item', 'L0000009', 'csl.title', '"題名 9"', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000010', 'csl.we"ird', '"v"', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000010', 'csl.we\ird', 'null', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000011', 'csl.title', '"題"', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000011', 'csl.volume', '1.0', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000011', 'csl.volume', '1', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000011', 'csl.note', 'null', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000012', 'csl.title', 'null', '0000000000000001', 'x', '0000000000000002', 'x'),
                     ('item', 'L0000012', 'csl.0', '"配列"', '0000000000000001', 'x', '0000000000000002', 'x')"#);
    let st = dbsync::status(&a.db).unwrap();
    let dups = dbsync::duplicates(&a.db).unwrap();
    assert_eq!(st.duplicates, dups.len() as i64, "重複の候補の件数が一覧と合わない");
    assert!(dups.len() >= 20, "前提: 重複の組が作れていない: {}", dups.len());
    let rows = dbsync::conflicts(&a.db).unwrap();
    assert_eq!(st.conflicts, rows.len() as i64, "上書きされた変更の件数が一覧と合わない");
    // 数える = 違う題名 80 + 後で変えた文献（9・11・12）の同じ題名 3・消えた物・星 true・読めない・無いタグ・墓標・we"ird・
    // volume 1（1.0 と違う）・CSL が物でない文献の csl.0
    assert_eq!(rows.len(), 80 + 3 + 4 + 4, "前提: 今の値と同じ行を数えた・違う行を数えない");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 測る（手で回す）: 文献 10,000 件・上書きされた変更 5,000 行での状態の所要
#[test]
#[ignore]
fn measure_status_with_many_rows() {
    let b0 = base("lists-status-measure");
    let a = Mac::new(&b0, "A");
    seed_status_load(&a, 10_000, 300, 5_000, 500);
    let short = time_status(&a);
    // 抄録つき（CSL 1 件 約 1.5 KB）
    exec(&a, &format!("UPDATE items SET csl = json_set(csl, '$.abstract', '{}')", "抄録の文。".repeat(100)));
    let long = time_status(&a);
    eprintln!("状態の所要（文献 10,000 件・上書きされた変更 5,000 行・5 回の中央値）: 短い CSL {short:?}・抄録つき {long:?}");
    let _ = std::fs::remove_dir_all(&b0);
}

fn time_status(a: &Mac) -> Duration {
    let mut times = Vec::new();
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let st = dbsync::status(&a.db).unwrap();
        times.push(t0.elapsed());
        assert_eq!(st.conflicts, 4_500);
    }
    times.sort();
    times[2]
}
