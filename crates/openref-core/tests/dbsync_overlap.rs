//! 蔵書の同期: 手元で同期の key が重なるタグ・保存した検索がある間に相手の変更を受けても、重なりを片付けた後に
//! 表の古い値で相手の変更を巻き戻さない。重なっている間は何も変わらない回に置き場へ書かず、解けた回に控えの値が表に出る

mod dbsync_common;
use dbsync_common::*;
use openref_core::{edit, tags};

const CAFE: &str = "Caf\u{e9}";
const CAFE_NFD: &str = "Cafe\u{301}";

fn tag_id(m: &Mac, name: &str) -> i64 {
    m.db.conn.query_row("SELECT id FROM tags WHERE name = ?1", [name], |r| r.get(0)).unwrap()
}

fn color(m: &Mac, name: &str) -> Option<String> {
    m.db.conn.query_row("SELECT color FROM tags WHERE name = ?1", [name], |r| r.get(0)).unwrap()
}

fn stuck(m: &Mac, kind: &str) -> i64 {
    m.count(&format!("SELECT COUNT(*) FROM sync_obj WHERE kind = '{kind}' AND stuck = 1"))
}

fn item_tag_count(m: &Mac, key: &str) -> i64 {
    m.count(&format!("SELECT COUNT(*) FROM item_tags it JOIN items i ON i.id = it.item_id WHERE i.key = '{key}'"))
}

/// 置き場のファイルの名前と mtime の一覧（書いたかどうかを見る）
fn files_state(m: &Mac) -> Vec<(String, std::time::SystemTime)> {
    sync_files(m)
        .into_iter()
        .map(|r| {
            let t = std::fs::metadata(m.sd().join(&r)).unwrap().modified().unwrap();
            (r, t)
        })
        .collect()
}

#[test]
fn tag_color_change_survives_overlap_cleanup() {
    let b0 = base("ovl-color");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    tags::update_tag(&a.db, tag_id(&a, CAFE), None, Some("#ff0000")).unwrap();
    settle_all(&[&a, &b]);
    assert_eq!(color(&b, CAFE).as_deref(), Some("#ff0000"));
    // B: 同期の key が同じになる 2 行目
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    assert_marked(&b);
    // A: 色を変える → B は重なっている間に受ける（表には書かない）
    tags::update_tag(&a.db, tag_id(&a, CAFE), None, Some("#0000ff")).unwrap();
    a.run();
    carry(&a, &b);
    b.run();
    assert_marked(&b);
    assert_eq!(color(&b, CAFE).as_deref(), Some("#ff0000"), "重なっている間に表へ書いた");
    assert_eq!(stuck(&b, "tag"), 1, "重なっている間に控えと違う行があるのに印が無い");
    // B: 重複を消す → 解けた回に印が外れ、控えの値が表に出る・古い色を出さない
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    assert_marked(&b);
    assert_eq!(stuck(&b, "tag"), 0, "重なりが解けた回に印が外れない");
    assert_eq!(color(&b, CAFE).as_deref(), Some("#0000ff"), "解けた回に控えの値が表に出ない");
    assert!(
        !own_lines(&b).iter().any(|l| l["t"] == "tag" && l["f"] == "color" && l["v"] == "#ff0000"),
        "重なりを片付けた後に表の古い色を出した"
    );
    settle_all(&[&a, &b]);
    assert_eq!(color(&a, CAFE).as_deref(), Some("#0000ff"), "相手の色の変更が古い値で巻き戻された");
    assert_eq!(color(&b, CAFE).as_deref(), Some("#0000ff"));
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn tag_removal_survives_overlap_cleanup() {
    let b0 = base("ovl-member");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    // A: 文献からタグを外す → B は重なっている間に受ける
    edit::remove_tag(&a.db, &k, CAFE).unwrap();
    a.run();
    carry(&a, &b);
    b.run();
    assert_marked(&b);
    assert_eq!(item_tag_count(&b, &k), 1, "重なっている間に所属を表から外した");
    // B: 重複を消す → 手元で文献を編集する（文献の差が出る回）
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    edit::set_starred(&b.db, &k, true).unwrap();
    b.run();
    assert_marked(&b);
    assert_eq!(item_tag_count(&b, &k), 0, "解けた回に控えの所属が表に出ない");
    assert!(
        !own_lines(&b).iter().any(|l| l["t"] == "item" && l["f"].as_str().is_some_and(|f| f.starts_with("tag:")) && l["v"] == true),
        "重なりを片付けた後に外された所属を出した"
    );
    settle_all(&[&a, &b]);
    assert_eq!(item_tag_count(&a, &k), 0, "相手で外したタグが古い所属で戻った");
    assert_eq!(stuck(&b, "item"), 0);
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 重なっている間の手元の色の変更は、解けた回に手元の編集として出る
#[test]
fn local_edit_during_overlap_is_sent_after_cleanup() {
    let b0 = base("ovl-local");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    tags::update_tag(&a.db, tag_id(&a, CAFE), None, Some("#ff0000")).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    tags::update_tag(&b.db, tag_id(&b, CAFE), None, Some("#00ff00")).unwrap();
    b.run();
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    settle_all(&[&a, &b]);
    assert_eq!(color(&a, CAFE).as_deref(), Some("#00ff00"), "重なっている間の手元の編集が届かない");
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 重なっている間、何も変わらない回は置き場に書かない（印の試し直しを含む）
#[test]
fn quiet_runs_during_overlap_write_nothing() {
    let b0 = base("ovl-quiet");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    tags::update_tag(&a.db, tag_id(&a, CAFE), None, Some("#0000ff")).unwrap();
    edit::remove_tag(&a.db, &k, CAFE).unwrap();
    a.run();
    carry(&a, &b);
    b.run();
    b.run();
    assert!(stuck(&b, "tag") + stuck(&b, "item") > 0, "前提: 重なっている間の印");
    let before = files_state(&b);
    let out_before = outbox_seq(&b);
    std::thread::sleep(std::time::Duration::from_millis(20));
    for _ in 0..3 {
        b.run();
    }
    assert_eq!(files_state(&b), before, "重なっている間の何も変わらない回に置き場へ書いた");
    assert_eq!(outbox_seq(&b), out_before);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_out"), 0);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 重なっている間に手元で文献に付けた所属（控えに値の無い所属）は、重なりが解けた回に手元の編集として出る
#[test]
fn membership_added_during_overlap_is_sent_after_cleanup() {
    let b0 = base("ovl-newmember");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k1 = a.new_item("one");
    let k2 = a.new_item("two");
    edit::add_tag(&a.db, &k1, CAFE).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    let id: i64 = b.count(&format!("SELECT id FROM tags WHERE name = '{CAFE}'"));
    exec(&b, &format!("INSERT INTO item_tags (item_id, tag_id) VALUES ({}, {id})", item_id(&b, &k2)));
    b.run();
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    settle_all(&[&a, &b]);
    assert_eq!(item_tag_count(&a, &k2), 1, "重なっている間に付けた所属が届かない");
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 控えがまだ知らない key が手元で重なっている間に相手が同じ key を作ると、重なりを片付けた後も相手の値が残る
/// （重なっていた行の古い値を手元の編集として出さない）
#[test]
fn remote_create_while_local_keys_overlap() {
    let b0 = base("ovl-create");
    let a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    exec(&b, &format!("INSERT INTO tags (name, color) VALUES ('{CAFE}', '#00ff00')"));
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    exec(&a, &format!("INSERT INTO tags (name, color) VALUES ('{CAFE}', '#0000ff')"));
    a.run();
    carry(&a, &b);
    b.run();
    assert_marked(&b);
    assert_eq!(stuck(&b, "tag"), 1, "重なっている間に相手の値を受けたのに印が無い");
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    settle_all(&[&a, &b]);
    assert_eq!(color(&a, CAFE).as_deref(), Some("#0000ff"), "重なっていた行の古い色で相手の値を上書きした");
    assert_eq!(color(&b, CAFE).as_deref(), Some("#0000ff"));
    let _ = std::fs::remove_dir_all(&b0);
}

/// 何も変わらない回は DB に COMMIT しない（他の接続の data_version が進まない = 画面が読み直さない）
#[test]
fn quiet_run_commits_nothing() {
    let b0 = base("ovl-idle");
    let mut a = Mac::new(&b0, "A");
    a.enable();
    a.new_item("t");
    a.run();
    a.run();
    let other = openref_core::Db::open(&a.app.join("openref.sqlite")).unwrap();
    let dv = |d: &openref_core::Db| d.conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0)).unwrap();
    let before = dv(&other);
    for _ in 0..3 {
        a.run();
    }
    assert_eq!(dv(&other), before, "何も変わらない回が DB に書いた");
    let st = openref_core::dbsync::status(&a.db).unwrap();
    assert!(st.last_ok_at.is_some(), "最後に揃った時刻が無い");
    let _ = std::fs::remove_dir_all(&b0);
}

/// 重なっている間に手元で文献から外した所属（控えは付いている）は、文献が他に変わらなくても、重なりが解けた回に手元の編集として出る
#[test]
fn membership_removed_during_overlap_is_sent_after_cleanup() {
    let b0 = base("ovl-unlink");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    tags::detach_tag(&b.db, &k, tag_id(&b, CAFE)).unwrap();
    b.run();
    assert_eq!(item_tag_count(&b, &k), 0);
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    b.run();
    assert_eq!(item_tag_count(&b, &k), 0, "重なりが解けた回に手元で外した所属が表に戻った");
    settle_all(&[&a, &b]);
    assert_eq!(item_tag_count(&a, &k), 0, "重なっている間に外した所属が届かない");
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}

/// 重なっている間に手元で外した所属は、その後に相手が同じ文献の別の項目を変えても（表へ書く回が来ても）、重なりが解けた回に出る
#[test]
fn membership_removed_during_overlap_survives_remote_edit() {
    let b0 = base("ovl-unlink-edit");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("t");
    edit::add_tag(&a.db, &k, CAFE).unwrap();
    settle_all(&[&a, &b]);
    exec(&b, &format!("INSERT INTO tags (name) VALUES ('{CAFE_NFD}')"));
    b.run();
    tags::detach_tag(&b.db, &k, tag_id(&b, CAFE)).unwrap();
    b.run();
    a.set_csl(&k, |c| {
        c.insert("title".into(), "changed".into());
    });
    a.run();
    carry(&a, &b);
    b.run();
    assert_eq!(b.csl(&k)["title"], "changed");
    tags::delete_tag(&b.db, tag_id(&b, CAFE_NFD)).unwrap();
    b.run();
    b.run();
    assert_eq!(item_tag_count(&b, &k), 0, "重なりが解けた回に手元で外した所属が表に戻った");
    settle_all(&[&a, &b]);
    assert_eq!(item_tag_count(&a, &k), 0, "重なっている間に外した所属が届かない");
    assert_eq!(a.csl(&k)["title"], "changed");
    assert_same(&[&a, &b]);
    let _ = std::fs::remove_dir_all(&b0);
}
