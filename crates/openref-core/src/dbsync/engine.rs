//! 控えと表の間: 差を出す（outbox → 変更の行）・行を混ぜる（控えへ）・控えから表へ書く

use super::clock;
use super::wire::{self, by_name, default_of, load_obj, project_field, read_row, row_id, Ctx, Field, Line, ObjState, Row};
use crate::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};

/// 物（種類・key）
pub type Obj = (String, String);

/// 自分の時計を進める（大きい方）
pub fn raise_hlc(conn: &Connection, c: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("UPDATE sync_state SET hlc = ?1 WHERE id = 1 AND hlc < ?1")?.execute([c])?;
    Ok(())
}

pub fn hlc(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT hlc FROM sync_state WHERE id = 1", [], |r| r.get(0))
}

/// 次の時計（自分の時計を進める）
pub fn tick(conn: &Connection, now_ms: i64) -> rusqlite::Result<String> {
    let c = clock::tick(&hlc(conn)?, now_ms);
    raise_hlc(conn, &c)?;
    Ok(c)
}

fn put_field(conn: &Connection, kind: &str, key: &str, f: &str, x: &Field) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO sync_field (kind, key, field, value, clock, device, prev) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(kind, key, field) DO UPDATE SET value = excluded.value, clock = excluded.clock,
           device = excluded.device, prev = excluded.prev",
    )?
    .execute(params![kind, key, f, x.value.to_string(), x.clock, x.device, x.prev])?;
    Ok(())
}

fn ensure_obj(conn: &Connection, kind: &str, key: &str, creator: Option<&str>) -> rusqlite::Result<()> {
    conn.prepare_cached("INSERT OR IGNORE INTO sync_obj (kind, key, creator) VALUES (?1, ?2, ?3)")?.execute(params![kind, key, creator])?;
    Ok(())
}

fn set_local(conn: &Connection, kind: &str, key: &str, on: bool) -> rusqlite::Result<()> {
    conn.prepare_cached("UPDATE sync_obj SET local = ?3 WHERE kind = ?1 AND key = ?2")?.execute(params![kind, key, on as i64])?;
    Ok(())
}

/// 出す行を未封の束（`sync_out` の番号 0）に足す
fn stage(conn: &Connection, l: &Line) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO sync_out (seq, line, body) VALUES (0, (SELECT COALESCE(MAX(line), -1) + 1 FROM sync_out WHERE seq = 0), ?1)",
    )?
    .execute([l.to_json()])?;
    Ok(())
}

/// 飛ばした事の記録（同じ所・同じ理由は 1 回）
pub fn record_skip(conn: &Connection, device: &str, file: &str, line: Option<i64>, reason: &str, raw: Option<&str>) -> rusqlite::Result<()> {
    let head = raw.map(|r| {
        let mut end = r.len().min(512);
        while !r.is_char_boundary(end) {
            end -= 1;
        }
        r[..end].to_string()
    });
    let sha = raw.map(|r| {
        use sha2::Digest;
        super::files::hex(&sha2::Sha256::digest(r.as_bytes()))
    });
    conn.prepare_cached(
        "INSERT INTO sync_skipped (device, file, line, reason, head, raw, raw_sha)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
         WHERE NOT EXISTS (SELECT 1 FROM sync_skipped WHERE device = ?1 AND file = ?2 AND line IS ?3 AND reason = ?4)
           AND (?7 IS NULL OR NOT EXISTS (SELECT 1 FROM sync_skipped WHERE raw_sha = ?7))",
    )?
    .execute(params![device, file, line, reason, head, raw, sha])?;
    Ok(())
}

// ---------------------------------------------------------------- 差を出す

/// 自分の変更を控えに書き、出す行に足す
#[allow(clippy::too_many_arguments)]
fn emit(conn: &Connection, ctx: &Ctx, kind: &str, key: &str, o: Option<&str>, f: &str, v: Value, c: String, p: Option<String>) -> rusqlite::Result<()> {
    raise_hlc(conn, &c)?;
    if f != "$new" && f != "$del" {
        put_field(conn, kind, key, f, &Field { value: v.clone(), clock: c.clone(), device: ctx.me.clone(), prev: p.clone() })?;
    }
    stage(conn, &Line { t: kind.into(), k: key.into(), o: o.map(str::to_string), f: f.into(), v, c, p, d: ctx.me.clone() })
}

/// outbox の差を出す。`limit` = 1 回に扱う物の数の上限。戻り値 = 扱った物の数と、表へ書き直す物
pub fn diff_outbox(conn: &Connection, ctx: &Ctx, limit: usize) -> Result<(usize, Vec<Obj>)> {
    let top: Option<i64> = conn.query_row("SELECT MAX(seq) FROM sync_outbox", [], |r| r.get(0))?;
    let Some(top) = top else { return Ok((0, Vec::new())) };
    let groups: Vec<(String, String, i64, i64)> = conn
        .prepare(
            "SELECT kind, key, CAST(round((julianday(MAX(at)) - 2440587.5) * 86400000) AS INTEGER), MAX(enable)
             FROM sync_outbox WHERE seq <= ?1 GROUP BY kind, key ORDER BY MIN(seq) LIMIT ?2",
        )?
        .query_map(params![top, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.unwrap_or(0), r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut norm: HashMap<Obj, (i64, bool)> = HashMap::new();
    let mut order: Vec<Obj> = Vec::new();
    for (kind, raw, at, en) in &groups {
        let key = match kind.as_str() {
            "tag" => wire::tag_key(raw),
            "search" => wire::nfc(raw),
            _ => raw.clone(),
        };
        let o = (kind.clone(), key);
        match norm.get_mut(&o) {
            Some(x) => {
                x.0 = x.0.max(*at);
                x.1 |= *en != 0;
            }
            None => {
                norm.insert(o.clone(), (*at, *en != 0));
                order.push(o);
            }
        }
    }
    // 置き場の Library/ が一時的に見えない回は、添付のパスの差を出さない（パスを空として出さない・outbox に残す）
    let lib_ok = ctx.lib_visible();
    let mut resettle = Vec::new();
    let mut done = 0usize;
    for o in &order {
        // 見えない回の添付はパス以外の差を出す（パスは outbox に残して見える回に出す）・進んだ数には数えない
        if !(o.0 == "attachment" && !lib_ok) {
            done += 1;
        }
        let (at, en) = norm[o];
        if wire::valid_key(&o.0, &o.1) && diff_obj(conn, ctx, &o.0, &o.1, at, en)? {
            resettle.push(o.clone());
        }
        // 手元で作り直したタグの名前を待っていた所属も表に出す（取り込みで表に出たときと同じ結果）
        if o.0 == "tag" {
            resettle.extend(dependents(conn, &o.0, &o.1)?);
        }
    }
    let mut del = conn.prepare_cached("DELETE FROM sync_outbox WHERE seq <= ?1 AND kind = ?2 AND key = ?3")?;
    for (kind, raw, _, _) in &groups {
        if kind == "attachment" && !lib_ok {
            continue;
        }
        del.execute(params![top, kind, raw])?;
    }
    // タグの差が積み直した文献は、同じ呼び出しの中で差を出す（呼び手がタグを待っていた所属を表へ書く前に、
    // key が重なっていた間の手元の付け外しを出す = 控えの古い所属で表を上書きしない）
    if order.iter().any(|o| o.0 == "tag") {
        let again: Vec<(String, i64, i64)> = conn
            .prepare(
                "SELECT key, CAST(round((julianday(MAX(at)) - 2440587.5) * 86400000) AS INTEGER), MAX(seq)
                 FROM sync_outbox WHERE seq > ?1 AND kind = 'item' GROUP BY key ORDER BY MIN(seq)",
            )?
            .query_map([top], |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (key, at, last) in again {
            if wire::valid_key("item", &key) && diff_obj(conn, ctx, "item", &key, at, false)? {
                resettle.push(("item".into(), key.clone()));
            }
            conn.execute("DELETE FROM sync_outbox WHERE seq > ?1 AND seq <= ?2 AND kind = 'item' AND key = ?3", params![top, last, key])?;
        }
    }
    // 進んだ数 = 差を出した物（飛ばした添付は数えない = 呼び手の loop が進まない周で抜ける）
    Ok((done, resettle))
}

/// 同期より前からある値の時計: 実際の時計より必ず小さい帯の中で、その物の `date_modified` の順
/// （ミリ秒を 8 bit 右にずらした値を時計のミリ秒の欄に入れる。同じ DB の写しどうしは同じ時計・後で編集した写しが勝つ）
fn legacy_clock(conn: &Connection, dm: Option<&Value>, now_ms: i64) -> rusqlite::Result<String> {
    let ms: i64 = match dm.and_then(|v| v.as_str()) {
        Some(s) => conn
            .prepare_cached("SELECT CAST(round((julianday(?1) - 2440587.5) * 86400000) AS INTEGER)")?
            .query_row([s], |r| r.get::<_, Option<i64>>(0))?
            .unwrap_or(0),
        None => 0,
    };
    // 解釈できない・今より先の値は 0（写しどうしで揃う）
    let ms = if ms <= 0 || ms > now_ms { 0 } else { ms };
    Ok(clock::encode(clock::from_ms(ms >> 8).max(1)))
}

/// 1 つの物の差。戻り値 = 表へ書き直す（控えでは消えた物が表に残っている）
fn diff_obj(conn: &Connection, ctx: &Ctx, kind: &str, key: &str, at_ms: i64, enable: bool) -> Result<bool> {
    let st = load_obj(conn, kind, key)?;
    let row = read_row(conn, ctx, kind, key)?;
    // 置き場の Library/ が見えない回は、添付のパスを比べない（表の絶対パスを相対に直せない）
    let no_path = kind == "attachment" && !ctx.lib_visible();
    if no_path && !st.exists {
        return Ok(false); // 見えない回に新しく見つけた添付は、見える回にまとめて出す（outbox に残る）
    }
    if no_path && st.tomb.is_none() && !st.stuck_row.as_ref().is_some_and(|m| m.contains_key(ABS)) {
        // 見えない回の手元のパスの変更（outbox に残る）: 控えのパスに当たる表の姿を印に添える
        // = この回に相手の変更を受けても、見える回に手元のパスの変更として出せる
        if let (Some(rel), Row::Present(_)) = (st.str("path").filter(|r| !r.is_empty()), &row) {
            let then = ctx.lib.join(rel).to_string_lossy().into_owned();
            if let Row::Present(mut m) = snapshot(conn, ctx, kind, key)? {
                if m.get(ABS).and_then(|v| v.as_str()) != Some(then.as_str()) {
                    m.insert("path".into(), Value::String(rel.to_string()));
                    m.insert(ABS.into(), Value::String(then));
                    conn.execute("UPDATE sync_obj SET stuck = 1, stuck_row = ?3 WHERE kind = ?1 AND key = ?2", params![kind, key, Value::Object(m).to_string()])?;
                }
            }
        }
    }
    // 墓標の物は下で表から消す（手元の編集は出さない = 墓標が勝つ）
    if st.stuck && st.tomb.is_none() {
        // 表が控えと食い違う物: 控えの値（まだ表に書けていない）と比べず、印を付けた時点の表の姿から手元で変えた項目だけを出す
        if let (Row::Present(_), Some(snap)) = (&row, &st.stuck_row) {
            let Row::Present(mut m) = snapshot(conn, ctx, kind, key)? else { return Ok(true) };
            if kind == "item" {
                add_overlapping_tags(conn, ctx, key, &st, &mut m)?;
            }
            // key の重なりが解けた物の印は、重なっていた行の姿の並び = どれかと同じ値は手元の編集でない
            let thens: Vec<&Map<String, Value>> = match snap.get(ROWS).and_then(|v| v.as_array()) {
                Some(rows) => rows.iter().filter_map(|r| r.as_object()).collect(),
                None => vec![snap],
            };
            let at = clock::encode(clock::from_ms(at_ms));
            let mut fields: BTreeSet<String> = m.keys().cloned().collect();
            for t in &thens {
                fields.extend(t.keys().cloned());
            }
            for f in &fields {
                if f == ABS || f == ROWS || (no_path && f == "path") || overlapping_field(conn, ctx, kind, f)? {
                    continue;
                }
                // 添付のパスは表の元のパスでも比べる（印を付けた回に Library/ が見えなかったときも）
                if kind == "attachment" && f == "path" && snap.get(ABS).is_some() && snap.get(ABS) == m.get(ABS) {
                    continue;
                }
                let now = m.get(f).cloned().unwrap_or_else(|| default_of(f));
                if thens.iter().any(|t| t.get(f).cloned().unwrap_or_else(|| default_of(f)) == now) {
                    continue;
                }
                let cur = st.fields.get(f);
                let c = match cur {
                    Some(x) => clock::max(&at, &clock::succ(&x.clock)).to_string(),
                    None => at.clone(),
                };
                emit(conn, ctx, kind, key, st.creator.as_deref(), f, now, c, cur.map(|x| x.clock.clone()))?;
            }
            keep_path(ctx, kind, Some(snap), &mut m);
            keep_overlapping(conn, ctx, snap, &mut m)?;
            if kind == "tag" && snap.contains_key(ROWS) {
                requeue_tagged_items(conn, ctx, key)?;
            }
            conn.execute("UPDATE sync_obj SET stuck_row = ?3 WHERE kind = ?1 AND key = ?2", params![kind, key, Value::Object(m).to_string()])?;
            return Ok(true); // 表への出し直しを試す
        }
        if !matches!(row, Row::Absent) {
            return Ok(true);
        }
    }
    let at = clock::encode(clock::from_ms(at_ms));
    let clock_for = |prev: Option<&Field>| -> String {
        match prev {
            Some(p) => clock::max(&at, &clock::succ(&p.clock)).to_string(),
            None => at.clone(),
        }
    };
    let m = match row {
        // 手元に同じ key の行が 2 つ以上ある間は差を出さない。控えのある物は、控えの姿を印に添える
        // （重なりが解けた回に、控えと違う値だけを手元の編集として出す = 表の古い値で相手の変更を巻き戻さない）
        Row::Ambiguous => {
            if st.exists && st.tomb.is_none() {
                let mut snap = Map::new();
                snap.insert(ROWS.into(), Value::Array(vec![Value::Object(expected_row(conn, ctx, kind, &st)?)]));
                conn.execute("UPDATE sync_obj SET stuck = 1, stuck_row = ?3 WHERE kind = ?1 AND key = ?2", params![kind, key, Value::Object(snap).to_string()])?;
            }
            return Ok(false);
        }
        Row::Absent => {
            if !st.exists || !st.local {
                return Ok(false);
            }
            if by_name(kind) {
                let cur = st.fields.get("alive");
                if cur.is_some_and(|x| x.value == Value::Bool(true)) {
                    emit(conn, ctx, kind, key, None, "alive", Value::Bool(false), clock_for(cur), cur.map(|x| x.clock.clone()))?;
                }
            } else if st.tomb.is_none() {
                let c = clock::max(&at, &clock::succ(&hlc(conn)?)).to_string();
                let creator = st.creator.clone();
                emit(conn, ctx, kind, key, creator.as_deref(), "$del", Value::Null, c.clone(), None)?;
                conn.execute("UPDATE sync_obj SET tomb_clock = ?3, tomb_device = ?4, born = NULL WHERE kind = ?1 AND key = ?2", params![kind, key, c, ctx.me])?;
                conn.execute("DELETE FROM sync_field WHERE kind = ?1 AND key = ?2", [kind, key])?;
            }
            set_local(conn, kind, key, false)?;
            return Ok(false);
        }
        Row::Present(m) => m,
    };
    if st.tomb.is_some() {
        return Ok(true); // 墓標の物が手元にある（古い写しから戻した）= 表から消す
    }
    if kind == "tag" && !st.exists && !enable {
        requeue_tagged_items(conn, ctx, key)?;
    }
    let fresh = !st.exists;
    let legacy = fresh && enable;
    let legacy_clock = if legacy { legacy_clock(conn, m.get("date_modified"), ctx.now_ms)? } else { String::new() };
    let creator: Option<String> = if by_name(kind) {
        None
    } else if fresh {
        Some(if !legacy {
            format!("{}:{}", ctx.me, clock::max(&at, &clock::succ(&hlc(conn)?)))
        } else {
            match m.get("date_added").and_then(|v| v.as_str()) {
                Some(d) if kind != "collection" => {
                    // 受け手の上限（128 バイト）に収まるよう、字の境目で切る
                    let mut end = d.len().min(100);
                    while !d.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}:{}", wire::LEGACY, &d[..end])
                }
                _ => wire::LEGACY.to_string(),
            }
        })
    } else {
        st.creator.clone()
    };
    if fresh {
        ensure_obj(conn, kind, key, creator.as_deref())?;
        if !by_name(kind) {
            let born = if legacy { legacy_clock.clone() } else { at.clone() };
            conn.execute("UPDATE sync_obj SET born = ?3 WHERE kind = ?1 AND key = ?2", params![kind, key, born])?;
            emit(conn, ctx, kind, key, creator.as_deref(), "$new", Value::Null, born, None)?;
        }
    } else if !by_name(kind) && st.born.is_none() {
        return Ok(false); // 作り主の入れ替えの途中（作った行が未着）= 手元の行を出さない
    }
    set_local(conn, kind, key, true)?;
    let mut fields: BTreeSet<&String> = m.keys().collect();
    fields.extend(st.fields.keys());
    for f in fields {
        if no_path && f == "path" {
            continue;
        }
        let rv = m.get(f).cloned().unwrap_or_else(|| default_of(f));
        let cur = st.fields.get(f);
        let pv = match cur {
            Some(x) => project_field(conn, ctx, kind, f, &x.value)?,
            None => default_of(f),
        };
        if rv == pv {
            continue;
        }
        let c = if legacy { legacy_clock.clone() } else { clock_for(cur) };
        emit(conn, ctx, kind, key, creator.as_deref(), f, rv, c, cur.map(|x| x.clock.clone()))?;
    }
    // 控えの値を持つ所属のタグの key が手元で重なっている: 表の所属が控えと違えば、手元の付け外し（差は出せない）。
    // 控えの値を印の姿に添える（重なりが解けた回に、控えと違う所属を手元の編集として出す）
    if kind == "item" {
        let mut snap = m.clone();
        add_overlapping_tags(conn, ctx, key, &st, &mut snap)?;
        let st = load_obj(conn, kind, key)?;
        let mut off = false;
        for f in st.fields.keys() {
            if overlapping_field(conn, ctx, kind, f)? {
                let want = raw_value(&st, f);
                off |= snap.get(f).cloned().unwrap_or_else(|| default_of(f)) != want;
                match want {
                    Value::Bool(true) => snap.insert(f.clone(), want),
                    _ => snap.remove(f),
                };
            }
        }
        if off {
            keep_path(ctx, kind, None, &mut snap);
            conn.execute("UPDATE sync_obj SET stuck = 1, stuck_row = ?3 WHERE kind = ?1 AND key = ?2", params![kind, key, Value::Object(snap).to_string()])?;
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------- 混ぜる

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct MergeStats {
    pub applied: usize,
    pub held: usize,
    pub skipped: usize,
    pub quarantined: usize,
    pub conflicts: usize,
}

pub struct Merger<'a> {
    pub conn: &'a Connection,
    pub ctx: &'a Ctx,
    pub touched: BTreeSet<Obj>,
    pub stats: MergeStats,
}

impl<'a> Merger<'a> {
    pub fn new(conn: &'a Connection, ctx: &'a Ctx) -> Self {
        Merger { conn, ctx, touched: BTreeSet::new(), stats: MergeStats::default() }
    }

    /// 1 行（字のまま）を混ぜる。`{"raw": "…"}` は中の字を行として読み直す
    pub fn merge_raw(&mut self, raw: &str, device: &str, file: &str, line_no: i64) -> Result<()> {
        let parsed: std::result::Result<Value, _> = serde_json::from_str(raw);
        let (text, val) = match parsed {
            Ok(Value::Object(o)) if o.len() == 1 && o.get("raw").is_some_and(|v| v.is_string()) => {
                let inner = o["raw"].as_str().unwrap_or_default().to_string();
                let v = serde_json::from_str::<Value>(&inner);
                (inner, v)
            }
            other => (raw.to_string(), other),
        };
        let line = match val.map_err(|e| e.to_string()).and_then(|v| serde_json::from_value::<Line>(v).map_err(|e| e.to_string())) {
            Ok(l) => l,
            Err(e) => {
                self.stats.skipped += 1;
                record_skip(self.conn, device, file, Some(line_no), &format!("行を解釈できない: {e}"), Some(&text))?;
                return Ok(());
            }
        };
        if let Err(e) = wire::check_line(&line) {
            self.stats.skipped += 1;
            record_skip(self.conn, device, file, Some(line_no), &e, Some(&text))?;
            return Ok(());
        }
        self.merge_line(line)
    }

    pub fn merge_line(&mut self, l: Line) -> Result<()> {
        let conn = self.conn;
        if clock::ms_of(&l.c) > self.ctx.now_ms + clock::FUTURE_MS {
            conn.prepare_cached("INSERT OR IGNORE INTO sync_held (clock, body) VALUES (?1, ?2)")?.execute(params![l.c, l.to_json()])?;
            self.stats.held += 1;
            return Ok(());
        }
        raise_hlc(conn, &l.c)?;
        let mut st = load_obj(conn, &l.t, &l.k)?;
        if !by_name(&l.t) {
            let o = l.o.clone().unwrap_or_default();
            if let Some(cur) = st.creator.clone().filter(|_| st.exists) {
                if o != cur {
                    if o < cur {
                        self.swap(&l.t, &l.k, &st, &cur)?;
                        st = ObjState::default();
                        ensure_obj(conn, &l.t, &l.k, Some(&o))?;
                        self.apply_line(&mut st, &l)?;
                        // 隔離してあった、この作り主の行を戻す
                        let back: Vec<(i64, String)> = conn
                            .prepare("SELECT id, body FROM sync_quarantine WHERE kind = ?1 AND key = ?2 AND creator = ?3 ORDER BY id")?
                            .query_map(params![l.t, l.k, o], |r| Ok((r.get(0)?, r.get(1)?)))?
                            .collect::<rusqlite::Result<_>>()?;
                        for (id, body) in back {
                            conn.execute("DELETE FROM sync_quarantine WHERE id = ?1", [id])?;
                            if let Ok(x) = serde_json::from_str::<Line>(&body) {
                                self.merge_line(x)?;
                            }
                        }
                        return Ok(());
                    }
                    conn.prepare_cached("INSERT OR IGNORE INTO sync_quarantine (kind, key, creator, body) VALUES (?1, ?2, ?3, ?4)")?
                        .execute(params![l.t, l.k, o, l.to_json()])?;
                    self.stats.quarantined += 1;
                    return Ok(());
                }
            }
            ensure_obj(conn, &l.t, &l.k, Some(&o))?;
        } else {
            ensure_obj(conn, &l.t, &l.k, None)?;
        }
        st.exists = true;
        self.apply_line(&mut st, &l)
    }

    /// 今の作り主の控えを隔離へ移す（字の小さい作り主の物が来た）
    fn swap(&mut self, kind: &str, key: &str, st: &ObjState, creator: &str) -> Result<()> {
        let conn = self.conn;
        let dev = wire::creator_device(creator).map(str::to_string).unwrap_or_else(|| self.ctx.me.clone());
        let mut lines = Vec::new();
        if let Some(b) = &st.born {
            lines.push(Line { t: kind.into(), k: key.into(), o: Some(creator.into()), f: "$new".into(), v: Value::Null, c: b.clone(), p: None, d: dev.clone() });
        }
        for (f, x) in &st.fields {
            lines.push(Line { t: kind.into(), k: key.into(), o: Some(creator.into()), f: f.clone(), v: x.value.clone(), c: x.clock.clone(), p: x.prev.clone(), d: x.device.clone() });
        }
        if let Some((c, d)) = &st.tomb {
            lines.push(Line { t: kind.into(), k: key.into(), o: Some(creator.into()), f: "$del".into(), v: Value::Null, c: c.clone(), p: None, d: d.clone() });
        }
        for l in lines {
            conn.execute("INSERT OR IGNORE INTO sync_quarantine (kind, key, creator, body) VALUES (?1, ?2, ?3, ?4)", params![kind, key, creator, l.to_json()])?;
        }
        conn.execute("DELETE FROM sync_field WHERE kind = ?1 AND key = ?2", [kind, key])?;
        conn.execute("DELETE FROM sync_obj WHERE kind = ?1 AND key = ?2", [kind, key])?;
        self.stats.quarantined += 1;
        self.touched.insert((kind.into(), key.into()));
        Ok(())
    }

    fn apply_line(&mut self, st: &mut ObjState, l: &Line) -> Result<()> {
        let conn = self.conn;
        if let Some((tc, td)) = &st.tomb {
            // 墓標どうしは大きい時計に揃える（届く順に依らない）
            if l.f == "$del" && (l.c.as_str(), l.d.as_str()) > (tc.as_str(), td.as_str()) {
                conn.execute("UPDATE sync_obj SET tomb_clock = ?3, tomb_device = ?4 WHERE kind = ?1 AND key = ?2", params![l.t, l.k, l.c, l.d])?;
                st.tomb = Some((l.c.clone(), l.d.clone()));
            }
            return Ok(());
        }
        let obj = (l.t.clone(), l.k.clone());
        match l.f.as_str() {
            "$del" => {
                conn.execute("UPDATE sync_obj SET tomb_clock = ?3, tomb_device = ?4, born = NULL WHERE kind = ?1 AND key = ?2", params![l.t, l.k, l.c, l.d])?;
                conn.execute("DELETE FROM sync_field WHERE kind = ?1 AND key = ?2", [&l.t, &l.k])?;
                st.tomb = Some((l.c.clone(), l.d.clone()));
                self.touched.insert(obj);
                self.stats.applied += 1;
            }
            "$new" => {
                if st.born.as_deref().is_none_or(|b| l.c.as_str() < b) {
                    conn.execute("UPDATE sync_obj SET born = ?3 WHERE kind = ?1 AND key = ?2", params![l.t, l.k, l.c])?;
                    st.born = Some(l.c.clone());
                    self.touched.insert(obj);
                }
                self.stats.applied += 1;
            }
            f => {
                let new = Field { value: l.v.clone(), clock: l.c.clone(), device: l.d.clone(), prev: l.p.clone() };
                let quiet = f == "date_modified";
                let keep_new = match st.fields.get(f) {
                    None => true,
                    Some(cur) => {
                        let wins = (l.c.as_str(), l.d.as_str()) > (cur.clock.as_str(), cur.device.as_str());
                        let same = l.c == cur.clock && l.d == cur.device;
                        if wins {
                            if !quiet && cur.value != l.v && l.p.as_deref() != Some(cur.clock.as_str()) {
                                self.conflict(&l.t, &l.k, f, cur, &l.c, &l.d)?;
                            }
                        } else if !same && !quiet && cur.value != l.v && cur.prev.as_deref() != Some(l.c.as_str()) {
                            self.conflict(&l.t, &l.k, f, &new, &cur.clock, &cur.device)?;
                        }
                        wins
                    }
                };
                if keep_new {
                    put_field(conn, &l.t, &l.k, f, &new)?;
                    self.touched.insert(obj);
                    st.fields.insert(f.to_string(), new);
                }
                self.stats.applied += 1;
            }
        }
        Ok(())
    }

    fn conflict(&mut self, kind: &str, key: &str, f: &str, lost: &Field, won_c: &str, won_d: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO sync_conflict (kind, key, field, lost_value, lost_clock, lost_device, won_clock, won_device)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
                 WHERE NOT EXISTS (SELECT 1 FROM sync_conflict WHERE kind = ?1 AND key = ?2 AND field = ?3 AND lost_value = ?4
                   AND lost_clock = ?5 AND lost_device = ?6 AND won_clock = ?7 AND won_device = ?8)",
            )?
            .execute(params![kind, key, f, lost.value.to_string(), lost.clock, lost.device, won_c, won_d])?;
        self.stats.conflicts += 1;
        Ok(())
    }
}

// ---------------------------------------------------------------- 表へ書く

#[derive(Debug, PartialEq)]
enum Change {
    Same,
    Appeared,
    Vanished,
    /// 書かなかった（置き場の Library/ が見えない・外を指すパス・手元の key の重なり）。表に行がまだ無ければ印を付けて試し直す
    Deferred,
}

/// 物を待っていた物（表に出た / 消えたときに書き直す）
fn dependents(conn: &Connection, kind: &str, key: &str) -> rusqlite::Result<Vec<Obj>> {
    let q = |field: String, value: String| -> rusqlite::Result<Vec<Obj>> {
        conn.prepare_cached("SELECT kind, key FROM sync_field WHERE field = ?1 AND value = ?2")?
            .query_map([field, value], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    };
    let quoted = Value::String(key.into()).to_string();
    let mut out = Vec::new();
    match kind {
        "collection" => {
            out.extend(q(format!("col:{key}"), "true".into())?);
            out.extend(q("parent".into(), quoted)?.into_iter().filter(|o| o.0 == "collection"));
        }
        "tag" => out.extend(q(format!("tag:{key}"), "true".into())?),
        "item" => out.extend(q("item".into(), quoted)?.into_iter().filter(|o| o.0 == "attachment" || o.0 == "note")),
        "attachment" => out.extend(q("attachment".into(), quoted)?.into_iter().filter(|o| o.0 == "annotation")),
        _ => {}
    }
    Ok(out)
}

/// 印に添える表の姿の、添付の元のパスの鍵（置き場の Library/ の見え方に左右されない）
const ABS: &str = "$abs";

/// 表の姿（印に添える形）。添付は表の元のパスも持つ
fn snapshot(conn: &Connection, ctx: &Ctx, kind: &str, key: &str) -> rusqlite::Result<Row> {
    let mut row = read_row(conn, ctx, kind, key)?;
    if let (Row::Present(m), "attachment") = (&mut row, kind) {
        let p: Option<String> = conn.prepare_cached("SELECT path FROM attachments WHERE key = ?1")?.query_row([key], |r| r.get(0)).optional()?;
        m.insert(ABS.into(), p.map(Value::String).unwrap_or(Value::Null));
    }
    Ok(row)
}

/// 印に添える姿のうち、手元で同期の key が重なる行の姿の並び（`{"$rows":[…]}`。どれかと同じ値は手元の編集でない）
const ROWS: &str = "$rows";

/// 手元で同期の key が重なる行の姿（タグ・保存した検索）
fn overlapping_rows(conn: &Connection, ctx: &Ctx, kind: &str, key: &str) -> rusqlite::Result<Vec<Value>> {
    let mut out = Vec::new();
    match kind {
        "tag" => {
            for id in ctx.tag_ids(conn, key)? {
                let (name, color, so): (String, Option<String>, i64) = conn
                    .prepare_cached("SELECT name, color, sort_order FROM tags WHERE id = ?1")?
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                let mut m = Map::new();
                m.insert("name".into(), Value::String(name));
                m.insert("color".into(), color.map(Value::String).unwrap_or(Value::Null));
                m.insert("sort_order".into(), Value::from(so));
                m.insert("alive".into(), Value::Bool(true));
                out.push(Value::Object(m));
            }
        }
        "search" => {
            let mut st = conn.prepare_cached("SELECT name, query_json FROM saved_searches")?;
            for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (n, q) = r?;
                if wire::nfc(&n) == key {
                    let mut m = Map::new();
                    m.insert("query_json".into(), Value::String(q));
                    m.insert("alive".into(), Value::Bool(true));
                    out.push(Value::Object(m));
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

/// 文献の項目のうち、手元で key の重なるタグの所属（表へ書かず・差も出さない）
fn overlapping_field(conn: &Connection, ctx: &Ctx, kind: &str, f: &str) -> rusqlite::Result<bool> {
    match (kind, f.strip_prefix("tag:")) {
        ("item", Some(k)) => ctx.ambiguous_tag(conn, k),
        _ => Ok(false),
    }
}

/// 文献の姿に、key の重なるタグの所属を足す（控えがその所属の値を持つ物だけ = 相手の変更を待っている所属）
fn add_overlapping_tags(conn: &Connection, ctx: &Ctx, key: &str, st: &ObjState, m: &mut Map<String, Value>) -> rusqlite::Result<()> {
    let mut linked: Option<BTreeSet<String>> = None;
    for f in st.fields.keys() {
        if !overlapping_field(conn, ctx, "item", f)? {
            continue;
        }
        if linked.is_none() {
            let mut q = conn.prepare_cached("SELECT t.name FROM item_tags it JOIN tags t ON t.id = it.tag_id JOIN items i ON i.id = it.item_id WHERE i.key = ?1")?;
            let names: Vec<String> = q.query_map([key], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            linked = Some(names.iter().map(|n| wire::tag_key(n)).collect());
        }
        if linked.as_ref().is_some_and(|l| l.contains(&f["tag:".len()..])) {
            m.insert(f.clone(), Value::Bool(true));
        } else {
            m.remove(f);
        }
    }
    Ok(())
}

/// key の重なるタグの所属は、前の印の姿の値を保つ（重なっている間の手元の付け外しは、解けた回に差として出す）
fn keep_overlapping(conn: &Connection, ctx: &Ctx, old: &Map<String, Value>, m: &mut Map<String, Value>) -> rusqlite::Result<()> {
    let fields: BTreeSet<String> = m.keys().chain(old.keys()).cloned().collect();
    for f in fields {
        if overlapping_field(conn, ctx, "item", &f)? {
            match old.get(&f) {
                Some(v) => m.insert(f, v.clone()),
                None => m.remove(&f),
            };
        }
    }
    Ok(())
}

/// key の重なりが解けたタグの付いた文献と、控えでそのタグの付いた文献を outbox に積み直す
/// （重なっている間に付け外した所属は差を出せなかった。外した文献は表ではもうタグに付いていない）
fn requeue_tagged_items(conn: &Connection, ctx: &Ctx, key: &str) -> rusqlite::Result<()> {
    for id in ctx.tag_ids(conn, key)? {
        conn.prepare_cached(
            "INSERT INTO sync_outbox (kind, key) SELECT 'item', i.key FROM item_tags it JOIN items i ON i.id = it.item_id WHERE it.tag_id = ?1",
        )?
        .execute([id])?;
    }
    conn.prepare_cached("INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM sync_field WHERE kind = 'item' AND field = ?1 AND value = 'true'")?
        .execute([format!("tag:{key}")])?;
    Ok(())
}

/// 控えが表に書くはずの姿（印の姿の代わりに使う = 手元の今の値が控えと同じなら手元の編集でない）
fn expected_row(conn: &Connection, ctx: &Ctx, kind: &str, st: &ObjState) -> rusqlite::Result<Map<String, Value>> {
    let mut m = Map::new();
    for f in st.fields.keys() {
        if let Some(v) = expected(conn, ctx, kind, st, f)? {
            m.insert(f.clone(), v);
        }
    }
    Ok(m)
}

/// 置き場の Library/ が見えない回は、添付のパスを前の姿のまま保つ（見えない間の手元のパスの変更は、見える回に差として出す）
fn keep_path(ctx: &Ctx, kind: &str, old: Option<&Map<String, Value>>, m: &mut Map<String, Value>) {
    if kind != "attachment" || ctx.lib_visible() {
        return;
    }
    if let Some(old) = old.filter(|o| o.contains_key(ABS)) {
        for f in ["path", ABS] {
            match old.get(f) {
                Some(v) => m.insert(f.into(), v.clone()),
                None => m.remove(f),
            };
        }
    }
}

/// 控えが表に書く値（表へ書く処理と同じ形）。None = 比べない（表の値を保つ項目）
fn expected(conn: &Connection, ctx: &Ctx, kind: &str, st: &ObjState, f: &str) -> rusqlite::Result<Option<Value>> {
    let v = match st.fields.get(f) {
        Some(x) => project_field(conn, ctx, kind, f, &x.value)?,
        None => default_of(f),
    };
    Ok(match (kind, f) {
        ("item", "date_modified") if v.is_null() => None,
        ("attachment", "path") if st.str("path").is_none_or(str::is_empty) => None,
        ("tag", "sort_order") if v.is_null() => Some(Value::from(0)),
        _ => Some(v),
    })
}

/// 控えの値そのもの（key の重なるタグの所属は、表へ書く形に直すと重なっている間は常に「付いていない」になる = 比べるときはこちら）
fn raw_value(st: &ObjState, f: &str) -> Value {
    st.fields.get(f).map(|x| x.value.clone()).filter(|v| !v.is_null()).unwrap_or_else(|| default_of(f))
}

/// 表の姿が、控えが表に書くはずの姿と同じか（key の重なるタグの所属は控えの値そのものと比べる = 重なっている間の手元の付け外しを
/// 「揃っている」と見なして印を外さない）
fn agrees(conn: &Connection, ctx: &Ctx, kind: &str, st: &ObjState, m: &Map<String, Value>) -> rusqlite::Result<bool> {
    if st.tomb.is_some() {
        return Ok(false);
    }
    let mut fields: BTreeSet<&String> = m.keys().filter(|f| *f != ABS).collect();
    fields.extend(st.fields.keys());
    for f in fields {
        let want = if overlapping_field(conn, ctx, kind, f)? {
            raw_value(st, f)
        } else {
            let Some(w) = expected(conn, ctx, kind, st, f)? else { continue };
            w
        };
        if m.get(f).cloned().unwrap_or_else(|| default_of(f)) != want {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 表へ書いた（書かなかった・書けなかった）後の印。理由を問わず、表の姿が控えと食い違ったまま残る物は、
/// 印とその時点の表の姿を持つ（差はその姿と比べて出す = 表の古い値で相手の変更を巻き戻さない・毎回、差を全部出した後に試し直す）。
/// 表に行が無い物は、手元の編集が起きないので印は要らない（`retry` = 書かなかった・書けなかった物は試し直す）
fn mark(conn: &Connection, ctx: &Ctx, kind: &str, key: &str, retry: bool) -> Result<()> {
    let st = load_obj(conn, kind, key)?;
    match snapshot(conn, ctx, kind, key)? {
        Row::Present(mut m) => {
            if kind == "item" {
                add_overlapping_tags(conn, ctx, key, &st, &mut m)?;
            }
            if agrees(conn, ctx, kind, &st, &m)? {
                conn.prepare_cached(
                    "UPDATE sync_obj SET stuck = 0, stuck_row = NULL, local = 1 WHERE kind = ?1 AND key = ?2 AND (stuck <> 0 OR local = 0)",
                )?
                .execute([kind, key])?;
            } else {
                keep_path(ctx, kind, st.stuck_row.as_ref(), &mut m);
                if let (true, Some(old)) = (st.stuck, st.stuck_row.as_ref()) {
                    keep_overlapping(conn, ctx, old, &mut m)?;
                }
                conn.prepare_cached("UPDATE sync_obj SET stuck = 1, stuck_row = ?3, local = 1 WHERE kind = ?1 AND key = ?2 AND (stuck <> 1 OR local <> 1 OR stuck_row IS NOT ?3)")?
                    .execute(params![kind, key, Value::Object(m).to_string()])?;
            }
        }
        // 手元に同じ key の行が 2 つ以上ある: 控えと違う行があれば、印と今の行の姿の全部を持つ（既に印があれば前の姿を保つ）
        Row::Ambiguous => {
            if st.exists && st.tomb.is_none() && !st.stuck {
                let rows = overlapping_rows(conn, ctx, kind, key)?;
                let mut differs = false;
                for r in &rows {
                    if let Value::Object(m) = r {
                        differs |= !agrees(conn, ctx, kind, &st, m)?;
                    }
                }
                if differs {
                    let mut snap = Map::new();
                    snap.insert(ROWS.into(), Value::Array(rows));
                    conn.prepare_cached("UPDATE sync_obj SET stuck = 1, stuck_row = ?3 WHERE kind = ?1 AND key = ?2")?
                        .execute(params![kind, key, Value::Object(snap).to_string()])?;
                }
            }
        }
        Row::Absent => {
            conn.prepare_cached("UPDATE sync_obj SET stuck = ?3, stuck_row = NULL WHERE kind = ?1 AND key = ?2 AND (stuck <> ?3 OR stuck_row IS NOT NULL)")?
                .execute(params![kind, key, retry as i64])?;
        }
    }
    Ok(())
}

/// 物の集まりを表へ書く（待っていた物も）。物ごとに SAVEPOINT・失敗した物は記録して飛ばす。戻り値 = 書いた物の数
pub fn settle(conn: &Connection, ctx: &Ctx, objs: impl IntoIterator<Item = Obj>) -> Result<usize> {
    let mut q: VecDeque<Obj> = objs.into_iter().collect();
    let mut seen: HashMap<Obj, u8> = HashMap::new();
    let mut n = 0;
    while let Some(o) = q.pop_front() {
        let c = seen.entry(o.clone()).or_insert(0);
        *c += 1;
        if *c > 4 {
            continue;
        }
        // 外の IMMEDIATE の中で物ごとに巻き戻す = 入れ子でも使う SAVEPOINT
        conn.execute_batch("SAVEPOINT dbsync_obj")?;
        match materialize(conn, ctx, &o.0, &o.1) {
            Ok(ch) => {
                conn.execute_batch("RELEASE dbsync_obj")?;
                if ch != Change::Deferred {
                    n += 1;
                }
                if ch == Change::Appeared || ch == Change::Vanished {
                    q.extend(dependents(conn, &o.0, &o.1)?);
                }
                mark(conn, ctx, &o.0, &o.1, ch == Change::Deferred)?;
            }
            Err(e) => {
                conn.execute_batch("ROLLBACK TO dbsync_obj; RELEASE dbsync_obj")?;
                ctx.forget_tags();
                record_skip(conn, "local", &format!("{}:{}", o.0, o.1), None, &format!("表に書けません: {e}"), None)?;
                mark(conn, ctx, &o.0, &o.1, true)?;
            }
        }
    }
    Ok(n)
}

fn s(st: &ObjState, f: &str) -> Option<String> {
    st.str(f).map(str::to_string)
}
fn i(st: &ObjState, f: &str) -> Option<i64> {
    st.val(f).and_then(|v| v.as_i64())
}

/// collection の親に `parent` を置くと表で閉路になるか
fn would_cycle(conn: &Connection, me: i64, parent: i64) -> rusqlite::Result<bool> {
    let mut cur = Some(parent);
    let mut steps = 0;
    while let Some(c) = cur {
        if c == me || steps > 10_000 {
            return Ok(true);
        }
        steps += 1;
        cur = conn.prepare_cached("SELECT parent_id FROM collections WHERE id = ?1")?.query_row([c], |r| r.get(0)).optional()?.flatten();
    }
    Ok(false)
}

fn materialize(conn: &Connection, ctx: &Ctx, kind: &str, key: &str) -> Result<Change> {
    let st = load_obj(conn, kind, key)?;
    let ready = st.exists && st.tomb.is_none() && (by_name(kind) || st.born.is_some());
    match kind {
        "item" => {
            let row: Option<(i64, String, i64, String, String, Option<String>)> = conn
                .prepare_cached("SELECT id, csl, starred, date_added, date_modified, deleted_at FROM items WHERE key = ?1")?
                .query_row([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .optional()?;
            if st.tomb.is_some() {
                if let Some(r) = row {
                    conn.execute("DELETE FROM items_fts WHERE rowid = ?1", [r.0])?;
                    conn.execute("DELETE FROM items WHERE id = ?1", [r.0])?;
                    set_local(conn, kind, key, false)?;
                    return Ok(Change::Vanished);
                }
                return Ok(Change::Same);
            }
            let Some(da) = s(&st, "date_added").filter(|_| ready) else { return Ok(Change::Same) };
            let mut csl = Map::new();
            for (f, x) in &st.fields {
                if let Some(k) = f.strip_prefix("csl.") {
                    if !x.value.is_null() {
                        csl.insert(k.to_string(), x.value.clone());
                    }
                }
            }
            let csl = Value::Object(csl);
            let starred = st.flag("starred") as i64;
            let dm = s(&st, "date_modified");
            let del = s(&st, "deleted_at");
            let (id, ch) = match row {
                None => {
                    conn.execute(
                        "INSERT INTO items (key, csl, starred, date_added, date_modified, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![key, csl.to_string(), starred, da, dm.clone().unwrap_or_else(|| da.clone()), del],
                    )?;
                    let id = conn.last_insert_rowid();
                    crate::ingest::index_item(conn, id, &csl)?;
                    set_local(conn, kind, key, true)?;
                    (id, Change::Appeared)
                }
                Some((id, cur_csl, cur_star, cur_da, cur_dm, cur_del)) => {
                    if serde_json::from_str::<Value>(&cur_csl).ok().as_ref() != Some(&csl) {
                        conn.execute("UPDATE items SET csl = ?1 WHERE id = ?2", params![csl.to_string(), id])?;
                        crate::ingest::reindex_item(conn, id, &csl)?;
                    }
                    if cur_star != starred || cur_da != da || cur_del != del || dm.as_ref().is_some_and(|d| *d != cur_dm) {
                        conn.execute(
                            "UPDATE items SET starred = ?1, date_added = ?2, deleted_at = ?3, date_modified = COALESCE(?4, date_modified) WHERE id = ?5",
                            params![starred, da, del, dm, id],
                        )?;
                    }
                    (id, Change::Same)
                }
            };
            // 所属
            let mut want_cols = BTreeSet::new();
            let mut want_tags = BTreeSet::new();
            let mut skip_tags = BTreeSet::new();
            for (f, x) in &st.fields {
                if let Some(k) = f.strip_prefix("col:") {
                    if x.value == Value::Bool(true) {
                        if let Some(cid) = row_id(conn, "collection", k)? {
                            want_cols.insert(cid);
                        }
                    }
                } else if let Some(k) = f.strip_prefix("tag:") {
                    let ids = ctx.tag_ids(conn, k)?;
                    if ids.len() > 1 {
                        skip_tags.extend(ids);
                    } else if x.value == Value::Bool(true) && ids.len() == 1 {
                        want_tags.insert(ids[0]);
                    }
                }
            }
            let have_cols: BTreeSet<i64> = conn
                .prepare_cached("SELECT collection_id FROM collection_items WHERE item_id = ?1")?
                .query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for c in want_cols.difference(&have_cols) {
                conn.execute("INSERT OR IGNORE INTO collection_items (collection_id, item_id) VALUES (?1, ?2)", [c, &id])?;
            }
            for c in have_cols.difference(&want_cols) {
                conn.execute("DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2", [c, &id])?;
            }
            let have_tags: Vec<(i64, String)> = conn
                .prepare_cached("SELECT t.id, t.name FROM item_tags it JOIN tags t ON t.id = it.tag_id WHERE it.item_id = ?1")?
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut have = BTreeSet::new();
            for (tid, name) in have_tags {
                if skip_tags.contains(&tid) || ctx.ambiguous_tag(conn, &wire::tag_key(&name))? {
                    continue;
                }
                have.insert(tid);
            }
            for t in want_tags.difference(&have) {
                conn.execute("INSERT OR IGNORE INTO item_tags (item_id, tag_id) VALUES (?1, ?2)", [&id, t])?;
            }
            for t in have.difference(&want_tags) {
                conn.execute("DELETE FROM item_tags WHERE item_id = ?1 AND tag_id = ?2", [&id, t])?;
            }
            Ok(ch)
        }
        "collection" => {
            let row: Option<(i64, String, Option<i64>, Option<String>)> = conn
                .prepare_cached("SELECT id, name, parent_id, deleted_at FROM collections WHERE key = ?1")?
                .query_row([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()?;
            if st.tomb.is_some() {
                if let Some(r) = row {
                    conn.execute("UPDATE collections SET parent_id = NULL WHERE parent_id = ?1", [r.0])?;
                    conn.execute("DELETE FROM collections WHERE id = ?1", [r.0])?;
                    set_local(conn, kind, key, false)?;
                    return Ok(Change::Vanished);
                }
                return Ok(Change::Same);
            }
            let Some(name) = s(&st, "name").filter(|_| ready) else { return Ok(Change::Same) };
            let del = s(&st, "deleted_at");
            let parent = match s(&st, "parent") {
                Some(p) => row_id(conn, "collection", &p)?,
                None => None,
            };
            match row {
                None => {
                    conn.execute("INSERT INTO collections (key, name, parent_id, deleted_at) VALUES (?1, ?2, NULL, ?3)", params![key, name, del])?;
                    let id = conn.last_insert_rowid();
                    if let Some(p) = parent.filter(|p| !would_cycle(conn, id, *p).unwrap_or(true)) {
                        conn.execute("UPDATE collections SET parent_id = ?1 WHERE id = ?2", [p, id])?;
                    }
                    set_local(conn, kind, key, true)?;
                    Ok(Change::Appeared)
                }
                Some((id, cur_name, cur_parent, cur_del)) => {
                    let parent = match parent {
                        Some(p) if !would_cycle(conn, id, p)? => Some(p),
                        _ => None,
                    };
                    if cur_name != name || cur_parent != parent || cur_del != del {
                        conn.execute("UPDATE collections SET name = ?1, parent_id = ?2, deleted_at = ?3 WHERE id = ?4", params![name, parent, del, id])?;
                    }
                    Ok(Change::Same)
                }
            }
        }
        "tag" => {
            let ids = ctx.tag_ids(conn, key)?;
            if ids.len() > 1 {
                return Ok(Change::Deferred);
            }
            let alive = st.flag("alive") && ready;
            let name = s(&st, "name");
            match (ids.first(), alive, name) {
                (Some(&id), false, _) if st.fields.contains_key("alive") => {
                    conn.execute("DELETE FROM tags WHERE id = ?1", [id])?;
                    ctx.forget_tags();
                    Ok(Change::Vanished)
                }
                (None, true, Some(name)) => {
                    conn.execute(
                        "INSERT INTO tags (name, color, sort_order) VALUES (?1, ?2, ?3)",
                        params![name, s(&st, "color"), i(&st, "sort_order").unwrap_or(0)],
                    )?;
                    ctx.forget_tags();
                    set_local(conn, kind, key, true)?;
                    Ok(Change::Appeared)
                }
                (Some(&id), true, Some(name)) => {
                    conn.execute(
                        "UPDATE tags SET name = ?1, color = ?2, sort_order = ?3 WHERE id = ?4 AND (name IS NOT ?1 OR color IS NOT ?2 OR sort_order IS NOT ?3)",
                        params![name, s(&st, "color"), i(&st, "sort_order").unwrap_or(0), id],
                    )?;
                    Ok(Change::Same)
                }
                _ => Ok(Change::Same),
            }
        }
        "search" => {
            let rows: Vec<(i64, String)> = conn
                .prepare("SELECT id, name FROM saved_searches")?
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|(_, n)| wire::nfc(n) == key)
                .collect();
            if rows.len() > 1 {
                return Ok(Change::Deferred);
            }
            let alive = st.flag("alive") && ready;
            match (rows.first(), alive, s(&st, "query_json")) {
                (Some((id, _)), false, _) if st.fields.contains_key("alive") => {
                    conn.execute("DELETE FROM saved_searches WHERE id = ?1", [id])?;
                    Ok(Change::Vanished)
                }
                (None, true, Some(q)) => {
                    conn.execute("INSERT INTO saved_searches (name, query_json) VALUES (?1, ?2)", params![key, q])?;
                    set_local(conn, kind, key, true)?;
                    Ok(Change::Appeared)
                }
                (Some((id, _)), true, Some(q)) => {
                    conn.execute("UPDATE saved_searches SET query_json = ?1 WHERE id = ?2 AND query_json IS NOT ?1", params![q, id])?;
                    Ok(Change::Same)
                }
                _ => Ok(Change::Same),
            }
        }
        "attachment" | "annotation" | "note" => {
            // 置き場の Library/ が見えない間は、添付を表に出さない（パスを確かめられない）
            if kind == "attachment" && !ctx.lib_visible() {
                return Ok(Change::Deferred);
            }
            let (table, parent_kind, parent_field) = match kind {
                "attachment" => ("attachments", "item", "item"),
                "annotation" => ("annotations", "attachment", "attachment"),
                _ => ("notes", "item", "item"),
            };
            let row: Option<(i64, String)> = conn
                .prepare_cached(&format!(
                    "SELECT id, {} FROM {table} WHERE key = ?1",
                    if kind == "attachment" { "path" } else { "''" }
                ))?
                .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if st.tomb.is_some() {
                if let Some((id, _)) = row {
                    conn.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
                    set_local(conn, kind, key, false)?;
                    return Ok(Change::Vanished);
                }
                return Ok(Change::Same);
            }
            if !ready {
                return Ok(Change::Same);
            }
            let Some(pid) = (match s(&st, parent_field) {
                Some(p) => row_id(conn, parent_kind, &p)?,
                None => None,
            }) else {
                return Ok(Change::Same);
            };
            match kind {
                "attachment" => {
                    let (Some(k), Some(da), Some(rel)) = (s(&st, "kind"), s(&st, "date_added"), s(&st, "path")) else {
                        return Ok(Change::Same);
                    };
                    let path = if rel.is_empty() {
                        None
                    } else {
                        match wire::abs_from_rel(ctx, &rel) {
                            Some(p) => Some(p),
                            None => {
                                record_skip(conn, "local", &format!("attachment:{key}"), None, "添付のパスが Library の外を指しています", Some(&rel))?;
                                return Ok(Change::Deferred);
                            }
                        }
                    };
                    match (row, path) {
                        (None, None) => Ok(Change::Same),
                        (None, Some(p)) => {
                            conn.execute(
                                "INSERT INTO attachments (item_id, kind, md5, page_count, edition, doi_check, date_added, key, mode, path)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'linked', ?9)",
                                params![pid, k, s(&st, "md5"), i(&st, "page_count"), s(&st, "edition"), s(&st, "doi_check"), da, key, p],
                            )?;
                            set_local(conn, kind, key, true)?;
                            Ok(Change::Appeared)
                        }
                        (Some((id, cur)), p) => {
                            conn.prepare_cached(
                                "UPDATE attachments SET item_id = ?1, kind = ?2, md5 = ?3, page_count = ?4, edition = ?5, doi_check = ?6, date_added = ?7
                                 WHERE id = ?8 AND (item_id IS NOT ?1 OR kind IS NOT ?2 OR md5 IS NOT ?3 OR page_count IS NOT ?4 OR edition IS NOT ?5
                                   OR doi_check IS NOT ?6 OR date_added IS NOT ?7)",
                            )?
                            .execute(params![pid, k, s(&st, "md5"), i(&st, "page_count"), s(&st, "edition"), s(&st, "doi_check"), da, id])?;
                            if let Some(p) = p.filter(|p| *p != cur) {
                                conn.execute("UPDATE attachments SET path = ?1, mode = 'linked' WHERE id = ?2", params![p, id])?;
                            }
                            Ok(Change::Same)
                        }
                    }
                }
                "annotation" => {
                    let (Some(au), Some(k), Some(da), Some(dm)) = (s(&st, "author"), s(&st, "kind"), s(&st, "date_added"), s(&st, "date_modified")) else {
                        return Ok(Change::Same);
                    };
                    let rest = (s(&st, "color"), s(&st, "comment"), i(&st, "page"), s(&st, "quote"), s(&st, "prefix"), s(&st, "suffix"), s(&st, "rects"), s(&st, "sort_key"));
                    match row {
                        None => {
                            conn.execute(
                                "INSERT INTO annotations (key, attachment_id, author, kind, color, comment, page, quote, prefix, suffix, rects, sort_key, date_added, date_modified)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                                params![key, pid, au, k, rest.0, rest.1, rest.2, rest.3, rest.4, rest.5, rest.6, rest.7, da, dm],
                            )?;
                            set_local(conn, kind, key, true)?;
                            Ok(Change::Appeared)
                        }
                        Some((id, _)) => {
                            conn.execute(
                                "UPDATE annotations SET attachment_id = ?2, author = ?3, kind = ?4, color = ?5, comment = ?6, page = ?7, quote = ?8, prefix = ?9,
                                   suffix = ?10, rects = ?11, sort_key = ?12, date_added = ?13, date_modified = ?14
                                 WHERE id = ?1 AND (attachment_id IS NOT ?2 OR author IS NOT ?3 OR kind IS NOT ?4 OR color IS NOT ?5 OR comment IS NOT ?6
                                   OR page IS NOT ?7 OR quote IS NOT ?8 OR prefix IS NOT ?9 OR suffix IS NOT ?10 OR rects IS NOT ?11 OR sort_key IS NOT ?12
                                   OR date_added IS NOT ?13 OR date_modified IS NOT ?14)",
                                params![id, pid, au, k, rest.0, rest.1, rest.2, rest.3, rest.4, rest.5, rest.6, rest.7, da, dm],
                            )?;
                            Ok(Change::Same)
                        }
                    }
                }
                _ => {
                    let (Some(au), Some(c), Some(da), Some(dm)) = (s(&st, "author"), s(&st, "content_md"), s(&st, "date_added"), s(&st, "date_modified")) else {
                        return Ok(Change::Same);
                    };
                    match row {
                        None => {
                            conn.execute(
                                "INSERT INTO notes (key, item_id, author, content_md, date_added, date_modified) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                                params![key, pid, au, c, da, dm],
                            )?;
                            set_local(conn, kind, key, true)?;
                            Ok(Change::Appeared)
                        }
                        Some((id, _)) => {
                            conn.execute(
                                "UPDATE notes SET item_id = ?2, author = ?3, content_md = ?4, date_added = ?5, date_modified = ?6
                                 WHERE id = ?1 AND (item_id IS NOT ?2 OR author IS NOT ?3 OR content_md IS NOT ?4 OR date_added IS NOT ?5 OR date_modified IS NOT ?6)",
                                params![id, pid, au, c, da, dm],
                            )?;
                            Ok(Change::Same)
                        }
                    }
                }
            }
        }
        _ => Ok(Change::Same),
    }
}

/// 控えのフォルダの閉路を直す（閉路の中で時計のいちばん古い `parent` を親なしにして、自分の変更として出す）。戻り値 = 直した数
pub fn fix_cycles(conn: &Connection, ctx: &Ctx) -> Result<usize> {
    let mut fixed = 0;
    loop {
        let rows: Vec<(String, String, String, String)> = conn
            .prepare(
                "SELECT f.key, f.value, f.clock, f.device FROM sync_field f JOIN sync_obj o ON o.kind = f.kind AND o.key = f.key
                 WHERE f.kind = 'collection' AND f.field = 'parent' AND o.tomb_clock IS NULL AND f.value <> 'null'",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut parent: HashMap<String, (String, String, String)> = HashMap::new();
        for (k, v, c, d) in rows {
            if let Ok(Value::String(p)) = serde_json::from_str::<Value>(&v) {
                parent.insert(k, (p, c, d));
            }
        }
        // 閉路を 1 つ探す（key の順に辿る = どの Mac でも同じ閉路を先に見つける）
        let mut keys: Vec<&String> = parent.keys().collect();
        keys.sort();
        let mut cycle: Option<Vec<String>> = None;
        let mut done: BTreeSet<String> = BTreeSet::new();
        'outer: for start in keys {
            let mut path: Vec<String> = Vec::new();
            let mut cur = start.clone();
            loop {
                if done.contains(&cur) {
                    break;
                }
                if let Some(pos) = path.iter().position(|x| *x == cur) {
                    cycle = Some(path[pos..].to_vec());
                    break 'outer;
                }
                path.push(cur.clone());
                match parent.get(&cur) {
                    Some((p, _, _)) => cur = p.clone(),
                    None => break,
                }
            }
            done.extend(path);
        }
        let Some(cycle) = cycle else { break };
        let victim = cycle
            .iter()
            .min_by(|a, b| {
                let (_, ca, da) = &parent[*a];
                let (_, cb, db) = &parent[*b];
                (ca, da, *a).cmp(&(cb, db, *b))
            })
            .cloned()
            .unwrap_or_default();
        let (_, prev, _) = parent[&victim].clone();
        let c = clock::max(&tick(conn, ctx.now_ms)?, &clock::succ(&prev)).to_string();
        let creator: Option<String> = conn
            .query_row("SELECT creator FROM sync_obj WHERE kind = 'collection' AND key = ?1", [&victim], |r| r.get(0))
            .optional()?
            .flatten();
        emit(conn, ctx, "collection", &victim, creator.as_deref(), "parent", Value::Null, c, Some(prev))?;
        fixed += 1;
    }
    Ok(fixed)
}

/// 表に書けなかった物を、もう一度表に出してみる（原因が消えていれば印が外れる）
#[cfg(test)]
pub fn retry_stuck(conn: &Connection, ctx: &Ctx) -> Result<usize> {
    let keys: Vec<Obj> = conn
        .prepare("SELECT kind, key FROM sync_obj WHERE stuck = 1")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    settle(conn, ctx, keys)
}

/// 書けなかった物のうち、渡した物だけを試し直す（印の外れた物は飛ばす）
pub fn retry_stuck_among(conn: &Connection, ctx: &Ctx, objs: &[Obj]) -> Result<usize> {
    let mut q = conn.prepare_cached("SELECT stuck FROM sync_obj WHERE kind = ?1 AND key = ?2")?;
    let mut keep = Vec::new();
    for (k, key) in objs {
        if q.query_row([k, key], |r| r.get::<_, i64>(0)).optional()? == Some(1) {
            keep.push((k.clone(), key.clone()));
        }
    }
    settle(conn, ctx, keep)
}

/// 全部の collection を表へ書き直す（閉路の直しや親の出入りの後に、表の親を控えに揃える）
pub fn settle_collections(conn: &Connection, ctx: &Ctx) -> Result<usize> {
    let keys: Vec<Obj> = conn
        .prepare("SELECT kind, key FROM sync_obj WHERE kind = 'collection' AND tomb_clock IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    settle(conn, ctx, keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 置き場の Library/ が一時的に見えない回は、添付の差を出さず（パスを空として出さない）outbox に残す
    #[test]
    fn attachment_diff_waits_while_library_is_missing() {
        let db = crate::Db::open_in_memory().unwrap();
        let c = &db.conn;
        c.execute_batch(
            "UPDATE sync_gate SET enabled = 1;
             INSERT INTO items (key, csl) VALUES ('ITEM2345', '{}');
             INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATTA2345', 1, 'linked', '/somewhere/Library/All Papers/x.pdf');",
        )
        .unwrap();
        let me = "a".repeat(32);
        let ctx = Ctx::new(std::path::PathBuf::from("/nonexistent-openref-test/Library"), me, 1_000_000);
        diff_outbox(c, &ctx, usize::MAX).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM sync_obj WHERE kind = 'attachment'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "見えない間に添付の差を出した");
        let left: i64 = c.query_row("SELECT COUNT(*) FROM sync_outbox WHERE kind = 'attachment'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1, "添付の outbox を消した");
        let items: i64 = c.query_row("SELECT COUNT(*) FROM sync_obj WHERE kind = 'item'", [], |r| r.get(0)).unwrap();
        assert_eq!(items, 1);
    }

    /// 見えない間に飛ばした添付は進んだ数に数えない（分けて差を出す loop が進まない周で抜ける）
    #[test]
    fn skipped_attachments_do_not_count_as_progress() {
        let db = crate::Db::open_in_memory().unwrap();
        let c = &db.conn;
        c.execute_batch("UPDATE sync_gate SET enabled = 1; INSERT INTO items (key, csl) VALUES ('ITEM2345', '{}');").unwrap();
        for i in 0..601 {
            c.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES (?1, 1, 'linked', '/x.pdf')", [format!("A{i:07}")]).unwrap();
        }
        c.execute("DELETE FROM sync_outbox WHERE kind = 'item'", []).unwrap();
        let ctx = Ctx::new(std::path::PathBuf::from("/nonexistent-openref-test/Library"), "a".repeat(32), 1_000_000);
        let (n1, _) = diff_outbox(c, &ctx, 500).unwrap();
        let (n2, _) = diff_outbox(c, &ctx, 500).unwrap();
        assert_eq!((n1, n2), (0, 0), "飛ばした添付を進んだ数に数えた");
        let left: i64 = c.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 601);
    }

    fn outs(c: &Connection) -> Vec<String> {
        c.prepare("SELECT body FROM sync_out").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
    }

    /// 置き場の Library/ が見えない回の試し直しは書けた扱いにしない（書けなかった印と時点の表の値を保つ）=
    /// 戻った回に手元の編集だけが出て、相手の path を表の古い値で巻き戻さない
    #[test]
    fn stuck_snapshot_is_kept_while_library_is_invisible() {
        let base = std::env::temp_dir().join(format!("openref-dbsync-libgone-{}-{}", std::process::id(), fastrand::u64(..)));
        let lib = base.join("Library");
        std::fs::create_dir_all(lib.join("All Papers")).unwrap();
        let lib = std::fs::canonicalize(&lib).unwrap();
        std::fs::write(lib.join("All Papers/p.pdf"), b"%PDF").unwrap();
        std::fs::write(lib.join("All Papers/q.pdf"), b"%PDF").unwrap();
        let db = crate::Db::open_in_memory().unwrap();
        let c = &db.conn;
        c.execute_batch("UPDATE sync_gate SET enabled = 1; INSERT INTO items (key, csl) VALUES ('ITEM2345', '{}');").unwrap();
        c.execute(
            "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES ('ATTA2345', 1, 'pdf', 'linked', ?1, 'abc')",
            [lib.join("All Papers/p.pdf").to_string_lossy()],
        )
        .unwrap();
        let me = "a".repeat(32);
        let now = 2_000_000_000_000i64;
        let ok = Ctx::new(lib.clone(), me.clone(), now);
        let gone = Ctx::new(base.join("nope/Library"), me.clone(), now);
        diff_outbox(c, &ok, usize::MAX).unwrap();
        c.execute("DELETE FROM sync_out", []).unwrap();
        let st = load_obj(c, "attachment", "ATTA2345").unwrap();
        c.execute_batch("CREATE TRIGGER block_edition BEFORE UPDATE ON attachments WHEN NEW.edition = 'blocked' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
        // 相手: edition と path を書き換える（この Mac の表には書けない）
        c.execute("UPDATE sync_gate SET applying = 1", []).unwrap();
        let pc = clock::encode(clock::from_ms(now - 1000));
        let mut m = Merger::new(c, &ok);
        for (f, v) in [("edition", Value::from("blocked")), ("path", Value::from("All Papers/q.pdf"))] {
            m.merge_line(Line { t: "attachment".into(), k: "ATTA2345".into(), o: st.creator.clone(), f: f.into(), v, c: pc.clone(), p: None, d: "f".repeat(32) }).unwrap();
        }
        settle(c, &ok, vec![("attachment".to_string(), "ATTA2345".to_string())]).unwrap();
        c.execute("UPDATE sync_gate SET applying = 0", []).unwrap();
        assert!(load_obj(c, "attachment", "ATTA2345").unwrap().stuck);
        // 手元の編集
        c.execute("UPDATE attachments SET page_count = 7 WHERE key = 'ATTA2345'", []).unwrap();
        // Library/ が見えない回: 添付の差は出さず、試し直しは書けた扱いにしない
        diff_outbox(c, &gone, usize::MAX).unwrap();
        retry_stuck(c, &gone).unwrap();
        assert!(load_obj(c, "attachment", "ATTA2345").unwrap().stuck, "見えない回の試し直しで印を外した");
        // 戻った回
        diff_outbox(c, &ok, usize::MAX).unwrap();
        let o = outs(c);
        assert!(o.iter().any(|b| b.contains("\"page_count\"")), "Library/ が見えない間の手元の編集を捨てた");
        let pf: String = c.query_row("SELECT value FROM sync_field WHERE key = 'ATTA2345' AND field = 'path'", [], |r| r.get(0)).unwrap();
        assert_eq!(pf, "\"All Papers/q.pdf\"", "相手の path を表の古い値で巻き戻した");
        let _ = std::fs::remove_dir_all(&base);
    }

    struct Fix {
        base: std::path::PathBuf,
        db: crate::Db,
        ok: Ctx,
        gone: Ctx,
        now: i64,
    }

    /// 品目 1・添付 1（Library/ の中）・注釈 1 を、差を出した後の姿で用意する
    fn fixture(tag: &str) -> Fix {
        let base = std::env::temp_dir().join(format!("openref-dbsync-{tag}-{}-{}", std::process::id(), fastrand::u64(..)));
        let lib = base.join("Library");
        std::fs::create_dir_all(lib.join("All Papers")).unwrap();
        let lib = std::fs::canonicalize(&lib).unwrap();
        std::fs::write(lib.join("All Papers/p.pdf"), b"%PDF").unwrap();
        let db = crate::Db::open_in_memory().unwrap();
        let c = &db.conn;
        c.execute_batch("UPDATE sync_gate SET enabled = 1; INSERT INTO items (key, csl) VALUES ('ITEM2345', '{}');").unwrap();
        c.execute(
            "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES ('ATTA2345', 1, 'pdf', 'linked', ?1, 'abc')",
            [lib.join("All Papers/p.pdf").to_string_lossy()],
        )
        .unwrap();
        c.execute("INSERT INTO annotations (key, attachment_id, author, kind, comment, color) VALUES ('ANNO2345', 1, 'me', 'highlight', 'old', 'red')", []).unwrap();
        let now = 2_000_000_000_000i64;
        let ok = Ctx::new(lib, "a".repeat(32), now);
        let gone = Ctx::new(base.join("nope/Library"), "a".repeat(32), now);
        diff_outbox(c, &ok, usize::MAX).unwrap();
        c.execute("DELETE FROM sync_out", []).unwrap();
        Fix { base, db, ok, gone, now }
    }

    /// 相手の 1 行を混ぜて表へ書く
    fn receive(f: &Fix, ctx: &Ctx, kind: &str, key: &str, field: &str, v: Value) {
        let c = &f.db.conn;
        let st = load_obj(c, kind, key).unwrap();
        c.execute("UPDATE sync_gate SET applying = 1", []).unwrap();
        let mut m = Merger::new(c, ctx);
        let pc = clock::encode(clock::from_ms(f.now - 1000));
        m.merge_line(Line { t: kind.into(), k: key.into(), o: st.creator.clone(), f: field.into(), v, c: pc, p: None, d: "f".repeat(32) }).unwrap();
        settle(c, ctx, vec![(kind.to_string(), key.to_string())]).unwrap();
        c.execute("UPDATE sync_gate SET applying = 0", []).unwrap();
    }

    fn field(c: &Connection, key: &str, f: &str) -> String {
        c.query_row("SELECT value FROM sync_field WHERE key = ?1 AND field = ?2", [key, f], |r| r.get(0)).unwrap()
    }

    /// Library/ が見えない回に相手の注釈の編集を受け、戻った後に手元で同じ注釈の別の項目を変えても、相手の値を巻き戻さない
    #[test]
    fn annotation_received_while_library_is_invisible_is_not_rolled_back() {
        let f = fixture("annot");
        let c = &f.db.conn;
        receive(&f, &f.gone, "annotation", "ANNO2345", "comment", Value::from("remote"));
        let table: Option<String> = c.query_row("SELECT comment FROM annotations WHERE key = 'ANNO2345'", [], |r| r.get(0)).unwrap();
        let st = load_obj(c, "annotation", "ANNO2345").unwrap();
        assert!(table.as_deref() == Some("remote") || st.stuck, "表が控えと食い違ったまま印が無い");
        c.execute("UPDATE annotations SET color = 'blue' WHERE key = 'ANNO2345'", []).unwrap();
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        assert_eq!(field(c, "ANNO2345", "comment"), "\"remote\"", "相手の comment を表の古い値で巻き戻した");
        assert_eq!(field(c, "ANNO2345", "color"), "\"blue\"", "手元の color を出さなかった");
        let _ = std::fs::remove_dir_all(&f.base);
    }

    /// Library/ が見えない回に相手の添付の編集を受けた物も同じ（表に書かない間は印と表の姿を持つ）
    #[test]
    fn attachment_received_while_library_is_invisible_is_not_rolled_back() {
        let f = fixture("attach");
        let c = &f.db.conn;
        receive(&f, &f.gone, "attachment", "ATTA2345", "md5", Value::from("remote"));
        receive(&f, &f.gone, "attachment", "ATTA2345", "path", Value::from("All Papers/q.pdf"));
        assert!(load_obj(c, "attachment", "ATTA2345").unwrap().stuck, "表に書かなかった添付に印が無い");
        // 見えない間の手元の編集（パス以外は出る）
        c.execute("UPDATE attachments SET page_count = 3 WHERE key = 'ATTA2345'", []).unwrap();
        diff_outbox(c, &f.gone, usize::MAX).unwrap();
        retry_stuck(c, &f.gone).unwrap();
        assert_eq!(field(c, "ATTA2345", "md5"), "\"remote\"", "見えない回に相手の md5 を巻き戻した");
        // 戻った回: 手元の別の編集の後
        c.execute("UPDATE attachments SET edition = 'x' WHERE key = 'ATTA2345'", []).unwrap();
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        assert_eq!(field(c, "ATTA2345", "md5"), "\"remote\"", "相手の md5 を表の古い値で巻き戻した");
        assert_eq!(field(c, "ATTA2345", "page_count"), "3");
        assert_eq!(field(c, "ATTA2345", "edition"), "\"x\"");
        assert_eq!(field(c, "ATTA2345", "path"), "\"All Papers/q.pdf\"", "相手のパスを表の古い値で巻き戻した");
        assert!(!outs(c).iter().any(|b| b.contains("\"path\"")), "手元で変えていないパスを出した");
        retry_stuck(c, &f.ok).unwrap();
        let (md5, path): (String, String) = c.query_row("SELECT md5, path FROM attachments WHERE key = 'ATTA2345'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(md5, "remote");
        assert!(path.ends_with("All Papers/q.pdf"), "{path}");
        assert!(!load_obj(c, "attachment", "ATTA2345").unwrap().stuck, "戻った回の試し直しで印が外れない");
        let _ = std::fs::remove_dir_all(&f.base);
    }

    /// 相手の添付のパスが手元の Library/ の外を指す（書かない）とき、手元の別の編集で相手の値を巻き戻さない
    #[test]
    fn attachment_with_outside_path_is_not_rolled_back() {
        let f = fixture("outside");
        let c = &f.db.conn;
        let lib = f.ok.lib.clone();
        std::os::unix::fs::symlink(&f.base, lib.join("out")).unwrap();
        receive(&f, &f.ok, "attachment", "ATTA2345", "path", Value::from("out/x.pdf"));
        assert!(load_obj(c, "attachment", "ATTA2345").unwrap().stuck, "外を指すパスで書かなかった添付に印が無い");
        c.execute("UPDATE attachments SET md5 = 'local' WHERE key = 'ATTA2345'", []).unwrap();
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        assert_eq!(field(c, "ATTA2345", "path"), "\"out/x.pdf\"", "相手のパスを表の古い値で巻き戻した");
        assert_eq!(field(c, "ATTA2345", "md5"), "\"local\"");
        let _ = std::fs::remove_dir_all(&f.base);
    }

    /// Library/ が見えない回に手元で添付のパスを変え、同じ回に相手の別の項目の変更を受けても、見える回に手元のパスの変更を出す
    #[test]
    fn local_path_change_while_library_is_invisible_survives_remote_edit() {
        let f = fixture("pathedit");
        let c = &f.db.conn;
        std::fs::write(f.ok.lib.join("All Papers/r.pdf"), b"%PDF").unwrap();
        c.execute("UPDATE attachments SET path = ?1 WHERE key = 'ATTA2345'", [f.ok.lib.join("All Papers/r.pdf").to_string_lossy()]).unwrap();
        let mut gone = Ctx::new(f.ok.lib.clone(), "a".repeat(32), f.now);
        gone.hidden = true;
        diff_outbox(c, &gone, usize::MAX).unwrap();
        receive(&f, &gone, "attachment", "ATTA2345", "md5", Value::from("remote"));
        assert_eq!(field(c, "ATTA2345", "path"), "\"All Papers/p.pdf\"", "見えない回にパスを出した");
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        assert_eq!(field(c, "ATTA2345", "path"), "\"All Papers/r.pdf\"", "見えない間の手元のパスの変更を捨てた");
        assert_eq!(field(c, "ATTA2345", "md5"), "\"remote\"");
        retry_stuck(c, &f.ok).unwrap();
        assert!(!load_obj(c, "attachment", "ATTA2345").unwrap().stuck);
        let _ = std::fs::remove_dir_all(&f.base);
    }

    /// 印のある物に墓標が届いた後は、手元の編集を出さない（墓標が勝つ = 控えに項目を作らない）
    #[test]
    fn marked_object_with_tombstone_emits_no_local_edit() {
        let f = fixture("tombmark");
        let c = &f.db.conn;
        receive(&f, &f.gone, "attachment", "ATTA2345", "md5", Value::from("remote"));
        receive(&f, &f.gone, "attachment", "ATTA2345", "$del", Value::Null);
        assert!(load_obj(c, "attachment", "ATTA2345").unwrap().tomb.is_some());
        c.execute("DELETE FROM sync_out", []).unwrap();
        c.execute("UPDATE attachments SET page_count = 9 WHERE key = 'ATTA2345'", []).unwrap();
        diff_outbox(c, &f.gone, usize::MAX).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM sync_field WHERE key = 'ATTA2345'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "墓標の物の控えに手元の編集を書いた");
        assert!(outs(c).is_empty(), "墓標の物の手元の編集を出した");
        let _ = std::fs::remove_dir_all(&f.base);
    }

    /// 印のある物の手元の編集を出したら、印の表の姿もその場で今の姿にする（次の差で同じ編集を新しい時計で出し直さない
    /// = その間に相手が同じ項目を変えていたら、出し直しが相手の値を巻き戻す）
    #[test]
    fn marked_snapshot_follows_each_local_diff() {
        let f = fixture("snapfollow");
        let c = &f.db.conn;
        c.execute_batch("CREATE TRIGGER block_cmt BEFORE UPDATE ON annotations WHEN NEW.comment = 'blocked' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
        receive(&f, &f.ok, "annotation", "ANNO2345", "comment", Value::from("blocked"));
        assert!(load_obj(c, "annotation", "ANNO2345").unwrap().stuck, "前提: 表に書けない物の印");
        c.execute("DELETE FROM sync_out", []).unwrap();
        c.execute("UPDATE annotations SET color = 'blue' WHERE key = 'ANNO2345'", []).unwrap();
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        c.execute("UPDATE annotations SET page = 3 WHERE key = 'ANNO2345'", []).unwrap();
        diff_outbox(c, &f.ok, usize::MAX).unwrap();
        let colors = outs(c).iter().filter(|b| b.contains("\"f\":\"color\"")).count();
        assert_eq!(colors, 1, "印のある物の手元の編集を出し直した");
        assert_eq!(outs(c).iter().filter(|b| b.contains("\"f\":\"page\"")).count(), 1);
        let _ = std::fs::remove_dir_all(&f.base);
    }
}
