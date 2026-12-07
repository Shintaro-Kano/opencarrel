//! 整理系の書き込み操作（star / trash / tags / collections / 添付）。
//! すべて key（8桁）を入口にし、UI・MCP・CLI から共用する。

use crate::{ingest, keys, model, types, CoreError, Db, Result};
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::path::Path;

/// 手動入力・編集の共通サニタイズ: 型の妥当性 → 未知フィールド除去 → 空値除去 → DOI 正規化。
/// 「型カタログで検証する」の実行点。
fn sanitize(csl: &Value) -> Result<Value> {
    sanitize_with(csl, &[])
}

/// sanitize の本体。`carried` は型カタログの外でも通すキー（update_csl が「既存 item の、旧い型のカタログにも新しい型のカタログにも無いキー」を渡す）
fn sanitize_with(csl: &Value, carried: &[String]) -> Result<Value> {
    let type_id = types::canonical_type(model::s(csl, "type").unwrap_or("document")).to_string();
    if types::type_def(&type_id).is_none() {
        return Err(CoreError::BadInput(format!("未知の参照タイプ: {type_id}")));
    }
    let obj = csl
        .as_object()
        .ok_or_else(|| CoreError::BadInput("CSL がオブジェクトではありません".into()))?;
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if !types::is_valid_field(&type_id, k) && !carried.contains(k) {
            continue; // 型に無いフィールドは黙って落とす（混入防止）
        }
        let keep = match v {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(o) => !o.is_empty(),
            _ => true,
        };
        if !keep {
            continue;
        }
        let v = match (k.as_str(), v) {
            ("DOI", Value::String(s)) => match model::normalize_doi_for_storage(s) {
                d if d.is_empty() => continue, // 接頭辞だけ（`doi:` 等）は空値と同じ
                d => Value::String(d),
            },
            (_, Value::String(s)) => Value::String(s.trim().to_string()),
            _ => v.clone(),
        };
        out.insert(k.clone(), v);
    }
    out.insert("type".into(), Value::String(type_id));
    if model::s(&Value::Object(out.clone()), "title").is_none() {
        return Err(CoreError::BadInput("タイトルは必須です".into()));
    }
    Ok(Value::Object(out))
}

/// 手動作成（Create new reference）。DOI/PMID が既存と衝突する場合は拒否。
pub fn create_manual(db: &mut Db, csl: &Value) -> Result<String> {
    let csl = sanitize(csl)?;
    // 照合と書き込みを同じ IMMEDIATE の中で（ingest::add_item と同じ）= 照合の後に同じ識別子の文献が入らない
    let tx = db.write_tx()?;
    if let Some((existing_key, field)) = ingest::find_duplicate(&tx, &csl)? {
        return Err(CoreError::Duplicate { existing_key, field });
    }
    let key = keys::new_key();
    tx.execute(
        "INSERT INTO items (key, csl) VALUES (?1, ?2)",
        rusqlite::params![key, csl.to_string()],
    )?;
    let id = tx.last_insert_rowid();
    ingest::index_item(&tx, id, &csl)?;
    tx.commit()?;
    Ok(key)
}

/// 既存 item の書誌を差し替える（編集）。custom は既存を温存する。
///
/// 型カタログの外のキー（取込が書く `accessed`・Zotero の `citation-key` 等）は編集の画面に出ないので、
/// 「旧 CSL のうち、**旧い型**のカタログにも**新しい型**のカタログにも無いキー」は次の扱いにする（それ以外は sanitize のとおり）:
/// - 入力に無い → 旧い値を引き継ぐ（画面に出せないものを、出さなかったことを理由に消さない）
/// - 入力にあり空（null・空文字・空配列・空オブジェクト）→ 消す（明示の削除）
/// - 入力にあり値がある → その値にする（sanitize と同じ trim / DOI 正規化）
///
/// 旧い型のカタログに**あった**キーは、入力に無ければ消える（画面で空にした = 削除）。型を変えたとき、
/// 旧型の欄が新型の CSL に残らないのはこのため（sanitize の混入防止）。旧い型がカタログに無い型なら、
/// 旧 CSL の全キーが「旧い型のカタログに無かったキー」になる。ただし旧い型 `article` は例外で、document として扱う
/// （`types::canonical_type`）= document のカタログにある欄（genre・number 等）は「旧い型にあったキー」なので温存しない。
/// 新しい型のカタログに**ある**キーも温存しない: 新しい型では欄として見えている（エディタは型に関係なく
/// CSL の全キーを読む）ので、入力が正（空で保存すれば消える）。型を変えない編集では旧い型 = 新しい型なので、この条件は効かない。
pub fn update_csl(db: &mut Db, key: &str, csl: &Value) -> Result<()> {
    // 旧 CSL の読み・合成・書き込みを同じ IMMEDIATE の中で（間に入った書き込みを古い CSL で上書きしない）
    let tx = db.write_tx()?;
    let (id, old_s): (i64, String) = tx
        .query_row(
            "SELECT id, csl FROM items WHERE key = ?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("item {key}")))?;
    let old = serde_json::from_str::<Value>(&old_s).ok();
    // 新しい型の検証は sanitize_with がする（未知の型なら BadInput）。ここでは温存の判定にだけ使う
    let new_type = types::canonical_type(model::s(csl, "type").unwrap_or("document"));
    let carried: Vec<(String, Value)> = match old.as_ref().and_then(Value::as_object) {
        Some(o) => {
            let old_type = types::canonical_type(o.get("type").and_then(Value::as_str).unwrap_or("document"));
            o.iter()
                .filter(|(k, _)| !types::is_valid_field(old_type, k) && !types::is_valid_field(new_type, k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        }
        None => Vec::new(),
    };
    let carried_keys: Vec<String> = carried.iter().map(|(k, _)| k.clone()).collect();
    let mut new = sanitize_with(csl, &carried_keys)?;
    if let (Some(o), Some(input)) = (new.as_object_mut(), csl.as_object()) {
        for (k, v) in carried {
            if !input.contains_key(&k) {
                o.insert(k, v);
            }
        }
    }
    // custom（取込元・paperpile 情報・MeSH 等）は UI に出さないので既存から引き継ぐ
    if let Some(old) = old {
        if let (Some(o), Some(custom)) = (new.as_object_mut(), old.get("custom")) {
            let merged = match o.get("custom") {
                Some(Value::Object(edited)) => {
                    let mut base = custom.as_object().cloned().unwrap_or_default();
                    for (k, v) in edited {
                        base.insert(k.clone(), v.clone());
                    }
                    Value::Object(base)
                }
                _ => custom.clone(),
            };
            o.insert("custom".into(), merged);
        }
    }
    ingest::replace_csl(&tx, id, &new)?;
    tx.commit()?;
    Ok(())
}

/// item key → id（ゴミ箱の item も引く）。無ければ NotFound("item {key}")
pub(crate) fn item_id(db: &Db, key: &str) -> Result<i64> {
    db.conn
        .query_row("SELECT id FROM items WHERE key = ?1", [key], |r| r.get(0))
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("item {key}")))
}

// set_starred / trash / restore / add_to_collection: key の確認と書き込みを同じ IMMEDIATE の中で
// （間に完全に削除が入ると、UPDATE が 0 行のまま Ok で黙る・INSERT が外部キー違反を素で出す）。無い key は今までどおり NotFound
pub fn set_starred(db: &Db, key: &str, starred: bool) -> Result<()> {
    let tx = db.write_tx()?;
    let id = item_id(db, key)?;
    tx.execute(
        "UPDATE items SET starred = ?1, date_modified = datetime('now') WHERE id = ?2",
        rusqlite::params![starred as i64, id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn trash(db: &Db, key: &str) -> Result<()> {
    let tx = db.write_tx()?;
    let id = item_id(db, key)?;
    tx.execute(
        "UPDATE items SET deleted_at = datetime('now') WHERE id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn restore(db: &Db, key: &str) -> Result<()> {
    let tx = db.write_tx()?;
    let id = item_id(db, key)?;
    tx.execute("UPDATE items SET deleted_at = NULL WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

/// 完全削除の結果（UI の toast・ログ用）
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Purged {
    pub key: String,
    /// managed storage（OpenCarrel 所有）から削除したファイル数
    pub files_removed: usize,
    /// linked（Paperpile の Drive 等・OpenCarrel 所有でない）のため残したファイル数
    pub files_kept: usize,
    /// managed だが削除に失敗したファイル数（DB 行は消えている = 孤児。stderr に経路を出す）
    pub files_failed: usize,
    /// 置き場の PDF だが、置き場が見えないため消さずに残したファイル数（クラウドが未マウントなど）
    pub files_unreachable: usize,
}

/// 置き場の添付のファイル（拡張子は問わない = 行自身が指していたファイル・まとめるは元の拡張子を保つ）のうち、完全に削除で消してよい物か: (a) 今の置き場の `Library/` の中（symlink を解いた実体で）
/// (b) 名前の末尾がその添付自身の key（` [KEY].<拡張子>`。まとめるが付ける ` [KEY] (2).pdf` の付番も同じ添付の物）(c) 通常のファイル
/// （symlink は消さない）。`Paperpile/`・Drive の `OpenRef/All Papers`・利用者が置いた別のファイルは (a) か (b) で外れる
enum LibraryFile {
    /// 消す
    Remove,
    /// 置き場が見えないので消さない（結果に出す）
    Unreachable,
    /// 置き場の PDF ではない（今までどおり残す）
    NotOurs,
}

/// ほかの行（消した行はもう無い）が `path` と同じパス（NFC に揃えて比べる）を指しているか
fn same_path_elsewhere(db: &Db, path: &str) -> Result<bool> {
    use unicode_normalization::UnicodeNormalization;
    let want: String = path.nfc().collect();
    let mut stmt = db.conn.prepare("SELECT path FROM attachments")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for p in rows {
        if p?.nfc().eq(want.chars()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn library_file(db: &Db, att_key: &str, path: &Path) -> Result<LibraryFile> {
    let Some(root) = crate::carrel_root::root(db)? else { return Ok(LibraryFile::NotOurs) };
    let named = path
        .file_name()
        .and_then(|n| crate::consolidate::key_in_name(&n.to_string_lossy()))
        .is_some_and(|k| k == att_key);
    if !named {
        return Ok(LibraryFile::NotOurs);
    }
    let lib = match crate::carrel_root::target_for(&root) {
        crate::carrel_root::Target::Library(lib) => lib,
        _ => {
            return Ok(if path.starts_with(root.join("Library")) { LibraryFile::Unreachable } else { LibraryFile::NotOurs });
        }
    };
    let lib_canon = std::fs::canonicalize(&lib)?;
    let is_file = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file());
    let inside = path.parent().and_then(|d| std::fs::canonicalize(d).ok()).is_some_and(|d| d.starts_with(&lib_canon));
    Ok(if is_file && inside { LibraryFile::Remove } else { LibraryFile::NotOurs })
}

/// ゴミ箱内の item を**完全削除**する（復元不可）。Paperpile の Delete permanently に相当。
/// - ゴミ箱に無い item は拒否する（MCP/CLI からの誤爆防止。必ず trash を経由させる）
/// - DB: `items` 行の DELETE で creators_index / collection_items / item_tags / notes / retraction_flags /
///   attachments（→ annotations・fulltext）が FK CASCADE で消える（`PRAGMA foreign_keys = ON`）。
///   `items_fts` は contentless_delete=1 なので rowid 指定で明示 DELETE
/// - ファイル: mode='managed'（DB 同階層 storage/ 配下）を削除し、空になった `storage/<添付key>/` も畳む。置き場の PDF
///   （[`library_file`] の 3 条件 = 置き場の `Library/` の中・名前がその添付の key・通常のファイル）も消す（置き場が見えなければ消さずに
///   `files_unreachable`）。それ以外の linked（Paperpile の Drive フォルダ・`OpenRef/All Papers`・利用者の置いた所）は**触らない**。
///   消す直前に、ほかの行が同じパスを指していない事を確かめる。DB を確定してからファイルを消す（ゴミ箱に入れるだけでは消さない）
pub fn purge(db: &Db, key: &str) -> Result<Purged> {
    // ゴミ箱の確認・添付の控え・削除を同じ IMMEDIATE の中で（確認の後に restore された item を消さない）
    let tx = db.write_tx()?;
    let (id, deleted_at): (i64, Option<String>) = tx
        .query_row("SELECT id, deleted_at FROM items WHERE key = ?1", [key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(|| CoreError::NotFound(format!("item {key}")))?;
    if deleted_at.is_none() {
        return Err(CoreError::BadInput(format!(
            "item {key} はゴミ箱に無いので完全削除できません（先にゴミ箱へ移動してください）"
        )));
    }
    // 添付の所在は DB 行を消す前に控える
    let atts: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare("SELECT mode, path, key FROM attachments WHERE item_id = ?1")?;
        let rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    tx.execute("DELETE FROM items_fts WHERE rowid = ?1", [id])?;
    tx.execute("DELETE FROM items WHERE id = ?1", [id])?;
    tx.commit()?;

    // DB が真。ファイル削除の失敗で DB を巻き戻さない（孤児として報告する）
    let root = db.storage_root();
    let mut out = Purged { key: key.to_string(), files_removed: 0, files_kept: 0, files_failed: 0, files_unreachable: 0 };
    for (mode, path, att_key) in atts {
        let p = Path::new(&path);
        let ours = mode == "managed" && root.as_deref().is_some_and(|r| p.starts_with(r));
        if !ours {
            match library_file(db, &att_key, p) {
                Ok(LibraryFile::Remove) => {
                    // ほかの行が同じファイルを指していないか（綴りの違い = NFC / NFD も同じパスとして比べる）
                    let shared = same_path_elsewhere(db, &path).unwrap_or(true);
                    if shared {
                        out.files_kept += 1; // ほかの行が同じファイルを指している
                        continue;
                    }
                    match std::fs::remove_file(p) {
                        Ok(()) => out.files_removed += 1,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => out.files_removed += 1,
                        Err(e) => {
                            eprintln!("[openref] purge {key}: 置き場の PDF を削除できません {}: {e}", p.display());
                            out.files_failed += 1;
                        }
                    }
                }
                Ok(LibraryFile::Unreachable) => out.files_unreachable += 1,
                Ok(LibraryFile::NotOurs) => out.files_kept += 1,
                Err(e) => {
                    eprintln!("[openref] purge {key}: 置き場の PDF か確かめられないので残します {}: {e}", p.display());
                    out.files_kept += 1;
                }
            }
            continue;
        }
        match std::fs::remove_file(p) {
            Ok(()) => {
                out.files_removed += 1;
                if let Some(dir) = p.parent() {
                    let _ = std::fs::remove_dir(dir); // 空でなければ失敗して残る（それで良い）
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => out.files_removed += 1,
            Err(e) => {
                eprintln!("[openref] purge {key}: managed ファイル削除失敗 {}: {e}", p.display());
                out.files_failed += 1;
            }
        }
    }
    Ok(out)
}

pub fn add_tag(db: &Db, key: &str, tag: &str) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Err(CoreError::BadInput("空のタグ".into()));
    }
    item_id(db, key)?; // 無い key ならラベルを作らずに NotFound
    let tag_id = crate::tags::ensure_tag(db, tag, None)?;
    crate::tags::attach_tag(db, key, tag_id)
}

/// 名前は add_tag と同じく前後の空白を落とし、空なら同じ BadInput。
/// 呼び手は登録表（commands.rs の remove_tag）だけで、そちらも trim して渡す（GUI は detach_tag = id・CLI は呼ばない）
pub fn remove_tag(db: &Db, key: &str, tag: &str) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Err(CoreError::BadInput("空のタグ".into()));
    }
    item_id(db, key)?; // 無い key は NotFound（無い名前は no-op）
    match crate::tags::tag_by_name(&db.conn, tag)? {
        Some((tag_id, _)) => crate::tags::detach_tag(db, key, tag_id),
        None => Ok(()),
    }
}

/// ラベルをまとめて付ける / 外す（登録表の set_tags）。全部か無か: 名前に空が 1 つでもあれば何も書かずに BadInput・
/// 無い key は NotFound（ラベルも作らない）。add の順に付けてから remove の順に外す = 両方にある名前は外れる（ラベルは残る）。
/// write_tx は入れ子にできないので add_tag / remove_tag / tags::attach_tag は呼ばず、同じ書込を 1 つの IMMEDIATE の中で行う
pub fn set_tags(db: &Db, key: &str, add: &[String], remove: &[String]) -> Result<()> {
    let add: Vec<&str> = add.iter().map(|t| t.trim()).collect();
    let remove: Vec<&str> = remove.iter().map(|t| t.trim()).collect();
    if add.iter().chain(&remove).any(|t| t.is_empty()) {
        return Err(CoreError::BadInput("空のタグ".into()));
    }
    let tx = db.write_tx()?;
    let item_id = item_id(db, key)?;
    for t in add {
        let tag_id = crate::tags::ensure_tag_conn(&tx, t, None)?;
        tx.execute("INSERT OR IGNORE INTO item_tags (item_id, tag_id) VALUES (?1, ?2)", rusqlite::params![item_id, tag_id])?;
    }
    for t in remove {
        if let Some((tag_id, _)) = crate::tags::tag_by_name(&tx, t)? {
            tx.execute("DELETE FROM item_tags WHERE item_id = ?1 AND tag_id = ?2", rusqlite::params![item_id, tag_id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn add_to_collection(db: &Db, key: &str, collection_id: i64) -> Result<()> {
    let tx = db.write_tx()?;
    add_in(db, key, collection_id)?;
    tx.commit()?;
    Ok(())
}

/// add_to_collection の中身（呼び手が write_tx を開いている）。item・フォルダの確認と INSERT。戻り値 = item id
fn add_in(db: &Db, key: &str, collection_id: i64) -> Result<i64> {
    let id = item_id(db, key)?;
    let exists: Option<i64> = db
        .conn
        .query_row(
            "SELECT id FROM collections WHERE id = ?1 AND deleted_at IS NULL",
            [collection_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(CoreError::NotFound(format!("collection {collection_id}")));
    }
    db.conn.execute(
        "INSERT OR IGNORE INTO collection_items (collection_id, item_id) VALUES (?1, ?2)",
        rusqlite::params![collection_id, id],
    )?;
    Ok(id)
}

/// フォルダの移動（MCP の move_to_collection）: `to` へ足して `from` から外す（`from` が None か `to` と同じなら足すだけ）を
/// 1 つの IMMEDIATE の中で（片方だけ効いた状態 = 両方に入った途中を、別の接続に見せない）。エラーは add_to_collection と同じ
pub fn move_to_collection(db: &Db, key: &str, to: i64, from: Option<i64>) -> Result<()> {
    let tx = db.write_tx()?;
    let id = add_in(db, key, to)?;
    if let Some(f) = from.filter(|&f| f != to) {
        tx.execute(
            "DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2",
            rusqlite::params![f, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn remove_from_collection(db: &Db, key: &str, collection_id: i64) -> Result<()> {
    let id = item_id(db, key)?;
    db.conn.execute(
        "DELETE FROM collection_items WHERE collection_id = ?1 AND item_id = ?2",
        rusqlite::params![collection_id, id],
    )?;
    Ok(())
}

/// フォルダをパスで確保する（冪等）。'Parent/Child' 可・途中の親も無ければ作る。
/// 段の照合は `collections::walk`（MCP のフォルダ指定と同じ基準 = 大小無視。大小文字違いの重複を作らない）。
/// 返り値 = (最終セグメントの collection id, 新規作成したセグメント名の列)。
pub fn ensure_collection_path(db: &Db, path: &str) -> Result<(i64, Vec<String>)> {
    // 段の無いパスは DB を読まずに決まる（ensure_path と同じ BadInput）= 書きのロックの前に返す
    if crate::collections::segments(path).next().is_none() {
        return Err(CoreError::BadInput("フォルダ名が空です".into()));
    }
    let tx = db.write_tx()?; // 段の照合と作成を同じ IMMEDIATE の中で（同名の兄弟を作らない）
    let r = crate::collections::ensure_path(&tx, None, path)?;
    tx.commit()?;
    Ok(r)
}

/// 添付書込の実際の置き場所（attach_auto の戻り値。呼び手はログ・診断表示に使う）
#[derive(Debug)]
pub enum Placement {
    /// Drive 互換レイアウトへ書いた（pdf_write_mode=drive の正常経路）
    Drive(std::path::PathBuf),
    /// managed storage へ書いた（cutover 前の既定）
    Managed(std::path::PathBuf),
    /// 置き場 `OpenCarrel/Library/All Papers/` へ書いた（`opencarrel_root` の設定あり・`mode = 'linked'`）
    Library(std::path::PathBuf),
    /// drive モード・置き場の設定ありで書けず managed へ降格した（Drive 障害時も添付は失敗させない）
    ManagedFallback { path: std::path::PathBuf, reason: String },
}

/// 添付 1 本の結果: 行 id・実体の md5・置き場所。呼び手は同じバイト列の md5 を取り直さず（重複判定・照合印）、
/// 照合印は id で書く（`pdffetch::mark_doi_check`）
#[derive(Debug)]
pub struct Attached {
    pub id: i64,
    pub md5: String,
    pub placement: Placement,
}

/// 添付の統一入口: 置き場 `opencarrel_root`（carrel_root）があればそこへ、無ければ `pdf_write_mode` 設定に従い Drive 互換レイアウトまたは
/// managed storage へ書く。
/// drive モードで書けない場合は managed へ降格して理由を返す（捕獲・OA 取得を止めない）。ファイルは 1 度だけ読む
pub fn attach_auto(db: &Db, key: &str, src: &Path) -> Result<Attached> {
    if !src.exists() {
        return Err(CoreError::NotFound(format!("file {}", src.display())));
    }
    let fname = src
        .file_name()
        .ok_or_else(|| CoreError::BadInput(format!("ファイル名が取れません: {}", src.display())))?
        .to_string_lossy()
        .to_string();
    crate::db::reject_connection_file(&db.conn, src)?;
    let bytes = std::fs::read(src)?;
    attach_auto_bytes(db, key, &fname, &bytes)
}

/// `filename` は managed へ書くときの名前。区切りを含んでも最後の成分だけを使う（storage/<添付 key>/ の外へは書かない）。
/// md5 つきの入口（[`attach_auto_with_md5`]・[`attach_auto_extracted`]）も同じ
pub fn attach_auto_bytes(db: &Db, key: &str, filename: &str, bytes: &[u8]) -> Result<Attached> {
    attach_auto_with_md5(db, key, filename, bytes, &crate::pdffetch::md5_hex(bytes))
}

/// md5 を計算済みの呼び手（取込の重複判定・捕獲）用: 同じバイト列の md5 を取り直さない。`md5` = `bytes` の 16 進 md5。
/// `filename` は最後の成分だけを使う（[`attach_auto_bytes`] と同じ）。
/// 本文の抽出もこの中（= 呼び手のロックの中）で行う。ロックの外で抽出済みなら [`attach_auto_extracted`]
pub fn attach_auto_with_md5(db: &Db, key: &str, filename: &str, bytes: &[u8], md5: &str) -> Result<Attached> {
    attach_auto_extracted(db, key, filename, bytes, md5, None)
}

/// `attach_auto_with_md5` に、ロックの外で済ませた本文の抽出（`fulltext::extract_for_index`）を渡す版。
/// 本文の行は添付の行の INSERT と同じロックの中で書く = 本文の無い添付が他の経路から見える隙・別の結果が先に入る隙は無い。
/// `text` が None・抽出元の md5 が違う（呼び手の取り違え）ときは、今までどおりここで抽出する。
/// `filename` は最後の成分だけを使う（[`attach_auto_bytes`] と同じ）
pub fn attach_auto_extracted(
    db: &Db,
    key: &str,
    filename: &str,
    bytes: &[u8],
    md5: &str,
    text: Option<&crate::fulltext::ExtractedText>,
) -> Result<Attached> {
    if bytes.is_empty() {
        return Err(CoreError::BadInput("空のファイル".into()));
    }
    // 読むだけで繋いでいる蔵書には PDF を足さない（置き場にもアプリの中にもファイルを書かない）
    crate::dbsync::ensure_writable(db)?;
    // 置き場 `OpenCarrel/` が設定されていれば、pdf_write_mode に依らずそこへ（見えなければ managed へ降格して理由を返す）。
    // 未設定なら今までどおり（carrel_root::Target::Unset）
    match crate::carrel_root::write_target(db)? {
        crate::carrel_root::Target::Unset => {}
        crate::carrel_root::Target::Library(lib) => {
            let item = item_id(db, key)?;
            let csl_s: String = db.conn.query_row("SELECT csl FROM items WHERE id = ?1", [item], |r| r.get(0))?;
            let csl: Value = serde_json::from_str(&csl_s)?;
            // 名前の末尾に添付の key を付ける = 行の key を書く前に決める
            let att_key = keys::new_key();
            return match crate::drive_layout::place_library(&lib, &csl, &att_key, bytes) {
                Ok(dest) => {
                    let att_id = insert_attachment(db, key, &att_key, "linked", &dest, md5)?;
                    index_new_attachment(db, att_id, bytes, &dest, md5, text);
                    Ok(Attached { id: att_id, md5: md5.to_string(), placement: Placement::Library(dest) })
                }
                Err(e) => {
                    // 置き場に書けない（見えない・権限が無い・読むだけのファイルシステム）= Mac 内に保存して理由を返す。
                    // 蔵書は読むだけにしない（読むだけへ落とすのは同期の回 = `_sync/` への書き込みが拒まれたときだけ）
                    let reason = format!("OpenCarrel フォルダに書けないため、新しい PDF を Mac 内に保存しました: {e}");
                    let (att_id, path) = write_managed(db, key, filename, bytes, md5, text)?;
                    Ok(Attached { id: att_id, md5: md5.to_string(), placement: Placement::ManagedFallback { path, reason } })
                }
            };
        }
        crate::carrel_root::Target::Unreachable { reason, .. } => {
            let (att_id, path) = write_managed(db, key, filename, bytes, md5, text)?;
            return Ok(Attached { id: att_id, md5: md5.to_string(), placement: Placement::ManagedFallback { path, reason } });
        }
    }
    let (id, placement) = if db.pdf_write_mode()? != "drive" {
        let (att_id, path) = write_managed(db, key, filename, bytes, md5, text)?;
        (att_id, Placement::Managed(path))
    } else {
        let item = item_id(db, key)?;
        let csl_s: String = db
            .conn
            .query_row("SELECT csl FROM items WHERE id = ?1", [item], |r| r.get(0))?;
        let csl: Value = serde_json::from_str(&csl_s)?;
        // Drive に置けなければ（mount 未検出・書込失敗）理由を添えて managed へ降格
        let placed = match crate::mount::detect() {
            None => Err("Drive mount 未検出（cutover モードだが managed へ降格）".to_string()),
            Some(mount) => crate::drive_layout::place_bytes(&mount, &csl, bytes)
                .map_err(|e| format!("Drive 書込失敗のため managed へ降格: {e}")),
        };
        match placed {
            Ok(dest) => {
                let att_id = insert_attachment(db, key, &keys::new_key(), "linked", &dest, md5)?;
                index_new_attachment(db, att_id, bytes, &dest, md5, text);
                (att_id, Placement::Drive(dest))
            }
            Err(reason) => {
                let (att_id, path) = write_managed(db, key, filename, bytes, md5, text)?;
                (att_id, Placement::ManagedFallback { path, reason })
            }
        }
    };
    Ok(Attached { id, md5: md5.to_string(), placement })
}

/// managed の添付のファイル名を 1 つの成分にする: 前後の空白を落とし、最後の成分だけを取り、制御文字を除く。
/// 残りが空・`.`・`..` なら `file.pdf`。`\` を含むほかの字は変えない（1 成分で制御文字の無い名前は今までどおり）
fn managed_file_name(filename: &str) -> String {
    let last = Path::new(filename.trim())
        .file_name()
        .map(|n| n.to_string_lossy().chars().filter(|c| !c.is_control()).collect::<String>())
        .unwrap_or_default();
    if last.trim().is_empty() || last == "." || last == ".." {
        "file.pdf".to_string()
    } else {
        last
    }
}

/// managed 添付の本体: storage/<添付key>/<filename の最後の成分> へ書き、行を入れ、手元のバイト列から本文を索引する。
/// 戻り値 = (添付行 id, 書込先)
fn write_managed(
    db: &Db,
    key: &str,
    filename: &str,
    bytes: &[u8],
    md5: &str,
    text: Option<&crate::fulltext::ExtractedText>,
) -> Result<(i64, std::path::PathBuf)> {
    item_id(db, key)?; // 無い key ならファイルを書く前に NotFound（行を入れるときに insert_attachment が tx の中で確かめ直す）
    let root = db
        .storage_root()
        .ok_or_else(|| CoreError::BadInput("in-memory DB は managed 添付不可".into()))?;
    let att_key = keys::new_key();
    let dir = root.join(&att_key);
    let name = managed_file_name(filename);
    let dest = dir.join(&name);
    // 書く先は必ず storage/<添付 key>/ の直下（名前の規則が崩れても外へは書かない）
    if dest.parent() != Some(dir.as_path()) || dest.file_name() != Some(std::ffi::OsStr::new(&name)) {
        return Err(CoreError::BadInput(format!("添付のファイル名が不正です: {filename}")));
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&dest, bytes)?;
    let att_id = insert_attachment(db, key, &att_key, "managed", &dest, md5)?;
    index_new_attachment(db, att_id, bytes, &dest, md5, text);
    Ok((att_id, dest))
}

/// 添付の行を入れる: item の確認と INSERT を同じ IMMEDIATE の中で（ファイルの書き込みは呼び手 = この外 = クラウドへの書き込みの
/// 数秒をロックに抱えない）。間に完全に削除が入ったら NotFound（外部キー違反を素で出さない。書いたファイルは残る = 前と同じ）。
/// 戻り値 = 行 id
fn insert_attachment(db: &Db, key: &str, att_key: &str, mode: &str, dest: &Path, md5: &str) -> Result<i64> {
    let tx = db.write_tx()?;
    let item = item_id(db, key)?;
    tx.execute(
        "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES (?1, ?2, 'pdf', ?3, ?4, ?5)",
        rusqlite::params![att_key, item, mode, dest.to_string_lossy(), md5],
    )?;
    let att_id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(att_id)
}

/// 入れたばかりの添付行の本文索引（失敗しても添付は成立させる）。手元のバイト列から作る = 書いたファイルを読み直さない。
/// ロックの外で抽出済み（md5 が同じ）ならそれを書くだけ・無ければここで抽出する
fn index_new_attachment(
    db: &Db,
    att_id: i64,
    bytes: &[u8],
    dest: &Path,
    md5: &str,
    text: Option<&crate::fulltext::ExtractedText>,
) {
    match text {
        Some(t) if t.md5() == md5 => crate::fulltext::store_extracted_quietly(&db.conn, att_id, t, md5),
        other => {
            if let Some(t) = other {
                eprintln!("fulltext: 添付 {att_id} に渡された抽出は別のバイト列（md5 {}）→ ここで抽出し直す", t.md5());
            }
            crate::fulltext::index_bytes_quietly(&db.conn, att_id, bytes, dest, md5)
        }
    }
}

/// `attach_auto` の Mutex 版（DB を共有する呼び手 = Tauri の attach_pdf 用）: 存在確認・DB 自身のファイルの
/// 拒否は短いロックで、ファイルの読込・md5・本文の抽出はロックの外、添付（書込・行・本文の行）だけ再ロックして行う。
/// 外側の Err は `lock` の失敗だけ
pub fn attach_auto_unlocked<G, E>(lock: impl Fn() -> std::result::Result<G, E>, key: &str, src: &Path) -> std::result::Result<Result<Attached>, E>
where
    G: std::ops::Deref<Target = Db>,
{
    let checked = (|| -> Result<String> {
        if !src.exists() {
            return Err(CoreError::NotFound(format!("file {}", src.display())));
        }
        let fname = src
            .file_name()
            .ok_or_else(|| CoreError::BadInput(format!("ファイル名が取れません: {}", src.display())))?
            .to_string_lossy()
            .to_string();
        Ok(fname)
    })();
    let fname = match checked {
        Ok(f) => f,
        Err(e) => return Ok(Err(e)),
    };
    if let Err(e) = crate::db::reject_connection_file(&lock()?.conn, src) {
        return Ok(Err(e));
    }
    let bytes = match std::fs::read(src) {
        Ok(b) => b,
        Err(e) => return Ok(Err(e.into())),
    };
    let md5 = crate::pdffetch::md5_hex(&bytes);
    let text = if bytes.is_empty() { None } else { Some(crate::fulltext::extract_for_index(&bytes, &md5, Some(src))) };
    let g = lock()?;
    Ok(attach_auto_extracted(&g, key, &fname, &bytes, &md5, text.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_file_name_is_one_component() {
        for (input, want) in [
            ("../evil.pdf", "evil.pdf"),
            ("../../evil.pdf", "evil.pdf"),
            ("/etc/passwd", "passwd"),
            ("a/b.pdf", "b.pdf"),
            ("..", "file.pdf"),
            (".", "file.pdf"),
            ("", "file.pdf"),
            ("   ", "file.pdf"),
            ("a/..", "file.pdf"),
            ("/", "file.pdf"),
            ("  paper.pdf  ", "paper.pdf"),
            ("pa\u{0}per\nx\u{7f}.pdf", "paperx.pdf"),
            ("\u{1}..", "file.pdf"),
            ("Smith 2020 - Liver MRI.pdf", "Smith 2020 - Liver MRI.pdf"),
            ("a\\b.pdf", "a\\b.pdf"),
            ("胆道 の 画像.pdf", "胆道 の 画像.pdf"),
        ] {
            assert_eq!(managed_file_name(input), want, "{input:?}");
        }
    }

    /// ラベル名の空白: add_tag / remove_tag とも前後を落とし、空なら両方 BadInput（remove_tag が黙って no-op だった非対称を揃えた）
    #[test]
    fn tag_name_blank_and_trim_are_symmetric() {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{\"title\":\"x\",\"type\":\"article-journal\"}')")
            .unwrap();
        assert!(matches!(add_tag(&db, "ITEM0001", "   "), Err(CoreError::BadInput(_))));
        assert!(matches!(remove_tag(&db, "ITEM0001", "   "), Err(CoreError::BadInput(_))));
        let names = |db: &Db| -> Vec<String> {
            crate::search::item_detail(db, "ITEM0001").unwrap().unwrap().tags.into_iter().map(|t| t.name).collect()
        };
        add_tag(&db, "ITEM0001", "  liver ").unwrap();
        assert_eq!(names(&db), ["liver"]);
        remove_tag(&db, "ITEM0001", " liver  ").unwrap();
        assert!(names(&db).is_empty());
        // 付いていない / 存在しない名前は従来どおり no-op（エラーにしない）
        remove_tag(&db, "ITEM0001", "nope").unwrap();
    }

    /// 旧い型のカタログに無かったキー（取込由来の accessed・Zotero の citation-key）は編集で消えない。
    /// カタログ内のキーは入力から外せば消え、型を変えれば旧型の欄は残らない
    #[test]
    fn update_keeps_keys_outside_old_type_catalog() {
        use serde_json::json;
        let mut db = Db::open_in_memory().unwrap();
        let old = json!({
            "type": "article-journal", "title": "T", "author": [{"family": "Kato", "given": "S"}],
            "container-title": "Radiology", "volume": "1", "PMID": "123",
            "issued": {"date-parts": [[2020]]},
            "accessed": {"date-parts": [[2024, 5, 1]]}, "citation-key": "kato2020liver",
            "custom": {"source": "zotero"}
        });
        db.conn
            .execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', ?1)", [old.to_string()])
            .unwrap();
        let get = |db: &Db| -> Value {
            let s: String = db.conn.query_row("SELECT csl FROM items WHERE key = 'ITEM0001'", [], |r| r.get(0)).unwrap();
            serde_json::from_str(&s).unwrap()
        };
        let bibkey = |db: &Db| crate::bibtex::citekey(&get(db), "ITEM0001");

        // GUI の形（その型のカタログの欄だけ・空欄は送らない）: volume を空にし、PMID を外し、title を直す
        let before_key = bibkey(&db);
        update_csl(&mut db, "ITEM0001", &json!({
            "type": "article-journal", "title": "T2", "author": [{"family": "Kato", "given": "S"}],
            "container-title": "Radiology", "issued": {"date-parts": [[2020]]}, "custom": {"subtype": "review"}
        })).unwrap();
        let c = get(&db);
        assert_eq!(c["title"], "T2");
        assert_eq!(c["accessed"], json!({"date-parts": [[2024, 5, 1]]}), "accessed は残る");
        assert_eq!(c["citation-key"], "kato2020liver", "citation-key は残る");
        assert!(c.get("volume").is_none() && c.get("PMID").is_none(), "カタログ内のキーは入力から外すと消える");
        assert_eq!(c["custom"], json!({"source": "zotero", "subtype": "review"}));
        assert_eq!(before_key, "kato2020liver");
        assert_eq!(bibkey(&db), before_key, "BibTeX の引用キーが変わらない");

        // MCP の形（get_item の csl を直して渡す）: 値を変えれば変わり、空にすれば消える
        let mut m = get(&db);
        m["citation-key"] = json!("  kato2020b ");
        m["accessed"] = json!(null);
        update_csl(&mut db, "ITEM0001", &m).unwrap();
        let c = get(&db);
        assert_eq!(c["citation-key"], "kato2020b");
        assert!(c.get("accessed").is_none(), "空値は明示の削除");

        // 型を変える: 旧型（article-journal）の欄で新型（webpage）に無いものは残らない。カタログ外の citation-key は残る
        update_csl(&mut db, "ITEM0001", &json!({
            "type": "webpage", "title": "T2", "URL": "https://example.org/x",
            "container-title": "Radiology", "issued": {"date-parts": [[2020]]}
        })).unwrap();
        let c = get(&db);
        assert_eq!(c["type"], "webpage");
        assert!(c.get("author").is_none(), "入力に無いカタログ内のキーは消える");
        assert_eq!(c["citation-key"], "kato2020b");
        // webpage の accessed（カタログ内）を入れてから article-journal へ戻すと、旧型の欄なので残らない
        let mut w = get(&db);
        w["accessed"] = json!({"date-parts": [[2025, 1, 2]]});
        update_csl(&mut db, "ITEM0001", &w).unwrap();
        assert!(get(&db).get("accessed").is_some());
        update_csl(&mut db, "ITEM0001", &json!({"type": "article-journal", "title": "T2"})).unwrap();
        let c = get(&db);
        assert!(c.get("accessed").is_none() && c.get("URL").is_none(), "旧型の欄は新型に混ざらない");
        assert_eq!(c["citation-key"], "kato2020b");
        // カタログ外でも、元の CSL に無いキーは入れられない（混入防止は従来どおり）
        update_csl(&mut db, "ITEM0001", &json!({"type": "article-journal", "title": "T2", "bogus": "x"})).unwrap();
        assert!(get(&db).get("bogus").is_none());
    }

    /// 温存は「旧い型のカタログにも新しい型のカタログにも無いキー」だけ。新しい型で欄として見えるキーは入力が正
    /// （エディタで型を変え、見えている欄を空で保存したら消える）。型を変えない編集は温存する
    #[test]
    fn update_carries_only_keys_outside_both_catalogs() {
        use serde_json::json;
        let mut db = Db::open_in_memory().unwrap();
        // article-journal のカタログに accessed は無く、webpage のカタログには有る（どちらにも citation-key は無い）
        assert!(!types::is_valid_field("article-journal", "accessed") && types::is_valid_field("webpage", "accessed"));
        assert!(!types::is_valid_field("webpage", "citation-key") && !types::is_valid_field("article-journal", "citation-key"));
        let old = json!({
            "type": "article-journal", "title": "T", "URL": "https://example.org/a",
            "accessed": {"date-parts": [[2024, 5, 1]]}, "citation-key": "kato2020liver"
        });
        let put = |db: &Db, v: &Value| {
            db.conn.execute("DELETE FROM items WHERE key = 'ITEM0001'", []).unwrap();
            db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', ?1)", [v.to_string()]).unwrap();
        };
        let get = |db: &Db| -> Value {
            let s: String = db.conn.query_row("SELECT csl FROM items WHERE key = 'ITEM0001'", [], |r| r.get(0)).unwrap();
            serde_json::from_str(&s).unwrap()
        };

        // 型を変えない編集（GUI の形 = カタログの欄だけ）: accessed も citation-key も温存
        put(&db, &old);
        update_csl(&mut db, "ITEM0001", &json!({"type": "article-journal", "title": "T2"})).unwrap();
        let c = get(&db);
        assert_eq!(c["accessed"], json!({"date-parts": [[2024, 5, 1]]}));
        assert_eq!(c["citation-key"], "kato2020liver");

        // 型を変えて、新しい型の欄（accessed）を空で保存（= 入力に無い）→ 消える。どちらの型にも無い citation-key は温存
        put(&db, &old);
        update_csl(&mut db, "ITEM0001", &json!({"type": "webpage", "title": "T", "URL": "https://example.org/a"})).unwrap();
        let c = get(&db);
        assert_eq!(c["type"], "webpage");
        assert!(c.get("accessed").is_none(), "新しい型で見えている欄は入力が正 = 空なら消える");
        assert_eq!(c["citation-key"], "kato2020liver", "新しい型にも無いキーは温存");

        // 型を変えて accessed を入力に残す（エディタが旧値を欄に読んだまま保存）→ その値で残る
        put(&db, &old);
        update_csl(&mut db, "ITEM0001", &json!({
            "type": "webpage", "title": "T", "accessed": {"date-parts": [[2024, 5, 1]]}
        })).unwrap();
        let c = get(&db);
        assert_eq!(c["accessed"], json!({"date-parts": [[2024, 5, 1]]}));
        assert_eq!(c["citation-key"], "kato2020liver");
    }

    /// 型カタログに無い `article`（1.1.0 までの GUI 取込 stub・Zotero 移行の preprint）は document として編集・保存できる
    #[test]
    fn legacy_article_type_is_edited_as_document() {
        use serde_json::json;
        let mut db = Db::open_in_memory().unwrap();
        let old = json!({
            "type": "article", "title": "Preprint", "publisher": "medRxiv", "genre": "Preprint",
            "number": "2024.01.01.1", "citation-key": "kato2024",
            "custom": {"source": "zotero"}
        });
        db.conn
            .execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', ?1)", [old.to_string()])
            .unwrap();
        let get = |db: &Db| -> Value {
            let s: String = db.conn.query_row("SELECT csl FROM items WHERE key = 'ITEM0001'", [], |r| r.get(0)).unwrap();
            serde_json::from_str(&s).unwrap()
        };
        // 型が article のまま送られても通り、document として保存される（document の欄 = publisher・genre・number はそのまま）
        update_csl(&mut db, "ITEM0001", &json!({
            "type": "article", "title": "Preprint 2", "publisher": "medRxiv", "genre": "Preprint", "number": "2024.01.01.1"
        })).unwrap();
        let c = get(&db);
        assert_eq!(c["type"], "document");
        assert_eq!(c["title"], "Preprint 2");
        assert_eq!((c["publisher"].as_str(), c["genre"].as_str(), c["number"].as_str()), (Some("medRxiv"), Some("Preprint"), Some("2024.01.01.1")));
        assert_eq!(c["citation-key"], "kato2024", "どちらの型にも無いキーは温存");
        assert_eq!(c["custom"], json!({"source": "zotero"}));

        // 旧い型が article の item を document で保存し直しても、document の欄を空にすれば消える（旧型 = document 扱い）
        update_csl(&mut db, "ITEM0001", &json!({"type": "document", "title": "Preprint 2", "publisher": "medRxiv"})).unwrap();
        let c = get(&db);
        assert!(c.get("genre").is_none() && c.get("number").is_none(), "document の欄は入力が正");

        // 温存の判定: 旧 article の item を article-journal に型を変えて保存すると、document のカタログにある genre・number は
        // 旧型の欄（article を document として扱う）なので残らない。どちらの型にも無い citation-key は温存。
        // （article をカタログに無い型として扱うと全キーが温存対象になり、genre・number も残ってしまう）
        db.conn.execute("DELETE FROM items WHERE key = 'ITEM0001'", []).unwrap();
        db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', ?1)", [old.to_string()]).unwrap();
        update_csl(&mut db, "ITEM0001", &json!({"type": "article-journal", "title": "Preprint 3"})).unwrap();
        let c = get(&db);
        assert_eq!(c["type"], "article-journal");
        assert!(c.get("genre").is_none() && c.get("number").is_none() && c.get("publisher").is_none());
        assert_eq!(c["citation-key"], "kato2024");

        // 手動作成・sanitize も同じ
        let created = create_manual(&mut db, &json!({"type": "article", "title": "New"})).unwrap();
        let s: String = db.conn.query_row("SELECT csl FROM items WHERE key = ?1", [created], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&s).unwrap()["type"], "document");
        // 未知の型は従来どおり Err
        assert!(matches!(
            update_csl(&mut db, "ITEM0001", &json!({"type": "post-weblog", "title": "x"})),
            Err(CoreError::BadInput(_))
        ));
    }
}
