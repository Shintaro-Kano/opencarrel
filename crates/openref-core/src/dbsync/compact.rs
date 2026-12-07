//! 共有用に履歴を畳む（`compact`）と、畳まれた置き場に繋ぎ直す（`rejoin`）。
//!
//! 畳む = 置き場の `_sync/` を「今の蔵書だけの pack 1 本」から始め直す。消したメモ・上書きされた値・墓標・飛ばした行・隔離・
//! 前の log と pack・退いた Mac の記録を置き場からも手元の控えからも消す（共有した相手に見えない）。
//!
//! 1. 同期が入・読み書き・置き場が見える・世代が自分の物、を確かめる。ゴミ箱が空でなければ断る（`empty_trash` で完全に削除してから畳む）
//! 2. DB の写し（`backup/pre-compact-*`）→ 同期を 1 回回して揃える（他の Mac の分を取り込み、手元の分を出す）
//! 3. 回の排他を取り、新しい世代を `sync_state.epoch_pending` に覚えてから `format.json` を
//!    `{"format":2,"read_min":1,"write_min":2,"epoch":"<新しい世代>"}` で置き換える
//!    = 他の Mac は次の回に世代の違いを見て、読みも書きもせずに止まる（繋ぎ直すまで）。`write_min = 2` = 世代を知らない古い版は読むだけ
//! 4. [`finish`]: `_sync/` の `format.json` 以外を全部消す → 控えを今の姿だけにする（墓標・生きていない物・外れた所属・
//!    上書きされた変更・保留・隔離・飛ばした行・読んだ番号・出し残しを消し、値の `prev` を外す）→ 新しい同期用の ID で pack 1 を出し、
//!    `devices/` を書く → 置き場に前の物が残っていないかを数える（残っていれば `leftovers`）
//!
//! 3 の置き換えが失敗を返しても、`format.json` を読み直して自分の世代が載っていれば 4 へ進む（別の世代なら何も畳んでいない =
//! 覚えた世代を忘れる。読めなければ覚えた世代を残す = 次の回が読み直し、自分の世代なら 4 を終え、前の世代のままなら忘れる）。
//! 畳む途中で置き場が書き込みを拒んだ（権限・読むだけのファイルシステム）ときは [`WRITE_REFUSED_HEAD`] の文で断る
//! （読むだけに落とすのは同期の回 = ここでは落とさない）。
//! 世代を読めないことは別の世代の証拠にしない（覚えた世代を忘れず・止まった印を立てず・消す前なら何も消さず、次の回に任せる）。
//! 置き場の世代が自分の覚えた畳む途中の世代のときに畳むを押し直すと、止まった印を立てずに断る（次の回が 4 を終える）。
//! 回は、置き場の世代が自分の物と分かれば止まった印（`epoch_moved`）を消す（当たっていない印が残らない）。
//! 4 で出した pack 1 や `devices/` が、記録の後に置き場から消えても（同時に畳んだ別の Mac の消す・出し直しで諦めた・失敗の後に
//! 世代を読めなかった）、次の回が自分の出した物を番号で確かめて出し直す（`run` の 5.）= 新しい世代が空のまま残らない。
//! 4 は消す前と、消した後に失敗したときに置き場の世代を読み直し、別の Mac が同時に畳んで世代が替わっていれば
//! 何も消さずに（消した後なら残りをせずに）`EPOCH_MOVED` で止まる（繋ぎ直す側に回る）。
//! 3 と 4 の間で落ちても、次の回（`run`）が `epoch_pending` と置き場の世代が同じことを見て 4 を終える。
//! 畳む前に他の Mac がまだ置き場に出していなかった変更は、新しい世代には入らない（その Mac は繋ぎ直すと置き場の蔵書に置き換わる）。
//! 新しい世代の log と pack の頭の行は世代を持ち、世代の違う物は読まない（畳む前の Mac が後から置いたファイルを混ぜない）。
//!
//! 繋ぎ直す = この Mac の同期の控えを全部捨て、蔵書の行を外して（置き換えて繋ぐと同じ = PDF のファイルは消さない・前に
//! `backup/pre-rejoin-*`）、新しい世代の置き場に繋ぐ。繋ぎ方（読むだけ / 読み書き）は前のまま。この Mac がまだ置き場に
//! 出していなかった変更は入らない（写しにだけ残る）= 確かめの前に [`rejoin_preview`] がその数を出す

use super::access;
use super::engine;
use super::files;
use super::replace::{self, ReplaceReport};
use super::run::{self, load_state, RunReport, EPOCH_MOVED};
use super::wire::Ctx;
use crate::{CoreError, Db, Result};
use rusqlite::params;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// 畳む前の写しの名前の頭
pub const PRE_COMPACT: &str = "pre-compact-";
/// 繋ぎ直す前の写しの名前の頭（自動では消さない）
pub const PRE_REJOIN: &str = "pre-rejoin-";

/// 試験のための差し込み口。`after_format` = 世代を置いた直後に呼ぶ（別の Mac が同時に畳んだ形・読めない形を作る）・
/// `format_err` = 置けたのに失敗を返した形を作る・`stop_after_format` = 世代を置いた直後で落ちた形を作る・
/// `after_publish` = 畳んだ後の pack と `devices/` を出した直後に呼ぶ（別の Mac の消すに巻き込まれた形を作る）・
/// `stop_after_publish` = 出した直後で落ちた形を作る
#[doc(hidden)]
#[derive(Default)]
pub struct CompactHooks {
    pub after_format: Option<Box<dyn Fn(&Path)>>,
    pub format_err: bool,
    pub stop_after_format: bool,
    pub after_publish: Option<Box<dyn Fn(&Path)>>,
    pub stop_after_publish: bool,
}

#[derive(Debug, Default, Clone)]
pub struct CompactOptions {
    /// ゴミ箱の文献とフォルダを完全に削除してから畳む（ゴミ箱が空でないときに要る）
    pub empty_trash: bool,
}

#[derive(Debug, Serialize)]
pub struct CompactReport {
    /// 畳む前の DB の写し（メモリの DB は None）
    pub backup: Option<PathBuf>,
    /// 完全に削除したゴミ箱の文献・フォルダの数
    pub purged_items: usize,
    pub purged_collections: usize,
    /// 新しい同期用の ID と置き場の世代
    pub sync_id: String,
    pub epoch: String,
    /// 置き場の `_sync/` から消したファイルの数
    pub removed: usize,
    /// 消せずに残った前の物（`_sync/` からの相対パス）。空 = 置き場には今の姿だけ
    pub leftovers: Vec<String>,
}

/// この Mac が前に始めた畳むの途中で、置き場の世代はもう新しい物
const PENDING: &str = "前に始めた畳むの途中です。同期を 1 回回すと畳み終えます（もう一度畳む必要はありません）";

fn refuse(why: &str) -> CoreError {
    CoreError::BadInput(format!("履歴を畳めません: {why}"))
}

/// 共有用に履歴を畳む（上の 1〜4）
pub fn compact(db: &Db, opts: &CompactOptions) -> Result<CompactReport> {
    compact_with(db, opts, &CompactHooks::default())
}

#[doc(hidden)]
pub fn compact_with(db: &Db, opts: &CompactOptions, hooks: &CompactHooks) -> Result<CompactReport> {
    // 置き場が書き込みを拒んだ（権限・読むだけのファイルシステム）= 同期の回の読むだけへの切り替えと同じ言葉で断る
    // （ここでは読むだけに落とさない = 次の同期の回が出すときに拒まれれば、その回が落とす）
    compact_inner(db, opts, hooks).map_err(|e| if run::is_refused(&e) { CoreError::Conflict(write_refused_text(run::refused_detail(&e))) } else { e })
}

/// 畳む途中で置き場が書き込みを拒んだときの文の頭と結び（画面は頭と結びを訳し、間の理由はそのまま出す）
pub const WRITE_REFUSED_HEAD: &str = "OpenCarrel フォルダが書き込みを拒んだため、履歴を畳めませんでした";
pub const WRITE_REFUSED_TAIL: &str = "このフォルダに書き込めるようにしてから、もう一度畳んでください";

fn write_refused_text(why: &str) -> String {
    format!("{WRITE_REFUSED_HEAD}（{why}）。{WRITE_REFUSED_TAIL}")
}

/// 畳むの断りが「置き場が書き込みを拒んだ」なら、その理由（OS の文）
pub fn write_refused_reason(e: &CoreError) -> Option<&str> {
    let CoreError::Conflict(m) = e else { return None };
    m.strip_prefix(WRITE_REFUSED_HEAD)?.strip_prefix('（')?.strip_suffix(WRITE_REFUSED_TAIL)?.strip_suffix("）。")
}

fn compact_inner(db: &Db, opts: &CompactOptions, hooks: &CompactHooks) -> Result<CompactReport> {
    if !run::enabled(db)? {
        return Err(refuse("同期が切です"));
    }
    let lib = run::library(db)?.map_err(|(_, why)| refuse(&why))?;
    let sd = files::sync_dir(&lib);
    let fmt = files::read_format_full(&sd).ok_or_else(|| refuse("OpenCarrel フォルダの _sync/format.json が見えません"))?;
    if fmt.write_min > files::FORMAT || fmt.read_min > files::FORMAT {
        return Err(refuse("OpenCarrel フォルダの同期の形式が新しい版のものです（アプリを更新してください）"));
    }
    let st0 = load_state(&db.conn)?;
    if fmt.epoch != st0.epoch {
        // 置き場の世代が、この Mac が前に始めた畳むの物 = 次の回が畳み終える（別の Mac に畳まれたのではない）
        if st0.epoch_pending.is_some() && st0.epoch_pending == fmt.epoch {
            return Err(refuse(PENDING));
        }
        run::mark_epoch_moved(db)?;
        return Err(refuse(EPOCH_MOVED));
    }
    if st0.epoch_moved {
        // 置き場の世代はこの Mac の物 = 止まった印は当たっていない（消して口を今の繋ぎ方に戻す）
        run::clear_epoch_moved(db, st0.readonly)?;
    }
    if access::readonly(db)? {
        return Err(refuse("読むだけで繋いでいます"));
    }
    let (ti, tc): (i64, i64) = db.conn.query_row(
        "SELECT (SELECT COUNT(*) FROM items WHERE deleted_at IS NOT NULL), (SELECT COUNT(*) FROM collections WHERE deleted_at IS NOT NULL)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if ti + tc > 0 && !opts.empty_trash {
        return Err(refuse(&format!(
            "ゴミ箱に文献 {ti} 件・フォルダ {tc} 件があります（ゴミ箱の物も共有の相手に見えるため、完全に削除してから畳みます）"
        )));
    }
    let backup = crate::backup::snapshot(db, PRE_COMPACT, 3)?;
    let (purged_items, purged_collections) = if opts.empty_trash { empty_trash(db)? } else { (0, 0) };
    // 揃える（他の Mac の分を取り込み・手元の分を出す）
    let start = fmt.epoch.clone();
    let r = run::run(db).map_err(|e| raced(db, &sd, start.as_deref(), None, e))?;
    if r.reason.as_deref() == Some(EPOCH_MOVED) {
        return Err(refuse(EPOCH_MOVED));
    }
    if r.state != "ok" {
        return Err(refuse(&format!("同期を揃えられません（{}）", r.reason.unwrap_or(r.state))));
    }
    let Some(_lock) = run::try_lock(db)? else {
        return Err(refuse("別のプロセスが同期しています。少し待ってからやり直してください"));
    };
    let st = load_state(&db.conn)?;
    let me = st.sync_id.clone().ok_or_else(|| refuse("同期用の ID がありません"))?;
    let epoch = crate::util::random_hex();
    {
        let tx = db.write_tx()?;
        tx.execute("UPDATE sync_state SET epoch_pending = ?1 WHERE id = 1", [&epoch])?;
        tx.commit()?;
    }
    let body = serde_json::json!({ "format": files::FORMAT, "read_min": files::BASE_FORMAT, "write_min": files::FORMAT, "epoch": epoch }).to_string();
    let mut placed = run::put_over(db, &sd.join("tmp").join(&me), &sd.join("format.json"), body.as_bytes());
    if placed.is_ok() {
        if let Some(f) = &hooks.after_format {
            f(&sd);
        }
        if hooks.format_err {
            placed = Err(CoreError::Io(std::io::Error::other("試験: 置けたのに失敗を返した")));
        }
        if hooks.stop_after_format {
            return Err(refuse("試験: 世代を置いた直後で止めた"));
        }
    }
    if let Err(e) = placed {
        // 失敗を返しても置けていることがある（クラウドの応答の取り違え）= 読み直して自分の世代が載っていれば続ける。
        // 別の世代が載っていれば何も畳んでいない（覚えた世代を忘れる）。読めなければ覚えた世代を残す
        // （次の回が読み直し、自分の世代なら畳み終え、前の世代のままなら忘れる）
        match files::read_format_full(&sd).map(|f| f.epoch) {
            Some(now) if now.as_deref() == Some(epoch.as_str()) => {}
            Some(_) => {
                forget_pending(db, &epoch)?;
                return Err(raced(db, &sd, start.as_deref(), None, e));
            }
            None => {
                return Err(refuse(&format!(
                    "新しい世代を置けたかを確かめられません（{e}）。次の同期の回で確かめ、置けていれば畳み終えます"
                )));
            }
        }
        eprintln!("dbsync: format.json の置き換えは失敗を返しましたが、新しい世代が載っているので畳むのを続けます: {e}");
    }
    let (removed, leftovers) = match finish(db, &sd, &lib, &epoch, crate::dbsync::clock::now_ms(), Some(hooks)) {
        Ok(x) => x,
        Err(e) if run::is_epoch_moved(&e) => {
            run::mark_epoch_moved(db)?;
            return Err(refuse(EPOCH_MOVED));
        }
        Err(e) if is_unreadable(&e) => return Err(refuse(UNREADABLE)),
        Err(e) => return Err(raced(db, &sd, start.as_deref(), Some(&epoch), e)),
    };
    let sync_id = load_state(&db.conn)?.sync_id.unwrap_or_default();
    Ok(CompactReport { backup, purged_items, purged_collections, sync_id, epoch, removed, leftovers })
}

/// 畳む途中の生の失敗を、置き場の世代を読み直して言い直す。世代が畳む前の物でも自分が置いた物でもない = 別の Mac が
/// 先に畳んで置き場を消した（その手の下で読み書きが失敗した）→ 止まって繋ぎ直す側に回る。それ以外の失敗はそのまま返す
fn raced(db: &Db, sd: &Path, start: Option<&str>, mine: Option<&str>, e: CoreError) -> CoreError {
    if matches!(e, CoreError::BadInput(_)) {
        return e;
    }
    let Some(now) = files::read_format_full(sd).map(|f| f.epoch) else { return e };
    if now.as_deref() == start || (mine.is_some() && now.as_deref() == mine) {
        return e;
    }
    eprintln!("dbsync: 畳む途中で置き場の世代が別の Mac の物に替わりました: {e}");
    if let Err(e2) = run::mark_epoch_moved(db) {
        return e2;
    }
    if let Some(m) = mine {
        if let Err(e2) = forget_pending(db, m) {
            return e2;
        }
    }
    refuse(EPOCH_MOVED)
}

/// ゴミ箱の文献とフォルダを完全に削除する（文献は普段の完全に削除の口 = 置き場の PDF も消える）
fn empty_trash(db: &Db) -> Result<(usize, usize)> {
    let keys: Vec<String> =
        db.conn.prepare("SELECT key FROM items WHERE deleted_at IS NOT NULL ORDER BY id")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for k in &keys {
        crate::edit::purge(db, k)?;
    }
    let ids: Vec<i64> =
        db.conn.prepare("SELECT id FROM collections WHERE deleted_at IS NOT NULL ORDER BY id")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut n = 0;
    for id in ids {
        match crate::collections::delete_collection(db, id) {
            Ok(m) => n += m,
            Err(CoreError::NotFound(_)) => {} // 先に消した親のフォルダと一緒に消えた
            Err(e) => return Err(e),
        }
    }
    Ok((keys.len(), n))
}

/// 控えを今の姿だけにする SQL（同じトランザクションの中で、差を全部出した後に流す）
const RESET_SQL: &str = "
DELETE FROM sync_outbox;
DELETE FROM sync_out;
DELETE FROM sync_field WHERE EXISTS (SELECT 1 FROM sync_obj o WHERE o.kind = sync_field.kind AND o.key = sync_field.key
  AND (o.tomb_clock IS NOT NULL OR (o.born IS NULL AND o.kind NOT IN ('tag', 'search'))));
DELETE FROM sync_obj WHERE tomb_clock IS NOT NULL OR (born IS NULL AND kind NOT IN ('tag', 'search'));
CREATE TEMP TABLE IF NOT EXISTS compact_dead (kind TEXT NOT NULL, key TEXT NOT NULL);
DELETE FROM temp.compact_dead;
INSERT INTO temp.compact_dead (kind, key)
  SELECT DISTINCT f.kind, f.key FROM sync_field f WHERE f.kind IN ('tag', 'search') AND NOT EXISTS
    (SELECT 1 FROM sync_field a WHERE a.kind = f.kind AND a.key = f.key AND a.field = 'alive' AND a.value = 'true');
DELETE FROM sync_field WHERE EXISTS (SELECT 1 FROM temp.compact_dead d WHERE d.kind = sync_field.kind AND d.key = sync_field.key);
DELETE FROM sync_obj WHERE EXISTS (SELECT 1 FROM temp.compact_dead d WHERE d.kind = sync_obj.kind AND d.key = sync_obj.key);
DROP TABLE temp.compact_dead;
DELETE FROM sync_field WHERE (field LIKE 'tag:%' OR field LIKE 'col:%') AND value = 'false';
DELETE FROM sync_field WHERE field LIKE 'csl.%' AND value = 'null';
UPDATE sync_field SET prev = NULL WHERE prev IS NOT NULL;
DELETE FROM sync_conflict;
DELETE FROM sync_held;
DELETE FROM sync_quarantine;
DELETE FROM sync_skipped;
DELETE FROM sync_read;
DELETE FROM sync_wait;
DELETE FROM sync_badfile;
DELETE FROM sync_devwait;
";

/// 畳むの後半（上の 4）。回の排他を持った呼び手から呼ぶ（`compact`・世代が `epoch_pending` と同じときの `run`）。
/// 戻り値 = 消したファイルの数・消せずに残った前の物
pub(super) fn finish(db: &Db, sd: &Path, lib: &Path, epoch: &str, now: i64, hooks: Option<&CompactHooks>) -> Result<(usize, Vec<String>)> {
    // 別の Mac が同時に畳むと、置き場の世代は後から置いた方の物になる。負けた側は EPOCH_MOVED で止まり（繋ぎ直す側に回る）、
    // 勝った側は、出した物（または出す途中のフォルダ）が負けた側の消すに巻き込まれて消えていれば、消して出し直す
    // 世代が読めないときは別の世代の証拠にしない = 覚えた世代を忘れず・止まった印を立てず・（消す前なら）何も消さずに、
    // 読めるようになった次の回に任せる
    let mut tries = 0;
    loop {
        tries += 1;
        // 消す前に、置き場の世代がまだ自分の畳んだ物かを読み直す（替わっていれば何も消さずに止まる）
        match seen(sd, epoch) {
            Seen::Mine => {}
            Seen::Other => {
                forget_pending(db, epoch)?;
                return Err(run::epoch_moved());
            }
            Seen::Unreadable => return Err(CoreError::Conflict(UNREADABLE.into())),
        }
        let e = match finish_inner(db, sd, lib, epoch, now, hooks) {
            Err(e) if !run::is_epoch_moved(&e) => e,
            r => return r,
        };
        match seen(sd, epoch) {
            Seen::Other => {
                // 消した後の失敗（置き場のファイルが手の下で消えた・替わった）で世代が替わっていた = 負けた側
                eprintln!("dbsync: 畳む途中で置き場の世代が別の Mac の物に替わりました: {e}");
                forget_pending(db, epoch)?;
                return Err(run::epoch_moved());
            }
            Seen::Unreadable => {
                eprintln!("dbsync: 畳む途中の失敗の後、置き場の世代を読めません: {e}");
                return Err(CoreError::Conflict(UNREADABLE.into()));
            }
            Seen::Mine if is_keep_gone(&e) || is_vanished(&e) => {
                if tries >= 3 {
                    return Err(CoreError::Conflict(format!(
                        "畳んだ後の pack と devices を OpenCarrel フォルダに出し切れませんでした（出す途中・出した後にこのフォルダのファイルが消えました。別の Mac が同時に畳んでいる可能性があります）。次の同期の回で、無い物を出し直します（{e}）"
                    )));
                }
                eprintln!("dbsync: {e}（出し直します）");
                // 控えはもう新しい世代 = 次の消す・出すの前に、もう一度この世代で畳む印を付ける
                let tx = db.write_tx()?;
                tx.execute("UPDATE sync_state SET epoch_pending = ?1 WHERE id = 1", [epoch])?;
                tx.commit()?;
            }
            Seen::Mine => return Err(e),
        }
    }
}

/// 畳む途中に置き場の世代を読めない文（別の世代とは見なさない = 次の回に任せる）
pub(super) const UNREADABLE: &str =
    "OpenCarrel フォルダの _sync/format.json を読めないため、畳むのを続けられません（別の Mac に畳まれたとは見なしません）。読めるようになった次の同期の回で続けます";

pub(super) fn is_unreadable(e: &CoreError) -> bool {
    matches!(e, CoreError::Conflict(m) if m == UNREADABLE)
}

/// 畳んだ後に出した物が置き場から消えていた印の文の頭
const KEEP_GONE: &str = "畳んだ後の OpenCarrel フォルダから消えた物があります: ";

fn is_keep_gone(e: &CoreError) -> bool {
    matches!(e, CoreError::Conflict(m) if m.starts_with(KEEP_GONE))
}

/// 出す途中に置き場のファイルやフォルダが手の下で消えた（別の Mac の消す）
fn is_vanished(e: &CoreError) -> bool {
    matches!(e, CoreError::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
}

/// 置き場の `format.json` の世代の読み（3 値）
enum Seen {
    /// `epoch` が載っている
    Mine,
    /// 別の世代が載っている
    Other,
    /// 読めない（見えない・権限・壊れている・一時的に置き換え中）
    Unreadable,
}

fn seen(sd: &Path, epoch: &str) -> Seen {
    match files::read_format_full(sd) {
        None => Seen::Unreadable,
        Some(f) if f.epoch.as_deref() == Some(epoch) => Seen::Mine,
        Some(_) => Seen::Other,
    }
}

/// 覚えていた畳む途中の世代を忘れる（自分の物でなくなった = 次の回は世代の違いを見て止まる）
fn forget_pending(db: &Db, epoch: &str) -> Result<()> {
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_state SET epoch_pending = NULL WHERE id = 1 AND epoch_pending = ?1", [epoch])?;
    tx.commit()?;
    Ok(())
}

fn finish_inner(db: &Db, sd: &Path, lib: &Path, epoch: &str, now: i64, hooks: Option<&CompactHooks>) -> Result<(usize, Vec<String>)> {
    let st = load_state(&db.conn)?;
    let old = st.sync_id.clone().unwrap_or_default();
    // 1. 置き場の前の物を消す（format.json だけを残す）
    let removed = run::gated(db, || Ok(wipe(sd)))?;
    // 2. 控えを今の姿だけにして、新しい ID と世代にする
    let (id, inc) = (crate::util::random_hex(), crate::util::random_hex());
    let mut ctx = Ctx::new(lib.to_path_buf(), old, now);
    ctx.hidden = false;
    let mut lock_ms = 0u64;
    run::in_tx(db, &mut lock_ms, |c| {
        ctx.forget_tags();
        let (_, again) = engine::diff_outbox(c, &ctx, usize::MAX)?;
        c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
        engine::settle(c, &ctx, again)?;
        c.execute_batch(RESET_SQL)?;
        c.execute(
            "UPDATE sync_state SET sync_id = ?1, incarnation = ?2, next_seq = 2, published_seq = 0, pack_seq = 0, pending_pack = 1,
               dev_written = NULL, dev_written_at = NULL, stopped = NULL, epoch = ?3, epoch_pending = NULL WHERE id = 1",
            params![id, inc, epoch],
        )?;
        Ok(())
    })?;
    run::write_marker(db, &id, &inc);
    // 3. 新しい ID で pack 1 を出し、devices/ を書く
    let mut rep = RunReport::default();
    if let run::Pub::Collide = run::publish(db, sd, &mut rep, &mut lock_ms)? {
        return Err(CoreError::Conflict("畳んだ後の pack を置けません（同じ名前の別の中身があります）".into()));
    }
    run::write_device(db, sd, now, &mut lock_ms)?;
    if let Some(f) = hooks.and_then(|h| h.after_publish.as_ref()) {
        f(sd);
    }
    if hooks.is_some_and(|h| h.stop_after_publish) {
        return Err(CoreError::Conflict("試験: 出した直後で止めた".into()));
    }
    // 4. 置き場に前の物が残っていないか
    let keep = [
        "format.json".to_string(),
        format!("devices/{id}.json"),
        format!("pack/{id}/{}.jsonl.gz", files::seq_name(1)),
    ];
    let now_files = walk(sd);
    if let Some(gone) = keep.iter().find(|k| !now_files.contains(k)) {
        return Err(CoreError::Conflict(format!("{KEEP_GONE}{gone}（別の Mac が同時に畳んだ可能性があります）")));
    }
    let leftovers: Vec<String> = now_files.into_iter().filter(|r| !keep.contains(r)).collect();
    if !leftovers.is_empty() {
        eprintln!("dbsync: 畳んだ後の置き場に前の物が {} 個残っています", leftovers.len());
    }
    Ok((removed, leftovers))
}

/// `_sync/` の `format.json` 以外を消す（消したファイルの数）。消せない物は残る（後の数えで `leftovers` に出る）
fn wipe(sd: &Path) -> usize {
    let mut n = 0;
    let Ok(rd) = std::fs::read_dir(sd) else { return 0 };
    for e in rd.flatten() {
        if e.file_name() == "format.json" {
            continue;
        }
        let p = e.path();
        let is_dir = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
        if is_dir {
            let count = walk(&p).len();
            if std::fs::remove_dir_all(&p).is_ok() {
                n += count;
            } else {
                n += remove_files(&p);
            }
        } else if std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

/// 消せるファイルだけを消す（フォルダごと消せなかったとき）
fn remove_files(dir: &Path) -> usize {
    let mut n = 0;
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    for e in rd.flatten() {
        let p = e.path();
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            n += remove_files(&p);
            let _ = std::fs::remove_dir(&p);
        } else if std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

/// `dir` の下のファイルの相対パス（`/` 区切り・フォルダは数えない・symlink は辿らない）
pub fn walk(dir: &Path) -> Vec<String> {
    fn go(d: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { n } else { format!("{rel}/{n}") };
            if std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir()) {
                go(&e.path(), &r, out);
            } else {
                out.push(r);
            }
        }
    }
    let mut out = Vec::new();
    go(dir, "", &mut out);
    out.sort();
    out
}

/// 繋ぎ直す前の下見
#[derive(Debug, Serialize)]
pub struct RejoinPreview {
    /// 繋ぎ直すと置き場の蔵書に入らない変更のある物（文献・フォルダ・タグ・添付・注釈・ノート・保存した検索）の数 =
    /// この Mac がまだ置き場に出していない変更（出す前の控え・同期が切だった間・止まっている間の編集）。置き場に出した後、
    /// 畳んだ Mac に届く前だった変更は数えない（控えは出した時点で揃ったと見る = それも入らず、写しにだけ残る）
    pub unsent: usize,
    /// 繋ぎ直す前の写しを置くフォルダ（メモリの DB は None）
    pub backup_dir: Option<PathBuf>,
}

/// 繋ぎ直す前の下見（置き場にも DB にも書かない）: 手元の全部の物の差を、控え（最後に置き場と揃えた姿）に対して作って数え、
/// 巻き戻す
pub fn rejoin_preview(db: &Db) -> Result<RejoinPreview> {
    let lib = run::library(db)?.map_err(|(_, why)| CoreError::BadInput(format!("繋ぎ直せません: {why}")))?;
    let me = load_state(&db.conn)?.sync_id.unwrap_or_else(|| "0".repeat(32));
    let ctx = Ctx::new(lib, me, crate::dbsync::clock::now_ms());
    let tx = db.write_tx()?;
    tx.execute_batch(run::OUTBOX_ALL)?;
    engine::diff_outbox(&tx, &ctx, usize::MAX)?;
    let unsent: i64 = tx.query_row(
        "SELECT COUNT(*) FROM (SELECT DISTINCT json_extract(body, '$.t'), json_extract(body, '$.k') FROM sync_out)",
        [],
        |r| r.get(0),
    )?;
    tx.rollback()?;
    Ok(RejoinPreview { unsent: unsent as usize, backup_dir: crate::backup::backup_dir(db) })
}

/// 畳まれた置き場に繋ぎ直す（この Mac の同期の控えを捨て、蔵書の行を外して置き場の蔵書に置き換える = 上の頭の説明）。
/// 繋ぎ直す必要が無い（置き場の世代がこの Mac の控えと同じ）ときは断る。最初の取り込みは呼び手
pub fn rejoin(db: &Db) -> Result<ReplaceReport> {
    let lib = run::library(db)?.map_err(|(_, why)| CoreError::BadInput(format!("繋ぎ直せません: {why}")))?;
    let sd = files::sync_dir(&lib);
    let fmt = files::read_format_full(&sd).ok_or_else(|| CoreError::BadInput("繋ぎ直せません: OpenCarrel フォルダの _sync/format.json が見えません".into()))?;
    if fmt.read_min > files::FORMAT {
        return Err(CoreError::BadInput("繋ぎ直せません: OpenCarrel フォルダの同期の形式が新しい版のものです（アプリを更新してください）".into()));
    }
    let st = load_state(&db.conn)?;
    if fmt.epoch == st.epoch {
        return Err(CoreError::BadInput("繋ぎ直す必要はありません（OpenCarrel フォルダの同期の履歴は畳まれていません）".into()));
    }
    let readonly = st.readonly;
    let backup: PathBuf = match crate::backup::snapshot(db, PRE_REJOIN, usize::MAX)? {
        Some(p) if p.is_file() => p,
        _ => return Err(CoreError::BadInput("繋ぎ直せません: 蔵書の写しを取る所がありません".into())),
    };
    let tx = db.write_tx()?;
    let removed = run::local_counts(&tx)?;
    tx.execute_batch(
        "UPDATE sync_gate SET enabled = 0, applying = 0, readonly = 0 WHERE id = 1;
         DELETE FROM sync_outbox; DELETE FROM sync_out; DELETE FROM sync_field; DELETE FROM sync_obj; DELETE FROM sync_read;
         DELETE FROM sync_held; DELETE FROM sync_conflict; DELETE FROM sync_quarantine; DELETE FROM sync_skipped;
         DELETE FROM sync_wait; DELETE FROM sync_badfile; DELETE FROM sync_devwait;
         UPDATE sync_state SET sync_id = NULL, incarnation = NULL, next_seq = 1, published_seq = 0, pack_seq = 0, pending_pack = 0,
           last_ok_at = NULL, dev_written = NULL, dev_written_at = NULL, stopped = NULL, epoch = NULL, epoch_pending = NULL,
           readonly_why = NULL, epoch_moved = 0 WHERE id = 1;",
    )?;
    replace::remove_rows(&tx)?;
    tx.commit()?;
    match run::enable_after_backup(db, lib, Some(backup.clone()), readonly) {
        Ok(enable) => Ok(ReplaceReport { removed, backup, enable: Some(enable), stopped: None }),
        Err(e) => Ok(ReplaceReport { removed, backup, enable: None, stopped: Some(e.to_string()) }),
    }
}
