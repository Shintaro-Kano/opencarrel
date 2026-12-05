//! 同期の窓の一覧: 重複の候補・上書きされた変更（と、その値に戻す）・止まった物。
//! 戻すは、その項目を普段書く口（`edit`・`tags`・`collections`・`annotate`・`ingest::replace_csl`）で書く = 普通の編集として
//! outbox に積まれ、次の同期で相手に届く。蔵書の表と控えを直に書かない（ここが書くのは `sync_conflict` の行を消す事だけ）。
//! 同期が切の間は `sync_conflict` も消さない（切の間は控えに 1 バイトも書かない）

use super::clock;
use super::files::{self, DevRead};
use super::run::{enabled, library, sync_id};
use super::wire::{self, default_of, read_row, Ctx, Row};
use crate::{annotate, collections, edit, ingest, tags, CoreError, Db, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

// ---------------------------------------------------------------- 重複の候補

/// 重複の候補の 1 件
#[derive(Debug, Serialize, Clone)]
pub struct DupItem {
    pub key: String,
    pub title: String,
    /// 最初の著者（姓・無ければ字のまま）
    pub first_author: Option<String>,
    pub author_count: usize,
    pub year: Option<i64>,
    pub date_added: String,
    pub has_pdf: bool,
}

/// 同じ DOI（小文字で比べる）か同じ PMID の文献の組（ゴミ箱の中は除く）
#[derive(Debug, Serialize, Clone)]
pub struct DupGroup {
    /// doi / pmid
    pub by: String,
    pub value: String,
    pub items: Vec<DupItem>,
}

fn dup_item(conn: &Connection, key: &str) -> rusqlite::Result<Option<DupItem>> {
    let row: Option<(i64, String, Option<i64>, String)> = conn
        .prepare_cached("SELECT id, csl, year, date_added FROM items WHERE key = ?1")?
        .query_row([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let Some((id, csl, year, date_added)) = row else { return Ok(None) };
    let csl: Value = serde_json::from_str(&csl).unwrap_or(Value::Null);
    let authors = csl.get("author").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    let first_author = authors.first().and_then(|a| {
        a.get("family").or_else(|| a.get("literal")).and_then(|v| v.as_str()).map(str::to_string)
    });
    let has_pdf: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM attachments WHERE item_id = ?1 AND path <> '')")?
        .query_row([id], |r| r.get(0))?;
    Ok(Some(DupItem {
        key: key.to_string(),
        title: csl.get("title").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
        first_author,
        author_count: authors.len(),
        year,
        date_added,
        has_pdf,
    }))
}

/// 重複の候補の組の key（by・値・追加した日の順の key）。書誌は読まない
fn dup_sets(conn: &Connection) -> rusqlite::Result<Vec<(&'static str, String, Vec<String>)>> {
    let mut out: Vec<(&'static str, String, Vec<String>)> = Vec::new();
    let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
    for col in ["doi", "pmid"] {
        let rows: Vec<(String, String)> = conn
            .prepare(&format!(
                "SELECT {col}, key FROM items WHERE deleted_at IS NULL AND {col} IN
                   (SELECT {col} FROM items WHERE deleted_at IS NULL AND {col} IS NOT NULL AND {col} <> '' GROUP BY {col} HAVING COUNT(*) > 1)
                 ORDER BY {col}, date_added, key"
            ))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        for (v, k) in rows {
            match groups.last_mut() {
                Some((last, keys)) if *last == v => keys.push(k),
                _ => groups.push((v, vec![k])),
            }
        }
        for (v, keys) in groups {
            let mut sorted = keys.clone();
            sorted.sort();
            // 同じ文献の組が DOI と PMID の両方で重なるときは 1 組（DOI の側）だけ
            if seen.insert(sorted) {
                out.push((col, v, keys));
            }
        }
    }
    Ok(out)
}

fn dup_groups(conn: &Connection) -> rusqlite::Result<Vec<DupGroup>> {
    let mut out = Vec::new();
    for (by, value, keys) in dup_sets(conn)? {
        let mut items = Vec::new();
        for k in &keys {
            if let Some(it) = dup_item(conn, k)? {
                items.push(it);
            }
        }
        out.push(DupGroup { by: by.into(), value, items });
    }
    Ok(out)
}

/// 重複の候補（自動では統合しない = 候補を返すだけ）
pub fn duplicates(db: &Db) -> Result<Vec<DupGroup>> {
    Ok(dup_groups(&db.conn)?)
}

/// 重複の候補の組の数（状態に出す）
pub(crate) fn duplicate_count(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(dup_sets(conn)?.len() as i64)
}

// ---------------------------------------------------------------- 上書きされた変更

/// 項目の人が読める名前の材料（画面が言葉にする）。kind = csl（name = CSL の鍵）/ field（name = 項目）/ tag / col（name = タグ・フォルダの名前）
#[derive(Debug, Serialize, Clone)]
pub struct FieldLabel {
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct ConflictRow {
    pub id: i64,
    /// 物の種類（item / collection / tag / attachment / annotation / note / search）
    pub kind: String,
    pub key: String,
    /// 物の人が読める名前（文献なら題名・添付・注釈・ノートなら文献の題名・無ければ空）
    pub object: String,
    /// 文献の key（物が文献・添付・注釈・ノートで、文献が蔵書にあれば = 画面が選んで開ける）
    pub item_key: Option<String>,
    pub field: String,
    pub label: FieldLabel,
    /// 負けた値
    pub lost: Value,
    /// 今の値（物が蔵書に無ければ null）
    pub current: Value,
    /// 負けた値を書いた Mac の表示名（この Mac なら空）
    pub device: String,
    pub device_me: bool,
    /// 負けた値を書いた時刻（同期より前からあった値は記録の時刻）
    pub at: String,
    /// 戻せない理由の符号（None = 「この値に戻す」を出す）。bad_value = 負けた値が読めない・項目の型に合わない
    /// （読めない値は `lost` に記録の字のまま入れる）/ gone = 物が蔵書に無い / no_way = 戻す操作が無い項目 /
    /// folder_missing / tag_missing / tag_overlap / bad_folder_name / bad_tag_name / bad_color / no_color_clear / empty_note
    pub restore_blocked: Option<String>,
}

struct Raw {
    id: i64,
    kind: String,
    key: String,
    field: String,
    /// 負けた値（JSON として読めなければ None）
    lost: Option<Value>,
    /// 記録の字のまま
    lost_text: String,
    lost_clock: String,
    lost_device: String,
    at: String,
}

fn raws(conn: &Connection, only: Option<i64>) -> rusqlite::Result<Vec<Raw>> {
    let mut st = conn.prepare(
        "SELECT id, kind, key, field, lost_value, lost_clock, lost_device, at FROM sync_conflict
         WHERE ?1 IS NULL OR id = ?1 ORDER BY id DESC",
    )?;
    let rows = st.query_map([only], |r| {
        let lost_text: String = r.get(4)?;
        Ok(Raw {
            id: r.get(0)?,
            kind: r.get(1)?,
            key: r.get(2)?,
            field: r.get(3)?,
            lost: serde_json::from_str(&lost_text).ok(),
            lost_text,
            lost_clock: r.get(5)?,
            lost_device: r.get(6)?,
            at: r.get(7)?,
        })
    })?;
    rows.collect()
}

/// 一覧の文脈（置き場が見えなければ、添付のパスは比べない = 見えない物として）
fn ctx_of(db: &Db) -> Result<Ctx> {
    let me = sync_id(&db.conn)?.unwrap_or_default();
    Ok(match library(db)? {
        Ok(lib) => Ctx::new(lib, me, clock::now_ms()),
        Err(_) => {
            let mut c = Ctx::new(PathBuf::from("/nonexistent-library"), me, clock::now_ms());
            c.hidden = true;
            c
        }
    })
}

fn tombstoned(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .prepare_cached("SELECT tomb_clock IS NOT NULL FROM sync_obj WHERE kind = ?1 AND key = ?2")?
        .query_row([kind, key], |r| r.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false))
}

/// 今の値（物が表に無い・墓標なら None）
fn current_of(conn: &Connection, ctx: &Ctx, kind: &str, key: &str, field: &str) -> rusqlite::Result<Option<Value>> {
    if tombstoned(conn, kind, key)? {
        return Ok(None);
    }
    Ok(match read_row(conn, ctx, kind, key)? {
        Row::Present(m) => Some(m.get(field).cloned().unwrap_or_else(|| default_of(field))),
        Row::Absent | Row::Ambiguous => None,
    })
}

/// 控えの項目の値（物が表に無いときの名前に使う）
fn field_value(conn: &Connection, kind: &str, key: &str, field: &str) -> rusqlite::Result<Option<Value>> {
    let s: Option<String> = conn
        .prepare_cached("SELECT value FROM sync_field WHERE kind = ?1 AND key = ?2 AND field = ?3")?
        .query_row([kind, key, field], |r| r.get(0))
        .optional()?;
    Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
}

fn field_str(conn: &Connection, kind: &str, key: &str, field: &str) -> rusqlite::Result<Option<String>> {
    Ok(field_value(conn, kind, key, field)?.and_then(|v| v.as_str().map(str::to_string)))
}

/// 文献の題名（表 → 控え）
fn item_title(conn: &Connection, key: &str) -> rusqlite::Result<String> {
    let t: Option<Option<String>> = conn.prepare_cached("SELECT title FROM items WHERE key = ?1")?.query_row([key], |r| r.get(0)).optional()?;
    Ok(match t {
        Some(Some(t)) => t,
        _ => field_str(conn, "item", key, "csl.title")?.unwrap_or_default(),
    })
}

/// 物の持ち主の文献の key（文献・添付・注釈・ノート）
fn owner_item(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<Option<String>> {
    Ok(match kind {
        "item" => Some(key.to_string()),
        "attachment" | "note" => field_str(conn, kind, key, "item")?,
        "annotation" => match field_str(conn, kind, key, "attachment")? {
            Some(a) => field_str(conn, "attachment", &a, "item")?,
            None => None,
        },
        _ => None,
    })
}

/// 物の人が読める名前
fn object_name(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<String> {
    Ok(match kind {
        "item" | "attachment" | "annotation" | "note" => match owner_item(conn, kind, key)? {
            Some(k) => item_title(conn, &k)?,
            None => String::new(),
        },
        "collection" => {
            let n: Option<String> = conn.prepare_cached("SELECT name FROM collections WHERE key = ?1")?.query_row([key], |r| r.get(0)).optional()?;
            match n {
                Some(n) => n,
                None => field_str(conn, kind, key, "name")?.unwrap_or_default(),
            }
        }
        "tag" => match tag_rows(conn, key)?.into_iter().next() {
            Some((_, n)) => n,
            None => field_str(conn, kind, key, "name")?.unwrap_or_else(|| key.to_string()),
        },
        _ => key.to_string(),
    })
}

/// 同期の key（名前の NFC + 小文字）が同じタグの行（id・名前）
fn tag_rows(conn: &Connection, key: &str) -> rusqlite::Result<Vec<(i64, String)>> {
    let rows: Vec<(i64, String)> = conn
        .prepare_cached("SELECT id, name FROM tags ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows.into_iter().filter(|(_, n)| wire::tag_key(n) == key).collect())
}

fn collection_live(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT id FROM collections WHERE key = ?1 AND deleted_at IS NULL")?.query_row([key], |r| r.get(0)).optional()
}

fn label_of(conn: &Connection, field: &str) -> rusqlite::Result<FieldLabel> {
    Ok(if let Some(k) = field.strip_prefix("csl.") {
        FieldLabel { kind: "csl".into(), name: k.into() }
    } else if let Some(k) = field.strip_prefix("tag:") {
        let name = match tag_rows(conn, k)?.into_iter().next() {
            Some((_, n)) => n,
            None => field_str(conn, "tag", k, "name")?.unwrap_or_else(|| k.to_string()),
        };
        FieldLabel { kind: "tag".into(), name }
    } else if let Some(k) = field.strip_prefix("col:") {
        let n: Option<String> = conn.prepare_cached("SELECT name FROM collections WHERE key = ?1")?.query_row([k], |r| r.get(0)).optional()?;
        let name = match n {
            Some(n) => n,
            None => field_str(conn, "collection", k, "name")?.unwrap_or_else(|| k.to_string()),
        };
        FieldLabel { kind: "col".into(), name }
    } else {
        FieldLabel { kind: "field".into(), name: field.into() }
    })
}

/// CSL の鍵の値の形（参照タイプのカタログの項目の種類）
fn csl_kind(key: &str) -> Option<crate::types::FieldKind> {
    static KINDS: std::sync::OnceLock<BTreeMap<&'static str, crate::types::FieldKind>> = std::sync::OnceLock::new();
    KINDS
        .get_or_init(|| {
            let mut m = BTreeMap::new();
            for t in crate::types::catalog() {
                for f in t.fields {
                    m.entry(f.key).or_insert(f.kind);
                }
            }
            m
        })
        .get(key)
        .copied()
}

/// 日時の字（`YYYY-MM-DD…` で SQLite が日時と読める物）
fn is_datetime(conn: &Connection, s: &str) -> rusqlite::Result<bool> {
    let b = s.as_bytes();
    if b.len() < 10 || !b[..4].iter().all(u8::is_ascii_digit) || b[4] != b'-' {
        return Ok(false);
    }
    conn.query_row("SELECT julianday(?1) IS NOT NULL", [s], |r| r.get(0))
}

/// 字の項目のうち、字の配列も蔵書に入る物（レジストリが配列で返し、`model::journal_keys` などが配列のまま読む）
const CSL_LISTS: &[&str] = &["ISSN", "ISBN", "keyword"];

/// 負けた値が、その項目に書ける型か（読めない値は呼び手が先に断る）
fn fits(conn: &Connection, kind: &str, field: &str, v: &Value) -> rusqlite::Result<bool> {
    use crate::types::FieldKind;
    if let Some(k) = field.strip_prefix("csl.").filter(|_| kind == "item") {
        // null = その鍵が無い（戻すと鍵を外す）
        return Ok(v.is_null()
            || match (k, csl_kind(k)) {
                (_, Some(FieldKind::Names)) => v.as_array().is_some_and(|a| a.iter().all(Value::is_object)),
                // CSL の日付は date-parts などの物か、EDTF の字
                (_, Some(FieldKind::Date)) => v.is_object() || v.is_string(),
                (_, Some(FieldKind::Text | FieldKind::Multiline)) => {
                    v.is_string() || v.is_number() || (CSL_LISTS.contains(&k) && v.as_array().is_some_and(|a| a.iter().all(|x| x.is_string() || x.is_number())))
                }
                ("type", None) => v.is_string(),
                _ => true,
            });
    }
    if !wire::valid_field(kind, field, v) {
        return Ok(false);
    }
    let dated = matches!(field, "deleted_at" | "date_added" | "date_modified");
    match v.as_str() {
        Some(s) if dated => is_datetime(conn, s),
        _ => Ok(true),
    }
}

/// 負けた値が読めない・項目の型に合わない
fn bad_value(conn: &Connection, r: &Raw) -> rusqlite::Result<bool> {
    Ok(match &r.lost {
        None => true,
        Some(v) => !fits(conn, &r.kind, &r.field, v)?,
    })
}

/// 戻せない理由（None = 既存の口で戻せる）。今の値が無い（物が消えた）ときは呼ばない
fn blocked(conn: &Connection, kind: &str, field: &str, lost: &Value) -> rusqlite::Result<Option<&'static str>> {
    Ok(match (kind, field) {
        ("item", f) if f.starts_with("csl.") => None,
        ("item", "starred") => None,
        ("item", "deleted_at") => None,
        ("item", f) if f.starts_with("col:") => (lost.as_bool() == Some(true) && collection_live(conn, &f[4..])?.is_none()).then_some("folder_missing"),
        ("item", f) if f.starts_with("tag:") => match tag_rows(conn, &f[4..])?.len() {
            0 if lost.as_bool() == Some(true) => Some("tag_missing"),
            0 | 1 => None,
            _ => Some("tag_overlap"),
        },
        ("collection", "name") => match lost.as_str() {
            Some(s) if collections::validate_name(s).is_ok() => None,
            _ => Some("bad_folder_name"),
        },
        ("tag", "name") => (lost.as_str().is_none_or(|s| s.trim().is_empty())).then_some("bad_tag_name"),
        ("tag", "color") => match lost.as_str() {
            Some(c) if tags::valid_color(c) => None,
            Some(_) => Some("bad_color"),
            None => Some("no_color_clear"),
        },
        ("tag", "alive") => None,
        ("annotation", "comment") | ("annotation", "color") => None,
        ("annotation", "kind") => lost.as_str().is_none().then_some("no_way"),
        ("note", "content_md") => (lost.as_str().is_none_or(|s| s.trim().is_empty())).then_some("empty_note"),
        _ => Some("no_way"),
    })
}

/// 戻せない理由の符号の文（core の誤りとして返すとき）
fn blocked_text(code: &str) -> &'static str {
    match code {
        "gone" => "この物はもう蔵書にありません",
        "folder_missing" => "フォルダが蔵書にありません",
        "tag_missing" => "タグが蔵書にありません",
        "tag_overlap" => "同じ名前のタグが 2 つあります",
        "bad_folder_name" => "フォルダの名前に使えない値です",
        "bad_tag_name" => "タグの名前に使えない値です",
        "bad_color" => "タグの色に使えない値です",
        "no_color_clear" => "タグの色を消す操作はありません",
        "empty_note" => "空のノートには戻せません",
        "bad_value" => "上書きされた値が読めないか、この項目に合わない値です",
        _ => "この項目を戻す操作はありません",
    }
}

/// Mac の表示名（置き場の devices/ の記録 → 無ければ ID の頭 4 桁）
fn device_names(db: &Db) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Ok(lib) = library(db)? {
        let sd = files::sync_dir(&lib);
        for n in files::list(&sd.join("devices")).unwrap_or_default() {
            let Some(id) = n.strip_suffix(".json").filter(|x| wire::is_hex32(x)) else { continue };
            if let DevRead::Ok(d) = files::read_device(&sd, id) {
                if !d.name.is_empty() {
                    out.insert(id.to_string(), d.name);
                }
            }
        }
    }
    Ok(out)
}

fn device_name(names: &BTreeMap<String, String>, id: &str) -> String {
    names.get(id).cloned().unwrap_or_else(|| format!("Mac {}", id.get(..4).unwrap_or(id)))
}

/// 同期より前からあった値の時計（実際の時刻ではない帯）か
fn real_clock(c: &str) -> bool {
    clock::ms_of(c) > 946_684_800_000
}

/// 上書きされた変更の数（負けた値と今の値が同じ行 = 後で揃った物は数えない。DB に書かない）
/// 一覧の行は作らない。文献の CSL の 1 つの鍵の今の値は、CSL を全部読まずに SQLite がその鍵だけを取り出す（`current_of` と同じ値:
/// 文献が無い・墓標なら無い・CSL が読めない / 物でない / 鍵が無い / null なら null）。他の項目と、引用符の入った鍵は `current_of` で読む
pub(crate) fn conflict_count(db: &Db) -> Result<i64> {
    let conn = &db.conn;
    let mut ctx: Option<Ctx> = None;
    let mut st = conn.prepare(
        r#"WITH c AS (
             SELECT kind, key, field, lost_value,
                    kind = 'item' AND substr(field, 1, 4) = 'csl.' AND length(field) > 4 AND instr(field, '"') = 0 AND instr(field, '\') = 0 AS fast
             FROM sync_conflict)
           SELECT c.kind, c.key, c.field, c.lost_value, c.fast, i.id IS NOT NULL,
                  CASE WHEN c.fast AND i.id IS NOT NULL AND json_valid(i.csl)
                       THEN i.csl -> ('$."' || substr(c.field, 5) || '"') END,
                  EXISTS (SELECT 1 FROM sync_obj o WHERE o.kind = c.kind AND o.key = c.key AND o.tomb_clock IS NOT NULL)
           FROM c LEFT JOIN items i ON c.kind = 'item' AND i.key = c.key"#,
    )?;
    let mut rows = st.query([])?;
    let mut n = 0;
    while let Some(r) = rows.next()? {
        let Ok(lost) = serde_json::from_str::<Value>(&r.get::<_, String>(3)?) else {
            n += 1;
            continue;
        };
        let cur = if r.get::<_, bool>(4)? {
            let (has_item, tomb): (bool, bool) = (r.get(5)?, r.get(7)?);
            let text: Option<String> = r.get(6)?;
            (has_item && !tomb).then(|| text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null))
        } else {
            let ctx = match &ctx {
                Some(c) => c,
                None => ctx.insert(ctx_of(db)?),
            };
            current_of(conn, ctx, &r.get::<_, String>(0)?, &r.get::<_, String>(1)?, &r.get::<_, String>(2)?)?
        };
        if cur.as_ref() != Some(&lost) {
            n += 1;
        }
    }
    Ok(n)
}

/// 上書きされた変更の一覧（新しい順）。負けた値と今の値が同じ行は出さずに片付ける（同期が入のときだけ消す）
pub fn conflicts(db: &Db) -> Result<Vec<ConflictRow>> {
    let conn = &db.conn;
    let ctx = ctx_of(db)?;
    let me = sync_id(conn)?.unwrap_or_default();
    let names = device_names(db)?;
    let mut out = Vec::new();
    let mut settled = Vec::new();
    for r in raws(conn, None)? {
        let cur = current_of(conn, &ctx, &r.kind, &r.key, &r.field)?;
        if r.lost.is_some() && cur == r.lost {
            settled.push(r.id);
            continue;
        }
        let restore_blocked = match (&cur, &r.lost) {
            _ if bad_value(conn, &r)? => Some("bad_value".to_string()),
            (None, _) => Some("gone".to_string()),
            (Some(_), Some(lost)) => blocked(conn, &r.kind, &r.field, lost)?.map(str::to_string),
            (Some(_), None) => Some("bad_value".to_string()),
        };
        let item_key = match owner_item(conn, &r.kind, &r.key)? {
            Some(k) if conn.prepare_cached("SELECT 1 FROM items WHERE key = ?1")?.exists([&k])? => Some(k),
            _ => None,
        };
        out.push(ConflictRow {
            id: r.id,
            object: object_name(conn, &r.kind, &r.key)?,
            item_key,
            label: label_of(conn, &r.field)?,
            current: cur.unwrap_or(Value::Null),
            device_me: r.lost_device == me,
            device: if r.lost_device == me { String::new() } else { device_name(&names, &r.lost_device) },
            at: if real_clock(&r.lost_clock) { clock::iso(clock::ms_of(&r.lost_clock)) } else { r.at.clone() },
            restore_blocked,
            kind: r.kind,
            key: r.key,
            field: r.field,
            lost: r.lost.unwrap_or(Value::String(r.lost_text)),
        });
    }
    if !settled.is_empty() && enabled(db)? {
        let tx = db.write_tx()?;
        for id in settled {
            tx.execute("DELETE FROM sync_conflict WHERE id = ?1", [id])?;
        }
        tx.commit()?;
    }
    Ok(out)
}

/// 片付ける（`ids` = None は全部）。`sync_conflict` の行を消すだけ。戻り値 = 消した行の数
pub fn dismiss_conflicts(db: &Db, ids: Option<&[i64]>) -> Result<usize> {
    if !enabled(db)? {
        return Err(CoreError::BadInput("同期が切の間は片付けられません".into()));
    }
    let tx = db.write_tx()?;
    let n = match ids {
        None => tx.execute("DELETE FROM sync_conflict", [])?,
        Some(ids) => {
            let mut n = 0;
            for id in ids {
                n += tx.execute("DELETE FROM sync_conflict WHERE id = ?1", [id])?;
            }
            n
        }
    };
    tx.commit()?;
    Ok(n)
}

fn need_tag(conn: &Connection, key: &str) -> Result<i64> {
    let rows = tag_rows(conn, key)?;
    match rows.as_slice() {
        [(id, _)] => Ok(*id),
        [] => Err(CoreError::BadInput("タグが蔵書にありません".into())),
        _ => Err(CoreError::BadInput("同じ名前のタグが 2 つあります".into())),
    }
}

fn need_str(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| CoreError::BadInput("値の型が合いません".into()))
}

fn opt_str(v: &Value) -> Result<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(CoreError::BadInput("値の型が合いません".into())),
    }
}

/// 文献の CSL の 1 つの鍵だけを負けた値にする（他の鍵は今の値のまま）。書くのは `ingest::replace_csl`（索引も貼り替える）
fn restore_csl(db: &Db, key: &str, csl_key: &str, v: &Value) -> Result<()> {
    let tx = db.write_tx()?;
    let (id, csl): (i64, String) = tx
        .query_row("SELECT id, csl FROM items WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("item {key}")))?;
    let mut o: Map<String, Value> = match serde_json::from_str::<Value>(&csl) {
        Ok(Value::Object(o)) => o,
        _ => Map::new(),
    };
    if v.is_null() {
        o.remove(csl_key);
    } else {
        o.insert(csl_key.to_string(), v.clone());
    }
    ingest::replace_csl(&tx, id, &Value::Object(o))?;
    tx.commit()?;
    Ok(())
}

/// 負けた値を、その項目を普段書く口で書く（どの口を呼ぶかは `blocked` と同じ表）
fn write_back(db: &Db, kind: &str, key: &str, field: &str, v: &Value) -> Result<()> {
    let conn = &db.conn;
    match (kind, field) {
        ("item", f) if f.starts_with("csl.") => restore_csl(db, key, &f[4..], v),
        ("item", "starred") => edit::set_starred(db, key, v.as_bool().unwrap_or(false)),
        ("item", "deleted_at") => {
            if v.is_null() {
                edit::restore(db, key)
            } else {
                edit::trash(db, key)
            }
        }
        ("item", f) if f.starts_with("col:") => {
            let ck = &f[4..];
            if v.as_bool() == Some(true) {
                let id = collection_live(conn, ck)?.ok_or_else(|| CoreError::BadInput("フォルダが蔵書にありません".into()))?;
                edit::add_to_collection(db, key, id)
            } else {
                // 消えたフォルダ（ゴミ箱を含む）の所属も外せる
                let id: Option<i64> = conn.query_row("SELECT id FROM collections WHERE key = ?1", [ck], |r| r.get(0)).optional()?;
                match id {
                    Some(id) => edit::remove_from_collection(db, key, id),
                    None => Ok(()),
                }
            }
        }
        ("item", f) if f.starts_with("tag:") => {
            let tk = &f[4..];
            if v.as_bool() == Some(true) {
                tags::attach_tag(db, key, need_tag(conn, tk)?)
            } else {
                match tag_rows(conn, tk)?.as_slice() {
                    [] => Ok(()),
                    [(id, _)] => tags::detach_tag(db, key, *id),
                    _ => Err(CoreError::BadInput("同じ名前のタグが 2 つあります".into())),
                }
            }
        }
        ("collection", "name") => {
            let id = collection_live(conn, key)?.ok_or_else(|| CoreError::BadInput("この物はもう蔵書にありません".into()))?;
            collections::rename_collection(db, id, need_str(v)?)
        }
        ("tag", "name") => tags::update_tag(db, need_tag(conn, key)?, Some(need_str(v)?), None),
        ("tag", "color") => tags::update_tag(db, need_tag(conn, key)?, None, Some(need_str(v)?)),
        ("tag", "alive") => {
            if v.as_bool() == Some(true) {
                let name = field_str(conn, "tag", key, "name")?.ok_or_else(|| CoreError::BadInput("タグの名前が分かりません".into()))?;
                tags::create_tag(db, &name, None).map(|_| ())
            } else {
                tags::delete_tag(db, need_tag(conn, key)?)
            }
        }
        ("annotation", "comment") => {
            annotate::update_annotation(db, key, &annotate::AnnotationPatch { comment: Some(opt_str(v)?), ..Default::default() })
        }
        ("annotation", "color") => annotate::update_annotation(db, key, &annotate::AnnotationPatch { color: Some(opt_str(v)?), ..Default::default() }),
        ("annotation", "kind") => {
            annotate::update_annotation(db, key, &annotate::AnnotationPatch { kind: Some(need_str(v)?.to_string()), ..Default::default() })
        }
        ("note", "content_md") => annotate::update_note(db, key, need_str(v)?),
        _ => Err(CoreError::BadInput("この項目を戻す操作はありません".into())),
    }
}

/// 「この値に戻す」: 負けた値を既存の書き込み口で書き（普通の編集として outbox に積まれる）、その行を片付ける
pub fn restore_conflict(db: &Db, id: i64) -> Result<()> {
    if !enabled(db)? {
        return Err(CoreError::BadInput("同期が切の間は戻せません".into()));
    }
    super::access::ensure_writable(db)?;
    let Some(r) = raws(&db.conn, Some(id))?.into_iter().next() else {
        return Err(CoreError::NotFound(format!("上書きされた変更 {id}")));
    };
    let ctx = ctx_of(db)?;
    let cur = current_of(&db.conn, &ctx, &r.kind, &r.key, &r.field)?;
    match (&cur, &r.lost) {
        (Some(c), Some(lost)) if c == lost => {}
        _ if bad_value(&db.conn, &r)? => return Err(CoreError::BadInput(blocked_text("bad_value").into())),
        (None, _) => return Err(CoreError::BadInput(blocked_text("gone").into())),
        (Some(_), None) => return Err(CoreError::BadInput(blocked_text("bad_value").into())),
        (Some(_), Some(lost)) => {
            if let Some(code) = blocked(&db.conn, &r.kind, &r.field, lost)? {
                return Err(CoreError::BadInput(blocked_text(code).into()));
            }
            write_back(db, &r.kind, &r.key, &r.field, lost)?;
        }
    }
    db.conn.execute("DELETE FROM sync_conflict WHERE id = ?1", [id])?;
    Ok(())
}

// ---------------------------------------------------------------- 止まった物

/// 止まった物の 1 つ（隔離・表に書けない物）
#[derive(Debug, Serialize, Clone)]
pub struct StoppedObj {
    pub kind: String,
    pub key: String,
    pub name: String,
    /// 理由の符号: collision = 別の蔵書で作られた同じ key の物（隔離）/ overlap = 手元に同期で同じ名前と見なす物が 2 つ /
    /// library = 置き場の Library フォルダが見えない / unwritable = 表に書けない（`detail` = 記録した理由の細部 = SQLite などの文）
    pub reason: String,
    pub detail: Option<String>,
    /// 隔離した行の数（collision のとき）
    pub lines: Option<usize>,
    /// 理由から言える案内の符号（retry = 原因が無くなると次の同期で書き直す / overlap = 片方を改名するか消すと書き直す）
    pub hint: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct SkipRow {
    /// 書いた Mac の表示名（この Mac なら空）
    pub device: String,
    pub device_me: bool,
    pub file: String,
    pub line: Option<i64>,
    pub reason: String,
    pub at: String,
}

/// 飛ばした行の、理由ごとのまとまり
#[derive(Debug, Serialize, Clone)]
pub struct SkipGroup {
    /// 理由の頭（core の記録の文のまま）
    pub reason: String,
    pub count: i64,
    /// 案内の符号（newer = アプリを新しい版にすると読み直す / retry = 原因が無くなると次の同期で書き直す）
    pub hint: Option<String>,
    /// 先頭から最大 `SKIP_ROWS` 行
    pub rows: Vec<SkipRow>,
}

#[derive(Debug, Serialize, Clone)]
pub struct Stopped {
    /// key の衝突で隔離した物（別の蔵書で作られた同じ key の物）
    pub quarantined: Vec<StoppedObj>,
    /// 表に書けなかった物
    pub stuck: Vec<StoppedObj>,
    pub skipped: Vec<SkipGroup>,
    pub skipped_total: i64,
}

/// 飛ばした行のまとまりごとに見せる行の数
pub const SKIP_ROWS: usize = 100;

const HINT_NEWER: &str = "newer";
const HINT_RETRY: &str = "retry";
const HINT_OVERLAP: &str = "overlap";

/// 理由のまとまりの名前（「…: 細部」の頭）
fn reason_head(r: &str) -> String {
    r.split(": ").next().unwrap_or(r).to_string()
}

/// 止まった物の一覧（見るだけ・DB に書かない）
pub fn stopped(db: &Db) -> Result<Stopped> {
    let conn = &db.conn;
    let me = sync_id(conn)?.unwrap_or_default();
    let names = device_names(db)?;
    // 隔離: 物（種類・key・作り主）ごと
    let mut quarantined = Vec::new();
    {
        let rows: Vec<(String, String, String)> = conn
            .prepare("SELECT kind, key, body FROM sync_quarantine ORDER BY kind, key, id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut by: BTreeMap<(String, String), (usize, Option<String>)> = BTreeMap::new();
        for (kind, key, body) in rows {
            let e = by.entry((kind, key)).or_insert((0, None));
            e.0 += 1;
            if let Ok(l) = serde_json::from_str::<wire::Line>(&body) {
                if (l.f == "csl.title" || l.f == "name") && e.1.is_none() {
                    e.1 = l.v.as_str().map(str::to_string);
                }
            }
        }
        for ((kind, key), (n, theirs)) in by {
            let mine = object_name(conn, &kind, &key)?;
            quarantined.push(StoppedObj {
                reason: "collision".into(),
                detail: None,
                lines: Some(n),
                name: theirs.filter(|s| !s.is_empty()).unwrap_or(mine),
                hint: None,
                kind,
                key,
            });
        }
    }
    // 表に書けなかった物
    let mut stuck = Vec::new();
    {
        let rows: Vec<(String, String, Option<String>)> = conn
            .prepare("SELECT kind, key, stuck_row FROM sync_obj WHERE stuck = 1 ORDER BY kind, key")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let lib_ok = library(db)?.is_ok_and(|l| l.is_dir());
        for (kind, key, snap) in rows {
            let recorded: Option<String> = conn
                .prepare_cached("SELECT reason FROM sync_skipped WHERE device = 'local' AND file = ?1 ORDER BY id DESC LIMIT 1")?
                .query_row([format!("{kind}:{key}")], |r| r.get(0))
                .optional()?;
            let overlap = snap.as_deref().is_some_and(|s| s.contains("\"$rows\""))
                || (kind == "tag" && tag_rows(conn, &key)?.len() > 1)
                || (kind == "item" && item_has_overlap(conn, &key)?);
            let (reason, detail, hint) = if overlap {
                ("overlap", None, HINT_OVERLAP)
            } else if kind == "attachment" && !lib_ok && recorded.is_none() {
                ("library", None, HINT_RETRY)
            } else {
                let detail = recorded.map(|r| r.strip_prefix("表に書けません: ").map(str::to_string).unwrap_or(r));
                ("unwritable", detail, HINT_RETRY)
            };
            stuck.push(StoppedObj {
                name: object_name(conn, &kind, &key)?,
                reason: reason.into(),
                detail,
                lines: None,
                hint: Some(hint.into()),
                kind,
                key,
            });
        }
    }
    // 飛ばした行: 理由の頭ごと
    let rows: Vec<(String, String, Option<i64>, String, Option<String>, String)> = conn
        .prepare("SELECT device, file, line, reason, raw, at FROM sync_skipped ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let skipped_total = rows.len() as i64;
    let mut groups: BTreeMap<String, (i64, bool, Vec<SkipRow>)> = BTreeMap::new();
    for (device, file, line, reason, raw, at) in rows {
        let local = device == "local";
        let e = groups.entry(reason_head(&reason)).or_insert((0, true, Vec::new()));
        e.0 += 1;
        // 新しい版が読み直すのは、他の Mac から届いた行の字を持つ物だけ
        e.1 &= raw.is_some() && !local;
        if e.2.len() < SKIP_ROWS {
            let device_me = local || device == me;
            e.2.push(SkipRow {
                device: if device_me { String::new() } else { device_name(&names, &device) },
                device_me,
                file,
                line,
                reason,
                at,
            });
        }
    }
    let mut skipped: Vec<SkipGroup> = groups
        .into_iter()
        .map(|(reason, (count, newer, rows))| SkipGroup {
            hint: if newer {
                Some(HINT_NEWER.to_string())
            } else if reason.starts_with("表に書けません") {
                Some(HINT_RETRY.to_string())
            } else {
                None
            },
            reason,
            count,
            rows,
        })
        .collect();
    skipped.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.reason.cmp(&b.reason)));
    Ok(Stopped { quarantined, stuck, skipped, skipped_total })
}

/// 文献の控えの所属に、手元で key の重なるタグがあるか
fn item_has_overlap(conn: &Connection, key: &str) -> rusqlite::Result<bool> {
    let fields: Vec<String> = conn
        .prepare_cached("SELECT field FROM sync_field WHERE kind = 'item' AND key = ?1 AND field LIKE 'tag:%'")?
        .query_map([key], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for f in fields {
        if tag_rows(conn, &f[4..])?.len() > 1 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_head_groups_details() {
        assert_eq!(reason_head("行を解釈できない: missing field `t`"), "行を解釈できない");
        assert_eq!(reason_head("項目 csl.x の型が合わない"), "項目 csl.x の型が合わない");
    }

    #[test]
    fn duplicates_ignore_trash_and_compare_doi_case_insensitively() {
        let db = Db::open_in_memory().unwrap();
        // 手で作る口は同じ DOI を断る = 別々に作られて同期で並んだ姿を表に直に置く
        let put = |k: &str, csl: Value| db.conn.execute("INSERT INTO items (key, csl) VALUES (?1, ?2)", [k, &csl.to_string()]).unwrap();
        let (a, b, c, d) = ("AAAA0001", "BBBB0002", "CCCC0003", "DDDD0004");
        put(a, serde_json::json!({"type": "article-journal", "title": "A", "DOI": "10.9999/AbC"}));
        put(b, serde_json::json!({"type": "article-journal", "title": "B", "DOI": "10.9999/abc"}));
        put(c, serde_json::json!({"type": "article-journal", "title": "C", "PMID": "123"}));
        put(d, serde_json::json!({"type": "article-journal", "title": "D", "PMID": "123"}));
        let g = duplicates(&db).unwrap();
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].by, "doi");
        assert_eq!(g[0].items.iter().map(|i| i.key.as_str()).collect::<BTreeSet<_>>(), [a, b].into_iter().collect());
        assert_eq!(g[1].by, "pmid");
        edit::trash(&db, d).unwrap();
        let g = duplicates(&db).unwrap();
        assert_eq!(g.len(), 1, "ゴミ箱の中の文献を候補に入れた");
        assert_eq!(duplicate_count(&db.conn).unwrap(), 1);
        assert_eq!(g[0].items.len(), 2);
        let _ = c;
    }
}
