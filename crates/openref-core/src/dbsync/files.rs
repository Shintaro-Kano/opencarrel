//! 置き場の `_sync/` のファイル: 名前・書き切ってから置く・末尾の検査・上限つきの読み

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// 形式の版（このアプリが読み書きできる版。`format.json` の `read_min` / `write_min` と比べる）。
/// 版 2 = 置き場の世代（`epoch`）を知っている = 履歴を畳んだ置き場（`write_min = 2`）に書ける
pub const FORMAT: u64 = 2;
/// 新しく作る置き場の `read_min` / `write_min`（変更の行の形は版 1 から変わらない = 古いアプリも読み書きできる）
pub const BASE_FORMAT: u64 = 1;
/// 1 行の上限
pub const MAX_LINE: usize = 4 << 20;
/// log 1 本の上限
pub const MAX_LOG: u64 = 16 << 20;
/// pack（gzip）の上限
pub const MAX_PACK_GZ: u64 = 64 << 20;
/// pack の展開後の上限
pub const MAX_PACK_RAW: u64 = 256 << 20;

pub fn sync_dir(lib: &Path) -> PathBuf {
    lib.join("_sync")
}

pub fn seq_name(n: i64) -> String {
    format!("{n:010}")
}

pub fn log_path(sd: &Path, id: &str, n: i64) -> PathBuf {
    sd.join("log").join(id).join(format!("{}.jsonl", seq_name(n)))
}

pub fn pack_path(sd: &Path, id: &str, n: i64) -> PathBuf {
    sd.join("pack").join(id).join(format!("{}.jsonl.gz", seq_name(n)))
}

pub fn device_path(sd: &Path, id: &str) -> PathBuf {
    sd.join("devices").join(format!("{id}.json"))
}

/// `<10 桁>.jsonl` → 番号
pub fn parse_seq(name: &str, ext: &str) -> Option<i64> {
    let n = name.strip_suffix(ext)?;
    (n.len() == 10 && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

/// 頭の行・変更の行・検査の行を 1 つのバイト列に
pub fn encode(header: &Value, lines: &[String]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(json!({ "h": header }).to_string().as_bytes());
    buf.push(b'\n');
    for l in lines {
        buf.extend_from_slice(l.as_bytes());
        buf.push(b'\n');
    }
    let sha = hex(&Sha256::digest(&buf));
    buf.extend_from_slice(json!({ "end": { "lines": lines.len(), "sha256": sha } }).to_string().as_bytes());
    buf.push(b'\n');
    buf
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 検査の通ったファイルの変更の行（字を 1 つだけ持ち、行は範囲で指す）
#[derive(Debug, Default)]
pub struct Lines {
    text: String,
    spans: Vec<std::ops::Range<usize>>,
}

impl Lines {
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.spans.len()
    }
    pub fn get(&self, i: usize) -> &str {
        &self.text[self.spans[i].clone()]
    }
}

/// 読んだファイルの結果
#[derive(Debug)]
pub enum Got {
    /// 末尾の検査が通った（頭・変更の行）
    Ok(Value, Lines),
    /// 無い
    Missing,
    /// まだ届いていない（検査の行が無い・合わない）
    Incomplete,
    /// 上限を超えた・頭が読めない・行が長すぎる・展開できない = 中身が壊れている（理由）
    Bad(String),
    /// 開けない・読めない（クラウドの実体が無い・権限など。次の回にまた試す）
    Unreadable,
}

/// バイト列を検める（受け取ったバイト列をそのまま行の字にする = 写しを作らない）
pub fn decode(mut bytes: Vec<u8>) -> Got {
    if bytes.last() != Some(&b'\n') {
        return Got::Incomplete;
    }
    let body_end = bytes.len() - 1;
    let Some(split) = bytes[..body_end].iter().rposition(|&b| b == b'\n') else { return Got::Incomplete };
    let Ok(end) = serde_json::from_slice::<Value>(&bytes[split + 1..body_end]) else { return Got::Incomplete };
    let Some(e) = end.get("end") else { return Got::Incomplete };
    let sha = hex(&Sha256::digest(&bytes[..=split]));
    if e.get("sha256").and_then(|v| v.as_str()) != Some(sha.as_str()) {
        return Got::Incomplete;
    }
    let want = e.get("lines").and_then(|v| v.as_u64());
    bytes.truncate(split + 1);
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return Got::Bad("UTF-8 ではない".into()),
    };
    let mut spans = Vec::new();
    let mut start = 0;
    let mut header: Option<Value> = None;
    for (i, b) in text.bytes().enumerate() {
        if b != b'\n' {
            continue;
        }
        let r = start..i;
        start = i + 1;
        if header.is_none() {
            match serde_json::from_str::<Value>(&text[r]).ok().and_then(|v| v.get("h").cloned()) {
                Some(h) => header = Some(h),
                None => return Got::Bad("頭の行が読めない".into()),
            }
            continue;
        }
        if r.len() > MAX_LINE {
            return Got::Bad(format!("行が長すぎる（{} バイト）", r.len()));
        }
        spans.push(r);
    }
    let Some(header) = header else { return Got::Bad("頭の行が無い".into()) };
    if want != Some(spans.len() as u64) {
        return Got::Incomplete;
    }
    Got::Ok(header, Lines { text, spans })
}

/// 上限つきの読みの失敗
enum ReadErr {
    /// 中身（大きさ・種類）が受け付けられない
    Bad(String),
    /// 開けない・読めない
    Io,
}

/// 上限つきでファイルを読む（通常のファイルだけ）
fn read_capped(p: &Path, cap: u64) -> std::result::Result<Option<Vec<u8>>, ReadErr> {
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadErr::Io),
    };
    if !meta.is_file() {
        return Err(ReadErr::Bad("通常のファイルではない".into()));
    }
    if meta.len() > cap {
        return Err(ReadErr::Bad(format!("大きすぎる（{} バイト）", meta.len())));
    }
    let mut buf = Vec::new();
    std::fs::File::open(p).and_then(|f| f.take(cap + 1).read_to_end(&mut buf)).map_err(|_| ReadErr::Io)?;
    if buf.len() as u64 > cap {
        return Err(ReadErr::Bad("大きすぎる".into()));
    }
    Ok(Some(buf))
}

fn got_err(e: ReadErr) -> Got {
    match e {
        ReadErr::Bad(s) => Got::Bad(s),
        ReadErr::Io => Got::Unreadable,
    }
}

pub fn read_log(p: &Path) -> Got {
    match read_capped(p, MAX_LOG) {
        Ok(None) => Got::Missing,
        Ok(Some(b)) => decode(b),
        Err(e) => got_err(e),
    }
}

/// pack を読む。展開後の大きさは先に数えるだけの 1 回目で確かめる（膨らむ入力でメモリを使わない）
pub fn read_pack(p: &Path) -> Got {
    let gz = match read_capped(p, MAX_PACK_GZ) {
        Ok(None) => return Got::Missing,
        Ok(Some(b)) => b,
        Err(e) => return got_err(e),
    };
    let mut probe = flate2::read::GzDecoder::new(&gz[..]).take(MAX_PACK_RAW + 1);
    match std::io::copy(&mut probe, &mut std::io::sink()) {
        Ok(n) if n > MAX_PACK_RAW => return Got::Bad("展開後が大きすぎる".into()),
        Ok(_) => {}
        Err(e) => return Got::Bad(format!("展開できない: {e}")),
    }
    let mut raw = Vec::new();
    if let Err(e) = flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut raw) {
        return Got::Bad(format!("展開できない: {e}"));
    }
    drop(gz);
    match decode(raw) {
        Got::Incomplete => Got::Bad("pack の末尾の検査が合わない".into()),
        g => g,
    }
}

/// pack を 1 行ずつ読む（下見用 = 全部を持たない）。展開後の上限まで
pub fn stream_pack(p: &Path, mut f: impl FnMut(&str)) -> Option<Value> {
    let file = std::fs::File::open(p).ok()?;
    if file.metadata().ok()?.len() > MAX_PACK_GZ {
        return None;
    }
    let r = std::io::BufReader::new(flate2::read::GzDecoder::new(file).take(MAX_PACK_RAW));
    let mut header = None;
    for line in std::io::BufRead::lines(r) {
        let line = line.ok()?;
        if line.len() > MAX_LINE {
            return None;
        }
        if header.is_none() {
            header = serde_json::from_str::<Value>(&line).ok()?.get("h").cloned();
            continue;
        }
        f(&line);
    }
    header
}

/// pack の頭の行だけを読む（件数の下見）
pub fn read_pack_header(p: &Path) -> Option<Value> {
    let f = std::fs::File::open(p).ok()?;
    if f.metadata().ok()?.len() > MAX_PACK_GZ {
        return None;
    }
    let mut d = std::io::BufReader::new(flate2::read::GzDecoder::new(f).take(MAX_LINE as u64));
    let mut first = String::new();
    std::io::BufRead::read_line(&mut d, &mut first).ok()?;
    serde_json::from_str::<Value>(&first).ok()?.get("h").cloned()
}

pub fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes)?;
    e.finish()
}

/// 置いた結果
#[derive(Debug, PartialEq)]
pub enum Placed {
    New,
    /// 既にあって中身が同じ
    Same,
    /// 既にあって中身が違う
    Different,
}

/// 置き場へ書く直前に呼ぶ口（試験だけが登録する = 置き場が遅いとき・書いている間に同期をやめたときを再現する）
type StageHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;
static STAGE_HOOKS: std::sync::Mutex<Vec<(u64, PathBuf, StageHook)>> = std::sync::Mutex::new(Vec::new());

/// 登録を外す印（落とすと外れる）
#[doc(hidden)]
pub struct StageHookGuard(u64);

impl Drop for StageHookGuard {
    fn drop(&mut self) {
        STAGE_HOOKS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, _, _)| *id != self.0);
    }
}

/// `prefix` の下へ置くファイルを tmp に書き切る直前（fsync の前）に `f(置き先)` を呼ぶ（試験用）
#[doc(hidden)]
pub fn on_stage(prefix: &Path, f: impl Fn(&Path) + Send + Sync + 'static) -> StageHookGuard {
    let id = fastrand::u64(..);
    STAGE_HOOKS.lock().unwrap_or_else(|e| e.into_inner()).push((id, prefix.to_path_buf(), std::sync::Arc::new(f)));
    StageHookGuard(id)
}

fn run_stage_hooks(dest: &Path) {
    let hooks: Vec<StageHook> = {
        let g = STAGE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_empty() {
            return;
        }
        g.iter().filter(|(_, p, _)| dest.starts_with(p)).map(|(_, _, f)| f.clone()).collect()
    };
    for f in hooks {
        f(dest);
    }
}

/// `dest` に置く中身を `tmp_dir` の新しいファイルに書き切って fsync する（置くのは呼び手 = [`rename_new`] / [`rename_over`]）。
/// 失敗したら書きかけを消す
pub fn stage(tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(tmp_dir)?;
    let tmp = tmp_dir.join(format!("{:016x}.part", fastrand::u64(..)));
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        run_stage_hooks(dest);
        f.sync_all()
    })();
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// 書き切った `tmp` を `dest` へ「無ければ置く」。置いた = true・既にあった = false（`tmp` は消す）
pub fn rename_new(tmp: &Path, dest: &Path) -> std::io::Result<bool> {
    let r = dest.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| crate::drive_layout::rename_noreplace(tmp, dest));
    match r {
        Ok(()) => Ok(true),
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(false)
            } else {
                Err(e)
            }
        }
    }
}

/// 書き切った `tmp` で `dest` を置き換える（自分だけが書くファイル）
pub fn rename_over(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    let r = dest.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::rename(tmp, dest));
    r.inspect_err(|_| {
        let _ = std::fs::remove_file(tmp);
    })
}

/// 既にある `dest` の中身が `bytes` と同じか
pub fn same_as(dest: &Path, bytes: &[u8]) -> bool {
    std::fs::read(dest).ok().as_deref() == Some(bytes)
}

/// `tmp` に書き切って fsync → `dest` へ「無ければ置く」の rename（同期の入切に依らない所 = `format.json`）
pub fn place_noreplace(tmp_dir: &Path, dest: &Path, bytes: &[u8]) -> std::io::Result<Placed> {
    let tmp = stage(tmp_dir, dest, bytes)?;
    Ok(if rename_new(&tmp, dest)? {
        Placed::New
    } else if same_as(dest, bytes) {
        Placed::Same
    } else {
        Placed::Different
    })
}

/// 書きかけを消す（無ければ何もしない = 書かない）
pub fn clear_tmp(tmp_dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(tmp_dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".part") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// `format.json` の中身
#[derive(Debug, Clone, PartialEq)]
pub struct Format {
    pub read_min: u64,
    pub write_min: u64,
    /// 置き場の世代（履歴を畳むたびに変わる乱数。畳んだことの無い置き場は None）
    pub epoch: Option<String>,
}

/// `format.json` を読む: (read_min, write_min)。無い・読めない = None
pub fn read_format(sd: &Path) -> Option<(u64, u64)> {
    read_format_full(sd).map(|f| (f.read_min, f.write_min))
}

/// `format.json` を読む（世代つき）。無い・読めない = None
pub fn read_format_full(sd: &Path) -> Option<Format> {
    let b = read_capped(&sd.join("format.json"), 64 * 1024).ok().flatten()?;
    let v: Value = serde_json::from_slice(&b).ok()?;
    let epoch = match v.get("epoch") {
        None | Some(Value::Null) => None,
        Some(Value::String(e)) if !e.is_empty() && e.len() <= 64 && e.bytes().all(|b| b.is_ascii_hexdigit()) => Some(e.clone()),
        Some(_) => return None,
    };
    Some(Format { read_min: v.get("read_min")?.as_u64()?, write_min: v.get("write_min")?.as_u64()?, epoch })
}

/// 頭の行の世代（無ければ None）
pub fn header_epoch(h: &Value) -> Option<&str> {
    h.get("epoch").and_then(|v| v.as_str())
}

/// 自分の記録 `devices/<ID>.json`
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Device {
    #[serde(default)]
    pub format: u64,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub incarnation: String,
    #[serde(default)]
    pub last_seq: i64,
    #[serde(default)]
    pub read: std::collections::BTreeMap<String, i64>,
    #[serde(default)]
    pub pack_seq: i64,
    #[serde(default)]
    pub updated_at: String,
    /// 巻き戻り・写しで退いた ID の記録に、代わりの ID を書く（片付けはこの Mac を待たない）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_by: Option<String>,
}

pub enum DevRead {
    Missing,
    /// 中身が受け付けられない（壊れている・形が合わない）
    Bad(String),
    /// 開けない・読めない（置き場がまだ届けている最中など = 次の回にまた読む）
    Unreadable,
    Ok(Device),
}

pub fn read_device(sd: &Path, id: &str) -> DevRead {
    match read_capped(&device_path(sd, id), 4 << 20) {
        Ok(None) => DevRead::Missing,
        Err(ReadErr::Bad(e)) => DevRead::Bad(e),
        Err(ReadErr::Io) => DevRead::Unreadable,
        Ok(Some(b)) => match serde_json::from_slice::<Device>(&b) {
            Ok(d) if d.id == id => DevRead::Ok(d),
            Ok(_) => DevRead::Bad("ID が名前と違う".into()),
            Err(e) => DevRead::Bad(format!("解釈できない: {e}")),
        },
    }
}

/// 一覧（readdir）。読めなければ None
pub fn list(dir: &Path) -> Option<Vec<String>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}
