//! 同期の 1 回・pack・片付け・enable / disable・状態・下見

use super::clock;
use super::engine::{self, MergeStats, Merger, Obj};
use super::files::{self, DevRead, Device, Got, Placed};
use super::wire::{self, Ctx};
use crate::{carrel_root, CoreError, Db, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// 1 回の出しがこれを超えたら log でなく pack で出す（行）
pub const BULK: i64 = 5000;
/// 未読がこれを超え、覆う pack があれば pack を先に読む（本）
pub const PACK_FIRST: i64 = 32;
/// 自分の log が前の pack からこれだけ進んだら pack を出す（本）
pub const PACK_EVERY: i64 = 32;
/// これより長く記録の変わらない Mac は片付けで待たない
pub const SLEEP_MS: i64 = 30 * 24 * 3600 * 1000;
/// `devices/` の記録を、中身が変わらなくても書き直す間隔
pub const DEVICE_REFRESH_MS: i64 = 24 * 3600 * 1000;
/// 1 つのトランザクションで差を出す物の数・混ぜる pack の行の数
pub const DIFF_CHUNK: usize = 500;
pub const PACK_CHUNK: usize = 2000;
/// 1 つのトランザクションで試し直す、書けなかった物の数
pub const RETRY_CHUNK: usize = 500;
/// 読みの並列の数
pub const READERS: usize = 8;
/// DB の外の印（`<接頭辞><DB のファイル名>.json`）
pub const MARKER_PREFIX: &str = "dbsync-id-";
/// 読み直さない数の上限（covers・番号の妥当性）
const MAX_SEQ: i64 = 9_999_999_999;

/// 呼び手が変えられる所（試験で時刻を進める・置き場の Library/ が回の途中で見えなくなったときを再現する）
#[derive(Debug, Default, Clone)]
pub struct Options {
    pub now_ms: Option<i64>,
    /// 表との間の処理（差を出す・表へ書く）では、置き場の Library/ を見えない物として扱う（`_sync/` の読み書きはする）
    pub library_hidden: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct RunReport {
    /// off / unset / unreachable / busy / stopped / readonly / ok
    pub state: String,
    pub reason: Option<String>,
    pub published: Vec<i64>,
    pub packs: Vec<i64>,
    pub merged: MergeStats,
    pub diffed: usize,
    pub rekeyed: Option<String>,
    pub files_read: usize,
    pub max_lock_ms: u64,
    pub cleaned: usize,
    /// 読めないと分かっていて開かなかった pack の数
    pub known_bad_skipped: usize,
    /// 読んで書いた束の数（1 台の未読を数本ずつ読んで書く）
    pub read_batches: usize,
    /// 出したと記録している自分のファイルが置き場に無かった（新しい番号の pack で出し直した・`devices/` を書き直した）
    pub republished: Option<String>,
}

pub(super) fn random_hex() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        b = fastrand::u128(..).to_le_bytes();
    }
    files::hex(&b)
}

pub(super) struct State {
    pub sync_id: Option<String>,
    pub incarnation: Option<String>,
    pub next_seq: i64,
    pub published_seq: i64,
    pub pack_seq: i64,
    pub pending_pack: i64,
    pub dev_written: Option<String>,
    pub dev_written_at: Option<String>,
    /// 利用者が選んだ繋ぎ方（読むだけ）
    pub readonly: bool,
    /// 書き込みが拒まれて読むだけに落とした理由
    pub readonly_why: Option<String>,
    /// 繋いでいる置き場の世代・畳んでいる途中の新しい世代
    pub epoch: Option<String>,
    pub epoch_pending: Option<String>,
    pub device_name: Option<String>,
    /// 置き場の履歴が別の Mac で畳まれて止まっている（繋ぎ直すまで編集の口を閉じる）
    pub epoch_moved: bool,
}

pub(super) fn load_state(conn: &Connection) -> rusqlite::Result<State> {
    conn.query_row(
        "SELECT sync_id, incarnation, next_seq, published_seq, pack_seq, pending_pack, dev_written, dev_written_at,
                readonly, readonly_why, epoch, epoch_pending, device_name, epoch_moved FROM sync_state WHERE id = 1",
        [],
        |r| {
            Ok(State {
                sync_id: r.get(0)?,
                incarnation: r.get(1)?,
                next_seq: r.get(2)?,
                published_seq: r.get(3)?,
                pack_seq: r.get(4)?,
                pending_pack: r.get(5)?,
                dev_written: r.get(6)?,
                dev_written_at: r.get(7)?,
                readonly: r.get::<_, i64>(8)? != 0,
                readonly_why: r.get(9)?,
                epoch: r.get(10)?,
                epoch_pending: r.get(11)?,
                device_name: r.get(12)?,
                epoch_moved: r.get::<_, i64>(13)? != 0,
            })
        },
    )
}

pub fn enabled(db: &Db) -> Result<bool> {
    gate_on(&db.conn)
}

fn gate_on(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT enabled FROM sync_gate WHERE id = 1", [], |r| r.get::<_, i64>(0))? == 1)
}

/// 回の途中で同期が切になった（別の接続の disable）印の文。以後の書きと置き場への出しをやめ、回は off で終わる
const HALTED: &str = "同期が切になりました";

fn halted() -> CoreError {
    CoreError::BadInput(HALTED.into())
}

fn is_halted(e: &CoreError) -> bool {
    matches!(e, CoreError::BadInput(m) if m == HALTED)
}

/// 置き場の世代が変わった（別の Mac が履歴を畳んだ）印の文。読みも書きもせずに止まり、利用者が繋ぎ直すまで待つ
pub const EPOCH_MOVED: &str = "OpenCarrel フォルダの同期の履歴が別の Mac で畳まれました。この Mac を繋ぎ直すと続けられます（この Mac の蔵書はこのフォルダの蔵書に置き換わります）";

pub(super) fn epoch_moved() -> CoreError {
    CoreError::Conflict(EPOCH_MOVED.into())
}

pub(super) fn is_epoch_moved(e: &CoreError) -> bool {
    matches!(e, CoreError::Conflict(m) if m == EPOCH_MOVED)
}

/// 置き場の履歴が別の Mac で畳まれた = 止まった理由を残し、繋ぎ直すまで蔵書の編集の口を閉じる
/// （止まっている間の編集は繋ぎ直すと置き場の蔵書に入らない = 黙って溜めない）
pub(super) fn mark_epoch_moved(db: &Db) -> Result<()> {
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_state SET stopped = ?1, epoch_moved = 1 WHERE id = 1 AND (stopped IS NOT ?1 OR epoch_moved = 0)", [EPOCH_MOVED])?;
    tx.execute("UPDATE sync_gate SET readonly = 1 WHERE id = 1 AND readonly = 0", [])?;
    tx.commit()?;
    Ok(())
}

/// 置き場の世代がこの Mac の物と分かった = 止まった印を消し、口を今の繋ぎ方（`gate_ro`）に戻す
pub(super) fn clear_epoch_moved(db: &Db, gate_ro: bool) -> Result<()> {
    let tx = db.write_tx()?;
    tx.execute(
        "UPDATE sync_state SET epoch_moved = 0, stopped = CASE WHEN stopped = ?1 THEN NULL ELSE stopped END WHERE id = 1",
        [EPOCH_MOVED],
    )?;
    tx.execute("UPDATE sync_gate SET readonly = ?1 WHERE id = 1", [gate_ro as i64])?;
    tx.commit()?;
    Ok(())
}

/// 置き場への書き込みを OS が拒んだ（権限・読むだけのファイルシステム）印の文の頭
const REFUSED_HEAD: &str = "OpenCarrel フォルダの同期のフォルダへの書き込みを拒まれました: ";

/// 書き込みの拒み（権限が無い・読むだけのファイルシステム）か
pub(super) fn refused_kind(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)
}

/// 置き場への書き込みの失敗を包む（拒まれたなら印の文・ほかは I/O の失敗のまま）
fn cloud_err(e: std::io::Error) -> CoreError {
    if refused_kind(&e) {
        CoreError::Conflict(format!("{REFUSED_HEAD}{e}"))
    } else {
        e.into()
    }
}

/// 書き込みの拒みの印の文から OS の文だけを取り出す（印でなければ文の全体）
pub(super) fn refused_detail(e: &CoreError) -> &str {
    match e {
        CoreError::Conflict(m) => m.strip_prefix(REFUSED_HEAD).unwrap_or(m),
        _ => "",
    }
}

pub(super) fn is_refused(e: &CoreError) -> bool {
    matches!(e, CoreError::Conflict(m) if m.starts_with(REFUSED_HEAD))
}

/// 置き場の世代が自分の物のままか（読めない回は確かめない = 回の始めに読めている）
fn same_epoch(sd: &Path, mine: &Option<String>) -> Result<()> {
    match files::read_format_full(sd) {
        Some(f) if f.epoch != *mine => Err(epoch_moved()),
        _ => Ok(()),
    }
}

/// 同期がまだ入か（切なら `halted`）。置き場へ出す前・書きのトランザクションの始めに読み直す
fn still_on(conn: &Connection) -> Result<()> {
    if gate_on(conn)? {
        Ok(())
    } else {
        Err(halted())
    }
}

/// 置き場へ置く・消すときの手元の鍵（`<app_dir>/dbsync-place-<DB のファイル名>.lock`）。持つのは「切でない事の確かめ」と
/// rename・片付けの消す間だけ（tmp への書きと fsync は鍵の外 = DB の書きの鍵も持たない）。`disable` は切を COMMIT した後に
/// この鍵を 1 度取って離す = 確かめの済んだ置くが終わるのを待つ（`disable` から戻った後に置き場のファイルが増えない）
struct PlaceGuard {
    _file: Option<std::fs::File>,
    _local: Option<std::sync::MutexGuard<'static, ()>>,
}

/// app_dir の無い DB（メモリの DB）は同じプロセスの中でだけ排他する
static PLACE_LOCAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn place_guard(db: &Db) -> Result<PlaceGuard> {
    match db.app_dir() {
        Some(d) => {
            let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(d.join(format!("dbsync-place-{}.lock", db_name(db))))?;
            f.lock()?;
            Ok(PlaceGuard { _file: Some(f), _local: None })
        }
        None => Ok(PlaceGuard { _file: None, _local: Some(PLACE_LOCAL.lock().unwrap_or_else(|e| e.into_inner())) }),
    }
}

/// 手元の鍵の下で、同期がまだ入である事を確かめてから `f`（置き場への rename・消す）をする。切なら `f` をせずに `halted`
pub(super) fn gated<T>(db: &Db, f: impl FnOnce() -> std::io::Result<T>) -> Result<T> {
    let _g = place_guard(db)?;
    still_on(&db.conn)?;
    f().map_err(cloud_err)
}

/// `dest` に置く中身を tmp に書き切って fsync する（鍵の外）。書く直前と fsync の後にも切でない事を見て、切なら書きかけを消して
/// `halted`（鍵を待たない）。切の COMMIT と書き始めが重なると書きかけは `disable` の後にもできうるが、置かずに消す
fn staged(db: &Db, tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> Result<PathBuf> {
    still_on(&db.conn)?;
    let tmp = files::stage(tmp_dir, dest, bytes).map_err(cloud_err)?;
    still_on(&db.conn).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(tmp)
}

/// 置き場へ「無ければ置く」: tmp に書き切って fsync（鍵の外）→ 切でない事を確かめて rename（鍵の中）→ 既にあれば中身を比べる（鍵の外）
fn put_new(db: &Db, tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> Result<Placed> {
    let tmp = staged(db, tmp_dir, dest, bytes)?;
    let placed = gated(db, || files::rename_new(&tmp, dest)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(if placed {
        Placed::New
    } else if files::same_as(dest, bytes) {
        Placed::Same
    } else {
        Placed::Different
    })
}

/// 置き場の自分だけが書くファイルを置き換える（形は `put_new` と同じ）
pub(super) fn put_over(db: &Db, tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = staged(db, tmp_dir, dest, bytes)?;
    gated(db, || files::rename_over(&tmp, dest)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// 同期用の ID
pub(super) fn sync_id(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT sync_id FROM sync_state WHERE id = 1", [], |r| r.get(0))
}

pub(super) fn set_stopped(db: &Db, why: Option<&str>) -> Result<()> {
    db.conn.execute("UPDATE sync_state SET stopped = ?1 WHERE id = 1 AND stopped IS NOT ?1", [why])?;
    Ok(())
}

/// 置き場の `Library/`（見えなければ理由）
pub(super) fn library(db: &Db) -> Result<std::result::Result<PathBuf, (String, String)>> {
    let Some(root) = carrel_root::root(db)? else {
        return Ok(Err(("unset".into(), "OpenCarrel フォルダが未設定です".into())));
    };
    Ok(match carrel_root::target_for(&root) {
        carrel_root::Target::Library(lib) => Ok(lib),
        // 置き場の理由の文は PDF の保存先の言い方 = 同期の言い方に直す（見えない・Library が無い）。ほかは置き場の文のまま
        carrel_root::Target::Unreachable { root, reason } => {
            let label = carrel_root::folder_label(&root);
            let why = if !root.is_dir() {
                format!("{label}が見えません")
            } else if !root.join("Library").is_dir() {
                format!("{label}の中に Library が見つかりません")
            } else {
                reason
            };
            Err(("unreachable".into(), why))
        }
        carrel_root::Target::Unset => Err(("unset".into(), "OpenCarrel フォルダが未設定です".into())),
    })
}

/// DB のファイル名（印とロックの名前に入れる = 同じフォルダの別の DB と混ざらない）
fn db_name(db: &Db) -> String {
    db.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "memory".into())
}

/// 最後に揃った時刻の印（何も変わらなかった回は DB に書かない = ここにだけ書く）
fn ok_path(db: &Db) -> Option<PathBuf> {
    db.app_dir().map(|d| d.join(format!("dbsync-{}.ok", db_name(db))))
}

/// 印のファイルを書けない状態（パスごと）。同じ状態は 1 回だけログに出す
static OK_WRITE: std::sync::Mutex<BTreeMap<PathBuf, String>> = std::sync::Mutex::new(BTreeMap::new());

/// 印のファイルを書いた結果から、ログに出す 1 行（前の回と状態が同じなら None・書けたら状態を忘れる）
fn ok_write_note(p: &Path, r: std::io::Result<()>) -> Option<String> {
    let mut last = OK_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    match r {
        Ok(()) => {
            last.remove(p);
            None
        }
        Err(e) => {
            let line = format!("dbsync: 最後に揃った時刻の印を書けません（{}）: {e}", p.display());
            if last.get(p) == Some(&line) {
                return None;
            }
            last.insert(p.to_path_buf(), line.clone());
            Some(line)
        }
    }
}

/// 最後に揃った時刻（DB と印の新しい方）
fn last_ok_of(db: &Db, in_db: Option<String>) -> Option<String> {
    let file = ok_path(db).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match (in_db, file) {
        (Some(a), Some(b)) => Some(if b > a { b } else { a }),
        (a, b) => a.or(b),
    }
}

fn lock_path(db: &Db) -> Option<PathBuf> {
    db.app_dir().map(|d| d.join(format!("dbsync-{}.lock", db_name(db))))
}

/// 手元の排他（取れなければ None）
pub(super) fn try_lock(db: &Db) -> Result<Option<Option<std::fs::File>>> {
    let Some(p) = lock_path(db) else { return Ok(Some(None)) };
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&p)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(Some(f))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn marker_path(db: &Db) -> Option<PathBuf> {
    db.app_dir().map(|d| d.join(format!("{MARKER_PREFIX}{}.json", db_name(db))))
}

/// DB の外の印を書く（書けなければ何もしない = 次の回も書けないなら印の照合を飛ばす）
pub(super) fn write_marker(db: &Db, id: &str, inc: &str) {
    let Some(p) = marker_path(db) else { return };
    let tmp = p.with_extension(format!("{:016x}.tmp", fastrand::u64(..)));
    let ok = std::fs::write(&tmp, json!({ "sync_id": id, "incarnation": inc }).to_string()).and_then(|_| std::fs::rename(&tmp, &p));
    if ok.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

enum Marker {
    Match,
    Mismatch,
    /// 印が無く、書けもしない（照合しない）
    Unusable,
}

fn marker_state(db: &Db, id: &str, inc: &str) -> Marker {
    let Some(p) = marker_path(db) else { return Marker::Match };
    match std::fs::read(&p) {
        Ok(b) => {
            let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            if v.get("sync_id").and_then(|x| x.as_str()) == Some(id) && v.get("incarnation").and_then(|x| x.as_str()) == Some(inc) {
                Marker::Match
            } else {
                Marker::Mismatch
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // 書ける所に印が無い = DB だけが写された
            let probe = p.with_extension("probe");
            match std::fs::write(&probe, b"") {
                Ok(()) => {
                    let _ = std::fs::remove_file(&probe);
                    Marker::Mismatch
                }
                Err(_) => Marker::Unusable,
            }
        }
        Err(_) => Marker::Unusable,
    }
}

/// 書きのトランザクション（掴んだ時間を測る）
/// 接続を開いてからの変更の行の数（トリガーの中の変更も数える）
fn total_changes(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT total_changes()", [], |r| r.get(0))
}

/// 同じ回の中で続けて書きのトランザクションを取るときに、前の終わりから空ける間の上限。前のトランザクションが鍵を持っていた時間
/// （最大でこの値）だけ空ける = 待っている他の接続（画面の書き込み・同期をやめる操作）が SQLite の待ちの間隔の中で鍵を取れる
/// （空けないと、大きい取り込みの間ずっと鍵を取り続ける）。短いトランザクションの後はほとんど待たない
const TX_GAP: std::time::Duration = std::time::Duration::from_millis(20);

thread_local! {
    /// 同じ回の前の書きのトランザクション（終わった時刻・鍵を持っていた時間）
    static LAST_TX: std::cell::Cell<Option<(Instant, std::time::Duration)>> = const { std::cell::Cell::new(None) };
}

/// 短い IMMEDIATE。何も変えなかった回（`applying` の上げ下げだけ）は COMMIT せずに戻す
/// = 何も起きない周期が他の接続の `data_version` を進めない（画面が読み直さない）
pub(super) fn in_tx<T>(db: &Db, lock_ms: &mut u64, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if let Some((end, held)) = LAST_TX.with(|c| c.get()) {
        let want = held.min(TX_GAP);
        let since = end.elapsed();
        if since < want {
            std::thread::sleep(want - since);
        }
    }
    let t0 = Instant::now();
    let r = in_tx_now(db, lock_ms, f);
    LAST_TX.with(|c| c.set(Some((Instant::now(), t0.elapsed()))));
    r
}

fn in_tx_now<T>(db: &Db, lock_ms: &mut u64, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let t0 = Instant::now();
    let tx = db.write_tx()?;
    if !gate_on(&tx)? {
        tx.rollback()?;
        return Err(halted());
    }
    let c0 = total_changes(&tx)?;
    let r = f(&tx)?;
    let raised: i64 = tx.query_row("SELECT applying FROM sync_gate WHERE id = 1", [], |r| r.get(0))?;
    if total_changes(&tx)? - c0 - raised.min(1) > 0 {
        tx.execute("UPDATE sync_gate SET applying = 0 WHERE id = 1 AND applying <> 0", [])?;
        tx.commit()?;
    } else {
        tx.rollback()?;
    }
    *lock_ms = (*lock_ms).max(t0.elapsed().as_millis() as u64);
    Ok(r)
}

/// 読んだ単位（log 1 本・pack 1 本）
struct Unit {
    device: String,
    file: String,
    from: i64,
    to: i64,
    lines: files::Lines,
    covers: BTreeMap<String, i64>,
}

/// 読みの記録（回の最後に DB へ書く）
#[derive(Default)]
struct Reader {
    /// 中身が壊れていると分かっている pack（パス・大きさ・更新時刻 → 理由）
    bad: BTreeMap<(String, i64, i64), String>,
    new_bad: Vec<(String, i64, i64, String)>,
    known_bad_hits: usize,
    issues: Vec<(String, String, String)>,
    /// Mac ごとに、末尾の検査の合わない状態・一時的に読めない状態で待っているファイル
    waits: BTreeMap<String, String>,
    /// 置き場の世代（log と pack の頭の行の世代がこれと違えば読まない）
    epoch: Option<String>,
}

fn sig(p: &Path) -> Option<(i64, i64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len() as i64, t))
}

/// 置き場の名前の検査: 想定外の名前の Mac（`*` = 全体）
fn odd_names(sd: &Path, lib: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(names) = files::list(lib) {
        for n in names {
            if n.starts_with("_sync") && n != "_sync" {
                out.insert("*".into(), format!("OpenCarrel フォルダに想定外の名前があります（{n}）"));
            }
        }
    }
    let id_of = |n: &str| -> String {
        if let Some(id) = n.get(..32).filter(|x| wire::is_hex32(x)) {
            id.to_string()
        } else {
            "*".into()
        }
    };
    if let Some(names) = files::list(&sd.join("devices")) {
        for n in names {
            let ok = n.strip_suffix(".json").is_some_and(wire::is_hex32);
            if !ok && !n.starts_with('.') {
                out.insert(id_of(&n), format!("devices に想定外の名前があります（{n}）"));
            }
        }
    }
    for (sub, ext) in [("log", ".jsonl"), ("pack", ".jsonl.gz")] {
        let Some(ids) = files::list(&sd.join(sub)) else { continue };
        for id in ids {
            if id.starts_with('.') {
                continue;
            }
            if !wire::is_hex32(&id) {
                out.insert(id_of(&id), format!("{sub} に想定外の名前があります（{id}）"));
                continue;
            }
            if let Some(names) = files::list(&sd.join(sub).join(&id)) {
                for n in names {
                    if files::parse_seq(&n, ext).is_none() && !n.starts_with('.') {
                        out.insert(id.clone(), format!("{sub}/{id} に想定外の名前があります（{n}）"));
                    }
                }
            }
        }
    }
    out
}

fn read_map(conn: &Connection) -> rusqlite::Result<BTreeMap<String, i64>> {
    conn.prepare("SELECT device, seq FROM sync_read")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

/// D の pack で、番号が `after` より大きい物のうちいちばん新しい読める物（読めないと分かっている物は開かない）
fn find_pack(sd: &Path, d: &str, after: i64, rd: &mut Reader) -> Option<Unit> {
    let mut nums: Vec<i64> = files::list(&sd.join("pack").join(d))?.iter().filter_map(|n| files::parse_seq(n, ".jsonl.gz")).filter(|n| *n > after).collect();
    nums.sort_unstable_by(|a, b| b.cmp(a));
    for n in nums {
        let rel = format!("pack/{d}/{}.jsonl.gz", files::seq_name(n));
        let path = files::pack_path(sd, d, n);
        let sg = sig(&path);
        if let Some((sz, mt)) = sg {
            if let Some(why) = rd.bad.get(&(rel.clone(), sz, mt)).cloned() {
                // 開き直さないが、止まっている理由は出し続ける
                rd.known_bad_hits += 1;
                rd.issues.push((d.into(), rel, why));
                continue;
            }
        }
        let why = match files::read_pack(&path) {
            Got::Ok(h, _) if files::header_epoch(&h) != rd.epoch.as_deref() => "pack の世代が OpenCarrel フォルダの世代と違う".to_string(),
            Got::Ok(h, lines) => {
                if h.get("device").and_then(|v| v.as_str()) == Some(d) && h.get("pack").and_then(|v| v.as_i64()) == Some(n) {
                    let covers: BTreeMap<String, i64> = h
                        .get("covers")
                        .and_then(|v| v.as_object())
                        .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_i64().filter(|x| (0..=MAX_SEQ).contains(x))?))).collect())
                        .unwrap_or_default();
                    return Some(Unit { device: d.into(), file: rel, from: after, to: n, lines, covers });
                }
                "pack の頭が名前と合わない".to_string()
            }
            Got::Bad(r) => r,
            Got::Missing => continue,
            Got::Unreadable => {
                // 一時的かもしれない = 飛ばした行にも残さず、待っているファイルとして次の回にまた試す
                rd.waits.entry(d.into()).or_insert(rel);
                continue;
            }
            Got::Incomplete => "pack の末尾の検査が合わない".to_string(),
        };
        rd.issues.push((d.into(), rel.clone(), why.clone()));
        if let Some((sz, mt)) = sg {
            rd.bad.insert((rel.clone(), sz, mt), why.clone());
            rd.new_bad.push((rel, sz, mt, why));
        }
    }
    None
}

/// D の log を `r` の次から読む（8 並列・抜けで止まる・抜けや読めない log を覆う pack があれば pack）
fn pull(sd: &Path, d: &str, mut r: i64, hint: Option<i64>, rd: &mut Reader) -> (Vec<Unit>, bool) {
    let mut units = Vec::new();
    loop {
        // 数本ずつ返す（呼び手が書いてから次を読む = 1 台の未読を全部持たない）
        if units.len() >= READERS {
            return (units, false);
        }
        if hint.is_some_and(|l| l - r > PACK_FIRST) {
            if let Some(u) = find_pack(sd, d, r, rd) {
                r = u.to;
                units.push(u);
                continue;
            }
        }
        let window = match hint {
            Some(l) if l > r => (l - r).min(READERS as i64),
            _ => READERS as i64,
        };
        let seqs: Vec<i64> = (r + 1..=(r + window).min(MAX_SEQ)).collect();
        if seqs.is_empty() {
            return (units, true);
        }
        let got = read_parallel(sd, d, &seqs);
        let mut stop = false;
        let mut via_pack = false;
        for (n, g) in seqs.iter().zip(got) {
            let rel = format!("log/{d}/{}.jsonl", files::seq_name(*n));
            let bad = match g {
                Got::Ok(h, _) if files::header_epoch(&h) != rd.epoch.as_deref() => Some("log の世代が OpenCarrel フォルダの世代と違う".to_string()),
                Got::Ok(h, lines) => {
                    if h.get("device").and_then(|v| v.as_str()) == Some(d) && h.get("seq").and_then(|v| v.as_i64()) == Some(*n) {
                        units.push(Unit { device: d.into(), file: rel, from: r, to: *n, lines, covers: BTreeMap::new() });
                        r = *n;
                        continue;
                    }
                    Some("log の頭が名前と合わない".to_string())
                }
                Got::Missing => None,
                Got::Incomplete => {
                    rd.waits.insert(d.into(), rel);
                    stop = true;
                    break;
                }
                Got::Unreadable => {
                    // 開けない・読めない = 飛ばした行に残さず、待っているファイルとして次の回にまた試す（pack で越えない）
                    rd.waits.insert(d.into(), rel);
                    stop = true;
                    break;
                }
                Got::Bad(why) => Some(why),
            };
            if let Some(why) = bad {
                rd.issues.push((d.into(), rel, why));
            }
            // 無い・恒久的に読めない log は、そこを覆う pack で越える
            match find_pack(sd, d, r, rd) {
                Some(u) => {
                    r = u.to;
                    units.push(u);
                    via_pack = true;
                }
                None => stop = true,
            }
            break;
        }
        if via_pack {
            continue;
        }
        if stop || hint.is_some_and(|l| r >= l) {
            break;
        }
    }
    (units, true)
}

fn read_parallel(sd: &Path, d: &str, seqs: &[i64]) -> Vec<Got> {
    let idx = std::sync::atomic::AtomicUsize::new(0);
    let out: Vec<std::sync::Mutex<Option<Got>>> = seqs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..READERS.min(seqs.len()) {
            s.spawn(|| loop {
                let i = idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= seqs.len() {
                    break;
                }
                let g = files::read_log(&files::log_path(sd, d, seqs[i]));
                if let Ok(mut slot) = out[i].lock() {
                    *slot = Some(g);
                }
            });
        }
    });
    out.into_iter().map(|m| m.into_inner().ok().flatten().unwrap_or(Got::Missing)).collect()
}

/// pack を作る（控えの全部・墓標・保留・隔離・飛ばした行）
pub(crate) fn build_pack(conn: &Connection, me: &str, inc: &str, n: i64) -> Result<Vec<u8>> {
    let mut covers = read_map(conn)?;
    covers.insert(me.into(), n);
    let mut counts = BTreeMap::new();
    for k in wire::KINDS {
        let c: i64 = if wire::by_name(k) {
            conn.query_row(
                "SELECT COUNT(*) FROM sync_field WHERE kind = ?1 AND field = 'alive' AND value = 'true'",
                [k],
                |r| r.get(0),
            )?
        } else {
            conn.query_row("SELECT COUNT(*) FROM sync_obj WHERE kind = ?1 AND born IS NOT NULL AND tomb_clock IS NULL", [k], |r| r.get(0))?
        };
        counts.insert(k.to_string(), c);
    }
    let mut lines: Vec<String> = Vec::new();
    {
        let mut objs = conn.prepare("SELECT kind, key, creator, born, tomb_clock, tomb_device FROM sync_obj ORDER BY kind, key")?;
        let mut fields = conn.prepare_cached("SELECT field, value, clock, device, prev FROM sync_field WHERE kind = ?1 AND key = ?2 ORDER BY field")?;
        let rows = objs.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
        })?;
        for row in rows {
            let (kind, key, creator, born, tc, td) = row?;
            let dev_of = |c: &Option<String>| c.as_deref().and_then(wire::creator_device).map(str::to_string).unwrap_or_else(|| me.to_string());
            if let (Some(c), Some(d)) = (tc, td) {
                lines.push(wire::Line { t: kind, k: key, o: creator, f: "$del".into(), v: Value::Null, c, p: None, d }.to_json());
                continue;
            }
            if let Some(b) = born {
                lines.push(wire::Line { t: kind.clone(), k: key.clone(), o: creator.clone(), f: "$new".into(), v: Value::Null, c: b, p: None, d: dev_of(&creator) }.to_json());
            }
            let fs = fields.query_map([&kind, &key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
            })?;
            for f in fs {
                let (f, v, c, d, p) = f?;
                let v: Value = serde_json::from_str(&v).unwrap_or(Value::Null);
                lines.push(wire::Line { t: kind.clone(), k: key.clone(), o: creator.clone(), f, v, c, p, d }.to_json());
            }
        }
    }
    for sql in [
        "SELECT body FROM sync_held ORDER BY body",
        "SELECT body FROM sync_quarantine ORDER BY body",
    ] {
        let mut st = conn.prepare(sql)?;
        for b in st.query_map([], |r| r.get::<_, String>(0))? {
            lines.push(b?);
        }
    }
    let mut st = conn.prepare("SELECT DISTINCT raw FROM sync_skipped WHERE raw IS NOT NULL AND device <> 'local' ORDER BY raw")?;
    for b in st.query_map([], |r| r.get::<_, String>(0))? {
        lines.push(json!({ "raw": b? }).to_string());
    }
    let mut header = json!({ "format": files::FORMAT, "device": me, "pack": n, "inc": inc, "covers": covers, "counts": counts });
    with_epoch(&mut header, conn)?;
    Ok(files::gzip(&files::encode(&header, &lines))?)
}

/// 頭の行に置き場の世代を書く（畳んだことの無い置き場 = 世代が無ければ書かない = 古い形のまま）
fn with_epoch(header: &mut Value, conn: &Connection) -> rusqlite::Result<()> {
    let e: Option<String> = conn.query_row("SELECT epoch FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
    if let (Some(e), Some(o)) = (e, header.as_object_mut()) {
        o.insert("epoch".into(), Value::String(e));
    }
    Ok(())
}

/// 控えの一貫した姿から pack を作る（読むだけのトランザクション = 書きの鍵を取らない）
fn build_pack_snapshot(db: &Db, me: &str, inc: &str, n: i64) -> Result<Vec<u8>> {
    // 読むだけのトランザクション
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, rusqlite::TransactionBehavior::Deferred)?;
    let bytes = build_pack(&tx, me, inc, n)?;
    tx.commit()?;
    Ok(bytes)
}

/// 同じ ID を別の DB が使っていた・DB が巻き戻った → 新しい ID を採る（古い ID は退いた Mac として読むだけ・新しい ID で pack を出す）
fn rekey(db: &Db, sd: &Path, why: &str, now: i64, lock_ms: &mut u64, readonly: bool) -> Result<()> {
    let (id, inc) = (random_hex(), random_hex());
    let st = in_tx(db, lock_ms, |tx| {
        let st = load_state(tx)?;
        if let Some(old) = &st.sync_id {
            tx.execute(
                "INSERT INTO sync_read (device, seq, retired) VALUES (?1, ?2, 1)
                 ON CONFLICT(device) DO UPDATE SET seq = MAX(seq, excluded.seq), retired = 1",
                params![old, st.published_seq],
            )?;
        }
        tx.execute("DELETE FROM sync_out WHERE seq > 0", [])?;
        tx.execute(
            "UPDATE sync_state SET sync_id = ?1, incarnation = ?2, next_seq = 2, published_seq = 0, pack_seq = 0, pending_pack = 1,
               dev_written = NULL, dev_written_at = NULL, stopped = ?3 WHERE id = 1",
            params![id, inc, format!("同期用の ID を採り直しました（{why}）")],
        )?;
        Ok(st)
    })?;
    write_marker(db, &id, &inc);
    // 退いた ID の記録に代わりの ID を書く（他の Mac の片付けがこの ID を待たない）。書けなくても続ける・切になったらやめる。
    // 読むだけの間は書かない
    if let (false, Some(old)) = (readonly, &st.sync_id) {
        if let DevRead::Ok(mut d) = files::read_device(sd, old) {
            if d.retired_by.is_none() {
                d.retired_by = Some(id.clone());
                d.updated_at = clock::iso(now);
                if let Ok(body) = serde_json::to_string_pretty(&d) {
                    match put_over(db, &sd.join("tmp").join(&id), &files::device_path(sd, old), body.as_bytes()) {
                        Err(e) if is_halted(&e) || is_refused(&e) => return Err(e),
                        _ => {}
                    }
                }
            }
        }
    }
    Ok(())
}

/// ID の採り直しが要るか（理由）
fn needs_rekey(db: &Db, sd: &Path, st: &State, odd: &BTreeMap<String, String>) -> Option<String> {
    let (id, inc) = (st.sync_id.as_deref()?, st.incarnation.as_deref()?);
    match marker_state(db, id, inc) {
        Marker::Mismatch => return Some("DB の外の印と合わない = DB が写された".into()),
        Marker::Match | Marker::Unusable => {}
    }
    if let Some(r) = odd.get(id) {
        return Some(r.clone());
    }
    if let DevRead::Ok(d) = files::read_device(sd, id) {
        if d.incarnation != inc {
            return Some("OpenCarrel フォルダの記録と DB の世代が違う".into());
        }
        if d.last_seq > st.published_seq {
            return Some("OpenCarrel フォルダの記録より DB が古い".into());
        }
    }
    None
}

pub(super) enum Pub {
    Done,
    Collide,
}

/// 出し残しを出す（番号の順）
pub(super) fn publish(db: &Db, sd: &Path, rep: &mut RunReport, lock_ms: &mut u64) -> Result<Pub> {
    loop {
        let st = load_state(&db.conn)?;
        let (Some(me), Some(inc)) = (st.sync_id.clone(), st.incarnation.clone()) else { return Ok(Pub::Done) };
        let next_log: Option<i64> = db.conn.query_row("SELECT MIN(seq) FROM sync_out WHERE seq > 0", [], |r| r.get(0))?;
        let pack = (st.pending_pack > 0).then_some(st.pending_pack);
        let target = match (next_log, pack) {
            (None, None) => return Ok(Pub::Done),
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
        };
        let tmp = sd.join("tmp").join(&me);
        still_on(&db.conn)?;
        same_epoch(sd, &st.epoch)?;
        if pack == Some(target) {
            let bytes = build_pack_snapshot(db, &me, &inc, target)?;
            match put_new(db, &tmp, &files::pack_path(sd, &me, target), &bytes)? {
                Placed::Different => {
                    // 落ちた後の出し直しで中身が違う: 頭の世代が自分の物なら出し済み
                    let ours = files::read_pack_header(&files::pack_path(sd, &me, target))
                        .is_some_and(|h| h.get("inc").and_then(|v| v.as_str()) == Some(inc.as_str()));
                    if !ours {
                        return Ok(Pub::Collide);
                    }
                }
                Placed::New | Placed::Same => {}
            }
            in_tx(db, lock_ms, |c| {
                c.execute(
                    "UPDATE sync_state SET pending_pack = 0, published_seq = MAX(published_seq, ?1), pack_seq = MAX(pack_seq, ?1) WHERE id = 1",
                    [target],
                )?;
                Ok(())
            })?;
            rep.packs.push(target);
        } else {
            let lines: Vec<String> = db
                .conn
                .prepare("SELECT body FROM sync_out WHERE seq = ?1 ORDER BY line")?
                .query_map([target], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut header = json!({ "format": files::FORMAT, "device": me, "seq": target, "inc": inc });
            with_epoch(&mut header, &db.conn)?;
            let bytes = files::encode(&header, &lines);
            // 置くのは DB の書きの鍵の外（遅い置き場でも他の接続の書き込みを待たせない）。置いた後・片付ける前に落ちても、
            // 次の回が同じ番号・同じ中身で出し直し「既にあって中身が同じ」= 出し済みになる
            if put_new(db, &tmp, &files::log_path(sd, &me, target), &bytes)? == Placed::Different {
                return Ok(Pub::Collide);
            }
            in_tx(db, lock_ms, |c| {
                c.execute("DELETE FROM sync_out WHERE seq = ?1", [target])?;
                c.execute("UPDATE sync_state SET published_seq = MAX(published_seq, ?1) WHERE id = 1", [target])?;
                Ok(())
            })?;
            rep.published.push(target);
        }
    }
}

/// 出す行を封じる（5000 行まで = log の番号・超える = pack の番号）
fn seal(conn: &Connection) -> Result<()> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_out WHERE seq = 0", [], |r| r.get(0))?;
    if n == 0 {
        return Ok(());
    }
    let st = load_state(conn)?;
    let s = st.next_seq;
    if n > BULK || st.pending_pack > 0 {
        conn.execute("DELETE FROM sync_out WHERE seq = 0", [])?;
        if st.pending_pack == 0 {
            conn.execute("UPDATE sync_state SET pending_pack = ?1, next_seq = ?2 WHERE id = 1", [s, s + 1])?;
        }
    } else {
        conn.execute("UPDATE sync_out SET seq = ?1 WHERE seq = 0", [s])?;
        conn.execute("UPDATE sync_state SET next_seq = ?1 WHERE id = 1", [s + 1])?;
    }
    Ok(())
}

/// `devices/<自分>.json` を（中身が変わった・1 日経ったときだけ）書く
pub(super) fn write_device(db: &Db, sd: &Path, now: i64, lock_ms: &mut u64) -> Result<bool> {
    let st = load_state(&db.conn)?;
    let (Some(me), Some(inc)) = (st.sync_id.clone(), st.incarnation.clone()) else { return Ok(false) };
    let mut d = Device {
        format: files::FORMAT,
        id: me.clone(),
        name: st.device_name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| default_device_name(&me)),
        incarnation: inc,
        last_seq: st.published_seq,
        read: read_map(&db.conn)?,
        pack_seq: st.pack_seq,
        updated_at: String::new(),
        retired_by: None,
    };
    let body = serde_json::to_string(&d)?;
    let fresh = st.dev_written_at.as_deref().and_then(parse_iso).is_some_and(|t| now - t < DEVICE_REFRESH_MS);
    if st.dev_written.as_deref() == Some(body.as_str()) && fresh {
        return Ok(false);
    }
    d.updated_at = clock::iso(now);
    same_epoch(sd, &st.epoch)?;
    put_over(db, &sd.join("tmp").join(&me), &files::device_path(sd, &me), serde_json::to_string_pretty(&d)?.as_bytes())?;
    in_tx(db, lock_ms, |c| {
        c.execute("UPDATE sync_state SET dev_written = ?1, dev_written_at = ?2 WHERE id = 1", params![body, d.updated_at])?;
        Ok(())
    })?;
    Ok(true)
}

/// 表示名の既定 = `Mac <同期用の ID の頭 4 桁>`（ホスト名・ユーザー名を使わない）
pub fn default_device_name(id: &str) -> String {
    format!("Mac {}", id.get(..4).unwrap_or(id))
}

/// `YYYY-MM-DDTHH:MM:SS(.fff)Z` → ミリ秒（SQLite で読む）
fn parse_iso(s: &str) -> Option<i64> {
    let c = Connection::open_in_memory().ok()?;
    c.query_row("SELECT CAST(round((julianday(?1) - 2440587.5) * 86400000) AS INTEGER)", [s], |r| r.get::<_, Option<i64>>(0)).ok().flatten()
}

/// 同期の 1 回
pub fn run(db: &Db) -> Result<RunReport> {
    run_with(db, &Options::default())
}

pub fn run_with(db: &Db, opts: &Options) -> Result<RunReport> {
    match run_inner(db, opts) {
        Err(e) if is_halted(&e) => Ok(RunReport { state: "off".into(), ..Default::default() }),
        // 置き場が書き込みを拒んだ = 読むだけに落とす（理由を残す・出し残しは控えに残る = 読み書きに戻すと出す）
        Err(e) if is_refused(&e) => {
            let why = super::access::downgrade(db, &e.to_string())?;
            Ok(RunReport { state: "readonly".into(), reason: Some(why), ..Default::default() })
        }
        Err(e) if is_epoch_moved(&e) => {
            mark_epoch_moved(db)?;
            Ok(RunReport { state: "stopped".into(), reason: Some(EPOCH_MOVED.into()), ..Default::default() })
        }
        // 畳み終える途中で置き場の世代を読めなかった = 届かない回と同じく次の回に任せる
        Err(e) if super::compact::is_unreadable(&e) => {
            let why = e.to_string();
            set_stopped(db, Some(&why))?;
            Ok(RunReport { state: "unreachable".into(), reason: Some(why), ..Default::default() })
        }
        r => r,
    }
}

/// 置き場の形式が新しい版なので読むだけにしている理由の文
const FORMAT_RO: &str = "OpenCarrel フォルダの同期の形式が新しい版のものなので、読むだけにしています";

fn run_inner(db: &Db, opts: &Options) -> Result<RunReport> {
    LAST_TX.with(|c| c.set(None));
    let mut rep = RunReport::default();
    if !enabled(db)? {
        rep.state = "off".into();
        return Ok(rep);
    }
    let now = opts.now_ms.unwrap_or_else(clock::now_ms);
    let lib = match library(db)? {
        Ok(l) => l,
        Err((state, why)) => {
            set_stopped(db, Some(&why))?;
            rep.state = state;
            rep.reason = Some(why);
            return Ok(rep);
        }
    };
    let sd = files::sync_dir(&lib);
    let fmt = match files::read_format_full(&sd) {
        None => {
            let why = "OpenCarrel フォルダの _sync/format.json が見えません".to_string();
            set_stopped(db, Some(&why))?;
            rep.state = "unreachable".into();
            rep.reason = Some(why);
            return Ok(rep);
        }
        Some(f) if f.read_min > files::FORMAT => {
            let why = "OpenCarrel フォルダの同期の形式が新しい版のものです（アプリを更新してください）".to_string();
            set_stopped(db, Some(&why))?;
            rep.state = "stopped".into();
            rep.reason = Some(why);
            return Ok(rep);
        }
        Some(f) => f,
    };
    let Some(_lock) = try_lock(db)? else {
        rep.state = "busy".into();
        rep.reason = Some("別のプロセスが同期しています".into());
        return Ok(rep);
    };
    // 置き場の世代: 自分が畳んでいる途中の世代なら畳むのを終える。ほかの世代なら読みも書きもせずに止まる（繋ぎ直すまで）
    {
        let st = load_state(&db.conn)?;
        if fmt.epoch != st.epoch {
            if st.epoch_pending.is_some() && st.epoch_pending == fmt.epoch {
                super::compact::finish(db, &sd, &lib, fmt.epoch.as_deref().unwrap_or_default(), now, None)?;
            } else {
                return Err(epoch_moved());
            }
        } else if st.epoch_pending.is_some() {
            // 置き場の世代は控えのまま = 覚えていた畳む途中の世代は置けていなかった（忘れる）
            let tx = db.write_tx()?;
            tx.execute("UPDATE sync_state SET epoch_pending = NULL WHERE id = 1", [])?;
            tx.commit()?;
        }
    }
    let format_ro = fmt.write_min > files::FORMAT;
    let chosen = load_state(&db.conn)?;
    let readonly = format_ro || chosen.readonly;
    if chosen.epoch_moved {
        // 置き場の世代はこの Mac の物 = 止まった印は当たっていない（消す）
        clear_epoch_moved(db, readonly)?;
    }
    super::access::sync_gate_readonly(db, readonly)?;
    let odd = odd_names(&sd, &lib);
    if let Some(why) = odd.get("*") {
        set_stopped(db, Some(why))?;
        rep.state = "stopped".into();
        rep.reason = Some(why.clone());
        return Ok(rep);
    }
    let st = load_state(&db.conn)?;
    let Some(_) = st.sync_id.as_deref() else {
        rep.state = "stopped".into();
        rep.reason = Some("同期用の ID がありません（enable をやり直してください）".into());
        return Ok(rep);
    };
    // 1. ID の検査 → 2. 出し残し
    let mut lock_ms = 0u64;
    if let Some(why) = needs_rekey(db, &sd, &st, &odd) {
        rekey(db, &sd, &why, now, &mut lock_ms, readonly)?;
        rep.rekeyed = Some(why);
    }
    if !readonly {
        if let Some(me) = load_state(&db.conn)?.sync_id {
            files::clear_tmp(&sd.join("tmp").join(&me));
        }
        publish_or_rekey(db, &sd, &mut rep, now, &mut lock_ms)?;
    }
    let me = load_state(&db.conn)?.sync_id.unwrap_or_default();
    let mut ctx = Ctx::new(lib.clone(), me.clone(), now);
    ctx.hidden = opts.library_hidden;
    let mut stats = MergeStats::default();

    // 4. outbox が大きければ先に差を出す（短いトランザクションを重ねる）
    loop {
        let left: i64 = db.conn.query_row("SELECT COUNT(DISTINCT kind || ' ' || key) FROM sync_outbox", [], |r| r.get(0))?;
        if left as usize <= DIFF_CHUNK {
            break;
        }
        let n = in_tx(db, &mut lock_ms, |c| {
            ctx.forget_tags();
            let (n, again) = engine::diff_outbox(c, &ctx, DIFF_CHUNK)?;
            c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
            engine::settle(c, &ctx, again)?;
            Ok(n)
        })?;
        if n == 0 {
            break;
        }
        rep.diffed += n;
    }

    // アプリの版が変わったら、飛ばした行を読み直す（新しい版が読める行）。差を全部出した後に置く。
    // 書けなかった物の試し直しは、差を全部出した後の分けた回が受け持つ
    let ver: Option<String> = db.conn.query_row("SELECT app_version FROM sync_state WHERE id = 1", [], |r| r.get(0))?;
    if ver.as_deref() != Some(env!("CARGO_PKG_VERSION")) {
        in_tx(db, &mut lock_ms, |c| {
            ctx.forget_tags();
            let (n, again) = engine::diff_outbox(c, &ctx, usize::MAX)?;
            rep.diffed += n;
            c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
            let rows: Vec<(i64, String, String, Option<i64>, String)> = c
                .prepare("SELECT id, device, file, line, raw FROM sync_skipped WHERE raw IS NOT NULL AND device <> 'local' ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut m = Merger::new(c, &ctx);
            for (id, dev, file, line, raw) in rows {
                c.execute("DELETE FROM sync_skipped WHERE id = ?1", [id])?;
                m.merge_raw(&raw, &dev, &file, line.unwrap_or(0))?;
            }
            let mut objs: Vec<Obj> = m.touched.iter().cloned().collect();
            objs.extend(again);
            engine::settle(c, &ctx, objs)?;
            c.execute("UPDATE sync_state SET app_version = ?1 WHERE id = 1", [env!("CARGO_PKG_VERSION")])?;
            Ok(())
        })?;
    }

    // 3. 読みと書き: Mac ごとに読んで（IMMEDIATE の外）すぐ書く（全部の Mac の分を持たない）
    let mut rd = Reader { epoch: fmt.epoch.clone(), ..Default::default() };
    {
        let rows: Vec<(String, i64, i64, String)> = db
            .conn
            .prepare("SELECT path, size, mtime, why FROM sync_badfile")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rd.bad.extend(rows.into_iter().map(|(p, sz, mt, why)| ((p, sz, mt), why)));
    }
    let reads = read_map(&db.conn)?;
    let retired: BTreeSet<String> = db
        .conn
        .prepare("SELECT device FROM sync_read WHERE retired = 1")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let listed = files::list(&sd.join("devices"));
    let mut known: BTreeSet<String> = reads.keys().cloned().collect();
    if let Some(names) = &listed {
        known.extend(names.iter().filter_map(|n| n.strip_suffix(".json")).filter(|n| wire::is_hex32(n)).map(str::to_string));
    }
    known.remove(&me);
    let mut hints: BTreeMap<String, i64> = BTreeMap::new();
    // 記録が読めないまま待っている Mac（飛ばした行には残さず、いつから読めないかを状態に出す）
    let mut dev_unreadable: BTreeSet<String> = BTreeSet::new();
    for d in &known {
        match files::read_device(&sd, d) {
            DevRead::Ok(x) => {
                hints.insert(d.clone(), x.last_seq.clamp(0, MAX_SEQ));
            }
            DevRead::Bad(why) => rd.issues.push((d.clone(), format!("devices/{d}.json"), why)),
            DevRead::Unreadable => {
                dev_unreadable.insert(d.clone());
            }
            DevRead::Missing => {}
        }
    }
    for d in &known {
        if let Some(why) = odd.get(d) {
            if !retired.contains(d) {
                rd.issues.push((d.clone(), format!("devices/{d}"), why.clone()));
                continue;
            }
        }
        let mut r = reads.get(d).copied().unwrap_or(0);
        'dev: loop {
            let (units, done) = pull(&sd, d, r, hints.get(d).copied(), &mut rd);
            if units.is_empty() {
                break;
            }
            rep.files_read += units.len();
            rep.read_batches += 1;
            for u in units {
                if !apply_unit(db, &ctx, &u, &reads, &hints, &mut lock_ms, &mut stats, &mut rep.diffed)? {
                    break 'dev;
                }
                r = u.to;
            }
            if done {
                break;
            }
        }
    }

    // 書けなかった物の試し直し（差を全部出した後）。印が多くても 1 つの IMMEDIATE を短く保つよう、分けて試す
    let marked: Vec<Obj> = db
        .conn
        .prepare("SELECT kind, key FROM sync_obj WHERE stuck = 1 ORDER BY kind, key")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for chunk in marked.chunks(RETRY_CHUNK) {
        in_tx(db, &mut lock_ms, |c| {
            ctx.forget_tags();
            let (n, again) = engine::diff_outbox(c, &ctx, usize::MAX)?;
            rep.diffed += n;
            c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
            engine::settle(c, &ctx, again)?;
            engine::retry_stuck_among(c, &ctx, chunk)?;
            Ok(())
        })?;
    }

    // 時刻の来た保留・記録・閉路・封じる
    in_tx(db, &mut lock_ms, |c| {
        let c0 = total_changes(c)?;
        ctx.forget_tags();
        let (n, again) = engine::diff_outbox(c, &ctx, usize::MAX)?;
        rep.diffed += n;
        c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
        let due: Vec<(i64, String)> = c
            .prepare("SELECT id, body FROM sync_held WHERE clock <= ?1 ORDER BY clock")?
            .query_map([clock::encode(clock::from_ms(now + clock::FUTURE_MS))], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut m = Merger::new(c, &ctx);
        for (id, body) in due {
            c.execute("DELETE FROM sync_held WHERE id = ?1", [id])?;
            m.merge_raw(&body, "held", "held", id)?;
        }
        let mut objs: Vec<Obj> = m.touched.iter().cloned().collect();
        objs.extend(again);
        stats.applied += m.stats.applied;
        stats.held += m.stats.held;
        engine::settle(c, &ctx, objs)?;
        engine::fix_cycles(c, &ctx)?;
        engine::settle_collections(c, &ctx)?;
        for (d, f, why) in &rd.issues {
            engine::record_skip(c, d, f, None, why, None)?;
        }
        // 読めた Mac の記録の、一時的に読めなかった行は片付ける
        for d in hints.keys() {
            c.execute(
                "DELETE FROM sync_skipped WHERE device = ?1 AND file = ?2 AND line IS NULL AND raw IS NULL AND reason LIKE '読めません: %'",
                params![d, format!("devices/{d}.json")],
            )?;
        }
        // 一時的に読めなかった log・pack は飛ばした行に残さない（待っているファイルとして出す）
        c.execute(
            "DELETE FROM sync_skipped WHERE line IS NULL AND raw IS NULL AND reason LIKE '読めません: %' AND (file LIKE 'log/%' OR file LIKE 'pack/%')",
            [],
        )?;
        // 記録が読めないまま待っている Mac（いつからを保つ）
        for d in &known {
            if dev_unreadable.contains(d) {
                c.execute("INSERT OR IGNORE INTO sync_devwait (device, since) VALUES (?1, ?2)", params![d, clock::iso(now)])?;
            } else {
                c.execute("DELETE FROM sync_devwait WHERE device = ?1", [d])?;
            }
        }
        for (p, sz, mt, why) in &rd.new_bad {
            c.execute(
                "INSERT INTO sync_badfile (path, size, mtime, why) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, why = excluded.why",
                params![p, sz, mt, why],
            )?;
        }
        // 待っているファイル（いつから未着か）
        for d in &known {
            match rd.waits.get(d) {
                Some(f) => {
                    c.execute(
                        "INSERT INTO sync_wait (device, file, since) VALUES (?1, ?2, ?3)
                         ON CONFLICT(device) DO UPDATE SET since = CASE WHEN file = excluded.file THEN since ELSE excluded.since END, file = excluded.file",
                        params![d, f, clock::iso(now)],
                    )?;
                }
                None => {
                    c.execute("DELETE FROM sync_wait WHERE device = ?1", [d])?;
                }
            }
        }
        // 見つけた Mac を覚える（readdir が拒まれる回も、番号を直に開いて読める）
        for d in &known {
            c.execute("INSERT OR IGNORE INTO sync_read (device, seq) VALUES (?1, 0)", [d])?;
        }
        if !readonly {
            seal(c)?;
        }
        let stopped: Option<String> = if format_ro {
            Some(FORMAT_RO.into())
        } else if let Some(w) = chosen.readonly_why.as_ref().filter(|_| chosen.readonly) {
            Some(w.clone())
        } else if let Some(r) = &rep.rekeyed {
            Some(format!("同期用の ID を採り直しました（{r}）"))
        } else {
            rd.issues.first().map(|(d, f, why)| format!("{d} の {f}: {why}"))
        };
        c.execute("UPDATE sync_state SET stopped = ?1 WHERE id = 1 AND stopped IS NOT ?1", [stopped])?;
        // 何かが変わった回だけ DB に書く（applying の上げの 1 行を除く）。何も変わらない回の時刻は印のファイルへ
        if total_changes(c)? - c0 > 1 {
            c.execute("UPDATE sync_state SET last_ok_at = ?1 WHERE id = 1", [clock::iso(now)])?;
        }
        Ok(())
    })?;
    if let Some(p) = ok_path(db) {
        if let Some(line) = ok_write_note(&p, std::fs::write(&p, clock::iso(now))) {
            eprintln!("{line}");
        }
    }
    rep.merged = stats;
    rep.known_bad_skipped = rd.known_bad_hits;

    // 5. 出す・6. pack と片付け（置き場への書きは DB の書きの鍵の外）
    if !readonly {
        rep.republished = ensure_own_files(db, &sd)?;
        publish_or_rekey(db, &sd, &mut rep, now, &mut lock_ms)?;
        let st = load_state(&db.conn)?;
        if st.published_seq - st.pack_seq >= PACK_EVERY {
            write_pack(db, &sd, &mut lock_ms)?;
            rep.packs.push(st.published_seq);
        }
        if !rep.packs.is_empty() || !rep.published.is_empty() {
            same_epoch(&sd, &st.epoch)?;
            rep.cleaned = cleanup(db, &sd, listed.is_some(), now)?;
        }
        write_device(db, &sd, now, &mut lock_ms)?;
    }
    rep.max_lock_ms = lock_ms;
    rep.state = if readonly { "readonly".into() } else { "ok".into() };
    rep.reason = load_state_stopped(&db.conn)?;
    Ok(rep)
}

/// 出したと記録している自分の物が置き場に在るかを、番号で直に確かめる（readdir に頼らない）: 最新の pack（`pack_seq`）と、
/// それより後に出した log（`pack_seq` の次から `published_seq` まで = 片付けが消さない範囲・多くて pack を出す間隔の数）と
/// `devices/<自分>.json`。どれかが無ければ（別の Mac の消す・利用者の手）、pack は新しい番号を採って今の姿で出し直す
/// （同じ番号は書き換えない = 消えた番号は空いたまま。読む側は次の番号の log が無ければ、そこを覆う pack を読む）。
/// `devices/` は次の書きで書き直す。呼ぶのは、置き場の世代が自分の物と確かめた読み書きの回だけ
/// （見えない・読めない回は呼ばない = 見えないことを消えたと見なさない）。無いと言うのは NotFound のときだけ
fn ensure_own_files(db: &Db, sd: &Path) -> Result<Option<String>> {
    let st = load_state(&db.conn)?;
    let Some(me) = st.sync_id.clone() else { return Ok(None) };
    let gone = |p: &Path| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let mut missing: Vec<String> = Vec::new();
    if st.pending_pack == 0 && st.published_seq > 0 {
        let lost = if st.pack_seq > 0 && gone(&files::pack_path(sd, &me, st.pack_seq)) {
            Some(format!("pack {}", st.pack_seq))
        } else {
            ((st.pack_seq + 1)..=st.published_seq).find(|n| gone(&files::log_path(sd, &me, *n))).map(|n| format!("log {n}"))
        };
        if let Some(l) = lost {
            let tx = db.write_tx()?;
            tx.execute("UPDATE sync_state SET pending_pack = next_seq, next_seq = next_seq + 1 WHERE id = 1 AND pending_pack = 0", [])?;
            tx.commit()?;
            missing.push(l);
        }
    }
    if st.dev_written.is_some() && gone(&files::device_path(sd, &me)) {
        let tx = db.write_tx()?;
        tx.execute("UPDATE sync_state SET dev_written = NULL WHERE id = 1", [])?;
        tx.commit()?;
        missing.push("devices".into());
    }
    if missing.is_empty() {
        return Ok(None);
    }
    let why = format!("出したはずの自分のファイルが OpenCarrel フォルダにありません（{}）。出し直します", missing.join("・"));
    eprintln!("dbsync: {why}");
    Ok(Some(why))
}

/// 出し残しを出す。同じ番号の log が別の中身で置かれていたら ID を採り直して出し直す
fn publish_or_rekey(db: &Db, sd: &Path, rep: &mut RunReport, now: i64, lock_ms: &mut u64) -> Result<()> {
    if let Pub::Collide = publish(db, sd, rep, lock_ms)? {
        let why = "同じ番号の log が別の中身で置かれていた";
        rekey(db, sd, why, now, lock_ms, false)?;
        rep.rekeyed = Some(why.into());
        publish(db, sd, rep, lock_ms)?;
    }
    Ok(())
}

/// 読んだ単位を混ぜる（log 1 本 = 1 トランザクション・pack は 2000 行ごと）。戻り値 = 続けてよい
#[allow(clippy::too_many_arguments)]
fn apply_unit(
    db: &Db,
    ctx: &Ctx,
    u: &Unit,
    reads: &BTreeMap<String, i64>,
    hints: &BTreeMap<String, i64>,
    lock_ms: &mut u64,
    stats: &mut MergeStats,
    diffed: &mut usize,
) -> Result<bool> {
    let total = u.lines.len();
    let mut start = 0usize;
    loop {
        let end = (start + PACK_CHUNK).min(total);
        let last = end >= total;
        let ok = in_tx(db, lock_ms, |c| {
            let cur: i64 = c.query_row("SELECT seq FROM sync_read WHERE device = ?1", [&u.device], |r| r.get(0)).optional()?.unwrap_or(0);
            if cur != u.from {
                return Ok(false); // 読みの後に別のプロセスが進めた・pack で越えた
            }
            ctx.forget_tags();
            let (n, again) = engine::diff_outbox(c, ctx, usize::MAX)?;
            *diffed += n;
            c.execute("UPDATE sync_gate SET applying = 1 WHERE id = 1", [])?;
            let mut m = Merger::new(c, ctx);
            for i in start..end {
                m.merge_raw(u.lines.get(i), &u.device, &u.file, (i + 1) as i64)?;
            }
            let mut objs: Vec<Obj> = m.touched.iter().cloned().collect();
            objs.extend(again);
            let s = m.stats.clone();
            engine::settle(c, ctx, objs)?;
            engine::fix_cycles(c, ctx)?;
            engine::settle_collections(c, ctx)?;
            if last {
                c.execute(
                    "INSERT INTO sync_read (device, seq) VALUES (?1, ?2) ON CONFLICT(device) DO UPDATE SET seq = excluded.seq",
                    params![u.device, u.to],
                )?;
                // pack が覆う他の Mac の範囲: その Mac の記録の番号を超える値は信じない
                for (x, n) in &u.covers {
                    let cap = hints.get(x).copied().unwrap_or(reads.get(x).copied().unwrap_or(0));
                    if *x != ctx.me && *x != u.device && wire::is_hex32(x) && *n <= cap {
                        c.execute(
                            "INSERT INTO sync_read (device, seq) VALUES (?1, ?2) ON CONFLICT(device) DO UPDATE SET seq = MAX(seq, excluded.seq)",
                            params![x, n],
                        )?;
                    }
                }
            }
            stats.applied += s.applied;
            stats.held += s.held;
            stats.skipped += s.skipped;
            stats.quarantined += s.quarantined;
            stats.conflicts += s.conflicts;
            Ok(true)
        })?;
        if !ok {
            return Ok(false);
        }
        if last {
            return Ok(true);
        }
        start = end;
    }
}

fn load_state_stopped(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT stopped FROM sync_state WHERE id = 1", [], |r| r.get(0))
}

/// pack を出す（自分の log の出し切った番号で）
fn write_pack(db: &Db, sd: &Path, lock_ms: &mut u64) -> Result<Option<i64>> {
    let st = load_state(&db.conn)?;
    let (Some(me), Some(inc)) = (st.sync_id, st.incarnation) else { return Ok(None) };
    let n = st.published_seq;
    if n == 0 || st.pending_pack > 0 {
        return Ok(None);
    }
    let dest = files::pack_path(sd, &me, n);
    if !dest.exists() {
        same_epoch(sd, &st.epoch)?;
        let bytes = build_pack_snapshot(db, &me, &inc, n)?;
        put_new(db, &sd.join("tmp").join(&me), &dest, &bytes)?;
    }
    in_tx(db, lock_ms, |c| {
        c.execute("UPDATE sync_state SET pack_seq = MAX(pack_seq, ?1) WHERE id = 1", [n])?;
        Ok(())
    })?;
    Ok(Some(n))
}

/// 片付け: 自分の log のうち、自分の最新の pack が覆い、全部の Mac が読み終えた物・古い pack（最新の 2 本を残す）
fn cleanup(db: &Db, sd: &Path, listed: bool, now: i64) -> Result<usize> {
    if !listed {
        return Ok(0);
    }
    let st = load_state(&db.conn)?;
    let Some(me) = st.sync_id else { return Ok(0) };
    let Some(names) = files::list(&sd.join("devices")) else { return Ok(0) };
    let mut ids: BTreeSet<String> = names.iter().filter_map(|n| n.strip_suffix(".json")).filter(|n| wire::is_hex32(n)).map(str::to_string).collect();
    ids.extend(read_map(&db.conn)?.into_keys());
    ids.remove(&me);
    let retired: BTreeSet<String> = db
        .conn
        .prepare("SELECT device FROM sync_read WHERE retired = 1")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut limit = st.pack_seq;
    for d in &ids {
        match files::read_device(sd, d) {
            DevRead::Ok(x) => {
                // 眠っている Mac・退いた ID は待たない（戻ったら pack で越える）
                let sleeping = parse_iso(&x.updated_at).is_none_or(|t| now - t > SLEEP_MS);
                if !sleeping && x.retired_by.is_none() && !retired.contains(d) {
                    limit = limit.min(x.read.get(&me).copied().unwrap_or(0));
                }
            }
            _ if retired.contains(d) => {}
            _ => return Ok(0), // 知っている Mac の記録が見えない = 消さない
        }
    }
    let mut doomed: Vec<PathBuf> = Vec::new();
    if let Some(logs) = files::list(&sd.join("log").join(&me)) {
        doomed.extend(logs.iter().filter_map(|x| files::parse_seq(x, ".jsonl")).filter(|s| *s <= limit).map(|s| files::log_path(sd, &me, s)));
    }
    if let Some(packs) = files::list(&sd.join("pack").join(&me)) {
        let mut nums: Vec<i64> = packs.iter().filter_map(|x| files::parse_seq(x, ".jsonl.gz")).collect();
        nums.sort_unstable();
        if nums.len() > 2 {
            doomed.extend(nums[..nums.len() - 2].iter().map(|s| files::pack_path(sd, &me, *s)));
        }
    }
    if doomed.is_empty() {
        return Ok(0);
    }
    // 消すのも置くのと同じ鍵の下で（同期をやめた後に置き場を変えない）
    gated(db, || Ok(doomed.iter().filter(|p| std::fs::remove_file(p).is_ok()).count()))
}

/// pack を出して片付ける（CLI の `pack`）
pub fn pack(db: &Db) -> Result<RunReport> {
    match pack_inner(db) {
        Err(e) if is_halted(&e) => Ok(RunReport { state: "off".into(), ..Default::default() }),
        Err(e) if is_refused(&e) => {
            let why = super::access::downgrade(db, &e.to_string())?;
            Ok(RunReport { state: "readonly".into(), reason: Some(why), ..Default::default() })
        }
        Err(e) if is_epoch_moved(&e) => {
            mark_epoch_moved(db)?;
            Ok(RunReport { state: "stopped".into(), reason: Some(EPOCH_MOVED.into()), ..Default::default() })
        }
        r => r,
    }
}

fn pack_inner(db: &Db) -> Result<RunReport> {
    let mut rep = RunReport::default();
    if !enabled(db)? {
        rep.state = "off".into();
        return Ok(rep);
    }
    let lib = match library(db)? {
        Ok(l) => l,
        Err((state, why)) => {
            rep.state = state;
            rep.reason = Some(why);
            return Ok(rep);
        }
    };
    let sd = files::sync_dir(&lib);
    if super::access::readonly(db)? {
        rep.state = "readonly".into();
        rep.reason = Some("読むだけで繋いでいるため、OpenCarrel フォルダに書きません".into());
        return Ok(rep);
    }
    let Some(_lock) = try_lock(db)? else {
        rep.state = "busy".into();
        return Ok(rep);
    };
    let st = load_state(&db.conn)?;
    // 置き場の世代がこの Mac の覚えた畳む途中の世代 = 別の Mac に畳まれたのではない（畳み終えるのは run）
    if st.epoch_pending.is_some() && files::read_format_full(&sd).is_some_and(|f| f.epoch == st.epoch_pending) {
        rep.state = "stopped".into();
        rep.reason = Some("履歴を畳む途中です（同期を 1 回回すと畳み終えます）".into());
        return Ok(rep);
    }
    same_epoch(&sd, &st.epoch)?;
    let mut lock_ms = 0u64;
    if let Pub::Collide = publish(db, &sd, &mut rep, &mut lock_ms)? {
        rep.state = "stopped".into();
        rep.reason = Some("同じ番号の log が別の中身で置かれていました（run で ID を採り直します）".into());
        return Ok(rep);
    }
    if let Some(n) = write_pack(db, &sd, &mut lock_ms)? {
        rep.packs.push(n);
    }
    let now = clock::now_ms();
    rep.cleaned = cleanup(db, &sd, files::list(&sd.join("devices")).is_some(), now)?;
    write_device(db, &sd, now, &mut lock_ms)?;
    rep.max_lock_ms = lock_ms;
    rep.state = "ok".into();
    Ok(rep)
}

// ---------------------------------------------------------------- enable / disable / 下見 / 状態

#[derive(Debug, Default, Serialize, Clone, PartialEq)]
pub struct Counts {
    pub items: i64,
    pub collections: i64,
    pub tags: i64,
    pub attachments: i64,
    pub annotations: i64,
    pub notes: i64,
    pub searches: i64,
}

pub(super) fn local_counts(conn: &Connection) -> rusqlite::Result<Counts> {
    let c = |t: &str| conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0));
    Ok(Counts {
        items: c("items")?,
        collections: c("collections")?,
        tags: c("tags")?,
        attachments: c("attachments")?,
        annotations: c("annotations")?,
        notes: c("notes")?,
        searches: c("saved_searches")?,
    })
}

#[derive(Debug, Serialize)]
pub struct RemoteDevice {
    pub id: String,
    pub name: String,
    pub pack: Option<i64>,
    pub counts: BTreeMap<String, i64>,
    /// 件数と同じ DOI / PMID の組を数えられた（最新の pack・pack が無ければ log を 1 番から上限まで）
    pub counted: bool,
}

/// 下見が pack の無い Mac の log を読む上限（本）。超える・欠けている・読めない → 数えない
pub const PREVIEW_LOGS: i64 = 64;

/// 下見の数え（文献の key → DOI / PMID・作った物・墓標）。pack と log の行を同じ形で受ける（後の行が前の値を上書きする）
#[derive(Default)]
struct Tally {
    born: BTreeSet<String>,
    dead: BTreeSet<String>,
    doi: BTreeMap<String, String>,
    pmid: BTreeMap<String, String>,
}

impl Tally {
    fn line(&mut self, l: &str) {
        let Ok(l) = serde_json::from_str::<wire::Line>(l) else { return };
        if l.t != "item" {
            return;
        }
        match l.f.as_str() {
            "$new" => {
                self.born.insert(l.k.clone());
            }
            "$del" => {
                self.dead.insert(l.k.clone());
            }
            "csl.DOI" => match l.v.as_str() {
                Some(s) => {
                    self.doi.insert(l.k.clone(), s.to_lowercase());
                }
                None => {
                    self.doi.remove(&l.k);
                }
            },
            "csl.PMID" => match l.v.as_str() {
                Some(s) => {
                    self.pmid.insert(l.k.clone(), s.to_string());
                }
                None => {
                    self.pmid.remove(&l.k);
                }
            },
            _ => {}
        }
    }

    /// log を 1 番から `last` 番（その Mac の記録の `last_seq`）まで読む。全部読めたら true。上限を超える・抜け（まだ届いていない・
    /// 片付けた）・欠け・壊れ → false。記録が読めなければ無い番号までを読み、その先の番号が 1 つでも見えれば false
    fn logs(&mut self, sd: &Path, id: &str, last: Option<i64>) -> bool {
        let stop = last.unwrap_or(PREVIEW_LOGS + 1);
        if stop > PREVIEW_LOGS && last.is_some() {
            return false;
        }
        for n in 1..=stop {
            match files::read_log(&files::log_path(sd, id, n)) {
                Got::Ok(_, lines) if n <= PREVIEW_LOGS => {
                    for i in 0..lines.len() {
                        self.line(lines.get(i));
                    }
                }
                Got::Missing if last.is_none() && n > 1 => {
                    // 記録が読めない: この先の番号が置き場にあれば抜け
                    let later = files::list(&sd.join("log").join(id))
                        .is_none_or(|ns| ns.iter().filter_map(|x| files::parse_seq(x, ".jsonl")).any(|x| x > n));
                    return !later;
                }
                _ => return false,
            }
        }
        last.is_some()
    }

    fn alive(&self) -> i64 {
        self.born.iter().filter(|k| !self.dead.contains(*k)).count() as i64
    }
}

#[derive(Debug, Serialize)]
pub struct DupPair {
    pub local_key: String,
    pub remote_key: String,
    pub by: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
pub struct Preview {
    pub local: Counts,
    pub remote: Vec<RemoteDevice>,
    pub duplicates: Vec<DupPair>,
    /// 置き場に既に `_sync/` がある（既にある蔵書に繋ぐ）
    pub sync_exists: bool,
    /// 手元の添付のうち、実体が置き場の `Library/` の外にある物の数（他の Mac には PDF が出ない）。置き場が見えなければ None
    pub outside_library: Option<i64>,
    /// 置き換えて繋ぐ（この Mac の蔵書を外して置き場の蔵書だけにする）を選べない理由の符号。None = 選べる
    pub replace_block: Option<String>,
    /// 置き場の世代が、この Mac の控えの世代と違う（別の Mac が履歴を畳んだ）= 合わせて繋ぐ・置き換えて繋ぐは選べず、繋ぎ直す
    pub rejoin_needed: bool,
    /// 置き場の同期の蔵書が読める（`_sync/format.json` がある = 読むだけで繋げる）
    pub format_ok: bool,
}

/// 手元の添付のうち、実体が `Library/` の外にある物の数
fn outside_count(conn: &Connection, lib: &Path) -> rusqlite::Result<i64> {
    let paths: Vec<String> = conn.prepare("SELECT path FROM attachments WHERE path <> ''")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(paths.iter().filter(|p| !wire::inside_library(lib, Path::new(p.as_str()))).count() as i64)
}

/// 繋ぐ前の下見: 置き場の各 Mac の最新の pack の件数・手元の件数・同じ DOI / PMID の文献の組（候補を返すだけ）
pub fn preview(db: &Db) -> Result<Preview> {
    let local = local_counts(&db.conn)?;
    let mut remote = Vec::new();
    let mut dups = Vec::new();
    let me = load_state(&db.conn)?.sync_id.unwrap_or_default();
    let Ok(lib) = library(db)? else {
        return Ok(Preview {
            local,
            remote,
            duplicates: dups,
            sync_exists: false,
            outside_library: None,
            replace_block: Some(super::replace::NO_LIBRARY.into()),
            rejoin_needed: false,
            format_ok: false,
        });
    };
    let sd = files::sync_dir(&lib);
    let sync_exists = sd.is_dir();
    let outside_library = Some(outside_count(&db.conn, &lib)?);
    let mut local_ids: Vec<(String, Option<String>, Option<String>)> = db
        .conn
        .prepare("SELECT key, doi, pmid FROM items")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    local_ids.retain(|x| x.1.is_some() || x.2.is_some());
    let mut seen = BTreeSet::new();
    for n in files::list(&sd.join("devices")).unwrap_or_default() {
        let Some(id) = n.strip_suffix(".json").filter(|x| wire::is_hex32(x)) else { continue };
        if id == me {
            continue;
        }
        let (name, last_seq) = match files::read_device(&sd, id) {
            DevRead::Ok(d) => (d.name, Some(d.last_seq)),
            _ => (String::new(), None),
        };
        // いちばん新しい pack を 1 行ずつ読む（全部を持たない）
        let mut nums: Vec<i64> = files::list(&sd.join("pack").join(id)).unwrap_or_default().iter().filter_map(|n| files::parse_seq(n, ".jsonl.gz")).collect();
        nums.sort_unstable();
        let newest = nums.last().copied();
        let mut counts = BTreeMap::new();
        let mut tally = Tally::default();
        let header = newest.and_then(|n| files::stream_pack(&files::pack_path(&sd, id, n), |l| tally.line(l)));
        let counted = match &header {
            Some(h) => {
                if let Some(o) = h.get("counts").and_then(|v| v.as_object()) {
                    counts = o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_i64()?))).collect();
                }
                true
            }
            // pack がまだ無い（始めた直後）・読めない → log を 1 番から上限まで読んで数える
            None => {
                tally = Tally::default();
                let ok = newest.is_none() && tally.logs(&sd, id, last_seq);
                if ok {
                    counts.insert("item".into(), tally.alive());
                }
                ok
            }
        };
        if counted {
            for (lk, ld, lp) in &local_ids {
                for (rk, rd) in &tally.doi {
                    if !tally.dead.contains(rk) && rk != lk && ld.as_deref() == Some(rd.as_str()) && seen.insert((lk.clone(), rk.clone())) {
                        dups.push(DupPair { local_key: lk.clone(), remote_key: rk.clone(), by: "doi".into(), value: rd.clone() });
                    }
                }
                for (rk, rp) in &tally.pmid {
                    if !tally.dead.contains(rk) && rk != lk && lp.as_deref() == Some(rp.as_str()) && seen.insert((lk.clone(), rk.clone())) {
                        dups.push(DupPair { local_key: lk.clone(), remote_key: rk.clone(), by: "pmid".into(), value: rp.clone() });
                    }
                }
            }
        }
        remote.push(RemoteDevice { id: id.into(), name, pack: header.and(newest), counts, counted });
    }
    let replace_block = super::replace::block(db, &remote)?;
    let fmt = files::read_format_full(&sd);
    let synced: bool = db.conn.query_row("SELECT EXISTS (SELECT 1 FROM sync_obj)", [], |r| r.get(0))?;
    let rejoin_needed = synced && fmt.as_ref().is_some_and(|f| f.epoch != load_state(&db.conn).map(|s| s.epoch).unwrap_or_default());
    Ok(Preview { local, remote, duplicates: dups, sync_exists, outside_library, replace_block, rejoin_needed, format_ok: fmt.is_some() })
}

#[derive(Debug, Serialize)]
pub struct EnableReport {
    pub sync_id: String,
    pub backup: Option<PathBuf>,
    pub preview: Preview,
}

/// 同期の前に取る写しの名前の頭
pub(super) const PRE_SYNC: &str = "pre-sync-";

/// 同期を入にする（読み書きで繋ぐ = [`enable_mode`] の `readonly = false`）
pub fn enable(db: &Db) -> Result<EnableReport> {
    enable_mode(db, false)
}

/// 同期を入にする（置き場が未設定・見えなければ断る・前に DB の写しを取る・今ある物と控えの key を全部 outbox に積む）。
/// `readonly` = 読むだけで繋ぐ（置き場に 1 バイトも書かない・既にある同期の蔵書 = `_sync/format.json` が要る・蔵書の編集の口は閉じる）
pub fn enable_mode(db: &Db, readonly: bool) -> Result<EnableReport> {
    let lib = match library(db)? {
        Ok(l) => l,
        Err((_, why)) => return Err(CoreError::BadInput(format!("同期を入にできません: {why}"))),
    };
    check_enable(db, &lib, readonly)?;
    let backup = crate::backup::snapshot(db, PRE_SYNC, 3)?;
    enable_after_backup(db, lib, backup, readonly)
}

/// 読むだけで繋ぐには置き場に同期の蔵書が要る・置き場の世代が変わった後に、前の世代の控えを持ったまま繋がない
/// （写しを取る前・蔵書を外す前に確かめる = 断るときは何も変えない）
pub(super) fn check_enable(db: &Db, lib: &Path, readonly: bool) -> Result<()> {
    let sd = files::sync_dir(lib);
    let fmt = files::read_format_full(&sd);
    if readonly {
        match &fmt {
            None => {
                return Err(CoreError::BadInput(
                    "読むだけで繋げません: OpenCarrel フォルダに同期している蔵書（Library/_sync/format.json）が見つかりません（共有したオーナーの Mac で同期を始めてから繋いでください）".into(),
                ))
            }
            Some(f) if f.read_min > files::FORMAT => {
                return Err(CoreError::BadInput("読むだけで繋げません: OpenCarrel フォルダの同期の形式が新しい版のものです（アプリを更新してください）".into()))
            }
            Some(_) => {}
        }
    }
    let st = load_state(&db.conn)?;
    let synced: bool = db.conn.query_row("SELECT EXISTS (SELECT 1 FROM sync_obj)", [], |r| r.get(0))?;
    if let Some(f) = &fmt {
        if synced && f.epoch != st.epoch {
            return Err(CoreError::BadInput(format!("同期を入にできません: {EPOCH_MOVED}")));
        }
    }
    Ok(())
}

/// 手元の全部の物（表の行と控えの物）を outbox に積む（enable の印つき = 次の差で、控えと違う値を全部出す）
pub(super) const OUTBOX_ALL: &str = "INSERT INTO sync_outbox (kind, key, enable)
   SELECT 'item', key, 1 FROM items
   UNION ALL SELECT 'collection', key, 1 FROM collections
   UNION ALL SELECT 'tag', name, 1 FROM tags
   UNION ALL SELECT 'attachment', key, 1 FROM attachments
   UNION ALL SELECT 'annotation', key, 1 FROM annotations
   UNION ALL SELECT 'note', key, 1 FROM notes
   UNION ALL SELECT 'search', name, 1 FROM saved_searches
   UNION ALL SELECT kind, key, 1 FROM sync_obj;";

/// 写しを取った後の enable（置き換えて繋ぐ・繋ぎ直すは写しを先に取って確かめてから蔵書を外し、ここへ来る）
pub(super) fn enable_after_backup(db: &Db, lib: PathBuf, backup: Option<PathBuf>, readonly: bool) -> Result<EnableReport> {
    let sd = files::sync_dir(&lib);
    if !readonly {
        let made = (|| -> std::io::Result<()> {
            for d in ["devices", "log", "pack", "tmp"] {
                std::fs::create_dir_all(sd.join(d))?;
            }
            if files::read_format(&sd).is_none() {
                let body = json!({ "format": files::FORMAT, "read_min": files::BASE_FORMAT, "write_min": files::BASE_FORMAT }).to_string();
                files::place_noreplace(&sd.join("tmp"), &sd.join("format.json"), body.as_bytes())?;
            }
            Ok(())
        })();
        if let Err(e) = made {
            if refused_kind(&e) {
                return Err(CoreError::BadInput(format!(
                    "同期を入にできません: OpenCarrel フォルダの同期のフォルダに書けません（{e}）。共有されたフォルダなら「読むだけ」で繋いでください"
                )));
            }
            return Err(e.into());
        }
    }
    let fmt = files::read_format_full(&sd)
        .ok_or_else(|| CoreError::BadInput("同期を入にできません: OpenCarrel フォルダの _sync/format.json が見えません".into()))?;
    let tx = db.write_tx()?;
    let st = load_state(&tx)?;
    let id = st.sync_id.unwrap_or_else(random_hex);
    let inc = st.incarnation.unwrap_or_else(random_hex);
    tx.execute(
        "UPDATE sync_state SET sync_id = ?1, incarnation = ?2, readonly = ?3, readonly_why = NULL, epoch = ?4, epoch_pending = NULL, epoch_moved = 0 WHERE id = 1",
        params![id, inc, readonly as i64, fmt.epoch],
    )?;
    tx.execute(
        "UPDATE sync_gate SET enabled = 1, applying = 0, readonly = ?1 WHERE id = 1",
        [(readonly || fmt.write_min > files::FORMAT) as i64],
    )?;
    tx.execute_batch(OUTBOX_ALL)?;
    tx.commit()?;
    write_marker(db, &id, &inc);
    // 下見の失敗で、入にした事を失敗にしない（下見は件数を見せるだけ）
    let preview = preview(db).unwrap_or_else(|_| Preview {
        local: local_counts(&db.conn).unwrap_or_default(),
        remote: Vec::new(),
        duplicates: Vec::new(),
        sync_exists: true,
        outside_library: None,
        replace_block: Some(super::replace::ENABLED.into()),
        rejoin_needed: false,
        format_ok: true,
    });
    Ok(EnableReport { sync_id: id, backup, preview })
}

/// 同期を切にする（outbox を空に。控えと置き場のファイルは残す）
pub fn disable(db: &Db) -> Result<()> {
    let tx = db.write_tx()?;
    tx.execute("UPDATE sync_gate SET enabled = 0, applying = 0 WHERE id = 1", [])?;
    tx.execute("DELETE FROM sync_outbox", [])?;
    tx.commit()?;
    // 走っている回が切の確かめの後に置いている最中なら、置き終わるのを待つ（戻った後に置き場のファイルが増えない）。
    // 鍵のファイルを開けない所では、回の側も開けずに置けない
    drop(place_guard(db).ok());
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct DeviceStatus {
    pub id: String,
    pub name: String,
    pub me: bool,
    pub last_seq: Option<i64>,
    pub read_by_me: i64,
    pub updated_at: Option<String>,
    pub sleeping: bool,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub sync_id: Option<String>,
    pub library: Option<PathBuf>,
    pub reachable: bool,
    pub stopped: Option<String>,
    pub last_ok_at: Option<String>,
    pub devices_visible: bool,
    pub devices: Vec<DeviceStatus>,
    pub held: i64,
    pub held_until: Option<String>,
    /// 上書きされた変更（負けた値と今の値が同じ行 = 後で揃った物は数えない）
    pub conflicts: i64,
    /// 重複の候補の組の数（同じ DOI / PMID の文献・ゴミ箱の中は除く）
    pub duplicates: i64,
    pub skipped: i64,
    pub quarantined: i64,
    /// 表の姿が控えと食い違ったまま止まっている物（表に書けない値・Library/ の外を指すパス・手元の key の重なりなど）
    pub stuck: i64,
    pub missing_pdfs: i64,
    pub outbox: i64,
    pub unpublished: i64,
    pub clock_ahead_ms: i64,
    pub tag_duplicates: Vec<String>,
    /// 保留の行の出どころ = 時計がずれている Mac（ID → 行の数・いちばん先の時刻）
    pub held_by: BTreeMap<String, (i64, String)>,
    /// 末尾の検査が合わない・一時的に読めないまま待っているファイル（Mac・ファイル・いつから）。読めないままの `devices/<ID>.json` も含む
    pub waiting: Vec<(String, String, String)>,
    /// 今この蔵書が読むだけか（選んだ・書き込みが拒まれて落とした・置き場の形式が新しい）= 蔵書の編集の口が閉じている
    pub readonly: bool,
    /// 利用者が読むだけを選んでいる（書き込みが拒まれて落とした場合も入る）
    pub readonly_chosen: bool,
    /// 書き込みが置き場に拒まれて読むだけに落とした理由
    pub readonly_why: Option<String>,
    /// 置き場の形式が新しい版なので読むだけ
    pub readonly_format: bool,
    /// 置き場の世代が変わった（別の Mac が履歴を畳んだ）= 繋ぎ直すまで止まっている
    pub epoch_moved: bool,
    /// この Mac の表示名（置き場の `devices/` に書く名前）と、利用者が付けた名前か
    pub device_name: String,
    pub device_name_custom: bool,
    /// ゴミ箱の文献とフォルダの数（履歴を畳む前に完全に削除する物）
    pub trash: i64,
}

/// 状態（置き場に書かない・DB にも書かない）
pub fn status(db: &Db) -> Result<Status> {
    let conn = &db.conn;
    let en = enabled(db)?;
    let st = load_state(conn)?;
    let (stopped, last_ok, hlc): (Option<String>, Option<String>, String) =
        conn.query_row("SELECT stopped, last_ok_at, hlc FROM sync_state WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let cnt = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0));
    let now = clock::now_ms();
    let lib = library(db)?;
    let (library_path, reachable, stopped) = match &lib {
        Ok(l) => (Some(l.clone()), files::sync_dir(l).is_dir(), stopped),
        Err((_, why)) => (None, false, Some(why.clone())),
    };
    let mut devices = Vec::new();
    let mut visible = false;
    let reads = read_map(conn)?;
    if let Ok(l) = &lib {
        let sd = files::sync_dir(l);
        let listed = files::list(&sd.join("devices"));
        visible = listed.is_some();
        let mut ids: BTreeSet<String> = reads.keys().cloned().collect();
        ids.extend(listed.unwrap_or_default().iter().filter_map(|n| n.strip_suffix(".json")).filter(|n| wire::is_hex32(n)).map(str::to_string));
        if let Some(me) = &st.sync_id {
            ids.insert(me.clone());
        }
        for id in ids {
            let (name, last, upd) = match files::read_device(&sd, &id) {
                DevRead::Ok(d) => (d.name, Some(d.last_seq), Some(d.updated_at)),
                _ => (String::new(), None, None),
            };
            let sleeping = upd.as_deref().and_then(parse_iso).is_none_or(|t| now - t > SLEEP_MS);
            devices.push(DeviceStatus {
                me: st.sync_id.as_deref() == Some(id.as_str()),
                read_by_me: reads.get(&id).copied().unwrap_or(0),
                id,
                name,
                last_seq: last,
                updated_at: upd,
                sleeping,
            });
        }
    }
    let missing_pdfs = match &lib {
        Ok(l) => {
            let canon = std::fs::canonicalize(l).unwrap_or_else(|_| l.clone());
            let paths: Vec<String> = conn.prepare("SELECT path FROM attachments")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            paths
                .iter()
                .filter(|p| {
                    let p = Path::new(p.as_str());
                    (p.starts_with(l) || p.starts_with(&canon)) && !p.exists()
                })
                .count() as i64
        }
        Err(_) => 0,
    };
    let mut held_by: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for b in conn.prepare("SELECT body FROM sync_held")?.query_map([], |r| r.get::<_, String>(0))? {
        if let Ok(l) = serde_json::from_str::<wire::Line>(&b?) {
            let e = held_by.entry(l.d.clone()).or_insert((0, String::new()));
            e.0 += 1;
            let t = clock::iso(clock::ms_of(&l.c));
            if t > e.1 {
                e.1 = t;
            }
        }
    }
    let waiting: Vec<(String, String, String)> = conn
        .prepare("SELECT device, file, since FROM sync_wait ORDER BY since")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut waiting = waiting;
    let devwait: Vec<(String, String)> =
        conn.prepare("SELECT device, since FROM sync_devwait ORDER BY since")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (d, since) in devwait {
        waiting.push((d.clone(), format!("devices/{d}.json"), since));
    }
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for n in conn.prepare("SELECT name FROM tags")?.query_map([], |r| r.get::<_, String>(0))? {
        *groups.entry(wire::tag_key(&n?)).or_default() += 1;
    }
    let fmt = lib.as_ref().ok().and_then(|l| files::read_format_full(&files::sync_dir(l)));
    let readonly_format = fmt.as_ref().is_some_and(|f| f.write_min > files::FORMAT);
    let epoch_moved = en
        && (st.epoch_moved || fmt.as_ref().is_some_and(|f| f.epoch != st.epoch && !(st.epoch_pending.is_some() && st.epoch_pending == f.epoch)));
    let gate_ro: bool = conn.query_row("SELECT readonly FROM sync_gate WHERE id = 1", [], |r| r.get::<_, i64>(0))? != 0;
    let device_name = st.device_name.clone().filter(|n| !n.trim().is_empty());
    Ok(Status {
        readonly: en && (gate_ro || st.readonly || readonly_format),
        readonly_chosen: st.readonly,
        readonly_why: st.readonly_why.clone().filter(|_| st.readonly),
        readonly_format,
        epoch_moved,
        device_name_custom: device_name.is_some(),
        device_name: device_name.unwrap_or_else(|| st.sync_id.as_deref().map(default_device_name).unwrap_or_default()),
        trash: cnt("SELECT (SELECT COUNT(*) FROM items WHERE deleted_at IS NOT NULL) + (SELECT COUNT(*) FROM collections WHERE deleted_at IS NOT NULL)")?,
        enabled: en,
        sync_id: st.sync_id,
        library: library_path,
        reachable,
        stopped,
        last_ok_at: last_ok_of(db, last_ok),
        devices_visible: visible,
        devices,
        held: cnt("SELECT COUNT(*) FROM sync_held")?,
        held_until: conn.query_row("SELECT MAX(clock) FROM sync_held", [], |r| r.get::<_, Option<String>>(0))?.map(|c| clock::iso(clock::ms_of(&c))),
        conflicts: super::lists::conflict_count(db)?,
        duplicates: super::lists::duplicate_count(conn)?,
        skipped: cnt("SELECT COUNT(*) FROM sync_skipped")?,
        quarantined: cnt("SELECT COUNT(DISTINCT kind || ' ' || key) FROM sync_quarantine")?,
        stuck: cnt("SELECT COUNT(*) FROM sync_obj WHERE stuck = 1")?,
        missing_pdfs,
        outbox: cnt("SELECT COUNT(*) FROM sync_outbox")?,
        unpublished: cnt("SELECT COUNT(*) FROM sync_out")? + (st.pending_pack > 0) as i64,
        clock_ahead_ms: (clock::ms_of(&hlc) - now - clock::FUTURE_MS).max(0),
        tag_duplicates: groups.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect(),
        held_by,
        waiting,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 印のファイルを書けない状態は、変わったときだけログの 1 行になる（毎周期出さない）
    #[test]
    fn ok_file_failure_is_logged_once_per_state() {
        let p = PathBuf::from("/nonexistent-dir-for-test/dbsync-x.ok");
        let fail = || std::fs::write(&p, "x");
        assert!(ok_write_note(&p, fail()).is_some(), "最初の失敗をログに出さない");
        assert!(ok_write_note(&p, fail()).is_none(), "同じ失敗を毎回ログに出した");
        assert!(ok_write_note(&p, Ok(())).is_none());
        assert!(ok_write_note(&p, fail()).is_some(), "書けた後の失敗をログに出さない");
    }
}
