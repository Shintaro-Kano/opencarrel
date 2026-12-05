//! 繋ぎ方（読むだけ / 読み書き）・書き込みが置き場に拒まれたときの読むだけへの切り替え・蔵書の編集の口の守り・この Mac の表示名。
//!
//! - 読むだけの間（`sync_gate.readonly = 1` かつ同期が入）は、蔵書の表への書き込みを DB のトリガーが断る（migration v12）=
//!   .app・CLI・MCP・connectd のどの書き込み口でも同じ文 [`READONLY_MSG`]。同期の取り込み（`applying = 1`）は断らない
//! - PDF を置き場に書く口・移行・まとめるなど、ファイルを書いてから行を入れる口は、書く前に [`ensure_writable`] で断る
//!   （断られた行のためのファイルを置き場に残さない）
//! - 読むだけになる理由は 3 つ: 利用者が選んだ・同期の回で置き場の `_sync/` が書き込みを拒んだ（[`downgrade`] = 理由を残す）・
//!   置き場の形式が新しい版（`format.json` の `write_min`）。回のたびに `sync_gate.readonly` を今の理由に揃える。
//!   PDF を置き場に書けなかったときは読むだけにしない（その PDF は Mac 内に保存する = edit の口）
//! - 置き場の履歴が別の Mac で畳まれて止まった間（`sync_state.epoch_moved`）も同じトリガーで口を閉じる（繋ぎ直すまで）。
//!   入口の断りの文は [`EPOCH_LOCK_MSG`]。置き場の世代が自分の物と分かった回（と畳む）は印を消す（当たっていない印を残さない）

use super::files;
use super::run::{self, load_state};
use crate::{CoreError, Db, Result};
use rusqlite::params;
use unicode_normalization::UnicodeNormalization;

/// 読むだけの蔵書への書き込みを断る文（DB のトリガーと同じ字。CoreError は前置きを付けずにこの文を返す）
pub const READONLY_MSG: &str = "この蔵書は読むだけで繋いでいるため変更できません";

/// 置き場の履歴が別の Mac で畳まれて止まっている蔵書への書き込みを断る文（入口で断る口。DB のトリガーは [`READONLY_MSG`]）
pub const EPOCH_LOCK_MSG: &str = "OpenCarrel フォルダの同期の履歴が別の Mac で畳まれたため、繋ぎ直すまでこの蔵書は変更できません（同期・共有タブの「繋ぎ直す…」）";

/// 蔵書の編集の口が閉じている理由
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditBlock {
    /// 読むだけで繋いでいる（選んだ・置き場が書き込みを拒んだ・置き場の形式が新しい）
    Readonly,
    /// 置き場の履歴が別の Mac で畳まれて止まっている（繋ぎ直すまで）
    Epoch,
}

impl EditBlock {
    pub fn message(self) -> &'static str {
        match self {
            EditBlock::Readonly => READONLY_MSG,
            EditBlock::Epoch => EPOCH_LOCK_MSG,
        }
    }
}

const BLOCK_SQL: &str = "SELECT g.enabled = 1 AND g.readonly = 1, s.epoch_moved <> 0 FROM sync_gate g, sync_state s WHERE g.id = 1 AND s.id = 1";

fn block_of(conn: &rusqlite::Connection) -> rusqlite::Result<Option<EditBlock>> {
    let (closed, epoch): (bool, bool) = conn.query_row(BLOCK_SQL, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(closed.then_some(if epoch { EditBlock::Epoch } else { EditBlock::Readonly }))
}

/// 今この蔵書の編集の口が閉じているか（閉じていれば理由）
pub fn edit_block(db: &Db) -> Result<Option<EditBlock>> {
    Ok(block_of(&db.conn)?)
}

/// 表示名の長さの上限（字）
pub const NAME_MAX: usize = 40;

/// 今この蔵書が読むだけか（同期が入で、読むだけの印が立っている）
pub fn readonly(db: &Db) -> Result<bool> {
    Ok(db.conn.query_row("SELECT enabled = 1 AND readonly = 1 FROM sync_gate WHERE id = 1", [], |r| r.get::<_, bool>(0))?)
}

/// 蔵書を変える口の始めに呼ぶ: 口が閉じていれば理由の文（[`READONLY_MSG`] / [`EPOCH_LOCK_MSG`]）で断る
pub fn ensure_writable(db: &Db) -> Result<()> {
    match edit_block(db)? {
        Some(b) => Err(CoreError::Conflict(b.message().into())),
        None => Ok(()),
    }
}

/// DB のファイルを読むだけで開いて [`ensure_writable`] と同じ確かめをする（自分の接続を後で開く口 = 移行の実行の始め）。
/// 開けない・同期の表が無い古い DB は書ける物として扱う（書く口がそれぞれ断る）
pub fn ensure_writable_at(path: &std::path::Path) -> Result<()> {
    let Ok(c) = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Ok(()) };
    match block_of(&c) {
        Ok(Some(b)) => Err(CoreError::Conflict(b.message().into())),
        _ => Ok(()),
    }
}

/// 編集の口の印（`sync_gate.readonly`）を `ro` に揃える（同じなら書かない = 何も変わらない回は COMMIT しない）
pub(super) fn sync_gate_readonly(db: &Db, ro: bool) -> Result<()> {
    let cur: bool = db.conn.query_row("SELECT readonly <> 0 FROM sync_gate WHERE id = 1", [], |r| r.get(0))?;
    if cur == ro {
        return Ok(());
    }
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_gate SET readonly = ?1 WHERE id = 1", [ro as i64])?;
    tx.commit()?;
    Ok(())
}

/// 置き場が書き込みを拒んだ → 読むだけに落とす（理由を残す）。戻り値 = 状態に出す文
pub(super) fn downgrade(db: &Db, why: &str) -> Result<String> {
    let msg = format!("OpenCarrel フォルダが書き込みを拒んだため、読むだけに切り替えました（{why}）");
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_state SET readonly = 1, readonly_why = ?1, stopped = ?1 WHERE id = 1", [&msg])?;
    tx.execute("UPDATE sync_gate SET readonly = 1 WHERE id = 1", [])?;
    tx.commit()?;
    eprintln!("dbsync: {msg}");
    Ok(msg)
}

/// 繋ぎ方を変える（`true` = 読むだけ・`false` = 読み書き）。読み書きに戻すと、読むだけの間に溜まった出し残しは次の回に出る。
/// 置き場の形式が新しい版なら、読み書きを選んでも読むだけのまま（状態に理由が出る）。置き場の履歴が別の Mac で畳まれて
/// 止まっている間も、繋ぎ直すまで口は閉じたまま
pub fn set_readonly(db: &Db, ro: bool) -> Result<()> {
    let format_ro = if ro {
        true
    } else {
        match run::library(db)? {
            Ok(lib) => files::read_format_full(&files::sync_dir(&lib)).is_some_and(|f| f.write_min > files::FORMAT),
            Err(_) => false,
        }
    };
    let tx = db.write_tx()?;
    tx.execute(
        "UPDATE sync_state SET readonly = ?1, readonly_why = NULL,
           stopped = CASE WHEN stopped IS NOT NULL AND stopped = readonly_why THEN NULL ELSE stopped END WHERE id = 1",
        [ro as i64],
    )?;
    let moved: bool = tx.query_row("SELECT epoch_moved <> 0 FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
    tx.execute("UPDATE sync_gate SET readonly = ?1 WHERE id = 1", [(ro || format_ro || moved) as i64])?;
    tx.commit()?;
    Ok(())
}

/// この Mac の表示名を付ける（None・空 = 既定の `Mac <ID の頭 4 桁>`）。置き場の `devices/` には次の回に書く（読むだけの間は書かない）。
/// 戻り値 = 今の表示名
pub fn set_device_name(db: &Db, name: Option<&str>) -> Result<String> {
    let name: Option<String> = name.map(|n| n.nfc().collect::<String>().trim().to_string()).filter(|n| !n.is_empty());
    if let Some(n) = &name {
        if n.chars().count() > NAME_MAX {
            return Err(CoreError::BadInput(format!("表示名は {NAME_MAX} 字までです")));
        }
        if n.chars().any(char::is_control) {
            return Err(CoreError::BadInput("表示名に制御文字は使えません".into()));
        }
    }
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_state SET device_name = ?1 WHERE id = 1", params![name])?;
    tx.commit()?;
    let st = load_state(&db.conn)?;
    Ok(name.unwrap_or_else(|| st.sync_id.as_deref().map(run::default_device_name).unwrap_or_default()))
}
