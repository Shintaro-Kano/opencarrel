//! 判定の読みと書き込みが同じ `BEGIN IMMEDIATE` の中にあること。
//!
//! 「読む → 判定 → 書く」の読みがトランザクションの外にあると、その間に別の書き手（別のプロセス・別の接続）が入って
//! 判定が古くなる。試験は rusqlite の trace（文の実行の直前に呼ばれる）で、入口の中の特定の文の直前に、**別の接続**から
//! 書き込みを差し込む。読みと書きが同じ IMMEDIATE の中にあれば、差し込みはロックで弾かれる（短い busy_timeout で諦める）。
//! 外にあれば差し込みが通り、入口は古い判定のまま書く = 表明が落ちる。

use openref_core::{annotate, collections, commands, edit, ingest, resolver::Resolved, tags, Db};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// trace は fn ポインタしか取らない = 差し込みの段取りは static に置く。試験は 1 本ずつ（SERIAL）
struct Inject {
    /// どれかを含む最初の文の直前で差し込む
    triggers: Vec<&'static str>,
    /// Some = この文を見るまでは差し込まない（見た文の次から triggers を探す）
    after: Option<&'static str>,
    path: PathBuf,
    sql: String,
    /// None = まだ差し込んでいない・Some(ok) = 差し込んだ結果（false = ロックで弾かれた）
    result: Option<bool>,
}
/// 書込のトランザクションの始まり。ここで差し込む = 外で読んだ判定がトランザクションの始まりまでに古くなる形
/// （読みが中にあれば、始まりの後に読むので差し込みは判定に入る。中の文を合図にするとロックで弾かれる）
const BEGIN: &str = "BEGIN IMMEDIATE";
static INJECT: Mutex<Option<Inject>> = Mutex::new(None);
static SERIAL: Mutex<()> = Mutex::new(());

fn on_sql(sql: &str) {
    let mut g = INJECT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(inj) = g.as_mut() else { return };
    if inj.result.is_some() {
        return;
    }
    if let Some(a) = inj.after {
        if sql.contains(a) {
            inj.after = None;
        }
        return;
    }
    if !inj.triggers.iter().any(|t| sql.contains(t)) {
        return;
    }
    let c = Connection::open(&inj.path).unwrap();
    c.busy_timeout(Duration::from_millis(100)).unwrap();
    c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    inj.result = Some(c.execute_batch(&inj.sql).is_ok());
}

/// db の上で f を呼ぶ。f の中で trigger を含む文が走る直前に、別の接続で sql を書き込もうとする。
/// 戻り値 = (f の結果, 差し込みが通ったか)
fn interleave<T>(db: &mut Db, trigger: &'static str, sql: &str, f: impl FnOnce(&mut Db) -> T) -> (T, bool) {
    interleave_any(db, &[trigger], sql, f)
}

/// `interleave` の合図を複数にした版: どれかを含む最初の文の直前で差し込む。
/// [BEGIN, 書きの文] と並べると、tx の中で読むなら BEGIN の直前（= 中で読み直すか）、tx が無ければ書きの文の直前で差し込む
fn interleave_any<T>(db: &mut Db, triggers: &[&'static str], sql: &str, f: impl FnOnce(&mut Db) -> T) -> (T, bool) {
    interleave_after(db, None, triggers, sql, f)
}

/// `interleave_any` を、`after` を含む文が走った後に限った版（その文の次の文から合図を探す）
fn interleave_after<T>(
    db: &mut Db,
    after: Option<&'static str>,
    triggers: &[&'static str],
    sql: &str,
    f: impl FnOnce(&mut Db) -> T,
) -> (T, bool) {
    let path = db.path.clone().unwrap();
    *INJECT.lock().unwrap() = Some(Inject { triggers: triggers.to_vec(), after, path, sql: sql.to_string(), result: None });
    db.conn.trace(Some(on_sql));
    let r = f(db);
    db.conn.trace(None);
    let inj = INJECT.lock().unwrap().take().unwrap();
    let injected = inj.result.unwrap_or_else(|| panic!("差し込みの合図の文が走らなかった: {:?}", inj.triggers));
    (r, injected)
}

fn setup(tag: &str) -> (PathBuf, Db) {
    let dir = std::env::temp_dir().join(format!("openref-wtx-interleave-{tag}-{}-{}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::open(&dir.join("openref.sqlite")).unwrap();
    (dir, db)
}

fn done(dir: PathBuf, db: Db) {
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

fn count(db: &Db, sql: &str) -> i64 {
    db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn csl_of(db: &Db, key: &str) -> Value {
    let s: String = db.conn.query_row("SELECT csl FROM items WHERE key = ?1", [key], |r| r.get(0)).unwrap();
    serde_json::from_str(&s).unwrap()
}

fn item(db: &mut Db, title: &str) -> String {
    edit::create_manual(db, &json!({"type": "article-journal", "title": title})).unwrap()
}

/// purge: ゴミ箱の確認の後に別の書き手が restore した item を、完全に消してはいけない
#[test]
fn purge_does_not_delete_an_item_restored_in_between() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("purge");
    let k = item(&mut db, "Trashed");
    edit::trash(&db, &k).unwrap();
    let restore = format!("UPDATE items SET deleted_at = NULL WHERE key = '{k}'");
    let (r, injected) = interleave(&mut db, "SELECT mode, path, key FROM attachments", &restore, |db| edit::purge(db, &k));
    let gone = count(&db, &format!("SELECT count(*) FROM items WHERE key = '{k}'")) == 0;
    assert!(!(injected && gone), "確認の後に restore された item を完全に消した（purge = {r:?}）");
    done(dir, db);
}

/// create_manual: 重複の照合の後に同じ DOI の文献が入ったら、2 件目を作らない
#[test]
fn create_manual_does_not_duplicate_a_doi_inserted_in_between() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("create");
    let other = r#"{"type":"article-journal","title":"Other","DOI":"10.1234/dup"}"#;
    let ins = format!("INSERT INTO items (key, csl) VALUES ('OTHERKEY', '{other}')");
    let (r, injected) = interleave(&mut db, BEGIN, &ins, |db| {
        edit::create_manual(db, &json!({"type": "article-journal", "title": "Mine", "DOI": "10.1234/dup"}))
    });
    let n = count(&db, "SELECT count(*) FROM items WHERE json_extract(csl, '$.DOI') = '10.1234/dup'");
    assert!(n <= 1, "照合の後に入った同じ DOI の文献と重複した（{n} 件・差し込み = {injected}・create = {r:?}）");
    done(dir, db);
}

/// update_csl: 旧 CSL を読んだ後に別の書き手が custom に書いた値を、古い CSL で上書きして消さない
#[test]
fn update_csl_keeps_a_custom_value_written_in_between() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("update");
    let k = item(&mut db, "Before");
    let w = format!("UPDATE items SET csl = json_set(csl, '$.custom.concurrent', 'kept') WHERE key = '{k}'");
    let (r, injected) = interleave(&mut db, BEGIN, &w, |db| {
        edit::update_csl(db, &k, &json!({"type": "article-journal", "title": "After"}))
    });
    r.unwrap();
    let csl = csl_of(&db, &k);
    assert_eq!(csl["title"], "After");
    assert!(!injected || csl["custom"]["concurrent"] == "kept", "間に書かれた custom.concurrent を古い CSL で消した: {csl}");
    done(dir, db);
}

/// merge_enrichment: 同上（取得した書誌と「tx の中で読み直した今の CSL」を合成する）
#[test]
fn merge_enrichment_keeps_a_value_written_in_between() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("enrich");
    let k = item(&mut db, "Enrich me");
    let id: i64 = db.conn.query_row("SELECT id FROM items WHERE key = ?1", [&k], |r| r.get(0)).unwrap();
    let w = format!("UPDATE items SET csl = json_set(csl, '$.note', 'kept') WHERE key = '{k}'");
    let resolved = Resolved {
        csl: json!({"type": "article-journal", "title": "Enrich me", "volume": "7"}),
        retracted: None,
        source: "pubmed",
        warnings: Vec::new(),
    };
    let (r, injected) =
        interleave(&mut db, BEGIN, &w, |db| ingest::merge_enrichment(db, id, &resolved));
    assert!(r.unwrap());
    let csl = csl_of(&db, &k);
    assert_eq!(csl["volume"], "7");
    assert!(!injected || csl["note"] == "kept", "間に書かれた note を古い CSL で消した: {csl}");
    done(dir, db);
}

/// 結果が Ok か、入口の決めた Err（BadInput / NotFound）か。SQLite の制約違反が素で出てはいけない
fn decided<T: std::fmt::Debug>(r: &openref_core::Result<T>) -> bool {
    matches!(r, Ok(_) | Err(openref_core::CoreError::BadInput(_)) | Err(openref_core::CoreError::NotFound(_)))
}

/// update_tag: 同名の確認の後に同じ名前のラベルが入っても、UNIQUE 違反を素で出さない
#[test]
fn update_tag_checks_name_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("tag");
    let a = tags::create_tag(&db, "alpha", None).unwrap();
    let (r, injected) =
        interleave(&mut db, BEGIN, "INSERT INTO tags (name) VALUES ('beta')", |db| {
            tags::update_tag(db, a, Some("beta"), None)
        });
    assert!(decided(&r), "確認の後に入った同名のラベルで素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// merge_tags: 存在の確認の後に統合先が消えても、外部キー違反を素で出さない
#[test]
fn merge_tags_checks_existence_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("merge");
    let k = item(&mut db, "Tagged");
    let a = tags::create_tag(&db, "target", None).unwrap();
    let b = tags::create_tag(&db, "source", None).unwrap();
    tags::attach_tag(&db, &k, b).unwrap();
    let del = format!("DELETE FROM tags WHERE id = {a}");
    let (r, injected) =
        interleave(&mut db, BEGIN, &del, |db| tags::merge_tags(db, &[b], a));
    assert!(decided(&r), "確認の後に消えた統合先で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// find_replace（ラベル）: 予定を立てた後に置換後と同じ名前のラベルが入っても、UNIQUE 違反を素で出さない
#[test]
fn find_replace_tags_plans_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("findrep");
    tags::create_tag(&db, "liver", None).unwrap();
    let (r, injected) =
        interleave(&mut db, BEGIN, "INSERT INTO tags (name) VALUES ('hepar')", |db| {
            tags::find_replace_tags(db, "liver", "hepar", false)
        });
    assert!(decided(&r), "予定の後に入った同名のラベルで素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

fn root_named(db: &Db, name: &str) -> i64 {
    count(db, &format!("SELECT count(*) FROM collections WHERE parent_id IS NULL AND name = '{name}' COLLATE NOCASE AND deleted_at IS NULL"))
}

/// create_collection: 兄弟の同名の確認の後に同じ名前のフォルダが入っても、同名の兄弟を作らない
#[test]
fn create_collection_checks_siblings_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("colnew");
    let ins = "INSERT INTO collections (key, name) VALUES ('COLOTHER', 'Liver')";
    let (r, injected) =
        interleave(&mut db, BEGIN, ins, |db| collections::create_collection(db, "liver", None));
    let n = root_named(&db, "liver");
    assert!(n <= 1, "同名の兄弟ができた（{n} 件・差し込み = {injected}・create = {r:?}）");
    done(dir, db);
}

/// rename_collection: 同上（改名）
#[test]
fn rename_collection_checks_siblings_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("colren");
    let id = collections::create_collection(&db, "Kidney", None).unwrap();
    let ins = "INSERT INTO collections (key, name) VALUES ('COLOTHER', 'Liver')";
    let (r, injected) = interleave(&mut db, BEGIN, ins, |db| {
        collections::rename_collection(db, id, "liver")
    });
    let n = root_named(&db, "liver");
    assert!(n <= 1, "改名で同名の兄弟ができた（{n} 件・差し込み = {injected}・rename = {r:?}）");
    done(dir, db);
}

/// ensure_collection_path: 段の照合の後に同じ名前のフォルダが入っても、同名の兄弟を作らない
#[test]
fn ensure_collection_path_checks_siblings_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("colpath");
    let ins = "INSERT INTO collections (key, name) VALUES ('COLOTHER', 'Liver')";
    let (r, injected) =
        interleave(&mut db, BEGIN, ins, |db| edit::ensure_collection_path(db, "Liver/HCC"));
    let n = root_named(&db, "liver");
    assert!(n <= 1, "パスの確保で同名の兄弟ができた（{n} 件・差し込み = {injected}・ensure = {r:?}）");
    done(dir, db);
}

/// MCP の create_collection（= ensure_path・親の解決も同じ tx）: 段の照合の後に同じ名前のフォルダが入っても、同名の兄弟を作らない
#[test]
fn mcp_create_collection_checks_siblings_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("mcpcol");
    let ins = "INSERT INTO collections (key, name) VALUES ('COLOTHER', 'Liver')";
    let (r, injected) = interleave(&mut db, BEGIN, ins, |db| {
        commands::call(db, "create_collection", &json!({"name": "Liver/HCC"}))
    });
    let n = root_named(&db, "liver");
    assert!(n <= 1, "MCP の create_collection で同名の兄弟ができた（{n} 件・差し込み = {injected}・create = {r:?}）");
    done(dir, db);
}

/// MCP の create_collection: 親の解決の後に親が消えても、外部キー違反を素で出さない（親の解決も同じ tx の中）
#[test]
fn mcp_create_collection_resolves_parent_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("mcpcolp");
    let p = collections::create_collection(&db, "Parent", None).unwrap();
    let del = format!("DELETE FROM collections WHERE id = {p}");
    let (r, injected) = interleave_any(&mut db, &[BEGIN, "INSERT INTO collections"], &del, |db| {
        commands::call(db, "create_collection", &json!({"name": "Child", "parent": "Parent"}))
    });
    assert!(decided(&r), "解決の後に消えた親で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    // 消えた親の rowid を新しい子が再利用すると、外部キーは通って自分を親に持つ輪ができる（親の解決が tx の外の形で実際に起きる）
    let broken = count(
        &db,
        "SELECT count(*) FROM collections c WHERE c.parent_id IS NOT NULL
           AND (c.parent_id = c.id OR NOT EXISTS (SELECT 1 FROM collections p WHERE p.id = c.parent_id))",
    );
    assert_eq!(broken, 0, "消えた親の下に子を作った（自分を親に持つ輪・親の無い行 = {broken} 件・差し込み = {injected}・結果 = {r:?}）");
    done(dir, db);
}

// ---- 読んでから別の文で書く入口: 間に完全に削除が入っても黙らない・素の SQLite のエラーを出さない ----

const PURGE_TRIGGERS_STAR: &[&str] = &[BEGIN, "UPDATE items SET starred"];
const PURGE_TRIGGERS_TRASH: &[&str] = &[BEGIN, "UPDATE items SET deleted_at"];

fn gone(db: &Db, key: &str) -> bool {
    count(db, &format!("SELECT count(*) FROM items WHERE key = '{key}'")) == 0
}

fn purge_sql(key: &str) -> String {
    format!("DELETE FROM items WHERE key = '{key}'")
}

/// set_starred / trash / restore: item の確認の後に完全に削除された item に Ok を返さない（UPDATE が 0 行のまま黙る）
#[test]
fn star_trash_restore_do_not_silently_succeed_on_an_item_purged_in_between() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let cases: [(&str, &'static [&'static str], fn(&Db, &str) -> openref_core::Result<()>); 3] = [
        ("set_starred", PURGE_TRIGGERS_STAR, |db, k| edit::set_starred(db, k, true)),
        ("trash", PURGE_TRIGGERS_TRASH, |db, k| edit::trash(db, k)),
        ("restore", PURGE_TRIGGERS_TRASH, |db, k| edit::restore(db, k)),
    ];
    for (name, triggers, f) in cases {
        let (dir, mut db) = setup(name);
        let k = item(&mut db, "Target");
        let (r, injected) = interleave_any(&mut db, triggers, &purge_sql(&k), |db| f(db, &k));
        assert!(
            decided(&r) && !(r.is_ok() && gone(&db, &k)),
            "{name}: 確認の後に完全に削除された item に Ok を返した（差し込み = {injected}・結果 = {r:?}）"
        );
        done(dir, db);
    }
}

/// attach_tag: item の確認の後に完全に削除されても、外部キー違反を素で出さない
#[test]
fn attach_tag_checks_item_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("attachtag");
    let k = item(&mut db, "Tagged");
    let t = tags::create_tag(&db, "liver", None).unwrap();
    let (r, injected) = interleave_any(&mut db, &[BEGIN, "INSERT OR IGNORE INTO item_tags"], &purge_sql(&k), |db| {
        tags::attach_tag(db, &k, t)
    });
    assert!(decided(&r), "確認の後に消えた item で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// attach_tag: ラベルの確認の後に消えても、外部キー違反を素で出さない
#[test]
fn attach_tag_checks_tag_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("attachtag2");
    let k = item(&mut db, "Tagged");
    let t = tags::create_tag(&db, "liver", None).unwrap();
    let del = format!("DELETE FROM tags WHERE id = {t}");
    let (r, injected) =
        interleave_any(&mut db, &[BEGIN, "INSERT OR IGNORE INTO item_tags"], &del, |db| tags::attach_tag(db, &k, t));
    assert!(decided(&r), "消えたラベルで素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// add_to_collection: 同上（フォルダ）
#[test]
fn add_to_collection_checks_item_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("addcol");
    let k = item(&mut db, "Filed");
    let c = collections::create_collection(&db, "Liver", None).unwrap();
    let (r, injected) =
        interleave_any(&mut db, &[BEGIN, "INSERT OR IGNORE INTO collection_items"], &purge_sql(&k), |db| {
            edit::add_to_collection(db, &k, c)
        });
    assert!(decided(&r), "確認の後に消えた item で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// add_note: 同上（メモ）
#[test]
fn add_note_checks_item_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("addnote");
    let k = item(&mut db, "Noted");
    let (r, injected) = interleave_any(&mut db, &[BEGIN, "INSERT INTO notes"], &purge_sql(&k), |db| {
        annotate::add_note(db, &k, "claude", "memo")
    });
    assert!(decided(&r), "確認の後に消えた item で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// add_annotation: PDF 添付の確認の後に完全に削除されても、外部キー違反を素で出さない
#[test]
fn add_annotation_checks_attachment_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("addann");
    let k = item(&mut db, "Annotated");
    db.conn
        .execute(
            "INSERT INTO attachments (key, item_id, kind, mode, path) SELECT 'ATTKEY01', id, 'pdf', 'linked', '/nowhere/a.pdf' FROM items WHERE key = ?1",
            [&k],
        )
        .unwrap();
    let na = annotate::NewAnnotation {
        author: "claude".into(),
        kind: "highlight".into(),
        quote: Some("q".into()),
        ..Default::default()
    };
    let (r, injected) = interleave_any(&mut db, &[BEGIN, "INSERT INTO annotations"], &purge_sql(&k), |db| {
        annotate::add_annotation(db, &k, &na)
    });
    assert!(decided(&r), "確認の後に消えた添付で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// 添付（managed へ書く経路）: item の確認の後に完全に削除されても、外部キー違反を素で出さない
#[test]
fn attach_checks_item_inside_the_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("attach");
    let k = item(&mut db, "Attached");
    let (r, injected) = interleave_any(&mut db, &[BEGIN, "INSERT INTO attachments"], &purge_sql(&k), |db| {
        edit::attach_auto_bytes(db, &k, "a.pdf", b"%PDF-1.4 not really")
    });
    assert!(decided(&r), "確認の後に消えた item で素の SQLite のエラー（差し込み = {injected}）: {r:?}");
    done(dir, db);
}

/// move_to_collection（MCP）: 足すと外すが 1 つの tx = 途中（両方に入った状態）が別の接続から見えない
#[test]
fn move_to_collection_is_one_write() {
    let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, mut db) = setup("move");
    let k = item(&mut db, "Moved");
    let from = collections::create_collection(&db, "From", None).unwrap();
    let to = collections::create_collection(&db, "To", None).unwrap();
    edit::add_to_collection(&db, &k, from).unwrap();
    let key_of = |id: i64| -> String {
        db.conn.query_row("SELECT key FROM collections WHERE id = ?1", [id], |r| r.get(0)).unwrap()
    };
    let (fk, tk) = (key_of(from), key_of(to));
    // 差し込み = 別の接続が「両方に入っている」を見たら印のラベルを作る
    let probe = format!(
        "INSERT INTO tags (name) SELECT 'seen-both' WHERE (SELECT count(*) FROM collection_items ci JOIN items i ON i.id = ci.item_id WHERE i.key = '{k}') = 2"
    );
    // 足した後の、次の BEGIN か外す文の直前で覗く（間で commit して tx を分けた形も、tx の無い形も落ちる）
    let (r, injected) = interleave_after(
        &mut db,
        Some("INSERT OR IGNORE INTO collection_items"),
        &[BEGIN, "DELETE FROM collection_items"],
        &probe,
        |db| commands::call(db, "move_to_collection", &json!({"key": k, "from": fk, "to": tk})),
    );
    r.unwrap();
    let seen = count(&db, "SELECT count(*) FROM tags WHERE name = 'seen-both'");
    assert_eq!(seen, 0, "移動の途中（足した後・外す前）が別の接続から見えた（差し込み = {injected}）");
    let n = count(&db, &format!("SELECT count(*) FROM collection_items ci JOIN items i ON i.id = ci.item_id WHERE i.key = '{k}'"));
    assert_eq!(n, 1);
    done(dir, db);
}
