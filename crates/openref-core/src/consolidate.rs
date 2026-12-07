//! 「まとめる」= 既にある PDF を置き場 `OpenCarrel/Library/All Papers/` へコピーして繋ぎ直す（元は消さない）。
//!
//! - 対象 = 置き場（`opencarrel_root`）が設定されている蔵書の、`<root>/Library/` の外を指す添付すべて（`managed` も `linked` も）
//! - 流れ = [`preview`]（何も書かない）→ [`run`]: DB の写し（`pre-consolidate-`）→ 1 件ずつコピー（tx の外・同じフォルダの一時ファイル →
//!   fsync → 「無ければ置く」の rename）→ md5 の照合 → コピーが済んだ分を **1 つの `write_tx` の中で** `path` と `mode='linked'` に書く
//!   （tx の中で各行を読み直し、`path` がコピーを始めたときのままの行だけ = 別のプロセスが消した・差し替えた行は触らない）
//! - **元のファイルは消さない・動かさない・改名しない**（読むだけ）。行は作り直さない = 全文の索引・注釈・ノートは行に付いたまま
//! - 何度流しても同じ結果: この Mac が作ったコピーと一時ファイルは控え（`<app_dir>/consolidate-ledger.jsonl`・追記型）に書いてから作る。
//!   次の回は控えにあるコピーを md5 で確かめて使う（合わなければ消して作り直す）・使わない物は消す = 孤児を残さない。消すのは控えにあり、
//!   置き場の `Library/All Papers/<頭文字>/` の中・名前が ` [<key>]`・通常のファイル、の検査を通った物だけ。控えに無い同じ key の名前の
//!   ファイル（利用者が編集したコピー・別の Mac の物）には触らず、新しいコピーは付番の別の名前で置いて報告する
//! - 繋ぎ直しの前に落ちても DB は元を指したまま。写しは 1 件以上繋ぎ直すときだけ、繋ぎ直しの直前に取る
//! - 登録の md5 と今の中身が違う添付は、今の中身でまとめて md5 を更新し報告する（今の中身を正とする）。元とコピーが合わない
//!   （途中で元が変わった・コピーが壊れた）・元が無い・読めない添付は飛ばして報告する（止まらない）。同じ元を 2 つの添付が指していれば、
//!   それぞれの key の名前で 2 つできる（行ごとに 1 ファイル）
//! - 移行（`import`）とは同じジョブのロック（`.openref-import.lock`）を取る = 同時に走らない

use crate::{carrel_root, drive_layout, model, CoreError, Db, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use unicode_normalization::UnicodeNormalization;

/// 実行の前の DB の写しの接頭辞（`<app_dir>/backup/pre-consolidate-<時刻>.sqlite`）
pub const BACKUP_PREFIX: &str = "pre-consolidate-";
/// 写しを残す個数（新しい順）
pub const BACKUP_KEEP: usize = 3;
/// コピーの一時ファイルの接頭辞（置き場の `All Papers/<頭文字>/` の中・控えに書いてから作る）
const TMP_PREFIX: &str = ".openref-consolidate-";
/// この Mac が作ったコピーの控え（`<app_dir>/` の中）
const LEDGER: &str = "consolidate-ledger.jsonl";
/// 空き容量の余裕（コピーの合計に足す）
const SPACE_MARGIN: u64 = 256 << 20;
/// 1 回に読む量
const CHUNK: usize = 1 << 20;

/// 元の置き場の種類
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// アプリの内部（`<app_dir>/storage/`）
    Internal,
    /// Google Drive などの `OpenRef/All Papers`（以前の版の Drive の書き先）
    Openref,
    /// Paperpile が管理するフォルダ `Paperpile/`（中身は 1 バイトも変えない = 読むだけ）
    Paperpile,
    /// それ以外（移行で「リンク」を選んだ任意の場所など）
    Other,
}

/// 区画のどれかが `name`（大小無視・NFC）
fn has_component(p: &Path, name: &str) -> Option<PathBuf> {
    let mut acc = PathBuf::new();
    for c in p.components() {
        acc.push(c.as_os_str());
        if let Component::Normal(s) = c {
            if s.to_string_lossy().nfc().collect::<String>().eq_ignore_ascii_case(name) {
                return Some(acc);
            }
        }
    }
    None
}

/// 元の置き場の種類と、その置き場のフォルダ（Finder で開く口。その他 = ファイルの親）
fn classify(path: &Path, storage: Option<&Path>) -> (Origin, PathBuf) {
    if let Some(s) = storage {
        if path.starts_with(s) {
            return (Origin::Internal, s.to_path_buf());
        }
    }
    if let Some(pp) = has_component(path, "Paperpile") {
        return (Origin::Paperpile, pp);
    }
    if let Some(or) = has_component(path, "OpenRef") {
        if path.strip_prefix(&or).ok().and_then(|r| r.components().next()).is_some_and(|c| c.as_os_str() == "All Papers") {
            return (Origin::Openref, or);
        }
    }
    (Origin::Other, path.parent().map(Path::to_path_buf).unwrap_or_default())
}

fn nfc(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().nfc().collect::<String>())
}

/// `path` が置き場の `Library/` の中か（字面の NFC か、symlink を解いた実体で）
fn inside(path: &Path, lib: &Path, lib_canon: &Path) -> bool {
    if nfc(path).starts_with(nfc(lib)) {
        return true;
    }
    std::fs::canonicalize(path).is_ok_and(|c| nfc(&c).starts_with(nfc(lib_canon)))
}

/// 名前の末尾の ` [<key>]`（` (n)` の付番と拡張子の前）
pub(crate) fn key_in_name(name: &str) -> Option<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r" \[([0-9A-Za-z]{8})\](?: \(\d+\))?\.[^.]+$").expect("固定の正規表現"));
    Some(re.captures(name)?[1].to_string())
}

/// 添付の行（読んだときの姿）
#[derive(Debug, Clone)]
struct Row {
    key: String,
    item_key: String,
    path: String,
    md5: Option<String>,
    csl: Value,
}

fn read_rows(db: &Db) -> Result<Vec<Row>> {
    let mut stmt = db.conn.prepare(
        "SELECT a.key, i.key, a.path, a.md5, i.csl FROM attachments a JOIN items i ON i.id = a.item_id ORDER BY a.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (key, item_key, path, md5, csl) = row?;
        out.push(Row {
            key,
            item_key,
            path,
            md5: md5.filter(|m| !m.trim().is_empty()).map(|m| m.trim().to_ascii_lowercase()),
            csl: serde_json::from_str(&csl).unwrap_or(Value::Null),
        });
    }
    Ok(out)
}

/// 置き場の名前（`<頭文字>`・`<著者 年 - 題名> [<key>].<拡張子>`）。拡張子は元のファイルのもの（`.pdf` 以外も名前を偽らない）
fn target_name(row: &Row) -> (String, String) {
    let (initial, name) = drive_layout::library_target(&row.csl, &row.key);
    let ext = Path::new(&row.path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "pdf".into());
    if ext == "pdf" {
        return (initial, name);
    }
    let stem = name.strip_suffix(".pdf").unwrap_or(&name);
    (initial, format!("{stem}.{ext}"))
}

/// 置き場の `All Papers/<頭文字>/` にある ` [<key>]` の名前のファイル（key → パス）
fn scan_library(lib: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let Ok(rd) = std::fs::read_dir(lib.join("All Papers")) else { return out };
    for d in rd.flatten() {
        if !d.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            let name = f.file_name().to_string_lossy().nfc().collect::<String>();
            if name.starts_with('.') || !f.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            if let Some(k) = key_in_name(&name) {
                out.entry(k).or_default().push(f.path());
            }
        }
    }
    for v in out.values_mut() {
        v.sort();
    }
    out
}

/// 空き容量（置き場のボリューム・バイト）
fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: c は NUL 終端・st は成功したときだけ読む
        if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
            return None;
        }
        let st = unsafe { st.assume_init() };
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// 飛ばした添付
#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub key: String,
    pub item_key: String,
    pub title: String,
    /// 元のファイル（画面の形 = [`carrel_root::display_path`]）
    pub path: String,
    pub reason: String,
}

/// 元の置き場ごとの件数
#[derive(Debug, Clone, Serialize)]
pub struct OriginCount {
    pub origin: Origin,
    pub count: usize,
    pub bytes: u64,
}

/// 元の置き場のフォルダ（Finder で開く口）
#[derive(Debug, Clone, Serialize)]
pub struct SourceFolder {
    pub origin: Origin,
    /// 絶対パス（Finder で開く）
    pub path: String,
    /// 画面の形
    pub display: String,
}

/// 下見の結果（何も書かない）
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    /// 置き場（画面の形）
    pub root: String,
    /// 添付の総数
    pub attachments: usize,
    /// 既に置き場の `Library/` の中を指している数
    pub inside: usize,
    /// まとめる対象（`Library/` の外を指す・元のファイルがある）
    pub targets: usize,
    /// 対象の合計バイト
    pub bytes: u64,
    pub by_origin: Vec<OriginCount>,
    /// 元のファイルが見つからない・読めない（飛ばす）
    pub missing: Vec<Skipped>,
    /// 対象のうち未ダウンロード（SF_DATALESS）の数 = コピーで取り寄せが起きる
    pub dataless: usize,
    pub dataless_bytes: u64,
    /// 置き場に同じ key・同じ大きさのコピーが既にある数（md5 を確かめて使う = コピーし直さない見込み）
    pub reusable: usize,
    /// これからコピーする見込みのバイト
    pub need_bytes: u64,
    /// 置き場のボリュームの空き（分からなければ None）
    pub free_bytes: Option<u64>,
    /// 空きが足りる（分からなければ true = 書くときの失敗で止まる）
    pub enough_space: bool,
    pub sources: Vec<SourceFolder>,
}

/// 進み具合
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    /// "copy" / "relink"
    pub phase: &'static str,
    pub done: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// 今の文献の題名
    pub title: String,
}

/// 実行の結果
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// 繋ぎ直した数（新しくコピーした + 置き場にあったこの Mac のコピーを使った）
    pub consolidated: usize,
    /// そのうち置き場にあったこの Mac のコピーを使った数（コピーし直さなかった）
    pub reused: usize,
    /// 実行の前から置き場の中を指していた数
    pub inside: usize,
    pub skipped: Vec<Skipped>,
    /// 登録の md5 と今の中身が違ったが、今の中身でまとめた（行の md5 を今の値に更新した）添付
    pub md5_updated: Vec<Skipped>,
    /// 置き場に同じ名前の別のファイルがあったので残した（新しいコピーは別の名前）。`path` = 残したファイル（画面の形）
    pub kept_files: Vec<Skipped>,
    /// 途中で止めた（済んだ分は繋ぎ直してある）
    pub cancelled: bool,
    /// 繋ぎ直しの直前に取った DB の写し（1 件も繋ぎ直さない回は取らない）
    pub backup_path: Option<String>,
    /// 元の置き場（元は残っている = アプリは消さない。種類ごとに画面の文を分ける）
    pub sources: Vec<SourceFolder>,
}

/// 試験で失敗を差し込む口（画面と CLI は既定のまま）
#[doc(hidden)]
#[derive(Default)]
pub struct Hooks {
    /// 1 件のコピーの最初の 1 塊を書いた後（key・元のファイル・一時ファイル・置く予定の名前）
    pub during_copy: Option<Box<dyn Fn(&str, &Path, &Path, &Path) + Send + Sync>>,
    /// 一時ファイルを fsync した後・照合の前（key・一時ファイル）
    pub after_copy: Option<Box<dyn Fn(&str, &Path) + Send + Sync>>,
    /// 繋ぎ直しの tx を開く直前（Err を返すとそこで落ちる = 繋ぎ直さずに戻る）
    pub before_relink: Option<Box<dyn Fn() -> Result<()> + Send + Sync>>,
    /// 空き容量の値を差し替える
    pub free_bytes: Option<u64>,
}

/// 置き場の `Library/` と、その実体
fn library_of(db: &Db) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let Some(root) = carrel_root::root(db)? else {
        return Err(CoreError::BadInput("OpenCarrel フォルダが設定されていません".into()));
    };
    match carrel_root::target_for(&root) {
        carrel_root::Target::Library(lib) => {
            let canon = std::fs::canonicalize(&lib).unwrap_or_else(|_| lib.clone());
            Ok((root, lib, canon))
        }
        carrel_root::Target::Unreachable { reason, .. } => {
            // 「新しい PDF を Mac 内に保存しました」の文は書き先の文 = ここでは使えない理由だけを言う
            let why = reason.split('、').next().unwrap_or(&reason).trim_end_matches("ため").to_string();
            Err(CoreError::BadInput(format!("OpenCarrel フォルダが使えないため、まとめられません（{why}）")))
        }
        carrel_root::Target::Unset => Err(CoreError::BadInput("OpenCarrel フォルダが設定されていません".into())),
    }
}

/// 1 件の候補（下見と実行で同じ判定）
struct Candidate {
    row: Row,
    origin: Origin,
    folder: PathBuf,
    size: u64,
    dataless: bool,
}

fn skipped(row: &Row, home: &Path, reason: String) -> Skipped {
    Skipped {
        key: row.key.clone(),
        item_key: row.item_key.clone(),
        title: model::s(&row.csl, "title").unwrap_or("").to_string(),
        path: carrel_root::display_path(Path::new(&row.path), home),
        reason,
    }
}

/// 行を「中」「対象」「飛ばす」に分ける（ファイルシステムは stat だけ = 中身を読まない・取り寄せを起こさない）
fn sort_rows(rows: Vec<Row>, lib: &Path, lib_canon: &Path, storage: Option<&Path>, home: &Path) -> (usize, Vec<Candidate>, Vec<Skipped>) {
    let mut inside_n = 0;
    let mut cands = Vec::new();
    let mut missing = Vec::new();
    for row in rows {
        let p = Path::new(&row.path);
        if p.is_absolute() && inside(p, lib, lib_canon) {
            inside_n += 1;
            continue;
        }
        if !p.is_absolute() {
            missing.push(skipped(&row, home, "パスが絶対パスではありません".into()));
            continue;
        }
        match std::fs::metadata(p) {
            Ok(m) if m.is_file() => {
                let (origin, folder) = classify(p, storage);
                cands.push(Candidate { origin, folder, size: m.len(), dataless: crate::util::dataless(&m), row });
            }
            Ok(_) => missing.push(skipped(&row, home, "通常のファイルではありません".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(skipped(&row, home, "元のファイルが見つかりません".into())),
            Err(e) => missing.push(skipped(&row, home, format!("元のファイルを読めません: {e}"))),
        }
    }
    (inside_n, cands, missing)
}

fn sources_of(cands: &[Candidate], home: &Path) -> Vec<SourceFolder> {
    let mut seen: BTreeMap<(Origin, PathBuf), ()> = BTreeMap::new();
    for c in cands {
        seen.insert((c.origin, c.folder.clone()), ());
    }
    let mut out: Vec<SourceFolder> = seen
        .into_keys()
        .map(|(origin, p)| SourceFolder { origin, display: carrel_root::display_path(&p, home), path: p.to_string_lossy().into_owned() })
        .collect();
    // その他（ファイルの親）は多くなりうる = 20 まで
    let mut other = 0;
    out.retain(|s| s.origin != Origin::Other || {
        other += 1;
        other <= 20
    });
    out
}

/// 下見（何も書かない・中身を読まない）
pub fn preview<G: Deref<Target = Db>>(db: impl Fn() -> Result<G>, home: &Path) -> Result<Preview> {
    preview_with(db, home, &Hooks::default())
}

/// 前の回のこの Mac のコピーで、使える見込みの物（控えにあり・置いた記録があり・今もあり・大きさが元と同じ）
fn reusable_size(owned: &HashMap<String, Vec<LedgerEntry>>, c: &Candidate) -> bool {
    owned.get(&c.row.key).is_some_and(|v| v.iter().any(|e| e.placed.is_some() && std::fs::symlink_metadata(&e.dest).is_ok_and(|m| m.is_file() && m.len() == c.size)))
}

#[doc(hidden)]
pub fn preview_with<G: Deref<Target = Db>>(db: impl Fn() -> Result<G>, home: &Path, hooks: &Hooks) -> Result<Preview> {
    let (root, lib, lib_canon, rows, storage, app_dir) = {
        let db = db()?;
        let (root, lib, canon) = library_of(&db)?;
        (root, lib, canon, read_rows(&db)?, db.storage_root(), db.app_dir())
    };
    let total = rows.len();
    let (inside_n, cands, missing) = sort_rows(rows, &lib, &lib_canon, storage.as_deref(), home);
    // 控えは読むだけ（書かない）
    let ledger = LedgerFile(app_dir.as_ref().map(|d| d.join(LEDGER)));
    let owned = by_key(ledger.load()?);
    let mut by: BTreeMap<Origin, (usize, u64)> = BTreeMap::new();
    let (mut bytes, mut need, mut reusable, mut dl, mut dl_bytes) = (0u64, 0u64, 0usize, 0usize, 0u64);
    for c in &cands {
        let e = by.entry(c.origin).or_default();
        e.0 += 1;
        e.1 += c.size;
        bytes += c.size;
        if c.dataless {
            dl += 1;
            dl_bytes += c.size;
        }
        if reusable_size(&owned, c) {
            reusable += 1;
        } else {
            need += c.size;
        }
    }
    let free = hooks.free_bytes.or_else(|| free_bytes(&lib));
    Ok(Preview {
        root: carrel_root::display_path(&root, home),
        attachments: total,
        inside: inside_n,
        targets: cands.len(),
        bytes,
        by_origin: by.into_iter().map(|(origin, (count, bytes))| OriginCount { origin, count, bytes }).collect(),
        missing,
        dataless: dl,
        dataless_bytes: dl_bytes,
        reusable,
        need_bytes: need,
        free_bytes: free,
        enough_space: free.is_none_or(|f| f >= need.saturating_add(SPACE_MARGIN)),
        sources: sources_of(&cands, home),
    })
}

// ---- 控え（この Mac が作ったコピーと一時ファイル）= 追記型の JSON Lines ----
// 1 行 = {"op":"add",key,tmp,dest}（一時ファイルを作る前）/ {"op":"placed",dest,md5,size,mtime_ns,ino}（置いた後 = 元の md5 と元の姿）/
// {"op":"drop",dest}。1 件ごとは 1 行の追記 + fsync（全体を書き直さない）。末尾の欠けた行（書いている途中で落ちた）は捨てる。
// 途中の行が読めない・大きすぎる控えは黙って空にせず止める（前のコピーが追跡から外れて孤児になる）。片付けの後に 1 回だけ書き直す

/// 控えの大きさの上限（1 行 ~400 バイト = 10 万件で 40 MB）
const LEDGER_MAX: u64 = 64 << 20;

/// 置いたときの元の md5 と元の姿（次の回で、元が同じ姿なら元を読み直さずに照合する）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Placed {
    md5: String,
    size: u64,
    mtime_ns: i64,
    ino: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct LedgerEntry {
    key: String,
    tmp: String,
    dest: String,
    placed: Option<Placed>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum LedgerLine {
    Add { key: String, tmp: String, dest: String },
    Placed { dest: String, #[serde(flatten)] p: Placed },
    Drop { dest: String },
}

struct LedgerFile(Option<PathBuf>);

impl LedgerFile {
    fn load(&self) -> Result<Vec<LedgerEntry>> {
        let Some(p) = &self.0 else { return Ok(Vec::new()) };
        let broken = |why: String| {
            CoreError::Conflict(format!(
                "まとめるの控え（{}）が壊れているため始めません（{why}）。控えのファイルを確かめてください（消すと、前の回のコピーが追跡から外れて OpenCarrel フォルダに残ります）",
                p.display()
            ))
        };
        let meta = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() {
            return Err(broken("通常のファイルではありません".into()));
        }
        if meta.len() > LEDGER_MAX {
            return Err(broken(format!("大きすぎます（{} バイト）", meta.len())));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(p)?.take(LEDGER_MAX + 1).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        let complete = text.ends_with('\n');
        let lines: Vec<&str> = text.split('\n').collect();
        let mut out: Vec<LedgerEntry> = Vec::new();
        let n = lines.len();
        for (i, l) in lines.into_iter().enumerate() {
            if l.trim().is_empty() {
                continue;
            }
            let last = i + 1 == n && !complete;
            let line: LedgerLine = match serde_json::from_str(l) {
                Ok(v) => v,
                Err(_) if last => break, // 書いている途中で落ちた末尾 = 捨てる
                Err(e) => return Err(broken(format!("{} 行目: {e}", i + 1))),
            };
            match line {
                LedgerLine::Add { key, tmp, dest } => {
                    out.retain(|e| e.dest != dest);
                    out.push(LedgerEntry { key, tmp, dest, placed: None });
                }
                LedgerLine::Placed { dest, p } => {
                    if let Some(e) = out.iter_mut().rev().find(|e| e.dest == dest) {
                        e.placed = Some(p);
                    }
                }
                LedgerLine::Drop { dest } => out.retain(|e| e.dest != dest),
            }
        }
        Ok(out)
    }
    fn append(&self, line: &LedgerLine) -> Result<()> {
        let Some(p) = &self.0 else { return Ok(()) };
        let mut s = serde_json::to_string(line)?;
        s.push('\n');
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p)?;
        f.write_all(s.as_bytes())?;
        f.sync_data()?;
        Ok(())
    }
    /// 書き直す（片付けの後に 1 回）。空なら消す
    fn rewrite(&self, entries: &[LedgerEntry]) -> Result<()> {
        let Some(p) = &self.0 else { return Ok(()) };
        if entries.is_empty() {
            return match std::fs::remove_file(p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        let mut s = String::new();
        for e in entries {
            s += &serde_json::to_string(&LedgerLine::Add { key: e.key.clone(), tmp: e.tmp.clone(), dest: e.dest.clone() })?;
            s.push('\n');
            if let Some(pl) = &e.placed {
                s += &serde_json::to_string(&LedgerLine::Placed { dest: e.dest.clone(), p: pl.clone() })?;
                s.push('\n');
            }
        }
        let tmp = p.with_extension(format!("jsonl.{:016x}.tmp", fastrand::u64(..)));
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(s.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, p)?;
        Ok(())
    }
}

fn by_key(entries: Vec<LedgerEntry>) -> HashMap<String, Vec<LedgerEntry>> {
    let mut m: HashMap<String, Vec<LedgerEntry>> = HashMap::new();
    for e in entries {
        m.entry(e.key.clone()).or_default().push(e);
    }
    m
}

/// 控えのパスが「この Mac がまとめるで作った物」の形か（消す直前の検査）: 今の置き場の `Library/All Papers/<頭文字>/` の直下
/// （字面でも、フォルダの実体でも）・`tmp` なら `.openref-consolidate-<key>-….part`・そうでなければ名前の末尾が ` [<key>]`（付番可）・
/// 通常のファイル（symlink でない）
fn owned_path_ok(path: &Path, key: &str, tmp: bool, lib: &Path, lib_canon: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_string_lossy().nfc().collect::<String>())) else {
        return false;
    };
    let ap = lib.join("All Papers");
    if dir.parent() != Some(ap.as_path()) || dir.file_name().is_none() {
        return false;
    }
    if !std::fs::canonicalize(dir).is_ok_and(|c| c.parent() == Some(lib_canon.join("All Papers").as_path())) {
        return false;
    }
    let named = if tmp {
        name.starts_with(&format!("{TMP_PREFIX}{key}-")) && name.ends_with(".part")
    } else {
        key_in_name(&name).as_deref() == Some(key)
    };
    named && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// 控えを片付ける（実行の始めと終わり）: 一時ファイルは（検査を通れば）消す・コピーは、どれかの行が指していれば控えから外す・
/// `keep`（今回の対象の key）なら残す（照合して使うか作り直す）・それ以外は（検査を通れば）消す。検査を通らない物は消さずに
/// 控えから外して知らせる。戻り値 = 残した控え（key ごと）と知らせ
fn settle_ledger<G: Deref<Target = Db>>(
    ledger: &LedgerFile,
    db: &impl Fn() -> Result<G>,
    keep: &HashSet<String>,
    lib: &Path,
    lib_canon: &Path,
) -> Result<(HashMap<String, Vec<LedgerEntry>>, Vec<String>)> {
    let entries = ledger.load()?;
    if entries.is_empty() {
        ledger.rewrite(&[])?; // 末尾の欠けた行だけの控えも消す（次の追記が欠けた行に繋がらない）
        return Ok((HashMap::new(), Vec::new()));
    }
    let mut warnings = Vec::new();
    let referenced: HashSet<String> = {
        let db = db()?;
        let mut stmt = db.conn.prepare("SELECT path FROM attachments")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut rest = Vec::new();
    for e in entries {
        let tmp = Path::new(&e.tmp);
        if std::fs::symlink_metadata(tmp).is_ok() {
            if owned_path_ok(tmp, &e.key, true, lib, lib_canon) {
                if let Err(err) = std::fs::remove_file(tmp) {
                    warnings.push(format!("一時ファイルを消せません {}: {err}", e.tmp));
                    rest.push(e);
                    continue;
                }
            } else {
                warnings.push(format!("控えの一時ファイルが置き場の形ではないので消しません: {}", e.tmp));
            }
        }
        let dest = Path::new(&e.dest);
        if referenced.contains(&e.dest) || std::fs::symlink_metadata(dest).is_err() {
            continue; // 繋ぎ直し済み = もう蔵書の PDF / もう無い
        }
        if !owned_path_ok(dest, &e.key, false, lib, lib_canon) {
            warnings.push(format!("控えのコピーが今の置き場の形ではないので消しません: {}", e.dest));
            continue;
        }
        if keep.contains(&e.key) {
            rest.push(e); // 今回の対象 = 照合して使うか作り直す
            continue;
        }
        if let Err(err) = std::fs::remove_file(dest) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warnings.push(format!("使われなかったコピーを消せません {}: {err}", e.dest));
                rest.push(e);
            }
        }
    }
    ledger.rewrite(&rest)?;
    Ok((by_key(rest), warnings))
}

/// md5 を取る（読んだ量を `cb` へ）
fn md5_file(p: &Path, cancel: &AtomicBool, cb: &mut dyn FnMut(u64)) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut ctx = md5::Context::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CoreError::Conflict("止めました".into()));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.consume(&buf[..n]);
        cb(n as u64);
    }
    Ok(format!("{:x}", ctx.compute()))
}

/// 元のファイルの姿（大きさ・mtime・inode）
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stamp {
    size: u64,
    mtime_ns: i64,
    ino: u64,
}

fn stamp(m: &std::fs::Metadata) -> Stamp {
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(m);
    #[cfg(not(unix))]
    let ino = 0;
    let mtime_ns = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(-1);
    Stamp { size: m.len(), mtime_ns, ino }
}

fn stamp_of(p: &Path) -> Option<Stamp> {
    std::fs::metadata(p).ok().map(|m| stamp(&m))
}

/// コピーが済んだ 1 件
struct Done {
    key: String,
    orig: String,
    dest: PathBuf,
    md5: String,
    reused: bool,
    /// 登録の md5 があり、今の中身と違った（今の中身でまとめて md5 を更新する）
    md5_changed: bool,
    /// コピーを始めたときの元の姿（繋ぎ直しの tx の中で比べ直す）
    src: Stamp,
}

enum Outcome {
    Done(Done),
    Skip(String),
    Cancelled,
}

/// `All Papers/<頭文字>/` を 1 段ずつ作る（`Library/` は作らない = クラウドが外れたら空の殻を作らず NotFound）。
/// どの段も symlink は辿らない・作った先の実体が置き場の `Library/All Papers/` の直下である事を書く前に確かめる
/// （利用者が `All Papers` を別のフォルダへ symlink していても、そこへ書かない）
fn ensure_dir(lib: &Path, lib_canon: &Path, initial: &str) -> std::io::Result<PathBuf> {
    let bad = |why: &str| std::io::Error::other(format!("OpenCarrel フォルダの形が違います（{why}）"));
    let mut dir = lib.to_path_buf();
    for seg in ["All Papers", initial] {
        dir.push(seg);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(bad(&format!("{seg} がフォルダではないか symlink です"))),
            Err(e) => return Err(e),
        }
    }
    if std::fs::canonicalize(&dir)?.parent() != Some(lib_canon.join("All Papers").as_path()) {
        return Err(bad("書く先の実体が OpenCarrel フォルダの外です"));
    }
    Ok(dir)
}

/// `dir` の中で、まだ無い名前（` (2)` ` (3)` … の付番）
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = match name.rfind('.') {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };
    for n in 1u32.. {
        let p = if n == 1 { dir.join(name) } else { dir.join(format!("{stem} ({n}){ext}")) };
        if std::fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    unreachable!()
}

struct Ctx<'a> {
    lib: &'a Path,
    lib_canon: &'a Path,
    cancel: &'a AtomicBool,
    hooks: &'a Hooks,
    ledger: &'a LedgerFile,
}

/// 1 件: 置き場にあるこの Mac のコピー（控えにある物だけ）を照合して使う → 無ければコピー（元は読むだけ）。
/// 控えに無い同じ key の名前のファイル（利用者が編集したコピー・別の Mac の物）には触らない = 新しいコピーは別の名前で置き、`kept` に返す
fn one<G: Deref<Target = Db>>(
    ctx: &Ctx,
    db: &impl Fn() -> Result<G>,
    c: &Candidate,
    owned: &[LedgerEntry],
    foreign: &[PathBuf],
    kept: &mut Vec<PathBuf>,
    bytes_cb: &mut dyn FnMut(u64),
) -> Result<Outcome> {
    let row = &c.row;
    let src = Path::new(&row.path);
    let referenced = |p: &Path| -> Result<bool> {
        let db = db()?;
        Ok(db.conn.query_row("SELECT EXISTS(SELECT 1 FROM attachments WHERE path = ?1)", [p.to_string_lossy()], |r| r.get(0))?)
    };
    // この Mac のコピー: 元の md5（置いたときの記録 = 元が同じ姿なら元を読まない・違えば元を読み直す）と合えば使う・合わなければ消す
    let mut src_md5: Option<(String, Stamp)> = None;
    for e in owned {
        let p = Path::new(&e.dest);
        if !owned_path_ok(p, &row.key, false, ctx.lib, ctx.lib_canon) || referenced(p)? {
            continue;
        }
        if src_md5.is_none() {
            let now = match stamp_of(src) {
                Some(s) => s,
                None => return Ok(Outcome::Skip("元のファイルを読めません".into())),
            };
            let recorded = e.placed.as_ref().filter(|pl| pl.size == now.size && pl.mtime_ns == now.mtime_ns && pl.ino == now.ino);
            src_md5 = Some(match recorded {
                Some(pl) => (pl.md5.clone(), now),
                None => match md5_file(src, ctx.cancel, &mut |_| {}) {
                    Ok(m) => (m, now),
                    Err(_) if ctx.cancel.load(Ordering::Relaxed) => return Ok(Outcome::Cancelled),
                    Err(e) => return Ok(Outcome::Skip(format!("元のファイルを読めません: {e}"))),
                },
            });
        }
        let (m, st) = src_md5.clone().expect("上で入れた");
        let have = match md5_file(p, ctx.cancel, bytes_cb) {
            Ok(h) => h,
            Err(_) if ctx.cancel.load(Ordering::Relaxed) => return Ok(Outcome::Cancelled),
            Err(_) => String::new(),
        };
        if have == m {
            let md5_changed = row.md5.as_deref().is_some_and(|r| r != m);
            return Ok(Outcome::Done(Done { key: row.key.clone(), orig: row.path.clone(), dest: p.to_path_buf(), md5: have, reused: true, md5_changed, src: st }));
        }
        // この Mac が作った・形の検査を通ったコピーで、中身が元と違う = 消して作り直す
        std::fs::remove_file(p)?;
        ctx.ledger.append(&LedgerLine::Drop { dest: e.dest.clone() })?;
    }
    // 控えに無い同じ key の名前のファイル（写しに戻す前の回のコピー・別の Mac の物）: どの行も指しておらず、中身が今の元と同じなら
    // 消さずにそのまま使う（写しに戻して流すたびに同じ中身の ` (2)` を増やさない）。中身が違えば残して別の名前で置く（kept で報告）
    let mut different = Vec::new();
    for f in foreign {
        let regular = std::fs::symlink_metadata(f).is_ok_and(|m| m.file_type().is_file());
        if !regular || referenced(f)? {
            different.push(f.clone());
            continue;
        }
        if src_md5.is_none() {
            let now = match stamp_of(src) {
                Some(s) => s,
                None => return Ok(Outcome::Skip("元のファイルを読めません".into())),
            };
            match md5_file(src, ctx.cancel, &mut |_| {}) {
                Ok(m) => src_md5 = Some((m, now)),
                Err(_) if ctx.cancel.load(Ordering::Relaxed) => return Ok(Outcome::Cancelled),
                Err(e) => return Ok(Outcome::Skip(format!("元のファイルを読めません: {e}"))),
            }
        }
        let (m, st) = src_md5.clone().expect("上で入れた");
        match md5_file(f, ctx.cancel, bytes_cb) {
            Ok(h) if h == m => {
                let md5_changed = row.md5.as_deref().is_some_and(|r| r != m);
                return Ok(Outcome::Done(Done { key: row.key.clone(), orig: row.path.clone(), dest: f.clone(), md5: h, reused: true, md5_changed, src: st }));
            }
            Err(_) if ctx.cancel.load(Ordering::Relaxed) => return Ok(Outcome::Cancelled),
            _ => different.push(f.clone()),
        }
    }
    let (initial, name) = target_name(row);
    let dir = ensure_dir(ctx.lib, ctx.lib_canon, &initial).map_err(|e| CoreError::BadInput(format!("OpenCarrel フォルダに書けません: {e}")))?;
    for f in different {
        if !kept.contains(&f) {
            kept.push(f);
        }
    }
    let dest = free_name(&dir, &name);
    let tmp = dir.join(format!("{TMP_PREFIX}{}-{:016x}.part", row.key, fastrand::u64(..)));
    // 控えに書いてから作る（落ちても次の回で消せる）
    let dest_s = dest.to_string_lossy().into_owned();
    ctx.ledger.append(&LedgerLine::Add { key: row.key.clone(), tmp: tmp.to_string_lossy().into_owned(), dest: dest_s.clone() })?;
    let result = copy_verify(ctx, row, src, &tmp, &dest, bytes_cb);
    let outcome = match result {
        Ok(Ok((md5, st))) => match drive_layout::rename_noreplace(&tmp, &dest) {
            Ok(()) => {
                ctx.ledger.append(&LedgerLine::Placed {
                    dest: dest_s.clone(),
                    p: Placed { md5: md5.clone(), size: st.size, mtime_ns: st.mtime_ns, ino: st.ino },
                })?;
                let md5_changed = row.md5.as_deref().is_some_and(|r| r != md5);
                Outcome::Done(Done { key: row.key.clone(), orig: row.path.clone(), dest: dest.clone(), md5, reused: false, md5_changed, src: st })
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Outcome::Skip("OpenCarrel フォルダの同じ名前に別のファイルが置かれたので、上書きせずに飛ばしました".into())
            }
            Err(e) => Outcome::Skip(format!("OpenCarrel フォルダに置けません: {e}")),
        },
        Ok(Err(reason)) => Outcome::Skip(reason),
        Err(_) if ctx.cancel.load(Ordering::Relaxed) => Outcome::Cancelled,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            ctx.ledger.append(&LedgerLine::Drop { dest: dest_s })?;
            return Err(e);
        }
    };
    // 一時ファイルは残さない（置けたら rename で消えている）。置けなかったコピーは控えから外す
    let _ = std::fs::remove_file(&tmp);
    if !matches!(outcome, Outcome::Done(_)) {
        ctx.ledger.append(&LedgerLine::Drop { dest: dest_s })?;
    }
    Ok(outcome)
}

/// 元 → 一時ファイル（md5 を取りながら）→ fsync → 読み直して md5 → 照合。Ok(Err(理由)) = この 1 件は採らない。
/// 登録の md5 と違っても、元とコピーが合えば採る（今の中身が正 = 呼び手が md5 を更新して報告する）
fn copy_verify(
    ctx: &Ctx,
    row: &Row,
    src: &Path,
    tmp: &Path,
    dest: &Path,
    bytes_cb: &mut dyn FnMut(u64),
) -> Result<std::result::Result<(String, Stamp), String>> {
    let before = match std::fs::metadata(src) {
        Ok(m) => stamp(&m),
        Err(e) => return Ok(Err(format!("元のファイルを読めません: {e}"))),
    };
    let mut input = match std::fs::File::open(src) {
        Ok(f) => f,
        Err(e) => return Ok(Err(format!("元のファイルを読めません: {e}"))),
    };
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let mut ctx5 = md5::Context::new();
    let mut buf = vec![0u8; CHUNK];
    let mut first = true;
    loop {
        if ctx.cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = std::fs::remove_file(tmp);
            return Err(CoreError::Conflict("止めました".into()));
        }
        let n = match input.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(tmp);
                return Ok(Err(format!("元のファイルを読めません: {e}")));
            }
        };
        if n == 0 {
            break;
        }
        ctx5.consume(&buf[..n]);
        out.write_all(&buf[..n])?;
        bytes_cb(n as u64);
        if first {
            first = false;
            if let Some(h) = &ctx.hooks.during_copy {
                h(&row.key, src, tmp, dest);
            }
        }
    }
    out.sync_all()?;
    drop(out);
    let copied = format!("{:x}", ctx5.compute());
    if let Some(h) = &ctx.hooks.after_copy {
        h(&row.key, tmp);
    }
    let reject = |why: &str| -> Result<std::result::Result<(String, Stamp), String>> {
        let _ = std::fs::remove_file(tmp);
        Ok(Err(why.to_string()))
    };
    if stamp_of(src) != Some(before) {
        return reject("コピーの途中で元のファイルが変わりました");
    }
    let reread = match md5_file(tmp, ctx.cancel, &mut |_| {}) {
        Ok(m) => m,
        Err(e) if ctx.cancel.load(Ordering::Relaxed) => {
            let _ = std::fs::remove_file(tmp);
            return Err(e);
        }
        Err(e) => return reject(&format!("コピーを読み直せません: {e}")),
    };
    if reread != copied {
        return reject("コピーの md5 が元のファイルと合いません（コピーが壊れています）");
    }
    Ok(Ok((copied, before)))
}

/// まとめる（下見と同じ判定 → コピー → 写し → 繋ぎ直し）。`progress` は 1 件ごとと読んだ量ごと
pub fn run<G: Deref<Target = Db>>(
    db: impl Fn() -> Result<G>,
    home: &Path,
    cancel: &AtomicBool,
    progress: impl FnMut(&Progress),
) -> Result<Report> {
    run_with(db, home, cancel, progress, &Hooks::default())
}

#[doc(hidden)]
pub fn run_with<G: Deref<Target = Db>>(
    db: impl Fn() -> Result<G>,
    home: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&Progress),
    hooks: &Hooks,
) -> Result<Report> {
    let (lib, lib_canon, app_dir, storage, db_path) = {
        let db = db()?;
        // 読むだけで繋いでいる蔵書は、置き場へ PDF を写す前に断る
        crate::dbsync::ensure_writable(&db)?;
        let (_, lib, canon) = library_of(&db)?;
        (lib, canon, db.app_dir(), db.storage_root(), db.path.clone())
    };
    // 移行と同じジョブのロック（同時に 2 本走らない・移行とも重ならない）
    let _lock = match &app_dir {
        Some(dir) => Some(crate::import::apply::JobLock::acquire(&dir.join(".consolidate")).map_err(|e| match e {
            CoreError::Conflict(_) => CoreError::Conflict("別の「まとめる」かライブラリ移行が実行中です".into()),
            other => other,
        })?),
        None => None,
    };
    let ledger = LedgerFile(app_dir.as_ref().map(|d| d.join(LEDGER)));
    let rows = read_rows(&*db()?)?;
    let (inside_n, cands, missing) = sort_rows(rows, &lib, &lib_canon, storage.as_deref(), home);
    let keep: HashSet<String> = cands.iter().map(|c| c.row.key.clone()).collect();
    let (owned, mut warnings) = settle_ledger(&ledger, &db, &keep, &lib, &lib_canon)?;
    let index = scan_library(&lib);
    // 空き容量: 足りなければ始めない（何も書かない）
    let need: u64 = cands.iter().filter(|c| !reusable_size(&owned, c)).map(|c| c.size).sum();
    if let Some(free) = hooks.free_bytes.or_else(|| free_bytes(&lib)) {
        if free < need.saturating_add(SPACE_MARGIN) {
            return Err(CoreError::BadInput(format!(
                "OpenCarrel フォルダのボリュームの空きが足りないため始めません（要るのは約 {} MB・空きは約 {} MB）",
                (need + SPACE_MARGIN) >> 20,
                free >> 20
            )));
        }
    }
    let sources = sources_of(&cands, home);
    let mut report = Report {
        consolidated: 0,
        reused: 0,
        inside: inside_n,
        skipped: missing,
        md5_updated: Vec::new(),
        kept_files: Vec::new(),
        cancelled: false,
        backup_path: None,
        sources,
    };
    if cands.is_empty() {
        return Ok(report);
    }
    let total = cands.len();
    let bytes_total: u64 = cands.iter().map(|c| c.size).sum();
    let mut bytes_done = 0u64;
    let ctx = Ctx { lib: &lib, lib_canon: &lib_canon, cancel, hooks, ledger: &ledger };
    let mut done: Vec<Done> = Vec::new();
    let mut kept: Vec<PathBuf> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let title = model::s(&c.row.csl, "title").unwrap_or("").to_string();
        progress(&Progress { phase: "copy", done: i, total, bytes_done, bytes_total, title: title.clone() });
        let start = bytes_done;
        let mut cb = |n: u64| {
            bytes_done = bytes_done.saturating_add(n).min(start + c.size);
            progress(&Progress { phase: "copy", done: i, total, bytes_done, bytes_total, title: title.clone() });
        };
        let mine: Vec<LedgerEntry> = owned.get(&c.row.key).cloned().unwrap_or_default();
        let mine_dests: HashSet<&str> = mine.iter().map(|e| e.dest.as_str()).collect();
        let foreign: Vec<PathBuf> = index
            .get(&c.row.key)
            .map(|v| v.iter().filter(|p| !mine_dests.contains(&*p.to_string_lossy())).cloned().collect())
            .unwrap_or_default();
        // 1 件の失敗（書けない・控えを書けない）はその 1 件を飛ばして続ける = 済んだ分は下で繋ぎ直す
        match one(&ctx, &db, c, &mine, &foreign, &mut kept, &mut cb) {
            Ok(Outcome::Done(d)) => done.push(d),
            Ok(Outcome::Skip(reason)) => report.skipped.push(skipped(&c.row, home, reason)),
            Err(e) => report.skipped.push(skipped(&c.row, home, e.to_string())),
            Ok(Outcome::Cancelled) => {
                report.cancelled = true;
                break;
            }
        }
        bytes_done = start + c.size;
    }
    report.kept_files = kept
        .iter()
        .map(|p| {
            let key = p.file_name().and_then(|n| key_in_name(&n.to_string_lossy())).unwrap_or_default();
            let row = cands.iter().find(|c| c.row.key == key).map(|c| c.row.clone());
            Skipped {
                key: key.clone(),
                item_key: row.as_ref().map(|r| r.item_key.clone()).unwrap_or_default(),
                title: row.as_ref().and_then(|r| model::s(&r.csl, "title").map(str::to_string)).unwrap_or_default(),
                path: carrel_root::display_path(p, home),
                reason: "OpenCarrel フォルダに同じ名前の別の中身のファイルがあったので残しました（新しいコピーは別の名前で置きました）".into(),
            }
        })
        .collect();
    progress(&Progress { phase: "relink", done: done.len(), total, bytes_done, bytes_total, title: String::new() });
    if let Some(h) = &hooks.before_relink {
        h()?;
    }
    // 写し: 1 件以上繋ぎ直すときだけ・繋ぎ直しの直前に・GUI の DB のロックの外で（別の接続で VACUUM INTO）
    if !done.is_empty() {
        if let Some(p) = &db_path {
            report.backup_path =
                crate::backup::snapshot(&Db::open(p)?, BACKUP_PREFIX, BACKUP_KEEP)?.map(|p| p.to_string_lossy().into_owned());
        }
    }
    // 繋ぎ直し: 1 つの IMMEDIATE の中で、path がコピーを始めたときのまま・元の姿（大きさ・mtime・inode）も始めたときのままの行だけ
    let mut not_linked: Vec<(&Done, &'static str)> = Vec::new();
    {
        let dbg = db()?;
        let tx = dbg.write_tx()?;
        for d in &done {
            let cur: Option<String> =
                rusqlite::OptionalExtension::optional(tx.query_row("SELECT path FROM attachments WHERE key = ?1", [&d.key], |r| r.get(0)))?;
            if cur.as_deref() != Some(d.orig.as_str()) {
                not_linked.push((d, "まとめている間に添付が消された・差し替えられたため繋ぎ直しませんでした"));
            } else if stamp_of(Path::new(&d.orig)) != Some(d.src) {
                not_linked.push((d, "コピーの後に元のファイルが変わったため繋ぎ直しませんでした（もう一度まとめると今の中身でまとめます）"));
            } else {
                // md5 が変わった（今の中身でまとめた）行の DOI の照合の結果は古い中身の物 = 同じ tx で消す（SET の右辺は更新前の値を読む）
                tx.execute(
                    "UPDATE attachments SET path = ?1, mode = 'linked', md5 = ?2,
                       doi_check = CASE WHEN md5 IS NOT NULL AND md5 <> ?2 THEN NULL ELSE doi_check END WHERE key = ?3",
                    rusqlite::params![d.dest.to_string_lossy(), d.md5, d.key],
                )?;
            }
        }
        tx.commit()?;
    }
    // 繋ぎ直せなかった行のコピーは消す（どの行も指していなければ・この Mac のコピーの形を通れば）
    for (d, why) in &not_linked {
        let c = cands.iter().find(|c| c.row.key == d.key).expect("done は cands から");
        let still: bool = db()?.conn.query_row("SELECT EXISTS(SELECT 1 FROM attachments WHERE path = ?1)", [d.dest.to_string_lossy()], |r| r.get(0))?;
        if !still && owned_path_ok(&d.dest, &d.key, false, &lib, &lib_canon) {
            if let Err(e) = std::fs::remove_file(&d.dest) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warnings.push(format!("使われなかったコピーを消せません {}: {e}", d.dest.display()));
                }
            }
        }
        report.skipped.push(skipped(&c.row, home, why.to_string()));
    }
    let not_keys: HashSet<&str> = not_linked.iter().map(|(d, _)| d.key.as_str()).collect();
    for d in &done {
        if !not_keys.contains(d.key.as_str()) {
            report.consolidated += 1;
            report.reused += usize::from(d.reused);
            if d.md5_changed {
                let c = cands.iter().find(|c| c.row.key == d.key).expect("done は cands から");
                report.md5_updated.push(skipped(&c.row, home, "登録の md5 と今の中身が違ったので、今の中身でまとめて md5 を更新しました".into()));
            }
        }
    }
    // 控え: 繋ぎ直した分（行が指す）と消した分を外す（ここで 1 回だけ書き直す）
    warnings.extend(settle_ledger(&ledger, &db, &HashSet::new(), &lib, &lib_canon)?.1);
    for w in warnings {
        eprintln!("[openref] まとめる: {w}");
    }
    progress(&Progress { phase: "done", done: total, total, bytes_done: bytes_total, bytes_total, title: String::new() });
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未ダウンロードの印は本棚の取り寄せ（shelf::hydrate）を通さずに見る（本番部 = 最初の `#[cfg(test)]` より前）
    #[test]
    fn production_code_does_not_use_shelf_hydrate() {
        let code = include_str!("consolidate.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!code.contains("shelf::hydrate"), "consolidate.rs の本番部が shelf::hydrate を使っている");
    }

    #[test]
    fn key_in_name_parses_suffix() {
        assert_eq!(key_in_name("Smith 2020 - T [AB12CD34].pdf").as_deref(), Some("AB12CD34"));
        assert_eq!(key_in_name("Smith 2020 - T [AB12CD34] (2).pdf").as_deref(), Some("AB12CD34"));
        assert_eq!(key_in_name("Smith 2020 - T.pdf"), None);
        assert_eq!(key_in_name("x [ABC].pdf"), None);
    }

    #[test]
    fn classify_origins() {
        let st = Path::new("/u/Library/Application Support/OpenRef/storage");
        assert_eq!(classify(&st.join("K/a.pdf"), Some(st)).0, Origin::Internal);
        let (o, f) = classify(Path::new("/u/Library/CloudStorage/G/マイドライブ/Paperpile/All Papers/S/a.pdf"), Some(st));
        assert_eq!((o, f.as_path()), (Origin::Paperpile, Path::new("/u/Library/CloudStorage/G/マイドライブ/Paperpile")));
        assert_eq!(classify(Path::new("/d/OpenRef/All Papers/S/a.pdf"), Some(st)).0, Origin::Openref);
        assert_eq!(classify(&Path::new("/d").join("OpenRef").join("other/a.pdf"), Some(st)).0, Origin::Other);
        assert_eq!(classify(Path::new("/x/y/a.pdf"), None), (Origin::Other, PathBuf::from("/x/y")));
    }
}
