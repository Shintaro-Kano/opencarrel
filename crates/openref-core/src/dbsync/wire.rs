//! 変更の行の形・項目の型・表の行と項目の行き来・添付のパスの検査

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

pub const KINDS: &[&str] = &["item", "collection", "tag", "attachment", "annotation", "note", "search"];
/// 同期より前からある物の作り主
pub const LEGACY: &str = "legacy";

/// 変更の行（log と pack の 1 行）
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Line {
    pub t: String,
    pub k: String,
    #[serde(default)]
    pub o: Option<String>,
    pub f: String,
    #[serde(default)]
    pub v: Value,
    pub c: String,
    #[serde(default)]
    pub p: Option<String>,
    pub d: String,
}

impl Line {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// key を名前で持つ種類（作り主・墓標を使わない）
pub fn by_name(kind: &str) -> bool {
    kind == "tag" || kind == "search"
}

pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// タグの同一性 = NFC + 小文字
pub fn tag_key(name: &str) -> String {
    nfc(name).to_lowercase()
}

/// 作り主の印から Mac の ID（同期より前からある物は None）
pub fn creator_device(c: &str) -> Option<&str> {
    c.split_once(':').map(|(d, _)| d).filter(|d| is_hex32(d))
}

pub fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_obj_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn valid_key(kind: &str, k: &str) -> bool {
    match kind {
        "tag" => !k.is_empty() && k.len() <= 4096 && tag_key(k) == k,
        "search" => !k.is_empty() && k.len() <= 4096 && nfc(k) == k,
        _ => valid_obj_key(k),
    }
}

fn valid_creator(kind: &str, o: &Option<String>) -> bool {
    match (by_name(kind), o) {
        (true, None) => true,
        (false, Some(s)) if s == LEGACY => true,
        (false, Some(s)) if s.starts_with("legacy:") => s.len() <= 128,
        (false, Some(s)) => match s.split_once(':') {
            Some((d, c)) => is_hex32(d) && super::clock::decode(c).is_some(),
            None => false,
        },
        _ => false,
    }
}

fn is_str(v: &Value) -> bool {
    v.is_string()
}
fn str_or_null(v: &Value) -> bool {
    v.is_string() || v.is_null()
}
fn int_or_null(v: &Value) -> bool {
    v.is_i64() || v.is_null()
}

/// 項目と値の型の検査
pub fn valid_field(kind: &str, f: &str, v: &Value) -> bool {
    if f == "$new" || f == "$del" {
        return v.is_null();
    }
    match kind {
        "item" => {
            if let Some(k) = f.strip_prefix("csl.") {
                return !k.is_empty();
            }
            if let Some(k) = f.strip_prefix("col:") {
                return valid_obj_key(k) && v.is_boolean();
            }
            if let Some(k) = f.strip_prefix("tag:") {
                return valid_key("tag", k) && v.is_boolean();
            }
            match f {
                "starred" => v.is_boolean(),
                "date_added" => is_str(v),
                "date_modified" | "deleted_at" => str_or_null(v),
                _ => false,
            }
        }
        "collection" => match f {
            "name" => is_str(v),
            "parent" => v.is_null() || v.as_str().is_some_and(valid_obj_key),
            "deleted_at" => str_or_null(v),
            _ => false,
        },
        "tag" => match f {
            "name" => is_str(v),
            "color" => str_or_null(v),
            "sort_order" => v.is_i64(),
            "alive" => v.is_boolean(),
            _ => false,
        },
        "attachment" => match f {
            "item" => v.as_str().is_some_and(valid_obj_key),
            "kind" | "path" | "date_added" => is_str(v),
            "md5" | "edition" | "doi_check" => str_or_null(v),
            "page_count" => int_or_null(v),
            _ => false,
        },
        "annotation" => match f {
            "attachment" => v.as_str().is_some_and(valid_obj_key),
            "author" | "kind" | "date_added" | "date_modified" => is_str(v),
            "color" | "comment" | "quote" | "prefix" | "suffix" | "rects" | "sort_key" => str_or_null(v),
            "page" => int_or_null(v),
            _ => false,
        },
        "note" => matches!(f, "item" if v.as_str().is_some_and(valid_obj_key))
            || matches!(f, "author" | "content_md" | "date_added" | "date_modified" if is_str(v)),
        "search" => match f {
            "query_json" => is_str(v),
            "alive" => v.is_boolean(),
            _ => false,
        },
        _ => false,
    }
}

/// 行の検査（理由を返す）
pub fn check_line(l: &Line) -> std::result::Result<(), String> {
    if !KINDS.contains(&l.t.as_str()) {
        return Err(format!("知らない種類 {}", l.t));
    }
    if !valid_key(&l.t, &l.k) {
        return Err("key の形が違う".into());
    }
    if !valid_creator(&l.t, &l.o) {
        return Err("作り主の形が違う".into());
    }
    if super::clock::decode(&l.c).is_none() {
        return Err("時計の形が違う".into());
    }
    if l.p.as_deref().is_some_and(|p| super::clock::decode(p).is_none()) {
        return Err("前の時計の形が違う".into());
    }
    if !is_hex32(&l.d) {
        return Err("Mac の ID の形が違う".into());
    }
    if by_name(&l.t) && (l.f == "$new" || l.f == "$del") {
        return Err("名前の物に作った / 墓標の行".into());
    }
    if !valid_field(&l.t, &l.f, &l.v) {
        return Err(format!("項目 {} の型が合わない", l.f));
    }
    Ok(())
}

/// 物ごとの控え
#[derive(Debug, Clone, Default)]
pub struct Field {
    pub value: Value,
    pub clock: String,
    pub device: String,
    pub prev: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ObjState {
    pub exists: bool,
    pub creator: Option<String>,
    pub born: Option<String>,
    pub tomb: Option<(String, String)>,
    pub local: bool,
    pub stuck: bool,
    /// 表に書けなかった時点の表の値
    pub stuck_row: Option<Map<String, Value>>,
    pub fields: BTreeMap<String, Field>,
}

impl ObjState {
    pub fn val(&self, f: &str) -> Option<&Value> {
        self.fields.get(f).map(|x| &x.value).filter(|v| !v.is_null())
    }
    pub fn str(&self, f: &str) -> Option<&str> {
        self.val(f).and_then(|v| v.as_str())
    }
    pub fn flag(&self, f: &str) -> bool {
        self.val(f).and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

pub fn load_obj(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<ObjState> {
    let mut st = ObjState::default();
    if let Some((creator, born, tc, td, local)) = conn
        .prepare_cached("SELECT creator, born, tomb_clock, tomb_device, local, stuck, stuck_row FROM sync_obj WHERE kind = ?1 AND key = ?2")?
        .query_row([kind, key], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, (r.get::<_, i64>(4)?, r.get::<_, i64>(5)?, r.get::<_, Option<String>>(6)?)))
        })
        .optional()?
    {
        st.exists = true;
        st.creator = creator;
        st.born = born;
        st.tomb = tc.zip(td);
        st.local = local.0 != 0;
        st.stuck = local.1 != 0;
        st.stuck_row = local.2.and_then(|t| match serde_json::from_str::<Value>(&t) {
            Ok(Value::Object(m)) => Some(m),
            _ => None,
        });
    }
    let mut stmt = conn.prepare_cached("SELECT field, value, clock, device, prev FROM sync_field WHERE kind = ?1 AND key = ?2")?;
    let rows = stmt.query_map([kind, key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
    })?;
    for row in rows {
        let (f, v, c, d, p) = row?;
        st.fields.insert(f, Field { value: serde_json::from_str(&v).unwrap_or(Value::Null), clock: c, device: d, prev: p });
    }
    Ok(st)
}

/// 同期の 1 回の文脈（置き場・自分の ID・時刻・タグの索引）
pub struct Ctx {
    pub lib: PathBuf,
    pub lib_canon: PathBuf,
    pub me: String,
    pub now_ms: i64,
    /// 置き場の Library/ を見えない物として扱う（回の途中で見えなくなったときの再現）
    pub hidden: bool,
    tags: RefCell<Option<HashMap<String, Vec<i64>>>>,
}

impl Ctx {
    pub fn new(lib: PathBuf, me: String, now_ms: i64) -> Self {
        let lib_canon = std::fs::canonicalize(&lib).unwrap_or_else(|_| lib.clone());
        Ctx { lib, lib_canon, me, now_ms, hidden: false, tags: RefCell::new(None) }
    }

    /// 置き場の Library/ が見えるか（見えない間は添付のパスを確かめられない）
    pub fn lib_visible(&self) -> bool {
        !self.hidden && self.lib.is_dir()
    }

    pub fn forget_tags(&self) {
        *self.tags.borrow_mut() = None;
    }

    /// タグの key → 行の id（2 つ以上 = 手元で同期の key が重なっている）
    pub fn tag_ids(&self, conn: &Connection, key: &str) -> rusqlite::Result<Vec<i64>> {
        if self.tags.borrow().is_none() {
            let mut m: HashMap<String, Vec<i64>> = HashMap::new();
            let mut stmt = conn.prepare("SELECT id, name FROM tags")?;
            for r in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
                let (id, name) = r?;
                m.entry(tag_key(&name)).or_default().push(id);
            }
            *self.tags.borrow_mut() = Some(m);
        }
        Ok(self.tags.borrow().as_ref().and_then(|m| m.get(key).cloned()).unwrap_or_default())
    }

    pub fn ambiguous_tag(&self, conn: &Connection, key: &str) -> rusqlite::Result<bool> {
        Ok(self.tag_ids(conn, key)?.len() > 1)
    }
}

/// パスの実体（symlink を解いた先）。無ければ、存在する所までの祖先を解いて残りを繋ぐ。解けなければ None
fn resolved(p: &Path) -> Option<PathBuf> {
    if std::fs::symlink_metadata(p).is_ok() {
        return std::fs::canonicalize(p).ok();
    }
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        let name = cur.file_name()?.to_os_string();
        rest.push(name);
        cur = cur.parent()?.to_path_buf();
        if std::fs::symlink_metadata(&cur).is_ok() {
            let mut base = std::fs::canonicalize(&cur).ok()?;
            for n in rest.iter().rev() {
                base.push(n);
            }
            return Some(base);
        }
    }
}

/// 添付のパスの実体（symlink を解いた先・まだ無ければ存在する所までの祖先を解いた先）が `lib`（置き場の `Library/`）の中か。
/// `..` を含むパスは中と見なさない
pub fn inside_library(lib: &Path, p: &Path) -> bool {
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let Ok(lc) = std::fs::canonicalize(lib) else { return false };
    resolved(p).is_some_and(|r| r.starts_with(&lc) && r != lc)
}

/// 相対パスの形の検査（絶対・`..`・`.`・NUL・空を拒む）
pub fn valid_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\0')
        && !rel.starts_with('/')
        && Path::new(rel).components().all(|c| matches!(c, Component::Normal(_)))
}

/// 手元の添付のパス → 出す形（`Library/` の中なら相対・外なら空）
pub fn rel_in_library(ctx: &Ctx, abs: &str) -> String {
    let p = Path::new(abs);
    if ctx.hidden || !inside_library(&ctx.lib, p) {
        return String::new();
    }
    let r = resolved(p).unwrap_or_else(|| p.to_path_buf());
    match r.strip_prefix(&ctx.lib_canon) {
        Ok(rel) => rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"),
        Err(_) => String::new(),
    }
}

/// 受けた相対パス → 手元の絶対パス（形と、実体が `Library/` の中かを確かめる）
pub fn abs_from_rel(ctx: &Ctx, rel: &str) -> Option<String> {
    if !valid_rel(rel) {
        return None;
    }
    let p = ctx.lib.join(rel);
    inside_library(&ctx.lib, &p).then(|| p.to_string_lossy().into_owned())
}

/// 表の行の読み
pub enum Row {
    Absent,
    /// 手元に同期の key が同じ行が 2 つ以上ある（タグ・保存した検索）
    Ambiguous,
    Present(Map<String, Value>),
}

fn opt_s(v: Option<String>) -> Value {
    v.map(Value::String).unwrap_or(Value::Null)
}
fn opt_i(v: Option<i64>) -> Value {
    v.map(Value::from).unwrap_or(Value::Null)
}

/// 表の行を項目に直す
pub fn read_row(conn: &Connection, ctx: &Ctx, kind: &str, key: &str) -> rusqlite::Result<Row> {
    let mut m = Map::new();
    match kind {
        "item" => {
            let Some((id, csl, starred, da, dm, del)) = conn
                .prepare_cached("SELECT id, csl, starred, date_added, date_modified, deleted_at FROM items WHERE key = ?1")?
                .query_row([key], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
                })
                .optional()?
            else {
                return Ok(Row::Absent);
            };
            if let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&csl) {
                for (k, v) in o {
                    if !v.is_null() {
                        m.insert(format!("csl.{k}"), v);
                    }
                }
            }
            m.insert("starred".into(), Value::Bool(starred != 0));
            m.insert("date_added".into(), Value::String(da));
            m.insert("date_modified".into(), opt_s(dm));
            m.insert("deleted_at".into(), opt_s(del));
            let mut st = conn.prepare_cached(
                "SELECT c.key FROM collection_items ci JOIN collections c ON c.id = ci.collection_id WHERE ci.item_id = ?1",
            )?;
            for k in st.query_map([id], |r| r.get::<_, String>(0))? {
                m.insert(format!("col:{}", k?), Value::Bool(true));
            }
            let mut st = conn.prepare_cached("SELECT t.name FROM item_tags it JOIN tags t ON t.id = it.tag_id WHERE it.item_id = ?1")?;
            let names: Vec<String> = st.query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<_>>()?;
            for n in names {
                let k = tag_key(&n);
                if !ctx.ambiguous_tag(conn, &k)? {
                    m.insert(format!("tag:{k}"), Value::Bool(true));
                }
            }
        }
        "collection" => {
            let Some((name, parent, del)) = conn
                .prepare_cached(
                    "SELECT c.name, p.key, c.deleted_at FROM collections c LEFT JOIN collections p ON p.id = c.parent_id WHERE c.key = ?1",
                )?
                .query_row([key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)))
                .optional()?
            else {
                return Ok(Row::Absent);
            };
            m.insert("name".into(), Value::String(name));
            m.insert("parent".into(), opt_s(parent));
            m.insert("deleted_at".into(), opt_s(del));
        }
        "tag" => {
            let ids = ctx.tag_ids(conn, key)?;
            match ids.len() {
                0 => return Ok(Row::Absent),
                1 => {}
                _ => return Ok(Row::Ambiguous),
            }
            let (name, color, so): (String, Option<String>, i64) = conn
                .prepare_cached("SELECT name, color, sort_order FROM tags WHERE id = ?1")?
                .query_row([ids[0]], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            m.insert("name".into(), Value::String(name));
            m.insert("color".into(), opt_s(color));
            m.insert("sort_order".into(), Value::from(so));
            m.insert("alive".into(), Value::Bool(true));
        }
        "search" => {
            let mut st = conn.prepare_cached("SELECT name, query_json FROM saved_searches")?;
            let hits: Vec<(String, String)> = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(n, _)| nfc(n) == key)
                .collect();
            match hits.len() {
                0 => return Ok(Row::Absent),
                1 => {}
                _ => return Ok(Row::Ambiguous),
            }
            m.insert("query_json".into(), Value::String(hits[0].1.clone()));
            m.insert("alive".into(), Value::Bool(true));
        }
        "attachment" => {
            let Some((ik, k, path, md5, pc, ed, dc, da)) = conn
                .prepare_cached(
                    "SELECT i.key, a.kind, a.path, a.md5, a.page_count, a.edition, a.doi_check, a.date_added
                     FROM attachments a JOIN items i ON i.id = a.item_id WHERE a.key = ?1",
                )?
                .query_row([key], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                })
                .optional()?
            else {
                return Ok(Row::Absent);
            };
            m.insert("item".into(), Value::String(ik));
            m.insert("kind".into(), Value::String(k));
            m.insert("path".into(), Value::String(rel_in_library(ctx, &path)));
            m.insert("md5".into(), opt_s(md5));
            m.insert("page_count".into(), opt_i(pc));
            m.insert("edition".into(), opt_s(ed));
            m.insert("doi_check".into(), opt_s(dc));
            m.insert("date_added".into(), Value::String(da));
        }
        "annotation" => {
            type R = (String, String, String, Option<String>, Option<String>, Option<i64>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, String, String);
            let row: Option<R> = conn
                .prepare_cached(
                    "SELECT a.key, n.author, n.kind, n.color, n.comment, n.page, n.quote, n.prefix, n.suffix, n.rects, n.sort_key,
                            n.date_added, n.date_modified
                     FROM annotations n JOIN attachments a ON a.id = n.attachment_id WHERE n.key = ?1",
                )?
                .query_row([key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?))
                })
                .optional()?;
            let Some(r) = row else { return Ok(Row::Absent) };
            m.insert("attachment".into(), Value::String(r.0));
            m.insert("author".into(), Value::String(r.1));
            m.insert("kind".into(), Value::String(r.2));
            m.insert("color".into(), opt_s(r.3));
            m.insert("comment".into(), opt_s(r.4));
            m.insert("page".into(), opt_i(r.5));
            m.insert("quote".into(), opt_s(r.6));
            m.insert("prefix".into(), opt_s(r.7));
            m.insert("suffix".into(), opt_s(r.8));
            m.insert("rects".into(), opt_s(r.9));
            m.insert("sort_key".into(), opt_s(r.10));
            m.insert("date_added".into(), Value::String(r.11));
            m.insert("date_modified".into(), Value::String(r.12));
        }
        "note" => {
            let Some((ik, au, c, da, dm)) = conn
                .prepare_cached(
                    "SELECT i.key, n.author, n.content_md, n.date_added, n.date_modified FROM notes n JOIN items i ON i.id = n.item_id WHERE n.key = ?1",
                )?
                .query_row([key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))
                .optional()?
            else {
                return Ok(Row::Absent);
            };
            m.insert("item".into(), Value::String(ik));
            m.insert("author".into(), Value::String(au));
            m.insert("content_md".into(), Value::String(c));
            m.insert("date_added".into(), Value::String(da));
            m.insert("date_modified".into(), Value::String(dm));
        }
        _ => return Ok(Row::Absent),
    }
    Ok(Row::Present(m))
}

/// 表にある物か（親の確かめ）
pub fn row_id(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<Option<i64>> {
    let sql = match kind {
        "item" => "SELECT id FROM items WHERE key = ?1",
        "collection" => "SELECT id FROM collections WHERE key = ?1",
        "attachment" => "SELECT id FROM attachments WHERE key = ?1",
        _ => return Ok(None),
    };
    conn.prepare_cached(sql)?.query_row([key], |r| r.get(0)).optional()
}

/// 表の値の既定（項目が無いときに表の行が持つ値）
pub fn default_of(f: &str) -> Value {
    if f.starts_with("col:") || f.starts_with("tag:") || f == "starred" {
        Value::Bool(false)
    } else {
        Value::Null
    }
}

/// 控えの値を、表に書くとしたら書く値に直す（相手が表に無い所属・親は無い物として）
pub fn project_field(conn: &Connection, ctx: &Ctx, kind: &str, f: &str, v: &Value) -> rusqlite::Result<Value> {
    if v.is_null() {
        return Ok(default_of(f));
    }
    if kind == "item" {
        if let Some(k) = f.strip_prefix("col:") {
            let on = v.as_bool() == Some(true) && row_id(conn, "collection", k)?.is_some();
            return Ok(Value::Bool(on));
        }
        if let Some(k) = f.strip_prefix("tag:") {
            let ids = ctx.tag_ids(conn, k)?;
            return Ok(Value::Bool(v.as_bool() == Some(true) && ids.len() == 1));
        }
    }
    if kind == "collection" && f == "parent" {
        let k = v.as_str().unwrap_or_default();
        return Ok(if row_id(conn, "collection", k)?.is_some() { v.clone() } else { Value::Null });
    }
    Ok(v.clone())
}
