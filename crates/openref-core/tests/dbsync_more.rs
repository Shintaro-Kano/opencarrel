//! 蔵書の同期: 時計の付け方・enable の積み方・待っていた物・フォルダの墓標・タグの key の重なり・下見

mod dbsync_common;
use dbsync_common::*;
use openref_core::{annotate, collections, dbsync, edit};
use serde_json::json;

/// 同期より前からある値は最低の時計 = 古い写しの DB が後から繋いでも、相手の実際の編集に勝たない。同じ値は衝突に残さない
#[test]
fn legacy_values_lose_to_real_edits() {
    let b0 = base("legacy");
    let mut a = Mac::new(&b0, "A");
    let k = a.new_item("T0");
    a.set_csl(&k, |c| {
        c.insert("volume".into(), json!("1"));
    });
    // B は A の DB の写しから始まる（同期より前）
    let mut b = Mac::new(&b0, "B");
    let path = b.app.join("openref.sqlite");
    drop(std::mem::replace(&mut b.db, openref_core::Db::open_in_memory().unwrap()));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{s}", path.display()));
    }
    a.db.conn.execute("VACUUM INTO ?1", [path.to_string_lossy()]).unwrap();
    b.reopen();
    b.db.set_setting(openref_core::carrel_root::KEY_ROOT, &b.root.to_string_lossy()).unwrap();
    // B は切のまま、古い値に書き換えてしまう（同期の時計が付いていない値）
    b.set_csl(&k, |c| {
        c.insert("page".into(), json!("9"));
    });
    a.enable();
    a.run();
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("T1"));
    });
    a.run();
    b.enable();
    carry(&a, &b);
    b.run();
    settle_all(&[&a, &b]);
    for m in [&a, &b] {
        let c = m.csl(&k);
        assert_eq!(c["title"], "T1", "{}: 実際の編集が負けた", m.name);
        assert_eq!(c["volume"], "1");
        assert_eq!(c["page"], "9", "{}: B だけにあった値が消えた", m.name);
    }
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_conflict WHERE field IN ('csl.volume', 'csl.type')"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_conflict WHERE field IN ('csl.volume', 'csl.type')"), 0);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 閉じていた間の古い編集は、後でした相手の編集に勝たない（時計 = 編集の時刻）
#[test]
fn edit_clock_is_edit_time_not_sync_time() {
    let b0 = base("edittime");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("early A"));
    });
    std::thread::sleep(std::time::Duration::from_millis(30));
    b.set_csl(&k, |c| {
        c.insert("title".into(), json!("later B"));
    });
    b.run();
    std::thread::sleep(std::time::Duration::from_millis(30));
    a.run(); // A の同期の回は B より後だが、編集は前
    settle_all(&[&a, &b]);
    assert_eq!(a.csl(&k)["title"], "later B");
    assert_eq!(b.csl(&k)["title"], "later B");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 切の間に完全に削除した物は、enable で墓標が出る（相手の変更で生き返らない）
#[test]
fn purge_while_off_emits_tombstone_on_enable() {
    let b0 = base("offpurge");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("doomed");
    settle_all(&[&a, &b]);
    dbsync::disable(&a.db).unwrap();
    edit::trash(&a.db, &k).unwrap();
    edit::purge(&a.db, &k).unwrap();
    assert_eq!(outbox_len(&a), 0);
    b.set_csl(&k, |c| {
        c.insert("note".into(), json!("edited on B"));
    });
    a.enable();
    settle_all(&[&a, &b]);
    assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")), 0, "A で生き返った");
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")), 0);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 子（ノート・所属）が親より先に届いても、親が表に出た回に子も表に出る
#[test]
fn children_wait_for_parents_across_macs() {
    let b0 = base("waitkids");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    let c = Mac::new(&b0, "C");
    for m in [&a, &b, &c] {
        m.enable();
    }
    let k = a.new_item("parent");
    a.run();
    carry(&a, &b);
    b.run();
    annotate::add_note(&b.db, &k, "me", "child note").unwrap();
    let col = collections::create_collection(&b.db, "Box", None).unwrap();
    edit::add_to_collection(&b.db, &k, col).unwrap();
    b.run();
    // C には B の分が先に届く（B の置き場にある A のファイルは運ばない）
    let ida = a.sync_id();
    carry_if(&b, &c, |r| !r.contains(&ida));
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM notes"), 0);
    carry(&a, &c);
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM notes"), 1, "親が来た回に子が出ていない");
    assert_eq!(c.count("SELECT COUNT(*) FROM collection_items"), 1);
    settle_all(&[&a, &b, &c]);
    assert_same(&[&a, &b, &c]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 子を持つフォルダの墓標が届くと、子は親なしに付け替えて残る（外部キーの違反で全体を巻き戻さない）
#[test]
fn collection_tombstone_reparents_unknown_children() {
    let b0 = base("coltomb");
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let p = collections::create_collection(&a.db, "P", None).unwrap();
    let pk = coll_key(&a, p);
    settle_all(&[&a, &b]);
    let bp = coll_id(&b, &pk).unwrap();
    let child = collections::create_collection(&b.db, "Child", Some(bp)).unwrap();
    let ck = coll_key(&b, child);
    b.run();
    collections::delete_collection(&a.db, p).unwrap();
    a.run();
    carry(&a, &b);
    let r = b.run();
    assert_eq!(r.state, "ok");
    assert_eq!(coll_id(&b, &pk), None);
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM collections WHERE key = '{ck}' AND parent_id IS NULL")), 1);
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 手元に同期の key が同じになるタグが 2 行ある → その key は出さず状態に出す。回ごとに値が入れ替わって書き続けない
#[test]
fn ambiguous_tags_are_held_back() {
    let b0 = base("tagdup");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    let k = a.new_item("t");
    exec(&a, "INSERT INTO tags (name) VALUES ('Caf\u{e9}'); INSERT INTO tags (name) VALUES ('Cafe\u{301}');");
    edit::add_tag(&a.db, &k, "Caf\u{e9}").unwrap();
    a.run();
    let s = dbsync::status(&a.db).unwrap();
    assert_eq!(s.tag_duplicates, vec!["caf\u{e9}".to_string()]);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_obj WHERE kind = 'tag'"), 0);
    edit::set_starred(&a.db, &k, true).unwrap();
    a.run();
    let r = a.run();
    assert!(r.published.is_empty() && r.packs.is_empty());
    let _ = std::fs::remove_dir_all(&b0);
}

/// 繋ぐ前の下見: 置き場の pack の件数・手元の件数・同じ DOI の文献の組（統合しない）
#[test]
fn preview_counts_and_duplicates() {
    let b0 = base("preview");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    let k = a.new_item("shared");
    a.set_csl(&k, |c| {
        c.insert("DOI".into(), json!("10.9/dup"));
    });
    a.run();
    dbsync::pack(&a.db).unwrap();
    let mut b = Mac::new(&b0, "B");
    let kb = b.new_item("mine");
    b.set_csl(&kb, |c| {
        c.insert("DOI".into(), json!("10.9/DUP"));
    });
    std::fs::create_dir_all(b.sd()).unwrap();
    carry(&a, &b);
    let p = dbsync::preview(&b.db).unwrap();
    assert_eq!(p.local.items, 1);
    assert_eq!(p.remote.len(), 1);
    assert_eq!(p.remote[0].counts.get("item"), Some(&1));
    assert_eq!(p.duplicates.len(), 1);
    assert_eq!((p.duplicates[0].local_key.as_str(), p.duplicates[0].remote_key.as_str()), (kb.as_str(), k.as_str()));
    b.enable();
    settle_all(&[&a, &b]);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 2, "重複の候補を自動で統合した");
    let _ = std::fs::remove_dir_all(&b0);
}

/// タグを消した後に同じ名前を手元で作り直すと、そのタグを待っていた所属は、作り直した Mac でも取り込んだ Mac でも同じに戻る
#[test]
fn recreated_tag_restores_waiting_memberships_everywhere() {
    let b0 = base("retag");
    let mut a = Mac::new(&b0, "A");
    let mut b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k1 = a.new_item("one");
    edit::add_tag(&a.db, &k1, "green").unwrap();
    settle_all(&[&a, &b]);
    let id: i64 = b.db.conn.query_row("SELECT id FROM tags WHERE name = 'green'", [], |r| r.get(0)).unwrap();
    openref_core::tags::delete_tag(&b.db, id).unwrap();
    settle_all(&[&a, &b]);
    let k2 = b.new_item("two");
    edit::add_tag(&b.db, &k2, "green").unwrap();
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}
