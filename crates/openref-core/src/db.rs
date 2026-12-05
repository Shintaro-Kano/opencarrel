use crate::Result;
use rusqlite::Connection;
use std::path::Path;

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Reject DB/sidecar aliases before opening a non-SQLite descriptor. Closing
/// even a read-only alias can release this process's POSIX SQLite locks.
/// This stat check does not protect against a concurrent path replacement.
pub fn reject_database_file(path: &Path, db: &Path) -> Result<()> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for suffix in ["", "-wal", "-shm"] {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        let other = match std::fs::metadata(Path::new(&name)) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            meta.dev() == other.dev() && meta.ino() == other.ino()
        };
        #[cfg(not(unix))]
        let same = { let _ = (&meta, &other); path.canonicalize()? == Path::new(&name).canonicalize()? };
        if same {
            return Err(crate::CoreError::BadInput(
                "DB・WAL・SHM は添付や結果保存先に指定できません".into(),
            ));
        }
    }
    Ok(())
}

pub fn reject_connection_file(conn: &Connection, path: &Path) -> Result<()> {
    // Includes attached databases, if a caller uses them.
    let mut stmt = conn.prepare("PRAGMA database_list")?;
    for db in stmt.query_map([], |r| r.get::<_, String>(2))? {
        let db = db?;
        if !db.is_empty() {
            reject_database_file(path, Path::new(&db))?;
        }
    }
    Ok(())
}

/// 蔵書の DB に書くトランザクションの入口 = `BEGIN IMMEDIATE`（書きのロックを先に取る）。
/// 4 つのプロセス（.app・connectd・MCP・CLI）が同じ DB を書く。deferred（`BEGIN` = 読んでから書きに上げる）は、WAL では
/// 中で先に読むと、別の書き手がいるとき busy_timeout が効かずに即 SQLITE_BUSY になる（相手が先に commit していれば BUSY_SNAPSHOT）。
/// IMMEDIATE は始めの時点で busy_timeout まで待つ。書かずに snapshot を揃えるだけの読みは deferred のままでよい
/// （行に「読むだけのトランザクション」と書く = tests/write_tx_contention.rs の検査が通す）。
/// 入れ子にはできない（外で開いていれば Err）。戻り値を commit せずに落とすと rollback
pub fn write_tx(conn: &Connection) -> Result<rusqlite::Transaction<'_>> {
    Ok(rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?)
}

pub struct Db {
    pub conn: Connection,
    /// DB ファイルパス（in-memory は None）。managed storage の位置決めに使う。
    pub path: Option<std::path::PathBuf>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?, Some(path.to_path_buf()))
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    /// DB の置き場（Application Support/OpenRef）。storage/・certs/・styles/ がこの下
    pub fn app_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.path.as_ref()?.parent()?.to_path_buf())
    }

    /// managed 添付の保存先（DB と同階層の `storage/`）
    pub fn storage_root(&self) -> Option<std::path::PathBuf> {
        Some(self.app_dir()?.join("storage"))
    }

    /// settings テーブルの読み出し（未設定は Ok(None)）。読めない（BUSY・表が無い等）は Err = 既定値へ倒すかは呼び手が決める
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    /// settings の行を消す（無ければ何もしない）。呼び手は GUI の本棚（shelf_gui.rs の `shelf_heal`）だけ = 解釈できない
    /// `shelf_workspaces` を別の鍵へ退避した後に元の鍵を消す
    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    /// 蔵書の DB に書くトランザクションを開く（`BEGIN IMMEDIATE`）。fn [`write_tx`] の Db 版
    pub fn write_tx(&self) -> Result<rusqlite::Transaction<'_>> {
        write_tx(&self.conn)
    }

    /// PDF 添付の書込先モード。'drive' = Drive 互換レイアウト / それ以外（未設定を含む）= managed storage。
    /// 読めなければ Err（黙って managed に倒すと、drive の利用者の添付が気づかれずに storage/ へ行く）
    pub fn pdf_write_mode(&self) -> Result<String> {
        Ok(self.setting("pdf_write_mode")?.unwrap_or_else(|| "managed".into()))
    }

    fn init(conn: Connection, path: Option<std::path::PathBuf>) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if current > SCHEMA_VERSION {
            return Err(too_new());
        }
        let db = Db { conn, path };
        // Preserve the old schema before any journal-mode or schema changes.
        if current > 0 && current < MIGRATIONS.len() as i64 {
            crate::backup::snapshot(&db, "pre-schema-", 5)?;
        }
        let Db { conn, path } = db;
        // journal_mode は行を返すので query で実行する（pragma_update は不可）
        // 新しい DB を 2 つのプロセスが同時に初めて開くと、WAL への切替は busy_timeout を待たずに即 BUSY になる → 5 秒まで取り直す
        let t0 = std::time::Instant::now();
        loop {
            match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
                Ok(_) => break,
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseBusy && t0.elapsed() < std::time::Duration::from_secs(5) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut db = Db { conn, path };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let current: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate() {
            let v = (i + 1) as i64;
            if v > current {
                let tx = write_tx(&self.conn)?;
                // 同じ DB を同時に開いた別のプロセスが、ロックを待つ間に移行を済ませていたら飛ばす
                let now: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
                if now > SCHEMA_VERSION {
                    return Err(too_new()); // 待つ間に新しい版のアプリが先に移行した
                }
                if now >= v {
                    continue;
                }
                if v == 12 {
                    columns_v12(&tx)?;
                }
                tx.execute_batch(sql)?;
                if v == 2 {
                    backfill_fts_v2(&tx)?;
                }
                if v == 6 {
                    backfill_journal_keys_v6(&tx)?;
                }
                if v == 7 {
                    backfill_fulltext_fts_v7(&tx)?;
                }
                if v == 10 {
                    crate::identity::create_identity_indexes(&tx)?;
                }
                tx.pragma_update(None, "user_version", v)?;
                tx.commit()?;
            }
        }
        Ok(())
    }
}

/// v12 の列（同期の読むだけ・世代・表示名）を、無い物だけ足す
fn columns_v12(conn: &Connection) -> Result<()> {
    for (table, col, decl) in [
        ("sync_gate", "readonly", "INTEGER NOT NULL DEFAULT 0"),
        ("sync_state", "readonly", "INTEGER NOT NULL DEFAULT 0"),
        ("sync_state", "readonly_why", "TEXT"),
        ("sync_state", "epoch", "TEXT"),
        ("sync_state", "epoch_pending", "TEXT"),
        ("sync_state", "device_name", "TEXT"),
        ("sync_state", "epoch_moved", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        let has: bool = conn.query_row(&format!("SELECT EXISTS (SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"), [col], |r| r.get(0))?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl};"))?;
        }
    }
    Ok(())
}

fn too_new() -> crate::CoreError {
    crate::CoreError::BadInput("この DB は新しい OpenCarrel で作成されています。対応する版を使ってください".into())
}

/// v2: FTS 再構築後の backfill（cjk 列は SQL では計算できないため Rust 側で全 item を再索引）
fn backfill_fts_v2(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id, csl FROM items")?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, csl_s) in rows {
        if let Ok(csl) = serde_json::from_str::<serde_json::Value>(&csl_s) {
            crate::ingest::index_fts(conn, id, &csl)?;
        }
    }
    Ok(())
}

/// v6: 誌名識別キー（journal_norm は Rust 側なので全 item を Rust で索引し直す）
fn backfill_journal_keys_v6(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id, csl FROM items")?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, csl_s) in rows {
        if let Ok(csl) = serde_json::from_str::<serde_json::Value>(&csl_s) {
            crate::ingest::index_journal(conn, id, &csl)?;
        }
    }
    Ok(())
}

const MIGRATIONS: &[&str] = &[
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
    SCHEMA_V9, SCHEMA_V10, SCHEMA_V11, SCHEMA_V12,
];

/// v12: 蔵書の同期を「読むだけ」で繋ぐ口と、共有用に履歴を畳む口。
/// - `sync_gate.readonly` = 今この蔵書が読むだけか（利用者が選んだ・書き込みが置き場に拒まれて落とした・置き場の形式が新しい）。
///   読むだけの間は、蔵書の表への書き込みを BEFORE トリガーが断る（4 つのプロセスのどの書き込み口でも同じ = 取り込み
///   `applying = 1` と同期が切の間は断らない）。添付の `md5`・`page_count` だけを変える更新（本文の索引が付ける派生の値）は通す
/// - `sync_state.readonly` = 利用者が選んだ繋ぎ方（1 = 読むだけ）・`readonly_why` = 書き込みが拒まれて読むだけに落とした理由
/// - `sync_state.epoch` = 繋いでいる置き場の世代（`format.json` の `epoch`）・`epoch_pending` = 畳んでいる途中の新しい世代
/// - `sync_state.device_name` = 置き場の `devices/` に書く表示名（無ければ `Mac <ID の頭 4 桁>`）
/// - `sync_state.epoch_moved` = 置き場の履歴が別の Mac で畳まれて止まっている（1 の間は `sync_gate.readonly = 1` = 繋ぎ直すまで
///   蔵書の編集の口を閉じる。0 に戻すのは繋ぎ直す・同期を入にする・置き場の世代が自分の物と分かった回と畳む）
/// - `sync_devwait` = 他の Mac の `devices/<ID>.json` が読めないまま待っている（いつから）
/// 列は `columns_v12` が先に足す（無い列だけ = 版の数を戻した DB を開き直しても落ちない）
const SCHEMA_V12: &str = r#"
CREATE TABLE IF NOT EXISTS sync_devwait (
  device TEXT PRIMARY KEY,
  since  TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS sync_ro_items_bi BEFORE INSERT ON items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_items_bu BEFORE UPDATE ON items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_items_bd BEFORE DELETE ON items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collections_bi BEFORE INSERT ON collections
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collections_bu BEFORE UPDATE ON collections
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collections_bd BEFORE DELETE ON collections
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collection_items_bi BEFORE INSERT ON collection_items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collection_items_bu BEFORE UPDATE ON collection_items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_collection_items_bd BEFORE DELETE ON collection_items
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_tags_bi BEFORE INSERT ON tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_tags_bu BEFORE UPDATE ON tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_tags_bd BEFORE DELETE ON tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_item_tags_bi BEFORE INSERT ON item_tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_item_tags_bu BEFORE UPDATE ON item_tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_item_tags_bd BEFORE DELETE ON item_tags
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_attachments_bi BEFORE INSERT ON attachments
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_attachments_bu BEFORE UPDATE ON attachments
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate) AND (new.key IS NOT old.key OR new.item_id IS NOT old.item_id OR new.kind IS NOT old.kind
    OR new.mode IS NOT old.mode OR new.path IS NOT old.path OR new.edition IS NOT old.edition
    OR new.doi_check IS NOT old.doi_check OR new.date_added IS NOT old.date_added OR new.id IS NOT old.id)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_attachments_bd BEFORE DELETE ON attachments
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_annotations_bi BEFORE INSERT ON annotations
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_annotations_bu BEFORE UPDATE ON annotations
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_annotations_bd BEFORE DELETE ON annotations
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_notes_bi BEFORE INSERT ON notes
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_notes_bu BEFORE UPDATE ON notes
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_notes_bd BEFORE DELETE ON notes
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_saved_searches_bi BEFORE INSERT ON saved_searches
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_saved_searches_bu BEFORE UPDATE ON saved_searches
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
CREATE TRIGGER IF NOT EXISTS sync_ro_saved_searches_bd BEFORE DELETE ON saved_searches
  WHEN (SELECT enabled = 1 AND applying = 0 AND readonly = 1 FROM sync_gate)
BEGIN
  SELECT RAISE(ABORT, 'この蔵書は読むだけで繋いでいるため変更できません');
END;
"#;

/// v11: 蔵書の同期（`dbsync`）の控えと、蔵書の表のトリガー。トリガーは同期が入（`sync_gate.enabled = 1`）で、取り込みの印
/// （`applying`）が立っていないときだけ outbox に「変わったかもしれない物」（種類と key）を積む = 切の間は 1 行も積まない。
/// 中間表は親の item の key を引いて積む。既にある表は作り直さない（`IF NOT EXISTS`）
const SCHEMA_V11: &str = r#"
CREATE TABLE IF NOT EXISTS sync_gate (
  id       INTEGER PRIMARY KEY CHECK (id = 1),
  enabled  INTEGER NOT NULL DEFAULT 0,
  applying INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO sync_gate (id, enabled, applying) VALUES (1, 0, 0);
CREATE TABLE IF NOT EXISTS sync_outbox (
  seq    INTEGER PRIMARY KEY AUTOINCREMENT,
  kind   TEXT NOT NULL,
  key    TEXT NOT NULL,
  at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  enable INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS sync_state (
  id             INTEGER PRIMARY KEY CHECK (id = 1),
  sync_id        TEXT,
  incarnation    TEXT,
  hlc            TEXT NOT NULL DEFAULT '0000000000000000',
  next_seq       INTEGER NOT NULL DEFAULT 1,
  published_seq  INTEGER NOT NULL DEFAULT 0,
  pack_seq       INTEGER NOT NULL DEFAULT 0,
  pending_pack   INTEGER NOT NULL DEFAULT 0,
  last_ok_at     TEXT,
  dev_written    TEXT,
  dev_written_at TEXT,
  stopped        TEXT,
  app_version    TEXT
);
INSERT OR IGNORE INTO sync_state (id) VALUES (1);
CREATE TABLE IF NOT EXISTS sync_obj (
  kind        TEXT NOT NULL,
  key         TEXT NOT NULL,
  creator     TEXT,
  born        TEXT,
  tomb_clock  TEXT,
  tomb_device TEXT,
  local       INTEGER NOT NULL DEFAULT 0,
  stuck       INTEGER NOT NULL DEFAULT 0,
  stuck_row   TEXT,
  PRIMARY KEY (kind, key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sync_field (
  kind   TEXT NOT NULL,
  key    TEXT NOT NULL,
  field  TEXT NOT NULL,
  value  TEXT NOT NULL CHECK (json_valid(value)),
  clock  TEXT NOT NULL,
  device TEXT NOT NULL,
  prev   TEXT,
  PRIMARY KEY (kind, key, field)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_sync_field_ref ON sync_field(field, value);
CREATE TABLE IF NOT EXISTS sync_out (
  seq  INTEGER NOT NULL,
  line INTEGER NOT NULL,
  body TEXT NOT NULL,
  PRIMARY KEY (seq, line)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sync_read (
  device  TEXT PRIMARY KEY,
  seq     INTEGER NOT NULL DEFAULT 0,
  retired INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS sync_wait (
  device TEXT PRIMARY KEY,
  file   TEXT NOT NULL,
  since  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_badfile (
  path  TEXT PRIMARY KEY,
  size  INTEGER NOT NULL,
  mtime INTEGER NOT NULL,
  why   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_held (
  id     INTEGER PRIMARY KEY,
  clock  TEXT NOT NULL,
  body   TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS sync_conflict (
  id          INTEGER PRIMARY KEY,
  kind        TEXT NOT NULL,
  key         TEXT NOT NULL,
  field       TEXT NOT NULL,
  lost_value  TEXT NOT NULL,
  lost_clock  TEXT NOT NULL,
  lost_device TEXT NOT NULL,
  won_clock   TEXT NOT NULL,
  won_device  TEXT NOT NULL,
  at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE TABLE IF NOT EXISTS sync_skipped (
  id     INTEGER PRIMARY KEY,
  device TEXT NOT NULL,
  file   TEXT NOT NULL,
  line   INTEGER,
  reason TEXT NOT NULL,
  head   TEXT,
  raw    TEXT,
  raw_sha TEXT,
  at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX IF NOT EXISTS idx_sync_skipped_raw ON sync_skipped(raw_sha) WHERE raw_sha IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_sync_skipped_at ON sync_skipped(device, file, line, reason);
CREATE TABLE IF NOT EXISTS sync_quarantine (
  id      INTEGER PRIMARY KEY,
  kind    TEXT NOT NULL,
  key     TEXT NOT NULL,
  creator TEXT NOT NULL,
  body    TEXT NOT NULL UNIQUE,
  at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX IF NOT EXISTS idx_sync_quarantine_key ON sync_quarantine(kind, key);
CREATE TRIGGER IF NOT EXISTS sync_items_ai AFTER INSERT ON items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('item', new.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_items_au AFTER UPDATE ON items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('item', new.key);
  INSERT INTO sync_outbox (kind, key) SELECT 'item', old.key WHERE old.key IS NOT new.key;
END;
CREATE TRIGGER IF NOT EXISTS sync_items_ad AFTER DELETE ON items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('item', old.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_collections_ai AFTER INSERT ON collections WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('collection', new.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_collections_au AFTER UPDATE ON collections WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('collection', new.key);
  INSERT INTO sync_outbox (kind, key) SELECT 'collection', old.key WHERE old.key IS NOT new.key;
END;
CREATE TRIGGER IF NOT EXISTS sync_collections_ad AFTER DELETE ON collections WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('collection', old.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_attachments_ai AFTER INSERT ON attachments WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('attachment', new.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_attachments_au AFTER UPDATE ON attachments WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('attachment', new.key);
  INSERT INTO sync_outbox (kind, key) SELECT 'attachment', old.key WHERE old.key IS NOT new.key;
END;
CREATE TRIGGER IF NOT EXISTS sync_attachments_ad AFTER DELETE ON attachments WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('attachment', old.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_annotations_ai AFTER INSERT ON annotations WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('annotation', new.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_annotations_au AFTER UPDATE ON annotations WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('annotation', new.key);
  INSERT INTO sync_outbox (kind, key) SELECT 'annotation', old.key WHERE old.key IS NOT new.key;
END;
CREATE TRIGGER IF NOT EXISTS sync_annotations_ad AFTER DELETE ON annotations WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('annotation', old.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_notes_ai AFTER INSERT ON notes WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('note', new.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_notes_au AFTER UPDATE ON notes WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('note', new.key);
  INSERT INTO sync_outbox (kind, key) SELECT 'note', old.key WHERE old.key IS NOT new.key;
END;
CREATE TRIGGER IF NOT EXISTS sync_notes_ad AFTER DELETE ON notes WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('note', old.key);
END;
CREATE TRIGGER IF NOT EXISTS sync_collection_items_ai AFTER INSERT ON collection_items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = new.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_collection_items_au AFTER UPDATE ON collection_items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = new.item_id;
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = old.item_id AND old.item_id IS NOT new.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_collection_items_ad AFTER DELETE ON collection_items WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = old.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_item_tags_ai AFTER INSERT ON item_tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = new.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_item_tags_au AFTER UPDATE ON item_tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = new.item_id;
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = old.item_id AND old.item_id IS NOT new.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_item_tags_ad AFTER DELETE ON item_tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) SELECT 'item', key FROM items WHERE id = old.item_id;
END;
CREATE TRIGGER IF NOT EXISTS sync_tags_ai AFTER INSERT ON tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('tag', new.name);
END;
CREATE TRIGGER IF NOT EXISTS sync_tags_au AFTER UPDATE ON tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('tag', new.name);
  INSERT INTO sync_outbox (kind, key) SELECT 'tag', old.name WHERE old.name IS NOT new.name;
  INSERT INTO sync_outbox (kind, key)
    SELECT 'item', i.key FROM item_tags it JOIN items i ON i.id = it.item_id
    WHERE it.tag_id = new.id AND old.name IS NOT new.name;
END;
CREATE TRIGGER IF NOT EXISTS sync_tags_ad AFTER DELETE ON tags WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('tag', old.name);
END;
CREATE TRIGGER IF NOT EXISTS sync_saved_searches_ai AFTER INSERT ON saved_searches WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('search', new.name);
END;
CREATE TRIGGER IF NOT EXISTS sync_saved_searches_au AFTER UPDATE ON saved_searches WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('search', new.name);
  INSERT INTO sync_outbox (kind, key) SELECT 'search', old.name WHERE old.name IS NOT new.name;
END;
CREATE TRIGGER IF NOT EXISTS sync_saved_searches_ad AFTER DELETE ON saved_searches WHEN (SELECT enabled = 1 AND applying = 0 FROM sync_gate)
BEGIN
  INSERT INTO sync_outbox (kind, key) VALUES ('search', old.name);
END;
"#;

/// Import provenance stays outside CSL/FTS. Target keys deliberately have no FK:
/// a purged target leaves a tombstone, preventing accidental resurrection.
const SCHEMA_V10: &str = r#"
ALTER TABLE tags ADD COLUMN import_key TEXT;
CREATE UNIQUE INDEX idx_tags_import_key ON tags(import_key) WHERE import_key IS NOT NULL;
CREATE TABLE import_sources (
  id TEXT PRIMARY KEY,
  format TEXT NOT NULL,
  date_added TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE import_runs (
  id TEXT PRIMARY KEY,
  source_id TEXT NOT NULL REFERENCES import_sources(id),
  input_sha256 TEXT NOT NULL,
  adapter_version TEXT NOT NULL,
  attachment_mode TEXT NOT NULL CHECK (attachment_mode IN ('copy','link')),
  state TEXT NOT NULL CHECK (state IN ('running','finished','cancelled','interrupted','failed')),
  input_json TEXT NOT NULL CHECK (json_valid(input_json)),
  report_json TEXT,
  backup_path TEXT,
  date_added TEXT NOT NULL DEFAULT (datetime('now')),
  date_finished TEXT
);
CREATE TABLE import_objects (
  source_id TEXT NOT NULL REFERENCES import_sources(id),
  kind TEXT NOT NULL,
  scope TEXT NOT NULL,
  object_id TEXT NOT NULL,
  target_key TEXT NOT NULL,
  raw_json TEXT NOT NULL CHECK (json_valid(raw_json)),
  content_sha256 TEXT NOT NULL,
  PRIMARY KEY (source_id,kind,scope,object_id)
);
CREATE INDEX idx_import_objects_target ON import_objects(kind,target_key);
CREATE TABLE import_results (
  run_id TEXT NOT NULL REFERENCES import_runs(id),
  ordinal INTEGER NOT NULL,
  result_json TEXT NOT NULL CHECK (json_valid(result_json)),
  PRIMARY KEY (run_id,ordinal)
);
CREATE TABLE import_files (
  run_id TEXT NOT NULL REFERENCES import_runs(id),
  key TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  staging_path TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  owns_staging INTEGER NOT NULL DEFAULT 0,
  file_device TEXT,
  file_inode TEXT,
  state TEXT NOT NULL CHECK (state IN ('planned','ready','attached','cleaned'))
);
"#;

/// v9: `attachments.doi_check` — 自動取得（pdffetch の DOI 起点連鎖）した PDF の同一性照合の結果を添付行に永続化する。
/// 'match' = 冒頭 2 頁に目的 DOI があった / 'unknown' = DOI で照合を試みたが本文に目的 DOI も別 DOI も無く、未確認のまま添付
/// （出版社が宣言した所在・`/capture/attachment`）/ NULL = 未照合（手動ドロップ・旧添付・item に DOI が無い・本文を抽出できない・
/// PMC 経路の Unknown = PMCID + json 照合で同一性が担保される）。GUI は 'unknown' のときだけ「DOI 未確認」を出す。
/// 既存の未使用列 `edition` は版種（author manuscript / 出版社版）用に予約されており意味が別なので流用しない。
/// 旧バイナリは列を参照しないので共存可（ALTER TABLE ADD COLUMN のみ）。
const SCHEMA_V9: &str = r#"
ALTER TABLE attachments ADD COLUMN doi_check TEXT;
"#;

/// v8: `INSERT OR REPLACE INTO fulltext`（v7 より前の MCP バイナリの get_or_extract が行う）への防御。
/// REPLACE が既存行を暗黙に消すとき AFTER DELETE トリガーは発火しない（recursive_triggers 既定 off）ので、
/// external content の索引に旧本文が残って壊れる（integrity-check が malformed を返す）。
/// BEFORE INSERT で「同じ attachment_id の行が既にあれば先に索引から消す」。素の INSERT が UNIQUE で失敗する場合は
/// statement ごと巻き戻るので整合は保たれる。v7 と分けたのは v7 まで適用済みの DB にも当てるため
const SCHEMA_V8: &str = r#"
CREATE TRIGGER fulltext_bi BEFORE INSERT ON fulltext
WHEN EXISTS (SELECT 1 FROM fulltext WHERE attachment_id = new.attachment_id)
BEGIN
  INSERT INTO fulltext_fts(fulltext_fts, rowid, text, cjk)
    SELECT 'delete', attachment_id, text, cjk FROM fulltext WHERE attachment_id = new.attachment_id;
END;
"#;

/// v7: 既存 fulltext 行の cjk 列を Rust で埋め（cjk_spaced は SQL では計算できない）、索引を rebuild してから
/// 同期トリガーを張る（トリガーを先に張ると UPDATE の 'delete' 命令が索引に無い旧値を消そうとして壊れる）
fn backfill_fulltext_fts_v7(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT attachment_id, text FROM fulltext")?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, text) in rows {
        if crate::model::has_cjk(&text) {
            conn.execute(
                "UPDATE fulltext SET cjk = ?1 WHERE attachment_id = ?2",
                rusqlite::params![crate::model::cjk_spaced(&text), id],
            )?;
        }
    }
    conn.execute_batch("INSERT INTO fulltext_fts(fulltext_fts) VALUES('rebuild');")?;
    conn.execute_batch(TRIGGERS_V7)?;
    Ok(())
}

/// v7: PDF 本文の全文検索（Paperpile の full-text search 相当）。
/// `fulltext_fts` は **external content**（content='fulltext'）: contentless だと `snippet()` が空を返す
/// （sqlite3 3.51 で実測）ため、抜粋を出すには本文の実体を FTS 側から読めなければならない。
/// 本文は既存の `fulltext.text` に 1 回だけ持ち、cjk 列（per-char 分かち書き。和文 PDF のみ非空）を同表に足す。
/// 索引の同期はトリガー（INSERT / DELETE / UPDATE。v8 で BEFORE INSERT も）で行うので、purge の FK CASCADE や
/// 旧バイナリの INSERT（OR REPLACE 含む・v8 以降）でも索引は追随する（旧バイナリは fulltext_fts を参照しないだけで共存可）。
/// md5 / status / detail = 再抽出スキップ判定と「空（スキャン PDF）/ 失敗」の記録（二重抽出を避ける）。
const SCHEMA_V7: &str = r#"
ALTER TABLE fulltext ADD COLUMN cjk    TEXT NOT NULL DEFAULT '';
ALTER TABLE fulltext ADD COLUMN md5    TEXT;
ALTER TABLE fulltext ADD COLUMN status TEXT NOT NULL DEFAULT 'ok';
ALTER TABLE fulltext ADD COLUMN detail TEXT;
CREATE VIRTUAL TABLE fulltext_fts USING fts5(
  text, cjk,
  content='fulltext', content_rowid='attachment_id',
  tokenize="unicode61 remove_diacritics 2"
);
"#;

const TRIGGERS_V7: &str = r#"
CREATE TRIGGER fulltext_ai AFTER INSERT ON fulltext BEGIN
  INSERT INTO fulltext_fts(rowid, text, cjk) VALUES (new.attachment_id, new.text, new.cjk);
END;
CREATE TRIGGER fulltext_ad AFTER DELETE ON fulltext BEGIN
  INSERT INTO fulltext_fts(fulltext_fts, rowid, text, cjk) VALUES ('delete', old.attachment_id, old.text, old.cjk);
END;
CREATE TRIGGER fulltext_au AFTER UPDATE ON fulltext BEGIN
  INSERT INTO fulltext_fts(fulltext_fts, rowid, text, cjk) VALUES ('delete', old.attachment_id, old.text, old.cjk);
  INSERT INTO fulltext_fts(rowid, text, cjk) VALUES (new.attachment_id, new.text, new.cjk);
END;
"#;

/// v6: 誌名識別キー `journal_keys`（item ごとに issn:… / t:<正規化誌名> を複数行）。
/// 誌名チップは「クリックした誌名のキーと同じキーを持つ item → その item の他のキー → …」と推移的に束ねて引く
/// （Paperpile の "Abdom. Radiol. (NY)" と PubMed の "Abdom Radiol (NY)"、print/electronic ISSN の違いを吸収）。
/// 旧バイナリ（v5 まで）はこのテーブルを参照しないので共存可
const SCHEMA_V6: &str = r#"
CREATE TABLE journal_keys (
  item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  key     TEXT NOT NULL,
  PRIMARY KEY (item_id, key)
);
CREATE INDEX idx_journal_keys_key ON journal_keys(key);
"#;

/// v5: settings（`pdf_write_mode` 等。旧バイナリはこのテーブルを参照しないだけで共存可）
const SCHEMA_V5: &str = r#"
CREATE TABLE settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

/// v2: items_fts に cjk 列を追加（CJK per-char 分かち書き列。和文タイトル・和文著者の部分一致用）
const SCHEMA_V2: &str = r#"
DROP TABLE IF EXISTS items_fts;
CREATE VIRTUAL TABLE items_fts USING fts5(
  title, abstract, creators, container_title, keywords, cjk,
  content='', contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2"
);
"#;

/// v3: tags に色と表示順を追加（Paperpile LABELS UX）
const SCHEMA_V3: &str = r#"
ALTER TABLE tags ADD COLUMN color TEXT;
ALTER TABLE tags ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
"#;

/// v4: annotations.kind の CHECK に 'strikethrough' を追加（注釈 v2）。
/// SQLite は CHECK 制約の変更不可 → 新テーブル作成 → INSERT SELECT（全列明示）→ 旧 DROP → RENAME。
/// annotations への FK は attachments 向きの一方向のみで、annotations を参照する他テーブル・トリガー・ビューは無い
/// （idx_annotations_attachment インデックスのみ再作成が必要）。
const SCHEMA_V4: &str = r#"
CREATE TABLE annotations_v4 (
  id            INTEGER PRIMARY KEY,
  key           TEXT NOT NULL UNIQUE,
  attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
  author        TEXT NOT NULL,
  kind          TEXT NOT NULL CHECK (kind IN ('highlight','note','underline','strikethrough')),
  color         TEXT,
  comment       TEXT,
  page          INTEGER,
  quote         TEXT,
  prefix        TEXT,
  suffix        TEXT,
  rects         TEXT,
  sort_key      TEXT,
  date_added    TEXT NOT NULL DEFAULT (datetime('now')),
  date_modified TEXT NOT NULL DEFAULT (datetime('now'))
);
INSERT INTO annotations_v4 (id, key, attachment_id, author, kind, color, comment, page, quote, prefix, suffix, rects, sort_key, date_added, date_modified)
  SELECT id, key, attachment_id, author, kind, color, comment, page, quote, prefix, suffix, rects, sort_key, date_added, date_modified
  FROM annotations;
DROP TABLE annotations;
ALTER TABLE annotations_v4 RENAME TO annotations;
CREATE INDEX idx_annotations_attachment ON annotations(attachment_id);
"#;

/// v1: CSL-JSON 正準 + 生成列 + FTS5（contentless）。
const SCHEMA_V1: &str = r#"
CREATE TABLE items (
  id              INTEGER PRIMARY KEY,
  key             TEXT NOT NULL UNIQUE,
  csl             TEXT NOT NULL CHECK (json_valid(csl)),
  item_type       TEXT    GENERATED ALWAYS AS (json_extract(csl, '$.type')) STORED,
  title           TEXT    GENERATED ALWAYS AS (json_extract(csl, '$.title')) STORED,
  year            INTEGER GENERATED ALWAYS AS (json_extract(csl, '$.issued."date-parts"[0][0]')) STORED,
  doi             TEXT    GENERATED ALWAYS AS (lower(json_extract(csl, '$.DOI'))) STORED,
  pmid            TEXT    GENERATED ALWAYS AS (json_extract(csl, '$.PMID')) STORED,
  pmcid           TEXT    GENERATED ALWAYS AS (json_extract(csl, '$.PMCID')) STORED,
  container_title TEXT    GENERATED ALWAYS AS (json_extract(csl, '$."container-title"')) STORED,
  starred         INTEGER NOT NULL DEFAULT 0,
  date_added      TEXT NOT NULL DEFAULT (datetime('now')),
  date_modified   TEXT NOT NULL DEFAULT (datetime('now')),
  deleted_at      TEXT
);
CREATE INDEX idx_items_doi  ON items(doi)  WHERE doi  IS NOT NULL;
CREATE INDEX idx_items_pmid ON items(pmid) WHERE pmid IS NOT NULL;
CREATE INDEX idx_items_year ON items(year);
CREATE INDEX idx_items_type ON items(item_type);

CREATE TABLE creators_index (
  item_id  INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  role     TEXT NOT NULL DEFAULT 'author',
  position INTEGER NOT NULL,
  family   TEXT,
  given    TEXT,
  literal  TEXT,
  PRIMARY KEY (item_id, role, position)
);
CREATE INDEX idx_creators_family ON creators_index(family);

CREATE TABLE collections (
  id         INTEGER PRIMARY KEY,
  key        TEXT NOT NULL UNIQUE,
  name       TEXT NOT NULL,
  parent_id  INTEGER REFERENCES collections(id),
  deleted_at TEXT
);
CREATE TABLE collection_items (
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  PRIMARY KEY (collection_id, item_id)
);

CREATE TABLE tags (
  id   INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
CREATE TABLE item_tags (
  item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  tag_id  INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
  PRIMARY KEY (item_id, tag_id)
);

CREATE TABLE attachments (
  id         INTEGER PRIMARY KEY,
  key        TEXT NOT NULL UNIQUE,
  item_id    INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  kind       TEXT NOT NULL DEFAULT 'pdf',
  mode       TEXT NOT NULL CHECK (mode IN ('managed','linked')),
  path       TEXT NOT NULL,
  md5        TEXT,
  page_count INTEGER,
  edition    TEXT,
  date_added TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_attachments_item ON attachments(item_id);

CREATE TABLE annotations (
  id            INTEGER PRIMARY KEY,
  key           TEXT NOT NULL UNIQUE,
  attachment_id INTEGER NOT NULL REFERENCES attachments(id) ON DELETE CASCADE,
  author        TEXT NOT NULL,
  kind          TEXT NOT NULL CHECK (kind IN ('highlight','note','underline')),
  color         TEXT,
  comment       TEXT,
  page          INTEGER,
  quote         TEXT,
  prefix        TEXT,
  suffix        TEXT,
  rects         TEXT,
  sort_key      TEXT,
  date_added    TEXT NOT NULL DEFAULT (datetime('now')),
  date_modified TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_annotations_attachment ON annotations(attachment_id);

CREATE TABLE notes (
  id            INTEGER PRIMARY KEY,
  key           TEXT NOT NULL UNIQUE,
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  author        TEXT NOT NULL,
  content_md    TEXT NOT NULL,
  date_added    TEXT NOT NULL DEFAULT (datetime('now')),
  date_modified TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE INDEX idx_notes_item ON notes(item_id);

CREATE TABLE saved_searches (
  id         INTEGER PRIMARY KEY,
  name       TEXT NOT NULL UNIQUE,
  query_json TEXT NOT NULL
);

CREATE TABLE fulltext (
  attachment_id INTEGER PRIMARY KEY REFERENCES attachments(id) ON DELETE CASCADE,
  text          TEXT NOT NULL,
  extracted_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE retraction_flags (
  item_id    INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  status     TEXT NOT NULL,
  detail     TEXT,
  source     TEXT,
  checked_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE VIRTUAL TABLE items_fts USING fts5(
  title, abstract, creators, container_title, keywords,
  content='', contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2"
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// delete_setting: 行を消す・無い鍵は何もしない・他の鍵は残る
    #[test]
    fn delete_setting_removes_only_that_key() {
        let db = Db::open_in_memory().unwrap();
        db.set_setting("a", "1").unwrap();
        db.set_setting("b", "2").unwrap();
        db.delete_setting("a").unwrap();
        db.delete_setting("a").unwrap();
        db.delete_setting("none").unwrap();
        assert_eq!(db.setting("a").unwrap(), None);
        assert_eq!(db.setting("b").unwrap().as_deref(), Some("2"));
    }

    /// v8 までの schema（旧バイナリが作った既存 DB の形）から開くと v9 で attachments.doi_check が増え、旧列はそのまま
    #[test]
    fn migration_v8_to_v9_adds_doi_check() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        for sql in &MIGRATIONS[..8] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        let cols = |c: &Connection| -> Vec<String> {
            let mut st = c.prepare("PRAGMA table_info(attachments)").unwrap();
            st.query_map([], |r| r.get::<_, String>(1)).unwrap().filter_map(|x| x.ok()).collect()
        };
        assert!(!cols(&conn).iter().any(|c| c == "doi_check"), "v8 には無い列");
        let db = Db::init(conn, None).unwrap();
        let v: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let c = cols(&db.conn);
        assert!(c.iter().any(|x| x == "doi_check"));
        for keep in ["id", "key", "item_id", "kind", "mode", "path", "md5", "page_count", "edition", "date_added"] {
            assert!(c.iter().any(|x| x == keep), "{keep} が残っている");
        }
        // 既定は NULL
        db.conn
            .execute(
                "INSERT INTO items (key, csl) VALUES ('K1', '{\"title\":\"t\"}')",
                [],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO attachments (key, item_id, kind, mode, path) VALUES ('A1', 1, 'pdf', 'managed', '/x.pdf')",
                [],
            )
            .unwrap();
        let mark: Option<String> = db
            .conn
            .query_row("SELECT doi_check FROM attachments WHERE key = 'A1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mark, None);
    }


    /// v10 の DB（旧バイナリの形）から開くと v11 で同期の表とトリガーが増え、同期は切・何も積まない・蔵書の行はそのまま
    #[test]
    fn migration_v10_to_v11_adds_sync_tables_off() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        for sql in &MIGRATIONS[..10] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 10).unwrap();
        conn.execute("INSERT INTO items (key, csl) VALUES ('K1', '{\"title\":\"t\"}')", []).unwrap();
        let db = Db::init(conn, None).unwrap();
        let v: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let (en, ap): (i64, i64) = db.conn.query_row("SELECT enabled, applying FROM sync_gate", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((en, ap), (0, 0));
        db.conn.execute("UPDATE items SET starred = 1 WHERE key = 'K1'", []).unwrap();
        db.conn.execute("INSERT INTO tags (name) VALUES ('x')", []).unwrap();
        let n: i64 = db.conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "同期が切の間は積まない");
        let title: String = db.conn.query_row("SELECT title FROM items WHERE key = 'K1'", [], |r| r.get(0)).unwrap();
        assert_eq!(title, "t");
        // 入にすると積む・取り込みの印が立つと積まない
        db.conn.execute("UPDATE sync_gate SET enabled = 1", []).unwrap();
        db.conn.execute("UPDATE items SET starred = 0 WHERE key = 'K1'", []).unwrap();
        db.conn.execute("UPDATE sync_gate SET applying = 1", []).unwrap();
        db.conn.execute("UPDATE items SET starred = 1 WHERE key = 'K1'", []).unwrap();
        let rows: Vec<(String, String)> = db
            .conn
            .prepare("SELECT kind, key FROM sync_outbox ORDER BY seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows, vec![("item".to_string(), "K1".to_string())]);
        let idx: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN ('idx_sync_skipped_raw', 'idx_sync_skipped_at')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(idx, 2, "飛ばした行の重複の検査の索引");
        // 重複の検査の 2 つ（場所・字の sha256）が、どちらも表を走査しない（値は実際と同じく束ねて渡す）
        for (what, sql) in [
            ("場所", "SELECT 1 FROM sync_skipped WHERE device = ?1 AND file = ?2 AND line IS ?3 AND reason = ?4"),
            ("字の sha256", "SELECT 1 FROM sync_skipped WHERE raw_sha = ?1"),
        ] {
            let mut st = db.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let n = st.parameter_count();
            let args: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let plan: Vec<String> = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert!(plan.iter().all(|p| !p.starts_with("SCAN")), "重複の検査（{what}）が表を走査する: {plan:?}");
            assert!(plan.iter().any(|p| p.contains("idx_sync_skipped")), "重複の検査（{what}）が索引を使わない: {plan:?}");
        }
    }

    /// 最新の版の DB で、同期する表の全部に AFTER INSERT / UPDATE / DELETE のトリガーがある（表を作り直して黙って消えない）
    #[test]
    fn sync_triggers_cover_every_synced_table() {
        let db = Db::open_in_memory().unwrap();
        for t in crate::dbsync::SYNCED_TABLES {
            for ev in ["INSERT", "UPDATE", "DELETE"] {
                let n: i64 = db
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1
                         AND sql LIKE '%AFTER ' || ?2 || ' ON%' AND sql LIKE '%INTO sync_outbox%'",
                        [t, ev],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(n >= 1, "{t} に AFTER {ev} の同期のトリガーが無い");
            }
        }
    }

    /// 外部キーの連鎖で消える子の行もトリガーが走る（item を消すと所属・添付・注釈・ノートが積まれる）
    #[test]
    fn cascade_delete_fires_child_triggers() {
        let db = Db::open_in_memory().unwrap();
        let c = &db.conn;
        c.execute_batch(
            "INSERT INTO items (key, csl) VALUES ('I1', '{}');
             INSERT INTO attachments (key, item_id, mode, path) VALUES ('A1', 1, 'linked', '/x.pdf');
             INSERT INTO annotations (key, attachment_id, author, kind) VALUES ('N1', 1, 'me', 'note');
             INSERT INTO notes (key, item_id, author, content_md) VALUES ('M1', 1, 'me', 'x');
             UPDATE sync_gate SET enabled = 1;
             DELETE FROM items WHERE key = 'I1';",
        )
        .unwrap();
        let mut got: Vec<String> = c
            .prepare("SELECT kind || ':' || key FROM sync_outbox")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        got.sort();
        got.dedup();
        assert_eq!(got, vec!["annotation:N1", "attachment:A1", "item:I1", "note:M1"]);
    }

    fn tmp_path(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("openref-dbopen-{tag}-{}-{}", std::process::id(), crate::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("openref.sqlite");
        (dir, p)
    }

    /// WAL の DB を版 v まで作る（v = 0 は空）
    fn make_at(path: &std::path::Path, v: usize) {
        let c = Connection::open(path).unwrap();
        let _: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        for sql in &MIGRATIONS[..v] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", v as i64).unwrap();
    }

    /// N 本のスレッドが Barrier で揃って Db::open する。全部 Ok で、版は SCHEMA_VERSION
    fn open_together(path: &std::path::Path, n: usize) {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(n));
        let hs: Vec<_> = (0..n)
            .map(|_| {
                let (b, p) = (barrier.clone(), path.to_path_buf());
                std::thread::spawn(move || {
                    b.wait();
                    Db::open(&p).map(|db| db.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap())
                })
            })
            .collect();
        for h in hs {
            match h.join().unwrap() {
                Ok(v) => assert_eq!(v, SCHEMA_VERSION),
                Err(e) => panic!("同時に開いた Db::open が失敗した: {e:?}"),
            }
        }
    }

    /// 古い DB（版 0 / 途中の版 8）を複数のプロセスが同時に開いても、後の方は先の方の移行を待ち、移行し直さない
    /// （tx の中の user_version の読み直しが無いと "table items already exists" などで落ちる）
    #[test]
    fn concurrent_open_migrates_once() {
        for v in [0, 8] {
            for round in 0..5 {
                let (dir, p) = tmp_path(&format!("mig{v}-{round}"));
                make_at(&p, v);
                open_together(&p, 8); // 8 = 版 8 を見た各本が取る pre-schema の写しが剪定の keep 5 を超える
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    /// まだ無い DB を複数のプロセスが同時に初めて開いても、WAL への切替で BUSY にならない
    /// （取り直しが無いと即 "database is locked"。窓が狭いので回数を重ねる。本数は 8 = 途中の版を見た各本が pre-schema の写しを取り、
    /// 剪定の keep 5 を超える = 別の本の剪定が取ったばかりの写しを消しても、open は失敗しない）
    #[test]
    fn concurrent_first_open_of_new_file() {
        for round in 0..150 {
            let (dir, p) = tmp_path(&format!("new-{round}"));
            open_together(&p, 8);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// 移行のロックを待つ間に、新しい版のアプリが先に移行した DB は開かない（新しすぎる DB を拒む検査をすり抜けない）
    #[test]
    fn newer_migration_while_waiting_is_rejected() {
        let (dir, p) = tmp_path("newer");
        make_at(&p, 8);
        let (tx, rx) = std::sync::mpsc::channel();
        let p2 = p.clone();
        let h = std::thread::spawn(move || {
            let c = Connection::open(&p2).unwrap();
            c.execute_batch("BEGIN IMMEDIATE").unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
            c.execute_batch("COMMIT").unwrap();
        });
        rx.recv().unwrap();
        let r = Db::open(&p);
        h.join().unwrap();
        match r {
            Err(crate::CoreError::BadInput(m)) => assert!(m.contains("新しい OpenCarrel"), "{m}"),
            Err(e) => panic!("新しすぎる DB の Err のはず: {e:?}"),
            Ok(_) => panic!("待つ間に新しい版へ移行された DB を開いてしまった"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
