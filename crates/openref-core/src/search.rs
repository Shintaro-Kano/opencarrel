use crate::{annotate::NoteRow, model::ItemRow, CoreError, Db, Result};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub fn list(db: &Db, limit: usize) -> Result<Vec<ItemRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT id, key, csl, starred, date_added FROM items
         WHERE deleted_at IS NULL ORDER BY date_added DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], row_to_item)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// FTS5 の問い合わせ語。ユーザー入力はトークンごとに引用符で包む（FTS 構文エラー防止・AND 意味論）。
/// CJK を含むトークンは index 側と同じ per-char 分かち書きに変換して phrase 化する
/// （cjk 列にヒット。"胆道" → "\"胆 道\"" が「胆 道 疾 患…」に部分一致）。
fn fts_query(q: &str) -> String {
    q.split_whitespace()
        .map(|t| {
            let t = t.replace('"', "");
            format!("\"{}\"", crate::model::cjk_spaced(&t))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// FTS5 検索。入力はトークンごとに引用符で包み（AND 意味論）、CJK を含むトークンは per-char の phrase にする（`fts_query`）
pub fn search(db: &Db, query: &str, limit: usize) -> Result<Vec<ItemRow>> {
    let fts_q = fts_query(query);
    if fts_q.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = db.conn.prepare(
        "SELECT i.id, i.key, i.csl, i.starred, i.date_added
         FROM items_fts JOIN items i ON i.id = items_fts.rowid
         WHERE items_fts MATCH ?1 AND i.deleted_at IS NULL
         ORDER BY items_fts.rank LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![fts_q, limit as i64], row_to_item)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// PMID → DOI の順で既存 item（ゴミ箱を除く）を探す（connectd の `/capture/save` の dedup 用）。照合は add_item の重複判定と同じ
/// （`ingest::find_duplicate` = DOI は接頭辞・大小・空白を、PMID は先頭の 0 を揃えて比べる）
pub fn find_by_ids(db: &Db, pmid: Option<&str>, doi: Option<&str>) -> Result<Option<(i64, String)>> {
    let mut ids = serde_json::Map::new();
    for (field, value) in [("PMID", pmid), ("DOI", doi)] {
        if let Some(v) = value {
            ids.insert(field.into(), v.into());
        }
    }
    let Some((key, _)) = crate::ingest::find_duplicate(&db.conn, &serde_json::Value::Object(ids))? else {
        return Ok(None);
    };
    let id = db.conn.query_row("SELECT id FROM items WHERE key = ?1", [&key], |r| r.get(0))?;
    Ok(Some((id, key)))
}

pub fn get_by_key(db: &Db, key: &str) -> Result<Option<ItemRow>> {
    Ok(db
        .conn
        .query_row(
            "SELECT id, key, csl, starred, date_added FROM items
             WHERE key = ?1 AND deleted_at IS NULL",
            [key],
            row_to_item,
        )
        .optional()?)
}

/// 複数 key をまとめて引く（`get_by_key` と同じ列・ゴミ箱を除く）→ key ごとの map。無い key は map に入らない。
/// 1 件ずつ引くと件数ぶん問い合わせるので、500 件ずつ IN で引く（プレースホルダの上限を避ける）。空なら問い合わせない
pub fn get_by_keys(db: &Db, keys: &[impl AsRef<str>]) -> Result<std::collections::HashMap<String, ItemRow>> {
    let mut out = std::collections::HashMap::new();
    for chunk in keys.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut stmt = db.conn.prepare(&format!(
            "SELECT id, key, csl, starred, date_added FROM items
             WHERE key IN ({marks}) AND deleted_at IS NULL"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter().map(|k| k.as_ref())), row_to_item)?;
        for r in rows {
            let it = r?;
            out.insert(it.key.clone(), it);
        }
    }
    Ok(out)
}

pub fn retraction_of(db: &Db, item_id: i64) -> Result<Option<String>> {
    Ok(db
        .conn
        .query_row(
            "SELECT COALESCE(detail, status) FROM retraction_flags WHERE item_id = ?1",
            [item_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

/// UI 一覧用フィルタ。search と他条件は併用可。GUI（Tauri）は JSON（camelCase）をそのまま渡す（無い項目は既定値）
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListFilter {
    pub search: Option<String>,
    pub collection_id: Option<i64>,
    /// ラベル id で絞る（GUI のラベルビュー。名前だと改名した瞬間に一覧が空になるため id で引く。MCP / CLI は名前から
    /// `tags::tag_by_name` で id に引いてから渡す = 綴り違いは呼び出し側でエラーにでき、「0 件」と見分けられる）
    pub tag_id: Option<i64>,
    pub starred_only: bool,
    pub trashed: bool,
    pub limit: usize,
    /// 著者チップ（Paperpile の author filter）: creators_index の family（または literal）完全一致・大小無視。
    /// 著者の位置は問わない（筆頭でなくても hit。Paperpile と同じ）
    pub author_family: Option<String>,
    /// 著者チップの given 頭文字（同姓の別人を外す。None なら姓だけで絞る）
    pub author_initial: Option<String>,
    /// 誌名チップ: 行に表示している誌名（full / short どちらでも可）。`model::journal_norm` で正規化し、
    /// journal_keys を推移的に辿って同一誌の全 item を返す（表記ゆれ・print/electronic ISSN・short の有無を吸収）
    pub journal: Option<String>,
    /// true = PDF 本文（fulltext_fts）を検索対象にしない（Word アドインの引用検索用: 著者名で「その著者を引用している
    /// だけの論文」が混ざると誤引用のもとになる）。GUI / CLI は false = 本文も検索。MCP は metadata_only 引数で選べる
    pub metadata_only: bool,
    /// 並び（`added` / `published` / `journal`）。検索中もこの並びで返す（一致度の順にしない）。None・空白だけ = 呼び出し側の
    /// 既定の順（検索なし = 追加日の新しい順・検索あり = 一致度の順）= GUI だけが常に渡し、Word の引用検索・CLI は渡さない
    pub sort: Option<String>,
    /// true = 降順（`sort` が無ければ見ない）
    pub desc: bool,
    /// 出版年（issued の date-parts の年）で絞る。検索の有無に依らず効く。出版年の無い item は出ない
    pub year: Option<i64>,
}

/// 行・詳細に付くラベルの参照（id は GUI が detach_tag・ラベルビューに使う。名前だけで足りる MCP は名前を取り出す）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TagRef {
    pub id: i64,
    pub name: String,
    pub color: Option<String>,
}

/// 詳細に付くフォルダの参照
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollectionRef {
    pub id: i64,
    pub name: String,
}

pub struct ListedItem {
    pub item: ItemRow,
    pub has_pdf: bool,
    pub retracted: bool,
    /// メモ（notes）が 1 件以上ある（一覧のインジケータ用）
    pub has_note: bool,
    /// 検索語が添付 PDF の本文に一致したときの抜粋（一致箇所は fulltext::HL_START / HL_END で囲む）。
    /// メタデータ（title 等）にも一致していれば併せて返す。search 無し・本文不一致は None
    pub fulltext_snippet: Option<String>,
    /// 付いているラベル（行のバッジ用・名前順）
    pub tags: Vec<TagRef>,
}

/// 詳細から一覧の 1 行を作る（登録直後の行を返すとき。本文の抜粋は無し）
impl From<ItemDetail> for ListedItem {
    fn from(d: ItemDetail) -> Self {
        ListedItem {
            has_pdf: !d.attachments.is_empty(),
            retracted: d.retraction.is_some(),
            has_note: !d.notes.is_empty(),
            fulltext_snippet: None,
            tags: d.tags,
            item: d.item,
        }
    }
}

/// GUI の一覧の行（表示に要る項目だけ・CSL は持たない）。MCP の list_items の要約（commands.rs の item_summary = 誌名 journal・
/// ラベルは名前だけ・抜粋の印は [ ]）とは形が違う別物で、そちらはエージェント向けの応答形式（契約）なので変えない
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemSummary {
    pub key: String,
    pub title: String,
    pub first_author: String,
    /// 筆頭著者の given（著者チップ用。無ければ None）
    pub first_author_given: Option<String>,
    pub year: Option<i64>,
    /// 誌名（short があれば short）
    pub container: String,
    pub starred: bool,
    pub has_pdf: bool,
    pub retracted: bool,
    pub has_note: bool,
    /// 検索語が PDF 本文に一致したときの抜粋（一致箇所は fulltext::HL_START / HL_END で囲む。UI が <mark> に変える）
    pub fulltext_snippet: Option<String>,
    pub date_added: String,
    /// 付いているラベル（行のバッジ・名前順）
    pub tags: Vec<TagRef>,
}

impl ListedItem {
    /// GUI の一覧の行へ整形する
    pub fn summary(&self) -> ItemSummary {
        let c = &self.item.csl;
        ItemSummary {
            key: self.item.key.clone(),
            title: crate::model::s(c, "title").unwrap_or("(no title)").to_string(),
            first_author: crate::model::first_author_family(c),
            first_author_given: crate::model::first_author_given(c),
            year: crate::model::year(c),
            container: crate::model::s(c, "container-title-short")
                .or_else(|| crate::model::s(c, "container-title"))
                .unwrap_or("")
                .to_string(),
            starred: self.item.starred,
            has_pdf: self.has_pdf,
            retracted: self.retracted,
            has_note: self.has_note,
            fulltext_snippet: self.fulltext_snippet.clone(),
            date_added: self.item.date_added.clone(),
            tags: self.tags.clone(),
        }
    }
}

/// 出版日の年 / 月 / 日。文字列の date-parts も数に読み、読めない物（空文字・0）は無い物と同じ（NULL）
const ISSUED_YEAR: &str = r#"NULLIF(CAST(json_extract(i.csl, '$.issued."date-parts"[0][0]') AS INTEGER), 0)"#;
const ISSUED_MONTH: &str = r#"NULLIF(CAST(json_extract(i.csl, '$.issued."date-parts"[0][1]') AS INTEGER), 0)"#;
const ISSUED_DAY: &str = r#"NULLIF(CAST(json_extract(i.csl, '$.issued."date-parts"[0][2]') AS INTEGER), 0)"#;
/// 一覧に出している誌名（`ListedItem::summary` の container と同じ規則: 文字列の short があればそれ・無ければ container-title）。
/// 前後の空白（半角・タブ・改行・NBSP・全角）は落とす = 空白だけは無い物（NULL）。SQLite の trim は既定で U+0020 しか落とさない
const JOURNAL: &str = r#"NULLIF(trim(COALESCE(
    CASE json_type(i.csl, '$."container-title-short"') WHEN 'text' THEN json_extract(i.csl, '$."container-title-short"') END,
    CASE json_type(i.csl, '$."container-title"') WHEN 'text' THEN json_extract(i.csl, '$."container-title"') END),
    char(32, 9, 10, 13, 160, 12288)), '')"#;

/// `ListFilter.sort` の ORDER BY の中身（SQL 側で並べる = LIMIT の切り出しが並びに従う）。sort が無ければ None = 呼び出し側の既定の順。
/// 無い物（出版日の年・月・日 / 誌名）は昇降どちらでも末尾。誌名の中は昇降に依らず新しい順（同じ誌の新しい論文を先に見たい）
fn sort_order(f: &ListFilter) -> Result<Option<String>> {
    let dir = if f.desc { "DESC" } else { "ASC" };
    let Some(sort) = f.sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    Ok(Some(match sort {
        "added" => format!("i.date_added {dir}, i.id {dir}"),
        "published" => format!(
            "({ISSUED_YEAR}) IS NULL, {ISSUED_YEAR} {dir}, ({ISSUED_MONTH}) IS NULL, {ISSUED_MONTH} {dir},
             ({ISSUED_DAY}) IS NULL, {ISSUED_DAY} {dir}, i.date_added {dir}, i.id {dir}"
        ),
        "journal" => format!(
            "({JOURNAL}) IS NULL, {JOURNAL} COLLATE NOCASE {dir}, {ISSUED_YEAR} DESC, i.date_added DESC, i.id DESC"
        ),
        other => return Err(CoreError::BadInput(format!("並び（sort）は added / published / journal のどれかです: {other}"))),
    }))
}

/// フィルタ付き一覧。search あり → items_fts の hit ∪ fulltext_fts の hit（添付 → item）、
/// メタデータ hit を先（items_fts.rank 順）・本文のみ hit を後（fulltext_fts.rank 順）に並べる。
/// なし → date_added 降順。`sort` があれば検索の有無に依らずその並び。チップ（著者/誌名）・ビュー（フォルダ/ラベル/★/ゴミ箱）とは常に AND
pub fn list_items(db: &Db, f: &ListFilter) -> Result<Vec<ListedItem>> {
    let limit = if f.limit == 0 { 200 } else { f.limit } as i64;
    let order = sort_order(f)?;
    let base_cols = "i.id, i.key, i.csl, i.starred, i.date_added,
        EXISTS(SELECT 1 FROM attachments a WHERE a.item_id = i.id) AS has_pdf,
        EXISTS(SELECT 1 FROM retraction_flags r WHERE r.item_id = i.id) AS retracted,
        EXISTS(SELECT 1 FROM notes n WHERE n.item_id = i.id) AS has_note";
    let common = format!("AND (?2 IS NULL OR i.id IN (SELECT item_id FROM collection_items WHERE collection_id = ?2))
        AND (?3 = 0 OR i.starred = 1)
        AND (?6 IS NULL OR i.id IN (SELECT item_id FROM item_tags WHERE tag_id = ?6))
        AND (?7 IS NULL OR i.id IN (SELECT ci.item_id FROM creators_index ci
             WHERE (ci.family = ?7 COLLATE NOCASE OR ci.literal = ?7 COLLATE NOCASE)
               AND (?8 IS NULL OR upper(substr(ci.given, 1, 1)) = upper(?8))))
        AND (?9 IS NULL OR i.id IN (
             WITH RECURSIVE jc(k) AS (
               SELECT 't:' || ?9
               UNION
               SELECT k2.key FROM jc JOIN journal_keys k1 ON k1.key = jc.k JOIN journal_keys k2 ON k2.item_id = k1.item_id
             )
             SELECT jk.item_id FROM journal_keys jk WHERE jk.key IN (SELECT k FROM jc)))
        AND (?11 IS NULL OR {ISSUED_YEAR} = ?11)");
    let (sql, fts_q) = match &f.search {
        Some(q) if !q.trim().is_empty() => {
            let fts_q = fts_query(q);
            let order = order.as_deref().unwrap_or("(meta.id IS NULL), COALESCE(meta.rank, ft.rank), i.id");
            // meta = items_fts の hit、ft = fulltext_fts の hit を添付 → item に畳む（item ごとに rank 最良の 1 添付 = att）。
            // 抜粋（snippet）は全文の走査で高価なので、ここでは作らず LIMIT 後の結果行だけ後段で引く（?10 = 本文検索 off）
            (
                format!(
                    "WITH meta AS (SELECT items_fts.rowid AS id, items_fts.rank AS rank FROM items_fts WHERE items_fts MATCH ?1),
                          ft AS (SELECT id, rank, att FROM (
                                   SELECT id, rank, att, row_number() OVER (PARTITION BY id ORDER BY rank, att) AS rn FROM (
                                     SELECT a.item_id AS id, fulltext_fts.rank AS rank, fulltext_fts.rowid AS att
                                     FROM fulltext_fts JOIN attachments a ON a.id = fulltext_fts.rowid
                                     WHERE fulltext_fts MATCH ?1 AND ?10 = 0))
                                 WHERE rn = 1)
                     SELECT {base_cols}, ft.att AS att
                     FROM items i LEFT JOIN meta ON meta.id = i.id LEFT JOIN ft ON ft.id = i.id
                     WHERE (meta.id IS NOT NULL OR ft.id IS NOT NULL)
                       AND ((?4 = 1) = (i.deleted_at IS NOT NULL)) {common}
                     ORDER BY {order} LIMIT ?5"
                ),
                Some(fts_q),
            )
        }
        _ => {
            let order = order.as_deref().unwrap_or("i.date_added DESC, i.id DESC");
            (
                format!(
                    "SELECT {base_cols}, NULL AS att FROM items i
                     WHERE ?1 IS NULL AND ?10 = ?10 AND ((?4 = 1) = (i.deleted_at IS NOT NULL)) {common}
                     ORDER BY {order} LIMIT ?5"
                ),
                None,
            )
        }
    };
    // 誌名チップはラベルを正規化キーに落としてから引く（空になれば未指定扱い）
    let journal_key = f
        .journal
        .as_deref()
        .map(crate::model::journal_norm)
        .filter(|k| !k.is_empty());
    let mut stmt = db.conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params![
            fts_q,
            f.collection_id,
            f.starred_only as i64,
            f.trashed as i64,
            limit,
            f.tag_id,
            // 空白だけは未指定扱い（GUI のチップ・MCP / CLI の引数もここで一本に判定する）
            f.author_family.as_deref().filter(|s| !s.trim().is_empty()),
            f.author_initial.as_deref().filter(|s| !s.trim().is_empty()),
            journal_key,
            f.metadata_only as i64,
            f.year
        ],
        |row| {
            let item = row_to_item(row)?;
            Ok((
                ListedItem {
                    item,
                    has_pdf: row.get::<_, i64>(5)? != 0,
                    retracted: row.get::<_, i64>(6)? != 0,
                    has_note: row.get::<_, i64>(7)? != 0,
                    fulltext_snippet: None,
                    tags: Vec::new(),
                },
                row.get::<_, Option<i64>>(8)?,
            ))
        },
    )?;
    let mut out: Vec<(ListedItem, Option<i64>)> = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    // 本文 hit の行だけ抜粋を引く: snippet(列 -1 = text / cjk のうち一致した方。マーカーは私用領域 U+E000/U+E001、最大 48 トークン)
    if let Some(q) = &fts_q {
        let mut snip_stmt = db.conn.prepare(
            "SELECT snippet(fulltext_fts, -1, char(57344), char(57345), '…', 48)
             FROM fulltext_fts WHERE fulltext_fts MATCH ?1 AND rowid = ?2",
        )?;
        for (li, att) in out.iter_mut() {
            if let Some(att) = *att {
                let raw: Option<String> = snip_stmt
                    .query_row(rusqlite::params![q, att], |r| r.get(0))
                    .optional()?;
                li.fulltext_snippet = raw.map(|s| crate::fulltext::tidy_snippet(&s, 24, 120));
            }
        }
    }
    // 行のラベル（バッジ）: 結果行の item だけを 1 本の問い合わせで引いて配る。
    // id は JSON 配列 1 個で渡す（行ごとに ? を並べると SQLite の変数上限 32,766 を超え得る）
    if !out.is_empty() {
        let ids: Vec<i64> = out.iter().map(|(li, _)| li.item.id).collect();
        let ids_json = serde_json::to_string(&ids)?;
        let mut tag_stmt = db.conn.prepare(
            "SELECT it.item_id, t.id, t.name, t.color FROM item_tags it JOIN tags t ON t.id = it.tag_id
             WHERE it.item_id IN (SELECT value FROM json_each(?1)) ORDER BY t.name COLLATE NOCASE, t.id",
        )?;
        let mut by_item: std::collections::HashMap<i64, Vec<TagRef>> = std::collections::HashMap::new();
        let rows = tag_stmt.query_map([ids_json], |r| {
            Ok((r.get::<_, i64>(0)?, TagRef { id: r.get(1)?, name: r.get(2)?, color: r.get(3)? }))
        })?;
        for row in rows {
            let (item_id, tag) = row?;
            by_item.entry(item_id).or_default().push(tag);
        }
        for (li, _) in out.iter_mut() {
            if let Some(t) = by_item.remove(&li.item.id) {
                li.tags = t;
            }
        }
    }
    Ok(out.into_iter().map(|(li, _)| li).collect())
}

/// 引用の検索語の仕分け（Note の文献の引用 = app/src/lib/wiki/cite.svelte.ts の citeQuery と同じ規則。表の試験で揃える）。
/// id = 全体が識別子の形（http(s) の URL・doi:…・10.NNNN/…・pmid:数字・素の数字 5〜9 桁）ならその文字列。
/// それ以外は語: 最初の 4 桁の年（1800〜2099）を外して year に・残りを空白 1 つで繋いで terms に
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiteQuery {
    pub id: Option<String>,
    pub terms: String,
    pub year: Option<i64>,
}

/// 識別子の形（4 桁の数字は年と読む = PMID の形にしない）。\d は ASCII に限る（Unicode の数字を PMID と読まない）
fn cite_id_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?i)^(?:https?://\S+|doi:\s*\S+|10\.[0-9]{4,9}/\S+|pmid:\s*[0-9]+|[0-9]{5,9})$").unwrap()
    })
}

fn is_year(w: &str) -> bool {
    w.len() == 4 && w.bytes().all(|b| b.is_ascii_digit()) && matches!(&w[..2], "18" | "19" | "20")
}

/// 語の仕分け（規則は [`CiteQuery`]）。空白と大小の扱いは JS と 3 字だけ違う（U+FEFF は JS だけが空白・U+0085 は Rust だけが空白・
/// `(?i)` で `ſ` が `s` に当たるのは Rust だけ）= 揃えない（Word の引用ダイアログは検索欄の値を JS の trim の後で送る・まれ）。表の試験には入れていない
pub fn cite_query(q: &str) -> CiteQuery {
    let s = q.trim();
    if cite_id_re().is_match(s) {
        return CiteQuery { id: Some(s.to_string()), terms: s.to_string(), year: None };
    }
    let mut year = None;
    let mut rest = Vec::new();
    for w in s.split_whitespace() {
        if year.is_none() && is_year(w) {
            year = w.parse().ok();
        } else {
            rest.push(w);
        }
    }
    CiteQuery { id: None, terms: rest.join(" "), year }
}

/// 引用の候補を探す（Word の引用ダイアログ）。ゴミ箱の item は出さない・書誌だけで引く（PDF の本文は見ない）。
/// ① 全体が識別子の形で、DOI / PMID として読めれば蔵書の照合（ネットワークなし）= その 1 件か 0 件。読めなければ語として ②
/// ② 年が無ければ語の検索（空なら新しい順）③ 年があれば「年を外した語 + その年」の結果を先に、limit に満たなければ
/// 「元の語ぜんぶ」の結果を重複を除いて後ろに足す（題名に 2018 を含む別の年の論文を落とさない）
pub fn cite_search(db: &Db, query: &str, limit: usize) -> Result<Vec<ItemRow>> {
    let cq = cite_query(query);
    if let Some(id) = &cq.id {
        if let Ok(parsed) = crate::resolver::parse_input(id) {
            let (pmid, doi) = match &parsed {
                crate::resolver::AddInput::Pmid(p) => (Some(p.as_str()), None),
                crate::resolver::AddInput::Doi(d) => (None, Some(d.as_str())),
            };
            return Ok(match find_by_ids(db, pmid, doi)? {
                Some((_, key)) => get_by_key(db, &key)?.into_iter().collect(),
                None => Vec::new(),
            });
        }
    }
    let terms_of = |t: &str| Some(t.to_string()).filter(|t| !t.trim().is_empty());
    let base = ListFilter { limit, metadata_only: true, ..Default::default() };
    // 識別子の形で読めなかった物（DOI でも PubMed でもない URL 等）は年を外さず全体を語にする（citeQuery と同じ）
    let Some(year) = cq.year else {
        let rows = list_items(db, &ListFilter { search: terms_of(query), ..base })?;
        return Ok(rows.into_iter().map(|li| li.item).collect());
    };
    let mut out: Vec<ItemRow> =
        list_items(db, &ListFilter { search: terms_of(&cq.terms), year: Some(year), ..base.clone() })?.into_iter().map(|li| li.item).collect();
    if out.len() < limit {
        for li in list_items(db, &ListFilter { search: terms_of(query), ..base })? {
            if !out.iter().any(|it| it.id == li.item.id) {
                out.push(li.item);
            }
        }
        out.truncate(limit);
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRow {
    pub id: i64,
    pub key: String,
    pub mode: String,
    pub path: String,
    pub exists: bool,
    pub page_count: Option<i64>,
    /// 自動取得 PDF の同一性照合（'match' / 'unknown' / NULL = 未照合）。db.rs v9
    pub doi_check: Option<String>,
}

/// 詳細（ゴミ箱の item も引ける）。GUI はこれをそのまま JSON にする: item の列は平坦（key / csl / starred / dateAdded …）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDetail {
    #[serde(flatten)]
    pub item: ItemRow,
    /// ゴミ箱にある（items.deleted_at IS NOT NULL）
    pub deleted: bool,
    /// MCP の get_item が返す生の値（GUI の JSON には出さない = 契約不変）
    #[serde(skip)]
    pub deleted_at: Option<String>,
    #[serde(skip)]
    pub date_modified: String,
    pub attachments: Vec<AttachmentRow>,
    pub collections: Vec<CollectionRef>,
    /// 名前順（大小無視・同名は id 順 = 行のバッジ・list_tags の名前順と同じ）
    pub tags: Vec<TagRef>,
    pub retraction: Option<String>,
    /// item 単位のメモ（user が UI で書くもの + MCP 経由で Claude が残すもの）
    pub notes: Vec<NoteRow>,
}

pub fn item_detail(db: &Db, key: &str) -> Result<Option<ItemDetail>> {
    let row = db
        .conn
        .query_row(
            "SELECT id, key, csl, starred, date_added, deleted_at, date_modified FROM items WHERE key = ?1",
            [key],
            |r| Ok((row_to_item(r)?, r.get::<_, Option<String>>(5)?, r.get::<_, String>(6)?)),
        )
        .optional()?;
    let Some((item, deleted_at, date_modified)) = row else { return Ok(None) };
    let mut stmt = db
        .conn
        .prepare("SELECT id, key, mode, path, page_count, doi_check FROM attachments WHERE item_id = ?1 ORDER BY id")?;
    let attachments = stmt
        .query_map([item.id], |r| {
            let path: String = r.get(3)?;
            Ok(AttachmentRow {
                id: r.get(0)?,
                key: r.get(1)?,
                mode: r.get(2)?,
                exists: std::path::Path::new(&path).exists(),
                path,
                page_count: r.get(4)?,
                doi_check: r.get(5)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut stmt = db.conn.prepare(
        "SELECT c.id, c.name FROM collections c JOIN collection_items ci ON ci.collection_id = c.id
         WHERE ci.item_id = ?1 AND c.deleted_at IS NULL ORDER BY c.name, ci.rowid",
    )?;
    let collections = stmt
        .query_map([item.id], |r| Ok(CollectionRef { id: r.get(0)?, name: r.get(1)? }))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut stmt = db.conn.prepare(
        "SELECT t.id, t.name, t.color FROM tags t JOIN item_tags it ON it.tag_id = t.id
         WHERE it.item_id = ?1 ORDER BY t.name COLLATE NOCASE, t.id",
    )?;
    let tags = stmt
        .query_map([item.id], |r| Ok(TagRef { id: r.get(0)?, name: r.get(1)?, color: r.get(2)? }))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let retraction = retraction_of(db, item.id)?;
    let notes = crate::annotate::list_notes(db, key)?;
    Ok(Some(ItemDetail {
        item,
        deleted: deleted_at.is_some(),
        deleted_at,
        date_modified,
        attachments,
        collections,
        tags,
        retraction,
        notes,
    }))
}

/// 登録表（MCP）の書き込み応答用: item のラベル名だけを詳細（`item_detail`）と同じ順（大小無視・同名は id 順）で返す。
/// 詳細を引き直すと添付の stat（`Path::exists`）まで走るため、要る列だけの SELECT 1 本にした。item が無ければ None（ゴミ箱の item は引ける）
pub fn item_tag_names(db: &Db, key: &str) -> Result<Option<Vec<String>>> {
    let mut stmt = db.conn.prepare_cached(
        "SELECT t.name FROM items i
         LEFT JOIN item_tags it ON it.item_id = i.id
         LEFT JOIN tags t ON t.id = it.tag_id
         WHERE i.key = ?1 ORDER BY t.name COLLATE NOCASE, t.id",
    )?;
    let rows = stmt.query_map([key], |r| r.get::<_, Option<String>>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(if rows.is_empty() { None } else { Some(rows.into_iter().flatten().collect()) })
}

/// 登録表（MCP）の書き込み応答用: item の所属フォルダを実表記のパス（'親/子'）で、詳細と同じ順（フォルダ名順・同名は所属に加えた順 = collection_items の rowid 順）で返す。
/// パスは再帰 CTE 1 本で辿る（soft-delete 済みの祖先も名前を出す・257 段で打ち切る = `collections::path_of` と同じ）。
/// item が無ければ None（ゴミ箱の item は引ける）。soft-delete 済みのフォルダ自身は出さない
pub fn item_collection_paths(db: &Db, key: &str) -> Result<Option<Vec<String>>> {
    let exists: bool =
        db.conn.query_row("SELECT EXISTS (SELECT 1 FROM items WHERE key = ?1)", [key], |r| r.get(0))?;
    if !exists {
        return Ok(None);
    }
    let mut stmt = db.conn.prepare_cached(
        "WITH RECURSIVE up(root, root_name, ord, name, parent_id, depth) AS (
           SELECT c.id, c.name, ci.rowid, c.name, c.parent_id, 0
           FROM items i JOIN collection_items ci ON ci.item_id = i.id
           JOIN collections c ON c.id = ci.collection_id AND c.deleted_at IS NULL
           WHERE i.key = ?1
           UNION ALL
           SELECT up.root, up.root_name, up.ord, c.name, c.parent_id, up.depth + 1
           FROM collections c JOIN up ON c.id = up.parent_id WHERE up.depth < 256
         )
         SELECT root, name FROM up ORDER BY root_name, ord, depth DESC",
    )?;
    let rows = stmt
        .query_map([key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out: Vec<(i64, Vec<String>)> = Vec::new();
    for (root, name) in rows {
        match out.last_mut() {
            Some((id, parts)) if *id == root => parts.push(name),
            _ => out.push((root, vec![name])),
        }
    }
    Ok(Some(out.into_iter().map(|(_, parts)| parts.join("/")).collect()))
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewCounts {
    pub all: i64,
    pub starred: i64,
    pub trash: i64,
}

pub fn view_counts(db: &Db) -> Result<ViewCounts> {
    let g = |sql: &str| -> Result<i64> { Ok(db.conn.query_row(sql, [], |r| r.get(0))?) };
    Ok(ViewCounts {
        all: g("SELECT COUNT(*) FROM items WHERE deleted_at IS NULL")?,
        starred: g("SELECT COUNT(*) FROM items WHERE deleted_at IS NULL AND starred = 1")?,
        trash: g("SELECT COUNT(*) FROM items WHERE deleted_at IS NOT NULL")?,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionRow {
    pub id: i64,
    /// 8 桁の不変キー。id は削除後に再利用されうる（INTEGER PRIMARY KEY・AUTOINCREMENT なし）ので、
    /// UI の永続（折畳など）はこちらで持つ
    pub key: String,
    pub name: String,
    pub parent_id: Option<i64>,
    pub n_items: i64,
}

/// サイドバーのフォルダ一覧（名前順・大小無視）。件数 = 直下の論文だけ・ゴミ箱の論文は数えない（ラベルの件数と同じ）
pub fn collections(db: &Db) -> Result<Vec<CollectionRow>> {
    let mut stmt = db.conn.prepare(
        "SELECT c.id, c.key, c.name, c.parent_id,
                (SELECT COUNT(*) FROM collection_items ci
                 JOIN items i ON i.id = ci.item_id
                 WHERE ci.collection_id = c.id AND i.deleted_at IS NULL)
         FROM collections c WHERE c.deleted_at IS NULL
         ORDER BY c.name COLLATE NOCASE, c.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(CollectionRow {
            id: r.get(0)?,
            key: r.get(1)?,
            name: r.get(2)?,
            parent_id: r.get(3)?,
            n_items: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// `collections` の行の id → パス（'親/子'）。親が行に無ければそこまで・257 段を超える鎖（万一の循環を含む）は 257 段で打ち切る
pub fn collection_paths(rows: &[CollectionRow]) -> std::collections::HashMap<i64, String> {
    let by_id: std::collections::HashMap<i64, &CollectionRow> = rows.iter().map(|r| (r.id, r)).collect();
    rows.iter()
        .map(|r| {
            let mut parts = Vec::new();
            let mut cur = Some(r.id);
            while let Some(c) = cur.and_then(|c| by_id.get(&c)) {
                parts.push(c.name.clone());
                cur = c.parent_id;
                if parts.len() > 256 {
                    break;
                }
            }
            parts.reverse();
            (r.id, parts.join("/"))
        })
        .collect()
}

/// 複数 item の所属集計（一括操作ツールバーの三状態表示: 全部 / 一部 / なし）。
/// 各 Vec は (collection_id または tag_id, keys のうち所属する件数)。0 件の所属先は含まない。JSON では [[id, n], …]
#[derive(Debug, Serialize)]
pub struct Membership {
    pub collections: Vec<(i64, i64)>,
    pub tags: Vec<(i64, i64)>,
}

pub fn membership(db: &Db, keys: &[String]) -> Result<Membership> {
    // プレースホルダ上限を避けるため keys は JSON 配列 1 本で渡し json_each で展開する
    let json = serde_json::to_string(keys).map_err(|e| CoreError::BadInput(e.to_string()))?;
    let q = |sql: &str| -> Result<Vec<(i64, i64)>> {
        let mut stmt = db.conn.prepare(sql)?;
        let rows = stmt.query_map([&json], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    };
    Ok(Membership {
        collections: q(
            "SELECT ci.collection_id, COUNT(*) FROM collection_items ci
             JOIN items i ON i.id = ci.item_id
             WHERE i.key IN (SELECT value FROM json_each(?1))
             GROUP BY ci.collection_id",
        )?,
        tags: q(
            "SELECT it.tag_id, COUNT(*) FROM item_tags it
             JOIN items i ON i.id = it.item_id
             WHERE i.key IN (SELECT value FROM json_each(?1))
             GROUP BY it.tag_id",
        )?,
    })
}

/// 登録表（MCP）の membership 用: フォルダ id 群 → (key, 実表記のパス)。祖先の鎖は再帰 CTE 1 本で辿る
/// （`collections::path_of` と同じ: soft-delete 済みの祖先も名前を出す・257 段で打ち切る）。表に無い id は結果に含まれない
pub fn collection_keys_and_paths(db: &Db, ids: &[i64]) -> Result<std::collections::HashMap<i64, (String, String)>> {
    let json = serde_json::to_string(ids).map_err(|e| CoreError::BadInput(e.to_string()))?;
    let mut stmt = db.conn.prepare(
        "WITH RECURSIVE up(root, key, name, parent_id, depth) AS (
           SELECT id, key, name, parent_id, 0 FROM collections WHERE id IN (SELECT value FROM json_each(?1))
           UNION ALL
           SELECT up.root, up.key, c.name, c.parent_id, up.depth + 1
           FROM collections c JOIN up ON c.id = up.parent_id WHERE up.depth < 256
         )
         SELECT root, key, name FROM up ORDER BY root, depth DESC",
    )?;
    let rows = stmt
        .query_map([&json], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut parts: std::collections::HashMap<i64, (String, Vec<String>)> = std::collections::HashMap::new();
    for (root, key, name) in rows {
        parts.entry(root).or_insert_with(|| (key, Vec::new())).1.push(name);
    }
    Ok(parts.into_iter().map(|(id, (key, p))| (id, (key, p.join("/")))).collect())
}

/// 登録表（MCP）の membership 用: ラベル id 群 → 名前（1 本）
pub fn tag_names_by_id(db: &Db, ids: &[i64]) -> Result<std::collections::HashMap<i64, String>> {
    let json = serde_json::to_string(ids).map_err(|e| CoreError::BadInput(e.to_string()))?;
    let mut stmt = db.conn.prepare("SELECT id, name FROM tags WHERE id IN (SELECT value FROM json_each(?1))")?;
    let rows = stmt.query_map([&json], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub struct Counts {
    pub items: i64,
    pub attachments: i64,
    pub annotations: i64,
    pub notes: i64,
    pub collections: i64,
    pub tags: i64,
}

pub fn counts(db: &Db) -> Result<Counts> {
    let g = |sql: &str| -> Result<i64> { Ok(db.conn.query_row(sql, [], |r| r.get(0))?) };
    Ok(Counts {
        items: g("SELECT COUNT(*) FROM items WHERE deleted_at IS NULL")?,
        attachments: g("SELECT COUNT(*) FROM attachments")?,
        annotations: g("SELECT COUNT(*) FROM annotations")?,
        notes: g("SELECT COUNT(*) FROM notes")?,
        collections: g("SELECT COUNT(*) FROM collections WHERE deleted_at IS NULL")?,
        tags: g("SELECT COUNT(*) FROM tags")?,
    })
}

fn row_to_item(row: &rusqlite::Row) -> rusqlite::Result<ItemRow> {
    let csl_s: String = row.get(2)?;
    let csl: Value = serde_json::from_str(&csl_s).unwrap_or(Value::Null);
    Ok(ItemRow {
        id: row.get(0)?,
        key: row.get(1)?,
        csl,
        starred: row.get::<_, i64>(3)? != 0,
        date_added: row.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GUI（Tauri）は core の型をそのまま JSON にする契約: 鍵は camelCase・一覧の行（ItemSummary）と詳細（ItemDetail）の鍵が揃っている・
    /// ListFilter は camelCase の JSON から読める（app/src/lib/api.ts の TS 型と 1:1）
    #[test]
    fn gui_json_shape() {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO items (key, csl) VALUES ('ITEM0001', '{\"title\":\"T\",\"type\":\"article-journal\",\"author\":[{\"family\":\"Kato\",\"given\":\"S\"}],\"container-title\":\"Radiology\",\"issued\":{\"date-parts\":[[2026]]}}')",
            )
            .unwrap();
        crate::edit::add_tag(&db, "ITEM0001", "liver").unwrap();
        crate::annotate::add_note(&db, "ITEM0001", "user", "memo").unwrap();
        let rows = list_items(&db, &ListFilter::default()).unwrap();
        let v = serde_json::to_value(rows[0].summary()).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["container", "dateAdded", "firstAuthor", "firstAuthorGiven", "fulltextSnippet", "hasNote", "hasPdf", "key", "retracted", "starred", "tags", "title", "year"]
        );
        assert_eq!((v["firstAuthor"].as_str(), v["firstAuthorGiven"].as_str(), v["year"].as_i64()), (Some("Kato"), Some("S"), Some(2026)));
        assert_eq!((v["container"].as_str(), v["hasNote"].as_bool(), v["hasPdf"].as_bool()), (Some("Radiology"), Some(true), Some(false)));
        assert_eq!(v["tags"][0]["name"], "liver");
        assert!(v["tags"][0]["id"].is_i64());
        let d = serde_json::to_value(item_detail(&db, "ITEM0001").unwrap().unwrap()).unwrap();
        let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["attachments", "collections", "csl", "dateAdded", "deleted", "id", "key", "notes", "retraction", "starred", "tags"],
            "item の列は平坦（flatten）"
        );
        assert_eq!((d["key"].as_str(), d["deleted"].as_bool(), d["csl"]["title"].as_str()), (Some("ITEM0001"), Some(false), Some("T")));
        assert_eq!((d["notes"][0]["contentMd"].as_str(), d["notes"][0]["author"].as_str()), (Some("memo"), Some("user")));
        assert_eq!(d["tags"][0]["name"], "liver");
        // 他の行型の鍵も camelCase: TagRow / CollectionRow / AttachmentRow / Purged（GUI がそのまま返す）
        let keys_of = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        let t = serde_json::to_value(&crate::tags::list_tags(&db, crate::tags::TagSort::Alphabetical).unwrap()[0]).unwrap();
        assert_eq!(keys_of(&t), ["color", "id", "nItems", "name"]);
        crate::collections::create_collection(&db, "Liver", None).unwrap();
        let c = serde_json::to_value(&collections(&db).unwrap()[0]).unwrap();
        assert_eq!(keys_of(&c), ["id", "key", "nItems", "name", "parentId"]);
        db.conn
            .execute_batch(
                "INSERT INTO attachments (key, item_id, kind, mode, path, md5) SELECT 'ATT00001', id, 'pdf', 'managed', '/nonexistent/x.pdf', 'd41d8cd98f00b204e9800998ecf8427e' FROM items WHERE key = 'ITEM0001'",
            )
            .unwrap();
        let a = serde_json::to_value(&item_detail(&db, "ITEM0001").unwrap().unwrap().attachments[0]).unwrap();
        assert_eq!(keys_of(&a), ["doiCheck", "exists", "id", "key", "mode", "pageCount", "path"]);
        assert_eq!((a["exists"].as_bool(), a["doiCheck"].is_null(), a["pageCount"].is_null()), (Some(false), true, true));
        let p = serde_json::to_value(crate::edit::Purged { key: "K".into(), files_removed: 1, files_kept: 0, files_failed: 0, files_unreachable: 0 }).unwrap();
        assert_eq!(keys_of(&p), ["filesFailed", "filesKept", "filesRemoved", "filesUnreachable", "key"]);
        crate::edit::trash(&db, "ITEM0001").unwrap();
        assert!(item_detail(&db, "ITEM0001").unwrap().unwrap().deleted, "ゴミ箱の item も引けて deleted が立つ");
        // ListFilter: camelCase・無い項目は既定値・空白だけの著者チップは未指定扱い
        let f: ListFilter = serde_json::from_value(serde_json::json!({"tagId": 3, "starredOnly": true, "authorFamily": "  "})).unwrap();
        assert_eq!((f.tag_id, f.starred_only, f.limit, f.metadata_only, f.trashed), (Some(3), true, 0, false, false));
        assert_eq!(list_items(&db, &ListFilter { trashed: true, author_family: Some("  ".into()), ..Default::default() }).unwrap().len(), 1);
    }

    /// get_by_keys: 空は問い合わせない・500 件ずつ引く（501 件 = 2 回）・ゴミ箱と無い key は入らない・重複した key は 1 つ。
    /// 行は get_by_key と同じ
    #[test]
    fn get_by_keys_reads_in_chunks() {
        use std::cell::Cell;
        thread_local!(static QUERIES: Cell<usize> = const { Cell::new(0) });
        fn tick(_: &str, _: std::time::Duration) {
            QUERIES.with(|c| c.set(c.get() + 1));
        }
        fn count<T>(f: impl FnOnce() -> T) -> (T, usize) {
            QUERIES.with(|c| c.set(0));
            let v = f();
            (v, QUERIES.with(|c| c.get()))
        }

        let mut db = Db::open_in_memory().unwrap();
        let keys: Vec<String> = (0..501).map(|i| format!("K{i:07}")).collect();
        for (i, k) in keys.iter().enumerate() {
            db.conn
                .execute("INSERT INTO items (key, csl, starred) VALUES (?1, ?2, ?3)", rusqlite::params![k, format!("{{\"title\":\"T{i}\"}}"), (i % 2) as i64])
                .unwrap();
        }
        crate::edit::trash(&db, &keys[7]).unwrap();
        db.conn.profile(Some(tick));

        let (m, q) = count(|| get_by_keys(&db, &[] as &[&str]).unwrap());
        assert!(m.is_empty());
        assert_eq!(q, 0, "空なら問い合わせない");

        let (m, q) = count(|| get_by_keys(&db, &keys).unwrap());
        assert_eq!(q, 2, "500 件ずつ");
        assert_eq!(m.len(), 500, "ゴミ箱の item は返らない");
        assert!(!m.contains_key(&keys[7]));
        db.conn.profile(None);
        for k in [&keys[0], &keys[499], &keys[500]] {
            let (a, b) = (&m[k], get_by_key(&db, k).unwrap().unwrap());
            assert_eq!((a.id, &a.key, &a.csl, a.starred, &a.date_added), (b.id, &b.key, &b.csl, b.starred, &b.date_added));
        }

        let m = get_by_keys(&db, &[keys[3].as_str(), "NOSUCH01", keys[3].as_str(), keys[7].as_str()]).unwrap();
        assert_eq!(m.keys().collect::<Vec<_>>(), [&keys[3]], "重複は 1 つ・無い key とゴミ箱は入らない");
    }

    /// 詳細のラベルと行のバッジは同じ順（名前順・大小無視）。作成の経路（Manage labels の create_tag・
    /// MCP / CLI の add_tag）で並びが変わらない
    #[test]
    fn detail_and_row_tags_share_name_order() {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{\"title\":\"T\",\"type\":\"article-journal\"}')")
            .unwrap();
        let z = crate::tags::create_tag(&db, "zeta", None).unwrap();
        let b = crate::tags::create_tag(&db, "Beta", Some("sky")).unwrap();
        crate::tags::attach_tag(&db, "ITEM0001", z).unwrap();
        crate::tags::attach_tag(&db, "ITEM0001", b).unwrap();
        crate::edit::add_tag(&db, "ITEM0001", "omega").unwrap();
        crate::edit::add_tag(&db, "ITEM0001", "alpha").unwrap();
        let names = |v: &[TagRef]| v.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        let detail = names(&item_detail(&db, "ITEM0001").unwrap().unwrap().tags);
        assert_eq!(detail, ["alpha", "Beta", "omega", "zeta"]);
        assert_eq!(names(&list_items(&db, &ListFilter::default()).unwrap()[0].tags), detail);
    }

    // ---------- 引用の検索（年・DOI・PMID）----------

    /// 試験の蔵書に 1 件入れる（識別子の照合は add_item が入れる索引で引く = 本物の道）。返り値は key
    fn cite_add(db: &mut Db, title: &str, family: &str, year: i64, doi: Option<&str>, pmid: Option<&str>) -> String {
        let mut csl = serde_json::json!({
            "type": "article-journal",
            "title": title,
            "author": [{"family": family, "given": "A"}],
            "container-title": "Test Journal",
            "issued": {"date-parts": [[year]]},
        });
        if let Some(d) = doi {
            csl["DOI"] = d.into();
        }
        if let Some(p) = pmid {
            csl["PMID"] = p.into();
        }
        crate::ingest::add_item(db, &crate::resolver::Resolved { csl, retracted: None, source: "test", warnings: vec![] }).unwrap().key
    }

    fn keys(rows: &[ItemRow]) -> Vec<String> {
        rows.iter().map(|r| r.key.clone()).collect()
    }

    /// Note の文献の引用の仕分け（app/src/lib/wiki/cite.svelte.ts の citeQuery と write.test.mjs の入力）と同じ結果になる表
    #[test]
    fn cite_query_matches_note_cite_query() {
        let id = |s: &str| CiteQuery { id: Some(s.to_string()), terms: s.to_string(), year: None };
        let terms = |t: &str, y: Option<i64>| CiteQuery { id: None, terms: t.to_string(), year: y };
        let cases: Vec<(&str, CiteQuery)> = vec![
            // write.test.mjs と同じ入力
            (" liver 2020 cirrhosis 2021 ", terms("liver cirrhosis 2021", Some(2020))),
            ("胆道 1999", terms("胆道", Some(1999))),
            ("12345", id("12345")),
            ("2020", terms("", Some(2020))),
            ("10.1000/x", id("10.1000/x")),
            ("doi: 10.1000/x", id("doi: 10.1000/x")),
            ("https://doi.org/10.1000/abc", id("https://doi.org/10.1000/abc")),
            ("10.9999/none", id("10.9999/none")),
            ("https://example.com/x", id("https://example.com/x")),
            ("   ", terms("", None)),
            // 同じ正規表現の境目
            ("pmid:2023", id("pmid:2023")),
            ("PMID: 36804602", id("PMID: 36804602")),
            ("DOI:10.1053/j.gastro.2023.02.012", id("DOI:10.1053/j.gastro.2023.02.012")),
            ("123456789", id("123456789")),
            ("1234567890", terms("1234567890", None)),
            ("1234", terms("1234", None)),
            ("1799 liver", terms("1799 liver", None)),
            ("2100 liver", terms("2100 liver", None)),
            ("1800 liver", terms("liver", Some(1800))),
            ("liver 2099", terms("liver", Some(2099))),
            ("10.123/x", terms("10.123/x", None)),
            ("Stoffel 2023", terms("Stoffel", Some(2023))),
            ("doi:10.1/x y", terms("doi:10.1/x y", None)),
            // 全角の数字は年でも PMID でもない（JS の \d は ASCII だけ）
            // 前後の空白は落としてから見る
            (" 12345 ", id("12345")),
            ("\t10.1000/x\n", id("10.1000/x")),
            ("２０２３", terms("２０２３", None)),
            ("１２３４５", terms("１２３４５", None)),
        ];
        for (q, want) in cases {
            assert_eq!(cite_query(q), want, "{q:?}");
        }
    }

    #[test]
    fn cite_search_by_year_doi_pmid() {
        let mut db = Db::open_in_memory().unwrap();
        let a = cite_add(&mut db, "Pancreatic cancer: changing epidemiology", "Stoffel", 2023, Some("10.1053/j.gastro.2023.02.012"), Some("36804602"));
        let b = cite_add(&mut db, "Pancreatic cancer genetics", "Stoffel", 2018, None, None);
        let p5 = cite_add(&mut db, "Five digit pmid", "Fivey", 1999, None, Some("12345"));
        let p9 = cite_add(&mut db, "Nine digit pmid", "Niner", 1999, None, Some("123456789"));
        let p4 = cite_add(&mut db, "Four digit pmid", "Foury", 1999, None, Some("2023"));
        let q = |s: &str| keys(&cite_search(&db, s, 20).unwrap());

        // 年 = 語から外して絞る（年の無い語の検索なら b も出る）
        assert_eq!(q("Stoffel 2023"), [a.as_str()]);
        assert_eq!(q("Stoffel 2018"), [b.as_str()]);
        assert_eq!(q("Stoffel").len(), 2);
        // 4 桁の数字だけ = 年（PMID 2023 の item は 1999 年なので出ない）
        assert_eq!(q("2023"), [a.as_str()], "2023 は年（PMID と読まない）");
        // 識別子 = 照合の 1 件
        assert_eq!(q("10.1053/j.gastro.2023.02.012"), [a.as_str()]);
        assert_eq!(q("doi: 10.1053/j.gastro.2023.02.012"), [a.as_str()], "doi: の後の空白");
        assert_eq!(q("DOI:10.1053/J.GASTRO.2023.02.012"), [a.as_str()], "DOI の大小");
        assert_eq!(q("https://doi.org/10.1053/j.gastro.2023.02.012"), [a.as_str()]);
        assert_eq!(q("36804602"), [a.as_str()]);
        assert_eq!(q("https://pubmed.ncbi.nlm.nih.gov/36804602/"), [a.as_str()]);
        assert_eq!(q("12345"), [p5.as_str()], "PMID 5 桁");
        assert_eq!(q("123456789"), [p9.as_str()], "PMID 9 桁");
        assert_eq!(q("pmid:2023"), [p4.as_str()], "pmid: を付ければ 4 桁も PMID");
        assert_eq!(q("pmid: 12345"), [p5.as_str()]);
        // 蔵書に無い識別子は 0 件（語の検索に倒さない）
        assert!(q("10.9999/none").is_empty());
        assert!(q("99999999").is_empty());
        // 識別子の形でも読めない URL = 語として（年は外さない）
        assert!(q("https://example.com/x").is_empty());
        // 空の語 = 新しい順（今までどおり）
        assert_eq!(q("   ").len(), 5);
        assert_eq!(q("")[0], p4, "追加の新しい順");
        // ゴミ箱は出ない（語・年・識別子のどれでも）
        crate::edit::trash(&db, &a).unwrap();
        assert!(q("Stoffel 2023").is_empty());
        assert!(q("2023").is_empty());
        assert!(q("10.1053/j.gastro.2023.02.012").is_empty());
        assert!(q("36804602").is_empty());
        assert_eq!(q("Stoffel"), [b.as_str()]);
        assert_eq!(q("").len(), 4);
    }

    /// 年で絞った結果が先・題名にその年の数字を含む別の年の論文が後ろ・重複なし・limit で切れる
    #[test]
    fn cite_search_year_first_then_whole_terms_without_duplicates() {
        let mut db = Db::open_in_memory().unwrap();
        let old = cite_add(&mut db, "Liver imaging trends since 2018", "Alpha", 2021, None, None);
        let hit = cite_add(&mut db, "Liver imaging 2018 consensus", "Beta", 2018, None, None);
        let plain = cite_add(&mut db, "Liver imaging basics", "Gamma", 2018, None, None);
        let _other = cite_add(&mut db, "Kidney imaging", "Delta", 2018, None, None);
        let r = keys(&cite_search(&db, "liver 2018", 20).unwrap());
        // 年で絞った物（hit・plain）が先・元の語ぜんぶ（liver AND 2018）で引ける別の年の old が後ろ・hit は 1 回だけ
        assert_eq!(r.len(), 3, "{r:?}");
        assert_eq!(r[2], old, "{r:?}");
        let mut first: Vec<String> = r[..2].to_vec();
        first.sort();
        let mut want = vec![hit.clone(), plain.clone()];
        want.sort();
        assert_eq!(first, want, "{r:?}");
        // limit で切れる（年で絞った物が limit に届けば後ろは足さない・届かなければ足した後で切る）
        assert_eq!(cite_search(&db, "liver 2018", 1).unwrap().len(), 1);
        assert_ne!(keys(&cite_search(&db, "liver 2018", 2).unwrap()).last(), Some(&old));
        assert_eq!(keys(&cite_search(&db, "liver 2018", 3).unwrap())[2], old);
        for i in 0..5 {
            cite_add(&mut db, &format!("Spleen study {i}"), "Epsilon", 2010, None, None);
        }
        assert_eq!(cite_search(&db, "spleen 2010", 3).unwrap().len(), 3);
        assert_eq!(cite_search(&db, "2010", 2).unwrap().len(), 2);
        assert_eq!(cite_search(&db, "spleen", 4).unwrap().len(), 4);
    }

    /// 年で絞った物が limit に満たないとき、足した後で limit に切る・語が年だけでも後ろを足す・
    /// 読めた識別子が蔵書に無ければ語に倒さず 0 件・前後の空白つきの識別子・本文（PDF）だけの hit は出さない
    #[test]
    fn cite_search_edges() {
        let mut db = Db::open_in_memory().unwrap();
        let y = cite_add(&mut db, "Liver imaging basics", "Alpha", 2018, None, None);
        let mut later = Vec::new();
        for (i, yr) in [2020, 2021, 2022].into_iter().enumerate() {
            later.push(cite_add(&mut db, &format!("Liver trends {i} since 2018"), "Beta", yr, None, None));
        }
        // 足した後で切る: 年で絞ると 1 件・元の語ぜんぶで 3 件 → limit 2 はちょうど 2 件で先頭が年で絞った物
        let r = keys(&cite_search(&db, "liver 2018", 2).unwrap());
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[0], y);
        assert!(later.contains(&r[1]), "{r:?}");
        // 語が年だけ: 2018 年の物が先・題名に 2018 を含む別の年の論文が後ろ
        let r = keys(&cite_search(&db, "2018", 20).unwrap());
        assert_eq!(r.len(), 4, "{r:?}");
        assert_eq!(r[0], y);
        let mut tail = r[1..].to_vec();
        tail.sort();
        let mut want = later.clone();
        want.sort();
        assert_eq!(tail, want);

        // 読めた識別子が蔵書に無い = 0 件（題名に同じ文字列がある item を語の検索で拾わない）
        let pmid_title = cite_add(&mut db, "Cohort 12345 follow-up", "Gamma", 2015, None, Some("777777"));
        let doi_title = cite_add(&mut db, "Erratum for 10.5555/zz.notinlib", "Delta", 2015, None, None);
        assert_eq!(keys(&cite_search(&db, "cohort 12345", 20).unwrap()), [pmid_title.as_str()], "語なら題名で引ける（対照）");
        assert_eq!(keys(&cite_search(&db, "erratum 10.5555/zz.notinlib", 20).unwrap()), [doi_title.as_str()], "語なら題名で引ける（対照）");
        assert!(cite_search(&db, "12345", 20).unwrap().is_empty(), "蔵書に無い PMID");
        assert!(cite_search(&db, "10.5555/zz.notinlib", 20).unwrap().is_empty(), "蔵書に無い DOI");

        // 前後の空白つきの識別子
        let p = cite_add(&mut db, "Trim pmid", "Eps", 2014, None, Some("54321"));
        let d = cite_add(&mut db, "Trim doi", "Zeta", 2014, Some("10.1000/trim.x"), None);
        assert_eq!(keys(&cite_search(&db, " 54321 ", 20).unwrap()), [p.as_str()]);
        assert_eq!(keys(&cite_search(&db, "\t10.1000/trim.x\n", 20).unwrap()), [d.as_str()]);

        // 本文（PDF）だけにある語は出さない（書誌だけで引く）。list_items なら本文 hit として出る = 対照
        let m = cite_add(&mut db, "Plain title", "Eta", 2016, None, None);
        let mid: i64 = db.conn.query_row("SELECT id FROM items WHERE key = ?1", [&m], |r| r.get(0)).unwrap();
        db.conn
            .execute("INSERT INTO attachments (key, item_id, kind, mode, path) VALUES ('ATZEBRA1', ?1, 'pdf', 'linked', '/nonexistent-openref/z.pdf')", [mid])
            .unwrap();
        let att: i64 = db.conn.query_row("SELECT id FROM attachments WHERE key = 'ATZEBRA1'", [], |r| r.get(0)).unwrap();
        crate::fulltext::store_text(&db.conn, att, "zebrafish xenograft model", None, "ok", None).unwrap();
        let all = list_items(&db, &ListFilter { search: Some("zebrafish".into()), ..Default::default() }).unwrap();
        assert_eq!(all.iter().map(|li| li.item.key.as_str()).collect::<Vec<_>>(), [m.as_str()], "対照: 本文 hit");
        assert!(cite_search(&db, "zebrafish", 20).unwrap().is_empty());
        assert!(cite_search(&db, "zebrafish 2016", 20).unwrap().is_empty());
    }

    /// ListFilter.year は検索あり / なしの両方で効く（出版年の無い item は出ない）
    #[test]
    fn list_filter_year_with_and_without_search() {
        let mut db = Db::open_in_memory().unwrap();
        let a = cite_add(&mut db, "Liver one", "A", 2018, None, None);
        let _b = cite_add(&mut db, "Liver two", "B", 2019, None, None);
        let c = cite_add(&mut db, "Kidney three", "C", 2018, None, None);
        db.conn.execute_batch("INSERT INTO items (key, csl) VALUES ('NODATE01', '{\"title\":\"Undated\"}')").unwrap();
        let f = |search: Option<&str>, year: Option<i64>| {
            let mut k: Vec<String> = list_items(&db, &ListFilter { search: search.map(String::from), year, ..Default::default() })
                .unwrap()
                .into_iter()
                .map(|li| li.item.key)
                .collect();
            k.sort();
            k
        };
        let mut want = vec![a.clone(), c.clone()];
        want.sort();
        assert_eq!(f(None, Some(2018)), want, "検索なし");
        assert_eq!(f(Some("liver"), Some(2018)), [a.as_str()], "検索あり");
        assert_eq!(f(Some("liver"), None).len(), 2, "年なしは今までどおり");
        assert_eq!(f(None, None).len(), 4, "年なし = 出版年の無い item も出る");
        assert!(!f(None, Some(2018)).contains(&"NODATE01".to_string()));
        assert!(f(None, Some(2030)).is_empty());
    }
}
