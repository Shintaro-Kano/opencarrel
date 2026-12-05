//! 同期の試験の道具: 偽の Mac（app_dir・DB・置き場を別の絶対パスに）と、置き場の間で `_sync/` のファイルを運ぶ運び手
#![allow(dead_code)]

use openref_core::{carrel_root, dbsync, Db};
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn base(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("openref-dbsync-{tag}-{}-{}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

pub struct Mac {
    pub name: String,
    pub app: PathBuf,
    pub root: PathBuf,
    pub db: Db,
}

impl Mac {
    pub fn new(base: &Path, name: &str) -> Mac {
        let app = base.join(name).join("app");
        let root = base.join(name).join("OpenCarrel");
        let db = Db::open(&app.join("openref.sqlite")).unwrap();
        let dev = carrel_root::device_id(&db).unwrap();
        carrel_root::ensure_layout(&root, &dev).unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        Mac { name: name.into(), app, root, db }
    }

    /// 置き場のフォルダ `root` を他の Mac と共有する偽の Mac（クラウドの共有フォルダを同じパスで見る形）
    pub fn with_root(base: &Path, name: &str, root: &Path) -> Mac {
        let app = base.join(name).join("app");
        let db = Db::open(&app.join("openref.sqlite")).unwrap();
        let dev = carrel_root::device_id(&db).unwrap();
        carrel_root::ensure_layout(root, &dev).unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        Mac { name: name.into(), app, root: root.to_path_buf(), db }
    }

    /// 同じ DB を別の接続で開き直す
    pub fn reopen(&mut self) {
        self.db = Db::open(&self.app.join("openref.sqlite")).unwrap();
    }

    pub fn lib(&self) -> PathBuf {
        self.root.join("Library")
    }

    pub fn sd(&self) -> PathBuf {
        self.lib().join("_sync")
    }

    pub fn enable(&self) -> dbsync::EnableReport {
        dbsync::enable(&self.db).unwrap()
    }

    pub fn run(&self) -> dbsync::RunReport {
        let r = dbsync::run(&self.db).unwrap();
        assert!(r.state == "ok", "{}: run の状態 {} {:?}", self.name, r.state, r.reason);
        r
    }

    pub fn run_at(&self, ms: i64) -> dbsync::RunReport {
        dbsync::run_with(&self.db, &dbsync::Options { now_ms: Some(ms), ..Default::default() }).unwrap()
    }

    pub fn sync_id(&self) -> String {
        self.db.conn.query_row("SELECT sync_id FROM sync_state", [], |r| r.get(0)).unwrap()
    }

    pub fn count(&self, sql: &str) -> i64 {
        self.db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    pub fn csl(&self, key: &str) -> Value {
        let s: String = self.db.conn.query_row("SELECT csl FROM items WHERE key = ?1", [key], |r| r.get(0)).unwrap();
        serde_json::from_str(&s).unwrap()
    }

    pub fn new_item(&mut self, title: &str) -> String {
        openref_core::edit::create_manual(&mut self.db, &json!({"type": "article-journal", "title": title})).unwrap()
    }

    pub fn set_csl(&mut self, key: &str, f: impl FnOnce(&mut Map<String, Value>)) {
        let mut c = self.csl(key);
        f(c.as_object_mut().unwrap());
        openref_core::edit::update_csl(&mut self.db, key, &c).unwrap();
    }
}

/// `_sync/` の下の相対パスの一覧（format.json・devices・log・pack。tmp は運ばない）
pub fn sync_files(m: &Mac) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { n.clone() } else { format!("{rel}/{n}") };
            if r == "tmp" || r.starts_with("tmp/") {
                continue;
            }
            if e.path().is_dir() {
                walk(&e.path(), &r, out);
            } else {
                out.push(r);
            }
        }
    }
    walk(&m.sd(), "", &mut out);
    out.sort();
    out
}

/// 運び手: from の `_sync/` のファイルのうち `pick` が通す物を to へ写す（devices は置き換え・他は無ければ置く）。
/// 同じ置き場を使う 2 台の間では運ばない（同じパスへの写しはファイルを 0 バイトにする）
pub fn carry_if(from: &Mac, to: &Mac, mut pick: impl FnMut(&str) -> bool) -> usize {
    if same_place(&from.sd(), &to.sd()) {
        return 0;
    }
    let mut n = 0;
    for rel in sync_files(from) {
        if !pick(&rel) {
            continue;
        }
        let src = from.sd().join(&rel);
        let dst = to.sd().join(&rel);
        let replace = rel.starts_with("devices/");
        if dst.exists() && !replace {
            continue;
        }
        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::fs::copy(&src, &dst).unwrap();
        n += 1;
    }
    n
}

fn same_place(a: &Path, b: &Path) -> bool {
    a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

pub fn carry(from: &Mac, to: &Mac) -> usize {
    carry_if(from, to, |_| true)
}

/// 全部の Mac の間で運ぶ
pub fn carry_all(macs: &[&Mac]) {
    for a in macs {
        for b in macs {
            if a.name != b.name {
                carry(a, b);
            }
        }
    }
}

/// 揃うまで回して運ぶ
pub fn settle_all(macs: &[&Mac]) {
    for _ in 0..4 {
        for m in macs {
            m.run();
        }
        carry_all(macs);
    }
    for m in macs {
        m.run();
    }
}

fn strip_nulls(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, strip_nulls(v))).collect()),
        x => x,
    }
}

/// 控えの射影（Mac の間で同じであるべき物）
pub fn state_projection(db: &Db) -> Value {
    let c = &db.conn;
    let objs: Vec<Value> = c
        .prepare("SELECT kind, key, creator, born, tomb_clock FROM sync_obj ORDER BY kind, key")
        .unwrap()
        .query_map([], |r| {
            Ok(json!([r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?]))
        })
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    let fields: Vec<Value> = c
        .prepare("SELECT kind, key, field, value, clock, device FROM sync_field ORDER BY kind, key, field")
        .unwrap()
        .query_map([], |r| {
            Ok(json!([r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?]))
        })
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    json!({ "objs": objs, "fields": fields })
}

fn rows(db: &Db, sql: &str, n: usize) -> Vec<Value> {
    let mut st = db.conn.prepare(sql).unwrap();
    let mut out: Vec<Value> = st
        .query_map([], |r| {
            let mut v = Vec::new();
            for i in 0..n {
                let x: rusqlite::types::Value = r.get(i)?;
                v.push(match x {
                    rusqlite::types::Value::Null => Value::Null,
                    rusqlite::types::Value::Integer(i) => json!(i),
                    rusqlite::types::Value::Real(f) => json!(f),
                    rusqlite::types::Value::Text(s) => json!(s),
                    rusqlite::types::Value::Blob(_) => json!("blob"),
                });
            }
            Ok(Value::Array(v))
        })
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    out.sort_by_key(|v| v.to_string());
    out
}

/// 蔵書の表の射影（整数 id・派生物は比べない・CSL は JSON として null の鍵を除いて比べる・添付と注釈は `lib` の中の物だけ）
pub fn table_projection(db: &Db, lib: &Path) -> Value {
    let items: Vec<Value> = rows(db, "SELECT key, csl, starred, date_added, deleted_at FROM items", 5)
        .into_iter()
        .map(|mut r| {
            r[1] = strip_nulls(serde_json::from_str(r[1].as_str().unwrap()).unwrap());
            r
        })
        .collect();
    let libs = lib.to_string_lossy().to_string() + "/";
    let atts: Vec<Value> = rows(db, "SELECT a.key, i.key, a.kind, a.path, a.md5, a.page_count, a.date_added FROM attachments a JOIN items i ON i.id = a.item_id", 7)
        .into_iter()
        .filter_map(|mut r| {
            let p = r[3].as_str().unwrap().to_string();
            let rel = p.strip_prefix(&libs)?.to_string();
            r[3] = json!(rel);
            Some(r)
        })
        .collect();
    let att_keys: Vec<String> = atts.iter().map(|r| r[0].as_str().unwrap().to_string()).collect();
    let anns: Vec<Value> = rows(
        db,
        "SELECT n.key, a.key, n.author, n.kind, n.color, n.comment, n.page, n.quote, n.prefix, n.suffix, n.rects, n.sort_key, n.date_added, n.date_modified
         FROM annotations n JOIN attachments a ON a.id = n.attachment_id",
        14,
    )
    .into_iter()
    .filter(|r| att_keys.contains(&r[1].as_str().unwrap().to_string()))
    .collect();
    json!({
        "items": items,
        "items_dates": rows(db, "SELECT key, date_modified FROM items", 2),
        "collections": rows(db, "SELECT c.key, c.name, p.key, c.deleted_at FROM collections c LEFT JOIN collections p ON p.id = c.parent_id", 4),
        "tags": rows(db, "SELECT name, color, sort_order FROM tags", 3),
        "item_tags": rows(db, "SELECT i.key, t.name FROM item_tags it JOIN items i ON i.id = it.item_id JOIN tags t ON t.id = it.tag_id", 2),
        "collection_items": rows(db, "SELECT c.key, i.key FROM collection_items ci JOIN collections c ON c.id = ci.collection_id JOIN items i ON i.id = ci.item_id", 2),
        "notes": rows(db, "SELECT n.key, i.key, n.author, n.content_md, n.date_added FROM notes n JOIN items i ON i.id = n.item_id", 5),
        "searches": rows(db, "SELECT name, query_json FROM saved_searches", 2),
        "attachments": atts,
        "annotations": anns,
    })
}

pub fn assert_same(macs: &[&Mac]) {
    for m in macs {
        assert_marked(m);
    }
    let a = macs[0];
    let sa = state_projection(&a.db);
    let ta = table_projection(&a.db, &a.lib());
    for b in &macs[1..] {
        let sb = state_projection(&b.db);
        assert!(sa == sb, "{} と {} の控えが違う\n{}\n----\n{}", a.name, b.name, diff_text(&sa, &sb), "");
        let tb = table_projection(&b.db, &b.lib());
        assert!(ta == tb, "{} と {} の表が違う\n{}", a.name, b.name, diff_text(&ta, &tb));
    }
}

pub fn diff_text(a: &Value, b: &Value) -> String {
    let fa = flatten(a);
    let fb = flatten(b);
    let mut out = String::new();
    for (k, v) in &fa {
        if fb.get(k) != Some(v) {
            out += &format!("- {k} = {v}\n+ {k} = {:?}\n", fb.get(k));
        }
    }
    for (k, v) in &fb {
        if !fa.contains_key(k) {
            out += &format!("+ {k} = {v}\n");
        }
    }
    out.chars().take(6000).collect()
}

fn flatten(v: &Value) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    fn go(v: &Value, p: String, m: &mut BTreeMap<String, String>) {
        match v {
            Value::Object(o) => {
                for (k, x) in o {
                    go(x, format!("{p}.{k}"), m);
                }
            }
            Value::Array(a) if a.iter().all(|x| x.is_array()) => {
                for x in a {
                    m.insert(format!("{p}[{}]", x.get(0).map(|y| y.to_string()).unwrap_or_default() + &x.get(1).map(|y| y.to_string()).unwrap_or_default() + &x.get(2).map(|y| y.to_string()).unwrap_or_default()), x.to_string());
                }
            }
            x => {
                m.insert(p, x.to_string());
            }
        }
    }
    go(v, String::new(), &mut m);
    m
}

pub fn exec(m: &Mac, sql: &str) {
    m.db.conn.execute_batch(sql).unwrap();
}

pub fn item_id(m: &Mac, key: &str) -> i64 {
    m.db.conn.query_row("SELECT id FROM items WHERE key = ?1", [key], |r| r.get(0)).unwrap()
}

pub fn coll_key(m: &Mac, id: i64) -> String {
    m.db.conn.query_row("SELECT key FROM collections WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

pub fn coll_id(m: &Mac, key: &str) -> Option<i64> {
    m.db.conn.query_row("SELECT id FROM collections WHERE key = ?1", [key], |r| r.get(0)).ok()
}

pub fn outbox_len(m: &Mac) -> i64 {
    m.count("SELECT COUNT(*) FROM sync_outbox")
}

pub fn insert_attachment(m: &Mac, item: &str, key: &str, path: &Path) {
    let id = item_id(m, item);
    m.db.conn
        .execute(
            "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES (?1, ?2, 'pdf', 'linked', ?3, 'abc')",
            params![key, id, path.to_string_lossy()],
        )
        .unwrap();
}

/// 偽の Mac の log を置き場に作る（末尾の検査つき）
pub fn forge_log(sd: &Path, dev: &str, seq: i64, lines: &[String]) -> Vec<u8> {
    use sha2::Digest;
    let mut buf = Vec::new();
    buf.extend_from_slice(json!({"h": {"format": 1, "device": dev, "seq": seq, "inc": "forged"}}).to_string().as_bytes());
    buf.push(b'\n');
    for l in lines {
        buf.extend_from_slice(l.as_bytes());
        buf.push(b'\n');
    }
    let sha: String = sha2::Sha256::digest(&buf).iter().map(|b| format!("{b:02x}")).collect();
    buf.extend_from_slice(json!({"end": {"lines": lines.len(), "sha256": sha}}).to_string().as_bytes());
    buf.push(b'\n');
    let p = sd.join("log").join(dev).join(format!("{seq:010}.jsonl"));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, &buf).unwrap();
    buf
}

pub fn forge_device(sd: &Path, dev: &str, last_seq: i64) {
    let p = sd.join("devices").join(format!("{dev}.json"));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, json!({"format": 1, "id": dev, "name": "Mac F", "incarnation": "forged", "last_seq": last_seq, "read": {}, "pack_seq": 0, "updated_at": "2099-01-01T00:00:00.000Z"}).to_string()).unwrap();
}

pub fn clock_hex(ms: i64) -> String {
    format!("{:016x}", (ms as u64) << 16)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

pub fn line(t: &str, k: &str, o: Option<&str>, f: &str, v: Value, c: &str, d: &str) -> String {
    json!({"t": t, "k": k, "o": o, "f": f, "v": v, "c": c, "p": null, "d": d}).to_string()
}

pub const FAKE: &str = "ffffffffffffffffffffffffffffffff";

/// 偽の Mac の pack を置き場に作る（gzip・末尾の検査つき）
pub fn forge_pack(sd: &Path, dev: &str, n: i64, covers: Value, lines: &[String]) {
    use sha2::Digest;
    use std::io::Write;
    let mut buf = Vec::new();
    buf.extend_from_slice(json!({"h": {"format": 1, "device": dev, "pack": n, "inc": "forged", "covers": covers, "counts": {}}}).to_string().as_bytes());
    buf.push(b'\n');
    for l in lines {
        buf.extend_from_slice(l.as_bytes());
        buf.push(b'\n');
    }
    let sha: String = sha2::Sha256::digest(&buf).iter().map(|b| format!("{b:02x}")).collect();
    buf.extend_from_slice(json!({"end": {"lines": lines.len(), "sha256": sha}}).to_string().as_bytes());
    buf.push(b'\n');
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(&buf).unwrap();
    let p = sd.join("pack").join(dev).join(format!("{n:010}.jsonl.gz"));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, e.finish().unwrap()).unwrap();
}

/// 自分の log に出した行（全部の番号）
pub fn own_lines(m: &Mac) -> Vec<Value> {
    let id = m.sync_id();
    let mut out = Vec::new();
    for rel in sync_files(m) {
        if rel.starts_with(&format!("log/{id}/")) {
            for l in std::fs::read_to_string(m.sd().join(&rel)).unwrap().lines() {
                let v: Value = serde_json::from_str(l).unwrap();
                if v.get("t").is_some() {
                    out.push(v);
                }
            }
        }
    }
    out
}

pub fn outbox_seq(m: &Mac) -> i64 {
    m.db.conn.query_row("SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'sync_outbox'), 0)", [], |r| r.get(0)).unwrap()
}

/// 回の後の不変条件: 表に行がある物は、書けなかった印を持つか、表の姿が控えの書くはずの姿と同じ
/// （控えから表の姿を、同期の処理とは別にここで組み立てて比べる）
pub fn assert_marked(m: &Mac) {
    let bad = unmarked(m);
    assert!(bad.is_empty(), "{}: 表が控えと食い違うのに印の無い物\n{}", m.name, bad.join("\n"));
}

pub fn unmarked(m: &Mac) -> Vec<String> {
    let c = &m.db.conn;
    let objs: Vec<(String, String, bool, bool)> = c
        .prepare("SELECT kind, key, tomb_clock IS NOT NULL, stuck <> 0 FROM sync_obj ORDER BY kind, key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    let mut bad = Vec::new();
    for (kind, key, tomb, stuck) in objs {
        // 印のある物・差をまだ出していない手元の編集（outbox に残る = 置き場の Library/ が見えない回の添付のパス）は対象外
        let pending: i64 = c.query_row("SELECT COUNT(*) FROM sync_outbox WHERE kind = ?1 AND key = ?2", [&kind, &key], |r| r.get(0)).unwrap();
        if stuck || pending > 0 {
            continue;
        }
        let fields: BTreeMap<String, Value> = c
            .prepare("SELECT field, value FROM sync_field WHERE kind = ?1 AND key = ?2")
            .unwrap()
            .query_map([&kind, &key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|x| {
                let (f, v) = x.unwrap();
                (f, serde_json::from_str(&v).unwrap())
            })
            .collect();
        let Some(table) = table_row(m, &kind, &key, &fields) else { continue };
        if tomb {
            bad.push(format!("{kind}:{key} 墓標なのに表に行がある"));
            continue;
        }
        let want = control_row(m, &kind, &fields, &table);
        if want != table {
            bad.push(format!("{kind}:{key}\n  表   {table}\n  控え {want}"));
        }
    }
    bad
}

fn get(f: &BTreeMap<String, Value>, k: &str) -> Value {
    f.get(k).cloned().unwrap_or(Value::Null)
}

fn one(c: &rusqlite::Connection, sql: &str, key: &str, n: usize) -> Option<Vec<Value>> {
    let mut st = c.prepare(sql).unwrap();
    let mut rows = st
        .query_map([key], |r| {
            let mut v = Vec::new();
            for i in 0..n {
                let x: rusqlite::types::Value = r.get(i)?;
                v.push(match x {
                    rusqlite::types::Value::Null => Value::Null,
                    rusqlite::types::Value::Integer(i) => json!(i),
                    rusqlite::types::Value::Real(f) => json!(f),
                    rusqlite::types::Value::Text(s) => json!(s),
                    rusqlite::types::Value::Blob(_) => json!("blob"),
                });
            }
            Ok(v)
        })
        .unwrap()
        .map(|x| x.unwrap());
    rows.next()
}

fn tag_ids_of(c: &rusqlite::Connection, key: &str) -> Vec<(i64, String)> {
    c.prepare("SELECT id, name FROM tags")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .filter(|(_, n)| dbsync::wire::tag_key(n) == key)
        .collect()
}

/// 表の行（比べる形）。行が無い物は None。同じ key の行が 2 つ以上あるタグ・保存した検索は、その行の全部
/// （控えの姿と同じにならない = 印を持つはず）。文献の所属のうち key の重なるタグは、控えがその所属の値を持つ物だけ
fn table_row(m: &Mac, kind: &str, key: &str, fields: &BTreeMap<String, Value>) -> Option<Value> {
    let c = &m.db.conn;
    match kind {
        "item" => {
            let r = one(c, "SELECT id, csl, starred, date_added, deleted_at FROM items WHERE key = ?1", key, 5)?;
            let id = r[0].as_i64().unwrap();
            let cols: Vec<String> = c
                .prepare("SELECT c.key FROM collection_items ci JOIN collections c ON c.id = ci.collection_id WHERE ci.item_id = ?1 ORDER BY c.key")
                .unwrap()
                .query_map([id], |r| r.get(0))
                .unwrap()
                .map(|x| x.unwrap())
                .collect();
            let mut tags: Vec<String> = c
                .prepare("SELECT t.name FROM item_tags it JOIN tags t ON t.id = it.tag_id WHERE it.item_id = ?1")
                .unwrap()
                .query_map([id], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|x| dbsync::wire::tag_key(&x.unwrap()))
                .filter(|k| tag_ids_of(c, k).len() == 1 || fields.contains_key(&format!("tag:{k}")))
                .collect();
            tags.sort();
            tags.dedup();
            let csl = strip_nulls(serde_json::from_str(r[1].as_str().unwrap()).unwrap());
            Some(json!([csl, r[2].as_i64() != Some(0), r[3], r[4], cols, tags]))
        }
        "collection" => {
            let r = one(c, "SELECT c.name, p.key, c.deleted_at FROM collections c LEFT JOIN collections p ON p.id = c.parent_id WHERE c.key = ?1", key, 3)?;
            Some(Value::Array(r))
        }
        "tag" => {
            let ids = tag_ids_of(c, key);
            if ids.len() > 1 {
                let rows: Vec<Value> = ids
                    .iter()
                    .filter_map(|(id, _)| one(c, "SELECT name, color, sort_order FROM tags WHERE id = CAST(?1 AS INTEGER)", &id.to_string(), 3).map(Value::Array))
                    .collect();
                return Some(json!({ "重なる行": rows }));
            }
            if ids.is_empty() {
                return None;
            }
            let r = one(c, "SELECT name, color, sort_order FROM tags WHERE id = CAST(?1 AS INTEGER)", &ids[0].0.to_string(), 3)?;
            Some(Value::Array(r))
        }
        "search" => {
            let hits: Vec<String> = c
                .prepare("SELECT name, query_json FROM saved_searches")
                .unwrap()
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .unwrap()
                .map(|x| x.unwrap())
                .filter(|(n, _)| dbsync::wire::nfc(n) == key)
                .map(|(_, q)| q)
                .collect();
            match hits.len() {
                0 => None,
                1 => Some(json!([hits[0]])),
                _ => Some(json!({ "重なる行": hits })),
            }
        }
        "attachment" => {
            let r = one(
                c,
                "SELECT i.key, a.kind, a.path, a.md5, a.page_count, a.edition, a.doi_check, a.date_added FROM attachments a JOIN items i ON i.id = a.item_id WHERE a.key = ?1",
                key,
                8,
            )?;
            Some(Value::Array(r))
        }
        "annotation" => {
            let r = one(
                c,
                "SELECT a.key, n.author, n.kind, n.color, n.comment, n.page, n.quote, n.prefix, n.suffix, n.rects, n.sort_key, n.date_added, n.date_modified
                 FROM annotations n JOIN attachments a ON a.id = n.attachment_id WHERE n.key = ?1",
                key,
                13,
            )?;
            Some(Value::Array(r))
        }
        "note" => {
            let r = one(c, "SELECT i.key, n.author, n.content_md, n.date_added, n.date_modified FROM notes n JOIN items i ON i.id = n.item_id WHERE n.key = ?1", key, 5)?;
            Some(Value::Array(r))
        }
        _ => None,
    }
}

/// 控えの項目から組み立てた、表に書くはずの姿（`table` = 控えが値を持たない項目は表の値を保つ所に使う）
fn control_row(m: &Mac, kind: &str, f: &BTreeMap<String, Value>, table: &Value) -> Value {
    let c = &m.db.conn;
    let on_table = |sql: &str, k: &str| one(c, sql, k, 1).is_some();
    match kind {
        "item" => {
            let mut csl = Map::new();
            let mut cols = Vec::new();
            let mut tags = Vec::new();
            for (k, v) in f {
                if let Some(x) = k.strip_prefix("csl.") {
                    if !v.is_null() {
                        csl.insert(x.to_string(), v.clone());
                    }
                } else if let Some(x) = k.strip_prefix("col:") {
                    if *v == json!(true) && on_table("SELECT 1 FROM collections WHERE key = ?1", x) {
                        cols.push(x.to_string());
                    }
                } else if let Some(x) = k.strip_prefix("tag:") {
                    // key の重なるタグの所属は表に書けない = 表に無いのは書き待ち（重なりが解けた回に書く）。表にあって控えが外す物だけ食い違い
                    let n = tag_ids_of(c, x).len();
                    let on_table = table[5].as_array().is_some_and(|a| a.iter().any(|t| t == x));
                    if *v == json!(true) && (n == 1 || (n > 1 && on_table)) {
                        tags.push(x.to_string());
                    }
                }
            }
            cols.sort();
            tags.sort();
            json!([strip_nulls(Value::Object(csl)), get(f, "starred") == json!(true), get(f, "date_added"), get(f, "deleted_at"), cols, tags])
        }
        "collection" => {
            let parent = match get(f, "parent") {
                Value::String(p) if on_table("SELECT 1 FROM collections WHERE key = ?1", &p) => json!(p),
                _ => Value::Null,
            };
            json!([get(f, "name"), parent, get(f, "deleted_at")])
        }
        "tag" => {
            let so = match get(f, "sort_order") {
                Value::Null => json!(0),
                v => v,
            };
            if get(f, "alive") != json!(true) {
                return json!("alive でない");
            }
            json!([get(f, "name"), get(f, "color"), so])
        }
        "search" => {
            if get(f, "alive") != json!(true) {
                return json!("alive でない");
            }
            json!([get(f, "query_json")])
        }
        "attachment" => {
            // パスが空（相手の Library/ の外）の物は表のパスを保つ
            let path = match get(f, "path") {
                Value::String(p) if !p.is_empty() => json!(m.lib().join(p).to_string_lossy()),
                _ => table[2].clone(),
            };
            json!([get(f, "item"), get(f, "kind"), path, get(f, "md5"), get(f, "page_count"), get(f, "edition"), get(f, "doi_check"), get(f, "date_added")])
        }
        "annotation" => json!([
            get(f, "attachment"),
            get(f, "author"),
            get(f, "kind"),
            get(f, "color"),
            get(f, "comment"),
            get(f, "page"),
            get(f, "quote"),
            get(f, "prefix"),
            get(f, "suffix"),
            get(f, "rects"),
            get(f, "sort_key"),
            get(f, "date_added"),
            get(f, "date_modified")
        ]),
        "note" => json!([get(f, "item"), get(f, "author"), get(f, "content_md"), get(f, "date_added"), get(f, "date_modified")]),
        _ => Value::Null,
    }
}
