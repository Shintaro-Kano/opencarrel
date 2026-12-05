//! 置き換えて繋ぐ = この Mac の蔵書（文献・フォルダ・タグ・添付の行・注釈・ノート・保存した検索）を DB から外し、置き場の蔵書だけにして
//! 同期を入にする。2 台が同じ文献を別々に取り込んでいたときに、繋いで倍にしないための選び方。
//!
//! - 出せるのは、置き場に他の Mac の蔵書があり（下見が文献を数えられて 1 件以上）・同期が切で・同期の控え（`sync_obj`）が空
//!   （= この DB はまだ一度も同期していない）のときだけ。一度同期した DB で外すと、外した物が墓標として相手に出て、相手の蔵書を消してしまう。
//!   相手の蔵書が空・数えられないのに外すと、この Mac の蔵書が空になるだけ
//! - 順番: DB の写し（`backup/pre-replace-*`・自動では消さない = `pre-sync-` の剪定で押し出されない。取れた事を確かめる。取れなければ何も外さない）→ 同期が切のまま 1 つの書きのトランザクションで蔵書の行を外す
//!   （同期が切なのでトリガーは outbox に積まない = 相手の Mac に削除は 1 つも出ない）→ enable。外した後・enable の前で落ちたら
//!   「空の蔵書で、同期は切」= もう一度繋げば済む
//! - 外すのは DB の行だけ。PDF のファイル（アプリ内部の `storage/`・置き場の `Library/`・linked の元のファイル）は消さない・動かさない。
//!   派生物（`creators_index`・`journal_keys`・`items_fts`・`fulltext` と `fulltext_fts`・`retraction_flags`）は行と一緒に片付ける。
//!   移行の記録（`import_*`）と settings は残す

use super::run::{self, Counts, EnableReport, RemoteDevice};
use crate::{CoreError, Db, Result};
use rusqlite::Connection;
use serde::Serialize;
use std::path::PathBuf;

/// 置き換えの前の写しの名前の頭（自動では消さない）
pub const PRE_REPLACE: &str = "pre-replace-";

/// 選べない理由の符号（画面が言葉にする）: 同期が入
pub const ENABLED: &str = "enabled";
/// この DB は一度同期した（控えが空でない）
pub const SYNCED_BEFORE: &str = "synced_before";
/// 置き場に他の Mac の記録が無い
pub const NO_OTHER_MAC: &str = "no_other_mac";
/// 置き場の他の Mac の文献を数えられない・0 件
pub const REMOTE_UNKNOWN: &str = "remote_unknown";
/// 置き場が未設定・見えない
pub const NO_LIBRARY: &str = "no_library";
/// DB の写しを取る所が無い（メモリの DB）
pub const NO_BACKUP: &str = "no_backup";

/// 置き換えの結果。`Err` で返るのは外す前の失敗（何も変えていない）だけ。外した後に同期を始められなかったときは
/// `stopped` に理由を入れて `Ok` で返す（蔵書は空・同期は切・写しは `backup`）= 呼び手が「外した後で止まった」と言える
#[derive(Debug, Serialize)]
pub struct ReplaceReport {
    /// 外した物の数（外す前の手元の数）
    pub removed: Counts,
    /// 外す前の蔵書の写し
    pub backup: PathBuf,
    /// 同期を始めた結果（`stopped` のときは None）
    pub enable: Option<EnableReport>,
    /// 外した後に同期を始められなかった理由（None = 始めた）
    pub stopped: Option<String>,
}

/// 同期が切で、控えが空か（でなければ理由の符号）
fn local_block(conn: &Connection) -> rusqlite::Result<Option<&'static str>> {
    let on: i64 = conn.query_row("SELECT enabled FROM sync_gate WHERE id = 1", [], |r| r.get(0))?;
    if on == 1 {
        return Ok(Some(ENABLED));
    }
    let synced: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM sync_obj)", [], |r| r.get(0))?;
    Ok(synced.then_some(SYNCED_BEFORE))
}

/// 置き換えて繋ぐを選べない理由（None = 選べる）。`remote` = 下見が読んだ置き場の他の Mac（自分を除く）
pub(super) fn block(db: &Db, remote: &[RemoteDevice]) -> Result<Option<String>> {
    if db.app_dir().is_none() {
        return Ok(Some(NO_BACKUP.into()));
    }
    if let Some(b) = local_block(&db.conn)? {
        return Ok(Some(b.into()));
    }
    if remote.is_empty() {
        return Ok(Some(NO_OTHER_MAC.into()));
    }
    let some = remote.iter().any(|d| d.counted && d.counts.get("item").is_some_and(|n| *n > 0));
    Ok((!some).then(|| REMOTE_UNKNOWN.into()))
}

fn refuse(code: &str) -> CoreError {
    let why = match code {
        ENABLED => "この Mac は既に同期しています",
        SYNCED_BEFORE => "この Mac の蔵書は一度同期しています（外すと他の Mac の蔵書から消えてしまいます）",
        NO_OTHER_MAC => "OpenCarrel フォルダに他の Mac の蔵書がありません",
        REMOTE_UNKNOWN => "OpenCarrel フォルダの蔵書の文献を数えられないか、0 件です",
        NO_LIBRARY => "OpenCarrel フォルダが未設定か見えません",
        NO_BACKUP => "蔵書の写しを取る所がありません",
        _ => code,
    };
    CoreError::BadInput(format!("置き換えて繋げません: {why}"))
}

/// 蔵書の表と派生物を外す（呼び手のトランザクションの中・同期が切で控えが空のときだけ）。PDF のファイルには触らない
pub(super) fn remove_rows(conn: &Connection) -> Result<()> {
    if let Some(b) = local_block(conn)? {
        return Err(refuse(b));
    }
    let outbox: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))?;
    // フォルダの親子は ON DELETE を持たない = 先に親なしにする。fulltext は先に消す（トリガーが fulltext_fts を追う）。
    // 文献は全部外すので、items_fts と（本文が空になった後の）fulltext_fts は丸ごと空にする
    conn.execute_batch(
        "UPDATE collections SET parent_id = NULL WHERE parent_id IS NOT NULL;
         DELETE FROM fulltext;
         INSERT INTO fulltext_fts(fulltext_fts) VALUES('delete-all');
         DELETE FROM annotations;
         DELETE FROM notes;
         DELETE FROM attachments;
         DELETE FROM item_tags;
         DELETE FROM collection_items;
         DELETE FROM creators_index;
         DELETE FROM journal_keys;
         DELETE FROM retraction_flags;
         INSERT INTO items_fts(items_fts) VALUES('delete-all');
         DELETE FROM items;
         DELETE FROM collections;
         DELETE FROM tags;
         DELETE FROM saved_searches;",
    )?;
    // 同期の控えへ何も積んでいない事を確かめる（積んでいれば外した物が相手に削除として出うる = 巻き戻す）
    let after: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))?;
    let obj: i64 = conn.query_row("SELECT COUNT(*) FROM sync_obj", [], |r| r.get(0))?;
    if after != outbox || obj != 0 {
        return Err(CoreError::Conflict("蔵書を外す間に同期の控えが変わりました（何も外していません）".into()));
    }
    Ok(())
}

/// この Mac の蔵書を置き場の蔵書に置き換えて同期を入にする（読み書きで繋ぐ = [`enable_replace_mode`] の `readonly = false`）
pub fn enable_replace(db: &Db) -> Result<ReplaceReport> {
    enable_replace_mode(db, false)
}

/// この Mac の蔵書を置き場の蔵書に置き換えて同期を入にする。最初の取り込みは呼び手（CLI は `run`・アプリは周期の 1 回）。
/// `readonly` = 読むだけで繋ぐ（置き場に書かない）
pub fn enable_replace_mode(db: &Db, readonly: bool) -> Result<ReplaceReport> {
    let lib = match run::library(db)? {
        Ok(l) => l,
        Err(_) => return Err(refuse(NO_LIBRARY)),
    };
    run::check_enable(db, &lib, readonly)?;
    // 画面を通らない呼び手（CLI）にも同じ条件 = 下見と同じ読みで決める
    if let Some(b) = run::preview(db)?.replace_block {
        return Err(refuse(&b));
    }
    // 写しが取れた事を確かめてから外す（取れなければ何も変えずに止まる）。自動では消さない
    let backup: PathBuf = match crate::backup::snapshot(db, PRE_REPLACE, usize::MAX)? {
        Some(p) if p.is_file() => p,
        _ => return Err(refuse(NO_BACKUP)),
    };
    let tx = db.write_tx()?;
    let removed = run::local_counts(&tx)?;
    remove_rows(&tx)?;
    tx.commit()?;
    // ここから先の失敗は「外した後で止まった」（蔵書は空・同期は切 = もう一度繋げば済む）
    match hooks::after_remove(db).and_then(|()| run::enable_after_backup(db, lib, Some(backup.clone()), readonly)) {
        Ok(enable) => Ok(ReplaceReport { removed, backup, enable: Some(enable), stopped: None }),
        Err(e) => Ok(ReplaceReport { removed, backup, enable: None, stopped: Some(e.to_string()) }),
    }
}

/// 試験の口: 外した直後・enable の前で止める（その DB のパスにだけ効く）
pub(super) mod hooks {
    use crate::{CoreError, Db, Result};
    use std::path::PathBuf;
    use std::sync::Mutex;

    static STOP: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// 落とすと外れる
    #[doc(hidden)]
    pub struct StopGuard(PathBuf);

    impl Drop for StopGuard {
        fn drop(&mut self) {
            STOP.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| *p != self.0);
        }
    }

    #[doc(hidden)]
    pub fn stop_after_remove(db_path: PathBuf) -> StopGuard {
        STOP.lock().unwrap_or_else(|e| e.into_inner()).push(db_path.clone());
        StopGuard(db_path)
    }

    pub(super) fn after_remove(db: &Db) -> Result<()> {
        let hit = db.path.as_ref().is_some_and(|p| STOP.lock().unwrap_or_else(|e| e.into_inner()).contains(p));
        if hit {
            return Err(CoreError::Conflict("試験の口: 外した後で止めました".into()));
        }
        Ok(())
    }
}
