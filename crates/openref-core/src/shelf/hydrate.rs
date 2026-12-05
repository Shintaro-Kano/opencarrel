//! 本の取り寄せ（画面の語は「取り寄せ」・コードの語は hydrate）。クラウドの同期フォルダ（Google Drive for Desktop のストリーミング等 =
//! OS がフォルダとして見せる物）の未ダウンロードの本を、先頭から最後まで 1 回読んで OS とクラウドのクライアントに実体化させる。
//! **読むだけ** = コピーを作らない・本棚のフォルダに書かない・各社の API を使わない。
//!
//! - 未ダウンロードの判定 = `st_flags` の SF_DATALESS（読まずに判る・stat 1 回）。1 区間だけ読んだ本は `st_blocks` が 0 でなくなるが、
//!   SF_DATALESS は全部落ちるまで立ったまま = ブロック数では判らない（実測）
//! - 同時に読むのは 1 冊。開いた本（book）が先・その次に「この Mac に全部置く」の棚の本（queue）を 1 冊ずつ。別の本を開くと前の本を止めて切り替える
//! - 止められる読み方 = CHUNK ずつ読み、塊ごとに世代（gen）を見る。読みが OS の中で待たされている間は止まらない（その読みが返った所で止まる）
//! - 読み手のスレッドは仕事がある間だけ生きる（無くなれば抜ける = 閉じた後にスレッドもファイルの握りも残らない）
//! - 実測（Google Drive・冷えた本）: 1 MiB ずつ順に読むと OS は 4 MiB ずつ取り寄せ（1 回 0.6〜2 秒）・89 MB を 21.6 秒（4.1 MB/s ≒ 丸ごとの速さ）・
//!   16 MiB ずつで 107 MB を 19.6 秒（5.4 MB/s）。読み終えた時点で SF_DATALESS が外れる。順に読むだけでは Drive の「全体の取り寄せ」は起きない。
//!   読み手（pdf.js）の散った区間読みは起こすことが多い（冷えた 498 / 529 / 643 MB の 3 冊とも・切り替わった後は約 40〜50 MB/s で 12 秒ほどで全体が届く）。
//!   開いた本は最初のページを描いた後に始める（画面の側 = ShelfViewer）。表紙（QuickLook）を作るだけでも本は丸ごと落ちる（109 MB・18 秒）

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// `st_flags` の SF_DATALESS（sys/stat.h）= 中身が手元に無い（クラウドの File Provider が持つ）
pub const SF_DATALESS: u32 = 0x4000_0000;
/// 1 回に読む量（OS の取り寄せの単位 4 MiB に合わせる = 止める合図を見る間隔は最大で 1 回の取り寄せ）
pub const CHUNK: usize = 4 << 20;
/// 空き容量の守りの下限（空きがこれ未満になる本は落とさない・次の本の大きさの 2 倍の方が大きければそちら）
pub const MIN_FREE: u64 = 10 << 30;
/// 進み具合を知らせる間隔
const TICK: Duration = Duration::from_secs(1);
/// 読みの失敗が続いたら諦める回数（File Provider が全体の取り寄せに切り替えたときの ETIMEDOUT は待って読み直す）
const MAX_ERRORS: u32 = 30;

/// st_flags の値が未ダウンロードを示すか
pub fn flags_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// 未ダウンロードか（stat の値から = 読まない）。macOS 以外は常に false
pub fn dataless(m: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        flags_dataless(m.st_flags())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = m;
        false
    }
}

/// 手元に場所を取っている量（st_blocks × 512）
pub fn local_bytes(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.blocks().saturating_mul(512)
}

/// 本の今の状態（stat 1 回）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Probe {
    pub dataless: bool,
    pub size: u64,
    /// 手元にある量（st_blocks × 512・size を超えない）
    pub local: u64,
}

/// 区間を読む口（本物 = File::read_at・試験 = 偽物）
pub trait Reader: Send {
    fn read_at(&mut self, buf: &mut [u8], off: u64) -> io::Result<usize>;
}

/// ファイルの読み方（試験は判定・読み・空き容量・待ちを差し替える）
pub trait Fs: Send + Sync {
    fn probe(&self, p: &Path) -> io::Result<Probe>;
    fn open(&self, p: &Path) -> io::Result<Box<dyn Reader>>;
    /// p のあるボリュームの空き（利用者が使える分）
    fn free(&self, p: &Path) -> io::Result<u64>;
    /// 読みの失敗の後に待つ
    fn pause(&self, d: Duration);
}

/// 本物のファイル
pub struct RealFs;

struct FileReader(std::fs::File);
impl Reader for FileReader {
    fn read_at(&mut self, buf: &mut [u8], off: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(&self.0, buf, off)
    }
}

impl Fs for RealFs {
    fn probe(&self, p: &Path) -> io::Result<Probe> {
        let m = std::fs::metadata(p)?;
        Ok(Probe { dataless: dataless(&m), size: m.len(), local: local_bytes(&m).min(m.len()) })
    }
    fn open(&self, p: &Path) -> io::Result<Box<dyn Reader>> {
        Ok(Box::new(FileReader(std::fs::File::open(p)?)))
    }
    fn free(&self, p: &Path) -> io::Result<u64> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other)?;
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: c は NUL 終端・s は statfs を書ける大きさの領域
        if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(clippy::unnecessary_cast)]
        Ok((s.f_bavail as u64).saturating_mul(s.f_bsize as u64))
    }
    fn pause(&self, d: Duration) {
        std::thread::sleep(d)
    }
}

/// 1 冊の読みの結末
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 最後まで読んだ（か、途中で手元に揃った）
    Done,
    /// 止める合図で止めた
    Stopped,
    /// 読めない（理由）
    Failed(String),
}

/// 次の本を落としてよいか: 落とした後の空き（free − 足りない分）が max(MIN_FREE, 本の大きさ × 2) を下回るなら false
pub fn room_for(free: u64, p: &Probe, min_free: u64) -> bool {
    let need = p.size.saturating_sub(p.local);
    free.saturating_sub(need) >= min_free.max(p.size.saturating_mul(2))
}

/// 1 冊を先頭から最後まで読む（中身は捨てる）。stop が true になったら塊の境目で止める。
/// progress(手元の量, 大きさ) は TICK ごと（手元の量 = 読んだ位置と st_blocks の大きい方）。手元に揃った（SF_DATALESS が外れた）ら残りを読まずに終える
pub fn pull(fs: &dyn Fs, path: &Path, stop: &dyn Fn() -> bool, progress: &mut dyn FnMut(u64, u64)) -> Outcome {
    let first = match fs.probe(path) {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    if !first.dataless {
        return Outcome::Done;
    }
    let mut f = match fs.open(path) {
        Ok(f) => f,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    let size = first.size;
    let mut buf = vec![0u8; CHUNK.min(size.max(1) as usize)];
    let mut off = 0u64;
    let mut errors = 0u32;
    let mut last = Instant::now();
    while off < size {
        if stop() {
            return Outcome::Stopped;
        }
        match f.read_at(&mut buf, off) {
            Ok(0) => break,
            Ok(n) => off += n as u64,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // ETIMEDOUT = File Provider が全体の取り寄せに切り替えた（読みかけを返す）= 待って同じ所を読み直す
                errors += 1;
                if errors > MAX_ERRORS {
                    return Outcome::Failed(e.to_string());
                }
                fs.pause(Duration::from_secs(1));
            }
        }
        if last.elapsed() >= TICK {
            last = Instant::now();
            match fs.probe(path) {
                Ok(p) if !p.dataless => return Outcome::Done,
                Ok(p) => progress(off.max(p.local).min(size), size),
                Err(e) => return Outcome::Failed(e.to_string()),
            }
        }
    }
    Outcome::Done
}

/// 「この Mac に全部置く」の 1 冊
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
}

/// 開いた本の状態
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BookState {
    Pulling,
    Done,
    Stopped,
    Failed,
}

/// 棚の状態
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShelfState {
    Pulling,
    /// 開いた本を先に読んでいる（棚の分は待っている）
    Waiting,
    Done,
    Stopped,
    /// 空き容量の守りで止めた
    LowSpace,
}

/// 棚の進み具合（n / N 冊・残りの量）
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct ShelfProgress {
    pub root: String,
    pub state: ShelfState,
    /// 手元にある冊数（N のうち）
    pub done: usize,
    pub total: usize,
    /// 残りの量（byte）
    pub left: u64,
    /// 読めずに飛ばした冊数
    pub failed: usize,
    /// 空き容量（LowSpace のとき）
    pub free: Option<u64>,
    /// 今読んでいる本 / 直前に手元に揃った本の id（画面の印を消す）
    pub book: Option<String>,
}

/// 知らせ（画面へ event で渡す）
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Book { root: String, id: String, state: BookState, local: u64, size: u64 },
    Shelf(ShelfProgress),
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Clone)]
struct BookJob {
    root: String,
    id: String,
    path: PathBuf,
}

struct Run {
    p: ShelfProgress,
    items: VecDeque<Item>,
}

#[derive(Default)]
struct St {
    book: Option<BookJob>,
    runs: Vec<Run>,
    running: bool,
    /// 未ダウンロードの本を開いた（root, id）= 棚の取り寄せを止めて待たせる（最初のページの区間を順読みの後ろに並べない）。
    /// その本を閉じた・その本が手元に揃ったら外す
    held: Option<(String, String)>,
    /// 本（root, id）ごとに、最後に効かせた頼み（開いた・閉じた）の通し番号（画面が付ける）。これ以下の同じ本の頼みは後から届いた古い頼み
    /// = 状態を変えない。ここで比べるのは同じ本の頼みだけ（本をまたぐのは前面の頼みの front_seq）。閉じても消さない（閉じた後に届いた古い open を捨てる）
    /// = 画面のプロセスの間に触れた本の数だけ残る
    seqs: HashMap<(String, String), u64>,
    /// 最後に効かせた前面の頼み（front: true）の通し番号（本をまたぐ）。前面は 1 つ = これより古い前面の頼みは、別の本の物でも
    /// 後から届いた古い頼み（素早い切替で stat が遅れた）= 新しい前面の本を押しのけない
    front_seq: u64,
}

impl St {
    /// 本（root, id）への番号 n の頼みが古い（同じ本に n 以上の頼みを効かせ済み）か。古くなければ n を記録する
    fn stale(&mut self, root: &str, id: &str, n: u64) -> bool {
        let last = self.seqs.entry((root.to_string(), id.to_string())).or_insert(0);
        if n <= *last {
            return true;
        }
        *last = n;
        false
    }
}

enum Job {
    Book(BookJob),
    Item(String, Item),
}

struct Inner {
    fs: Arc<dyn Fs>,
    notify: Notify,
    st: Mutex<St>,
    /// 世代。今の読みを捨てる変化（別の本・閉じた・棚を止めた）で進める = 読み手は塊ごとに見て止まる
    gen: AtomicU64,
    /// 生きている読み手のスレッドの数（試験とログ）
    threads: AtomicUsize,
    min_free: AtomicU64,
}

/// 取り寄せの持ち主（プロセスに 1 つ）
#[derive(Clone)]
pub struct Hydrator(Arc<Inner>);

struct ThreadGuard(Arc<Inner>);
impl Drop for ThreadGuard {
    fn drop(&mut self) {
        self.0.threads.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Hydrator {
    pub fn new(fs: Arc<dyn Fs>, notify: Notify) -> Hydrator {
        Hydrator(Arc::new(Inner {
            fs,
            notify,
            st: Mutex::new(St::default()),
            gen: AtomicU64::new(0),
            threads: AtomicUsize::new(0),
            min_free: AtomicU64::new(MIN_FREE),
        }))
    }

    /// 空き容量の守りの下限を差し替える（試験）
    pub fn set_min_free(&self, v: u64) {
        self.0.min_free.store(v, Ordering::SeqCst);
    }

    fn st(&self) -> MutexGuard<'_, St> {
        self.0.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.0.gen.fetch_add(1, Ordering::SeqCst);
    }

    /// 生きている読み手のスレッドの数
    pub fn threads(&self) -> usize {
        self.0.threads.load(Ordering::SeqCst)
    }

    /// 本を開いた（front = 前面のタブの本）: 今の状態を返す。未ダウンロードなら取り寄せ始める（start = false なら状態だけ）。
    /// 開いた本は 1 冊 = 前に開いた本の取り寄せは止める（手元にある本を開いたときも）
    pub fn open_book(&self, root: &str, id: &str, path: &Path, start: bool, front: bool) -> io::Result<Probe> {
        self.open_book_seq(root, id, path, start, front, None)
    }

    /// `open_book` に画面の付けた通し番号を添えた版（GUI の shelf_pull_book）。画面は頼みを待たずに続けて送り、各々は別のスレッドで
    /// stat してからロックを取る = 後の頼みが先に効きうる。同じ本に最後に効かせた番号（開いた・閉じた）以下の頼みは状態（棚を待たせる印・
    /// 取り寄せる本）を変えず、本の今の状態だけ返す。前面の頼みは本をまたいでも比べる（前面の本は 1 冊 = 後に前面になった本の頼みより
    /// 古い前面の頼みは、別の本の物でも状態を変えない）。None = 番号なし（いつも効かせる）
    pub fn open_book_seq(&self, root: &str, id: &str, path: &Path, start: bool, front: bool, seq: Option<u64>) -> io::Result<Probe> {
        let p = self.0.fs.probe(path)?;
        let mut st = self.st();
        if let Some(n) = seq {
            // 同じ本の番号は古くても記録する（stale の中）= 本ごとの順と前面の順の両方で古ければ捨てる
            let stale = st.stale(root, id, n);
            if stale || (front && n < st.front_seq) {
                return Ok(p);
            }
            if front {
                st.front_seq = n;
            }
        }
        // 棚の取り寄せを待たせる印（held）は「前面で開いている未ダウンロードの本」1 冊だけ: 最初のページの区間を棚の順読みの後ろに並べない。
        // 後ろのタブ・手元に揃った本・前面が別の本に替わった = 棚を止める理由が無い = 外す（閉じる・取り寄せ終えるのを待たない）
        let mine = st.held.as_ref().is_some_and(|(r, i)| r == root && i == id);
        let mut released = false;
        if front && p.dataless {
            if !mine {
                let was = st.held.replace((root.into(), id.into()));
                if was.is_none() && !st.runs.is_empty() {
                    self.bump();
                    for r in st.runs.iter_mut().filter(|r| r.p.state == ShelfState::Pulling) {
                        r.p.state = ShelfState::Waiting;
                        (self.0.notify)(Event::Shelf(r.p.clone()));
                    }
                }
            }
        } else if mine || (front && st.held.is_some()) {
            st.held = None;
            released = true;
        }
        if !start {
            if released && !st.runs.is_empty() {
                self.ensure(st);
            }
            return Ok(p);
        }
        let same = st.book.as_ref().is_some_and(|b| b.root == root && b.id == id);
        if same && p.dataless {
            return Ok(p); // 読んでいる最中
        }
        let had = st.book.take();
        let had_any = had.is_some();
        if p.dataless {
            st.book = Some(BookJob { root: root.into(), id: id.into(), path: path.into() });
        }
        if had_any || p.dataless {
            self.bump(); // 前の本・棚の本の読みを止めて選び直す
        }
        if let Some(b) = had.filter(|b| !(b.root == root && b.id == id)) {
            (self.0.notify)(Event::Book { root: b.root, id: b.id, state: BookState::Stopped, local: 0, size: 0 });
        }
        if p.dataless {
            for r in st.runs.iter_mut().filter(|r| r.p.state == ShelfState::Pulling) {
                r.p.state = ShelfState::Waiting;
                (self.0.notify)(Event::Shelf(r.p.clone()));
            }
            (self.0.notify)(Event::Book { root: root.into(), id: id.into(), state: BookState::Pulling, local: p.local, size: p.size });
            self.ensure(st);
        } else if (released || had_any) && !st.runs.is_empty() && st.held.is_none() {
            self.ensure(st);
        }
        Ok(p)
    }

    /// 本を閉じた: その本を読んでいれば止める（ほかの本なら何もしない）
    pub fn close_book(&self, root: &str, id: &str) {
        self.close_book_seq(root, id, None)
    }

    /// `close_book` に画面の付けた通し番号を添えた版（GUI の shelf_pull_close）。close は stat しない = 先に送られて stat で止まっている
    /// open より先にロックを取りうる → 番号を記録して、閉じた後に届いたその本の古い open（棚を待たせる印を立てる）を捨てる。
    /// 同じ本に最後に効かせた番号以下の close（閉じてすぐ開き直した後に届いた）は何もしない
    pub fn close_book_seq(&self, root: &str, id: &str, seq: Option<u64>) {
        let mut st = self.st();
        if let Some(n) = seq {
            if st.stale(root, id, n) {
                return;
            }
        }
        let released = st.held.as_ref().is_some_and(|(r, i)| r == root && i == id);
        if released {
            st.held = None;
        }
        if st.book.as_ref().is_some_and(|b| b.root == root && b.id == id) {
            st.book = None;
            self.bump();
            (self.0.notify)(Event::Book { root: root.into(), id: id.into(), state: BookState::Stopped, local: 0, size: 0 });
        }
        if (released || st.book.is_none()) && !st.runs.is_empty() && st.held.is_none() {
            self.ensure(st);
        }
    }

    /// 「この Mac に全部置く」を始める（同じ棚があれば置き換える）。total / done = 棚の全冊数と手元にある冊数・items = 未ダウンロードの本
    pub fn keep(&self, root: &str, total: usize, items: Vec<Item>) -> ShelfProgress {
        self.keep_if(root, total, items, &|| true).expect("still = true")
    }

    /// keep の本体。still = 始めてよいか（設定の「全部置く」を読み直す）を取り寄せの鍵の中で問う = unkeep（切）は鍵の後に来るので、
    /// 走査の間に切が押された・起動時の再開の間に切になった、を取りこぼさない。false なら始めず None
    pub fn keep_if(&self, root: &str, total: usize, items: Vec<Item>, still: &dyn Fn() -> bool) -> Option<ShelfProgress> {
        let mut st = self.st();
        if !still() {
            return None;
        }
        if let Some(i) = st.runs.iter().position(|r| r.p.root == root) {
            st.runs.remove(i);
            self.bump();
        }
        let left = items.iter().map(|i| i.size).sum();
        let state = if items.is_empty() {
            ShelfState::Done
        } else if st.book.is_some() || st.held.is_some() {
            ShelfState::Waiting
        } else {
            ShelfState::Pulling
        };
        let p = ShelfProgress { root: root.into(), state, done: total - items.len(), total, left, failed: 0, free: None, book: None };
        (self.0.notify)(Event::Shelf(p.clone()));
        if !items.is_empty() {
            st.runs.push(Run { p: p.clone(), items: items.into() });
            if st.held.is_none() || st.book.is_some() {
                self.ensure(st);
            }
        }
        Some(p)
    }

    /// 「この Mac に全部置く」を止める（読みかけも止める）
    pub fn unkeep(&self, root: &str) {
        let mut st = self.st();
        if let Some(i) = st.runs.iter().position(|r| r.p.root == root) {
            let mut r = st.runs.remove(i);
            self.bump();
            r.p.state = ShelfState::Stopped;
            r.p.book = None;
            (self.0.notify)(Event::Shelf(r.p));
            if st.book.is_some() || (!st.runs.is_empty() && st.held.is_none()) {
                self.ensure(st);
            }
        }
    }

    /// 棚の進み具合（走っている物だけ）
    pub fn progress(&self) -> Vec<ShelfProgress> {
        self.st().runs.iter().map(|r| r.p.clone()).collect()
    }

    /// 開いた本で今読んでいる物（root, id）
    pub fn current_book(&self) -> Option<(String, String)> {
        self.st().book.as_ref().map(|b| (b.root.clone(), b.id.clone()))
    }

    /// 読み手のスレッドが無ければ起こす
    fn ensure(&self, mut st: MutexGuard<'_, St>) {
        if st.running {
            return;
        }
        st.running = true;
        drop(st);
        self.0.threads.fetch_add(1, Ordering::SeqCst);
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("shelf-pull".into()).spawn(move || {
            let _g = ThreadGuard(me.0.clone());
            me.work();
        });
        if spawned.is_err() {
            self.0.threads.fetch_sub(1, Ordering::SeqCst);
            self.st().running = false;
        }
    }

    /// 次の仕事（開いた本 → 棚の先頭の本）。空き容量の守りもここ。無ければ None（running を下ろす）
    fn next(&self) -> Option<(Job, u64)> {
        let mut st = self.st();
        loop {
            let gen = self.0.gen.load(Ordering::SeqCst);
            if let Some(b) = &st.book {
                return Some((Job::Book(b.clone()), gen));
            }
            if st.held.is_some() {
                // 開いた未ダウンロードの本の最初のページを待つ（閉じるか揃ったら close_book / work が起こし直す）
                st.running = false;
                return None;
            }
            let Some(run) = st.runs.first_mut() else {
                st.running = false;
                return None;
            };
            if run.p.state == ShelfState::Waiting {
                run.p.state = ShelfState::Pulling;
            }
            let Some(item) = run.items.front().cloned() else {
                run.p.state = ShelfState::Done;
                run.p.book = None;
                (self.0.notify)(Event::Shelf(run.p.clone()));
                st.runs.remove(0);
                continue;
            };
            let probe = self.0.fs.probe(&item.path);
            match probe {
                // 手元に揃っている（ほかで落ちた）= 数えて次へ
                Ok(p) if !p.dataless => {
                    run.items.pop_front();
                    run.p.done += 1;
                    run.p.left = run.p.left.saturating_sub(item.size);
                    run.p.book = Some(item.id.clone());
                    (self.0.notify)(Event::Shelf(run.p.clone()));
                    continue;
                }
                Ok(p) => {
                    // 空きが取れない = 守れない = 進まない（LowSpace・free = None）
                    let free = self.0.fs.free(&item.path).ok();
                    if !free.is_some_and(|f| room_for(f, &p, self.0.min_free.load(Ordering::SeqCst))) {
                        run.p.state = ShelfState::LowSpace;
                        run.p.free = free;
                        run.p.book = None;
                        (self.0.notify)(Event::Shelf(run.p.clone()));
                        st.runs.remove(0);
                        continue;
                    }
                }
                Err(_) => {
                    // 消えた・読めない = 飛ばす
                    run.items.pop_front();
                    run.p.failed += 1;
                    run.p.left = run.p.left.saturating_sub(item.size);
                    continue;
                }
            }
            run.p.book = Some(item.id.clone());
            (self.0.notify)(Event::Shelf(run.p.clone()));
            return Some((Job::Item(run.p.root.clone(), item), gen));
        }
    }

    fn work(&self) {
        while let Some((job, gen)) = self.next() {
            let stop = || self.0.gen.load(Ordering::SeqCst) != gen;
            match job {
                Job::Book(b) => {
                    let notify = self.0.notify.clone();
                    let (root, id) = (b.root.clone(), b.id.clone());
                    let out = pull(&*self.0.fs, &b.path, &stop, &mut |local, size| {
                        // 止めた後（閉じた・別の本）の刻みは出さない = 画面に「取り寄せ中」を残さない
                        if !stop() {
                            notify(Event::Book { root: root.clone(), id: id.clone(), state: BookState::Pulling, local, size })
                        }
                    });
                    let mut st = self.st();
                    if out == Outcome::Stopped || !st.book.as_ref().is_some_and(|x| x.root == b.root && x.id == b.id) {
                        continue; // 別の本・閉じた（知らせは止めた側が出した）
                    }
                    st.book = None;
                    if st.held.as_ref().is_some_and(|(r, i)| *r == b.root && *i == b.id) {
                        st.held = None; // 揃った本の最初のページはもう待たない = 棚の取り寄せを続ける
                    }
                    let p = self.0.fs.probe(&b.path).unwrap_or(Probe { dataless: true, size: 0, local: 0 });
                    let state = if out == Outcome::Done { BookState::Done } else { BookState::Failed };
                    if let Outcome::Failed(why) = &out {
                        eprintln!("openref: shelf: 取り寄せられません（{why}）: {}", b.path.display());
                    }
                    (self.0.notify)(Event::Book { root: b.root, id: b.id, state, local: p.local, size: p.size });
                }
                Job::Item(root, item) => {
                    let notify = self.0.notify.clone();
                    let base = self.st().runs.iter().find(|r| r.p.root == root).map(|r| r.p.clone());
                    let Some(base) = base else { continue };
                    let out = pull(&*self.0.fs, &item.path, &stop, &mut |local, _| {
                        if !stop() {
                            let mut p = base.clone();
                            p.left = p.left.saturating_sub(local);
                            notify(Event::Shelf(p))
                        }
                    });
                    if out == Outcome::Stopped {
                        continue; // 開いた本に譲った・止めた（先頭に残して後で読み直す = 取り寄せ済みの区間は速い）
                    }
                    let mut st = self.st();
                    let Some(run) = st.runs.iter_mut().find(|r| r.p.root == root) else { continue };
                    if run.items.front().is_some_and(|i| i.id == item.id) {
                        run.items.pop_front();
                        run.p.left = run.p.left.saturating_sub(item.size);
                        match out {
                            Outcome::Done => run.p.done += 1,
                            _ => run.p.failed += 1,
                        }
                        run.p.book = Some(item.id.clone());
                        (self.0.notify)(Event::Shelf(run.p.clone()));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// 偽のファイル: 大きさ・手元の量・未ダウンロードの印を持つ。読むと手元の量が増え、全部読むと印が外れる。
    /// gate を閉じると read_at が開くまで待つ（OS の中で待たされる読み）・fail に入れた回数だけ ETIMEDOUT
    #[derive(Default)]
    struct FakeFs {
        files: Mutex<HashMap<PathBuf, (u64, u64, bool)>>,
        open: AtomicUsize,
        reads: AtomicUsize,
        free: AtomicU64,
        fail: AtomicUsize,
        gate: Mutex<bool>,
        cv: std::sync::Condvar,
        /// 読んだ本の順
        log: Mutex<Vec<PathBuf>>,
        /// 読むと必ず失敗する本
        broken: Mutex<Vec<PathBuf>>,
        /// 空き容量が取れない
        free_err: std::sync::atomic::AtomicBool,
        /// Some((path, false)) = その path の次の probe 1 回を、false が true になるまで待たせる（stat が遅れた頼み）・待っている間 probe_waiting が立つ。
        /// path を限る = 棚の読み手の probe（ロックの中のことがある）は待たせない
        probe_hold: Mutex<Option<(PathBuf, bool)>>,
        probe_cv: std::sync::Condvar,
        probe_waiting: std::sync::atomic::AtomicBool,
    }

    impl FakeFs {
        fn new() -> Arc<FakeFs> {
            let f = FakeFs { free: AtomicU64::new(u64::MAX / 2), ..FakeFs::default() };
            *f.gate.lock().unwrap() = true;
            Arc::new(f)
        }
        fn add(&self, p: &str, size: u64, dataless: bool) -> PathBuf {
            let p = PathBuf::from(p);
            self.files.lock().unwrap().insert(p.clone(), (size, if dataless { 0 } else { size }, dataless));
            p
        }
        fn is_dataless(&self, p: &Path) -> bool {
            self.files.lock().unwrap()[p].2
        }
        fn set_gate(&self, open: bool) {
            *self.gate.lock().unwrap() = open;
            self.cv.notify_all();
        }
    }

    struct FakeReader(Arc<FakeFs>, PathBuf);
    impl Drop for FakeReader {
        fn drop(&mut self) {
            self.0.open.fetch_sub(1, Ordering::SeqCst);
        }
    }
    impl Reader for FakeReader {
        fn read_at(&mut self, buf: &mut [u8], off: u64) -> io::Result<usize> {
            let mut g = self.0.gate.lock().unwrap();
            while !*g {
                g = self.0.cv.wait(g).unwrap();
            }
            drop(g);
            self.0.reads.fetch_add(1, Ordering::SeqCst);
            if self.0.broken.lock().unwrap().contains(&self.1) {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            if self.0.fail.load(Ordering::SeqCst) > 0 {
                self.0.fail.fetch_sub(1, Ordering::SeqCst);
                return Err(io::Error::from_raw_os_error(libc::ETIMEDOUT));
            }
            let mut files = self.0.files.lock().unwrap();
            let e = files.get_mut(&self.1).unwrap();
            let n = (e.0.saturating_sub(off)).min(buf.len() as u64);
            e.1 = e.1.max(off + n);
            if e.1 >= e.0 {
                e.2 = false;
            }
            Ok(n as usize)
        }
    }

    /// Arc<FakeFs> を Fs として渡す包み
    struct Shared(Arc<FakeFs>);
    impl Fs for Shared {
        fn probe(&self, p: &Path) -> io::Result<Probe> {
            {
                let mut g = self.0.probe_hold.lock().unwrap();
                if g.as_ref().is_some_and(|(hp, go)| hp == p && !go) && !self.0.probe_waiting.swap(true, Ordering::SeqCst) {
                    while !g.as_ref().is_some_and(|(_, go)| *go) {
                        g = self.0.probe_cv.wait(g).unwrap();
                    }
                    *g = None;
                }
            }
            let files = self.0.files.lock().unwrap();
            let &(size, local, dl) = files.get(p).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            Ok(Probe { dataless: dl, size, local })
        }
        fn open(&self, p: &Path) -> io::Result<Box<dyn Reader>> {
            self.probe(p)?;
            self.0.open.fetch_add(1, Ordering::SeqCst);
            self.0.log.lock().unwrap().push(p.to_path_buf());
            Ok(Box::new(FakeReader(self.0.clone(), p.to_path_buf())))
        }
        fn free(&self, _: &Path) -> io::Result<u64> {
            if self.0.free_err.load(Ordering::SeqCst) {
                return Err(io::Error::other("statfs"));
            }
            Ok(self.0.free.load(Ordering::SeqCst))
        }
        fn pause(&self, _: Duration) {}
    }

    fn hyd(fs: &Arc<FakeFs>) -> (Hydrator, Arc<Mutex<Vec<Event>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        (Hydrator::new(Arc::new(Shared(fs.clone())), Arc::new(move |e| ev.lock().unwrap().push(e))), events)
    }

    /// 条件が立つまで待つ（最大 5 秒）
    fn until(what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(5), "待ちきれない: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn book_states(ev: &Mutex<Vec<Event>>, id: &str) -> Vec<BookState> {
        ev.lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Book { id: i, state, .. } if i == id => Some(*state),
                _ => None,
            })
            .collect()
    }

    /// 印の判定: 本物の stat の値から（手元のファイルは未ダウンロードではない・st_blocks は手元の量）
    #[test]
    fn real_probe_of_local_file_is_not_dataless() {
        let d = std::env::temp_dir().join(format!("openref-hydrate-{}-{:x}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.pdf");
        std::fs::write(&p, vec![7u8; 100_000]).unwrap();
        let pr = RealFs.probe(&p).unwrap();
        assert_eq!(pr, Probe { dataless: false, size: 100_000, local: pr.local });
        assert!(pr.local > 0 && pr.local <= 100_000);
        assert!(RealFs.free(&d).unwrap() > 0);
        // 手元の本は読まずに Done
        assert_eq!(pull(&RealFs, &p, &|| false, &mut |_, _| {}), Outcome::Done);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 印の判定は SF_DATALESS の 1 ビット（ブロック数ではない）。実測の値: 未ダウンロード 0x40000060・揃った後 0x40
    #[test]
    fn dataless_bit_is_the_flag() {
        assert_eq!(SF_DATALESS, 0x4000_0000);
        assert!(flags_dataless(0x4000_0060));
        assert!(!flags_dataless(0x40));
        assert!(!flags_dataless(0));
    }

    /// 実物（クラウドの同期フォルダの本）: OPENREF_DATALESS_PDF = 未ダウンロードの本・OPENREF_LOCAL_PDF = 手元に揃った本。stat だけ（読まない）
    #[test]
    #[ignore]
    fn real_cloud_flags() {
        for (k, want) in [("OPENREF_DATALESS_PDF", true), ("OPENREF_LOCAL_PDF", false)] {
            let Some(p) = std::env::var_os(k) else { continue };
            let p = PathBuf::from(p);
            assert_eq!(RealFs.probe(&p).unwrap().dataless, want, "{k}");
            // 走査の印も同じ（本棚の木の本）
            let dir = p.parent().unwrap();
            let s = super::super::scan::scan(dir, &super::super::scan::ScanOpts { collapse_single: false, issue_titles: false, aliases: &Default::default() }).unwrap();
            let mut all = std::collections::HashMap::new();
            fn walk(f: &super::super::scan::ShelfFolder, out: &mut std::collections::HashMap<String, bool>) {
                for b in &f.books {
                    use unicode_normalization::UnicodeNormalization;
                    out.insert(b.path.nfc().collect(), b.dataless);
                }
                for c in &f.children {
                    walk(c, out);
                }
            }
            walk(&s.tree, &mut all);
            let key: String = unicode_normalization::UnicodeNormalization::nfc(&*p.to_string_lossy()).collect();
            assert_eq!(all.get(&key), Some(&want), "{k} の走査");
        }
    }

    /// pull: 未ダウンロードの本を最後まで読む・手元に揃えば印が外れる・ファイルの握りは残らない
    #[test]
    fn pull_reads_to_the_end() {
        let fs = FakeFs::new();
        let p = fs.add("/c/a.pdf", 3 * CHUNK as u64 + 5, true);
        let sh = Shared(fs.clone());
        assert_eq!(pull(&sh, &p, &|| false, &mut |_, _| {}), Outcome::Done);
        assert!(!fs.is_dataless(&p));
        assert_eq!(fs.reads.load(Ordering::SeqCst), 4);
        assert_eq!(fs.open.load(Ordering::SeqCst), 0);
        // 手元の本は開かない
        let q = fs.add("/c/b.pdf", 10, false);
        assert_eq!(pull(&sh, &q, &|| false, &mut |_, _| {}), Outcome::Done);
        assert_eq!(fs.log.lock().unwrap().len(), 1);
    }

    /// pull: ETIMEDOUT（全体の取り寄せへの切替）は待って同じ所を読み直す・続けば諦める・止める合図で止まる
    #[test]
    fn pull_retries_timeouts_and_stops() {
        let fs = FakeFs::new();
        let p = fs.add("/c/a.pdf", 2 * CHUNK as u64, true);
        let sh = Shared(fs.clone());
        fs.fail.store(3, Ordering::SeqCst);
        assert_eq!(pull(&sh, &p, &|| false, &mut |_, _| {}), Outcome::Done);
        assert!(!fs.is_dataless(&p));
        let q = fs.add("/c/b.pdf", 2 * CHUNK as u64, true);
        fs.fail.store(MAX_ERRORS as usize + 1, Ordering::SeqCst);
        assert!(matches!(pull(&sh, &q, &|| false, &mut |_, _| {}), Outcome::Failed(_)));
        fs.fail.store(0, Ordering::SeqCst);
        let r = fs.add("/c/c.pdf", 2 * CHUNK as u64, true);
        assert_eq!(pull(&sh, &r, &|| true, &mut |_, _| {}), Outcome::Stopped);
        assert!(fs.is_dataless(&r));
        assert_eq!(fs.open.load(Ordering::SeqCst), 0);
    }

    /// 空き容量の守り: 落とした後の空きが max(下限, 大きさ × 2) を下回るなら落とさない
    #[test]
    fn room_for_keeps_a_reserve() {
        let p = Probe { dataless: true, size: 1 << 30, local: 0 };
        assert!(room_for(20 << 30, &p, MIN_FREE));
        assert!(room_for(11 << 30, &p, MIN_FREE), "落とした後ちょうど 10 GB");
        assert!(!room_for((10 << 30) + (1 << 29), &p, MIN_FREE), "落とすと 10 GB を切る");
        assert!(room_for(11 << 30, &p, 1 << 30), "下限を差し替えると通る");
        let big = Probe { dataless: true, size: 8 << 30, local: 0 };
        assert!(room_for(30 << 30, &big, MIN_FREE), "落とした後 22 GB ≥ 本の 2 倍 16 GB");
        assert!(!room_for(20 << 30, &big, MIN_FREE), "落とした後 12 GB は 10 GB を超えるが、本の 2 倍 16 GB を下回る");
        let half = Probe { dataless: true, size: 8 << 30, local: 6 << 30 };
        assert!(room_for(20 << 30, &half, MIN_FREE), "足りない分（2 GB）だけ数える");
    }

    /// 開いた本: 未ダウンロードなら裏で読み切って Done を知らせる・スレッドもファイルの握りも残らない
    #[test]
    fn open_book_pulls_and_ends() {
        let fs = FakeFs::new();
        let p = fs.add("/c/a.pdf", 5 * CHUNK as u64, true);
        let (h, ev) = hyd(&fs);
        let pr = h.open_book("/c", "a", &p, true, true).unwrap();
        assert!(pr.dataless);
        until("読み切る", || book_states(&ev, "a").contains(&BookState::Done));
        until("スレッドが抜ける", || h.threads() == 0);
        assert!(!fs.is_dataless(&p));
        assert_eq!(fs.open.load(Ordering::SeqCst), 0);
        assert_eq!(h.current_book(), None);
        // 手元の本を開いても読まない・start = false は状態だけ
        let q = fs.add("/c/b.pdf", CHUNK as u64, false);
        assert!(!h.open_book("/c", "b", &q, true, true).unwrap().dataless);
        let r = fs.add("/c/c.pdf", CHUNK as u64, true);
        assert!(h.open_book("/c", "c", &r, false, true).unwrap().dataless);
        assert_eq!(h.threads(), 0);
        assert_eq!(fs.log.lock().unwrap().len(), 1);
    }

    /// 閉じると止まる: OS の中で待たされている読みが返った所で止まり、スレッドが抜けてファイルを閉じる。印は残る
    #[test]
    fn close_book_stops_the_read() {
        let fs = FakeFs::new();
        let p = fs.add("/c/a.pdf", 50 * CHUNK as u64, true);
        let (h, ev) = hyd(&fs);
        fs.set_gate(false);
        h.open_book("/c", "a", &p, true, true).unwrap();
        until("開く", || fs.open.load(Ordering::SeqCst) == 1);
        h.close_book("/c", "a");
        assert_eq!(h.threads(), 1, "読みが返るまではスレッドが居る");
        fs.set_gate(true);
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(fs.open.load(Ordering::SeqCst), 0);
        assert!(fs.is_dataless(&p));
        assert!(fs.reads.load(Ordering::SeqCst) <= 2, "閉じた後は読み続けない: {}", fs.reads.load(Ordering::SeqCst));
        assert_eq!(book_states(&ev, "a"), vec![BookState::Pulling, BookState::Stopped]);
        // 別の本を閉じても止めない
        let q = fs.add("/c/b.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "b", &q, true, true).unwrap();
        h.close_book("/c", "a");
        until("b を読み切る", || book_states(&ev, "b").contains(&BookState::Done));
    }

    /// 別の本を開くと前の本を止めて切り替える（同時に読むのは 1 冊）
    #[test]
    fn opening_another_book_switches() {
        let fs = FakeFs::new();
        let a = fs.add("/c/a.pdf", 50 * CHUNK as u64, true);
        let b = fs.add("/c/b.pdf", 3 * CHUNK as u64, true);
        let (h, ev) = hyd(&fs);
        fs.set_gate(false);
        h.open_book("/c", "a", &a, true, true).unwrap();
        until("a を開く", || fs.open.load(Ordering::SeqCst) == 1);
        h.open_book("/c", "b", &b, true, true).unwrap();
        fs.set_gate(true);
        until("b を読み切る", || book_states(&ev, "b").contains(&BookState::Done));
        until("スレッドが抜ける", || h.threads() == 0);
        assert!(fs.is_dataless(&a), "a は途中で止めた");
        assert!(!fs.is_dataless(&b));
        assert_eq!(*fs.log.lock().unwrap(), vec![a.clone(), b.clone()]);
        assert_eq!(book_states(&ev, "a"), vec![BookState::Pulling, BookState::Stopped]);
        // 同じ本をもう一度開いても読み直さない
        let c = fs.add("/c/c.pdf", 50 * CHUNK as u64, true);
        fs.set_gate(false);
        h.open_book("/c", "c", &c, true, true).unwrap();
        until("c を開く", || fs.log.lock().unwrap().len() == 3);
        h.open_book("/c", "c", &c, true, true).unwrap();
        fs.set_gate(true);
        until("c を読み切る", || book_states(&ev, "c").contains(&BookState::Done));
        assert_eq!(fs.log.lock().unwrap().len(), 3);
    }

    fn items(fs: &FakeFs, names: &[(&str, u64, bool)]) -> (usize, Vec<Item>) {
        let mut v = Vec::new();
        for (n, size, dl) in names {
            let p = fs.add(&format!("/s/{n}.pdf"), *size, *dl);
            if *dl {
                v.push(Item { id: n.to_string(), path: p, size: *size });
            }
        }
        (names.len(), v)
    }

    fn last_shelf(ev: &Mutex<Vec<Event>>) -> ShelfProgress {
        ev.lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Shelf(p) => Some(p.clone()),
                _ => None,
            })
            .unwrap()
    }

    /// 棚: 未ダウンロードの本を 1 冊ずつ順に読む・n / N と残りの量が合う・終われば Done とスレッドが抜ける
    #[test]
    fn keep_pulls_one_by_one() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, it) = items(&fs, &[("a", 2 * CHUNK as u64, true), ("b", 10, false), ("c", 3 * CHUNK as u64, true)]);
        let p = h.keep("/s", total, it);
        assert_eq!((p.done, p.total, p.left, p.state), (1, 3, 5 * CHUNK as u64, ShelfState::Pulling));
        until("終わる", || last_shelf(&ev).state == ShelfState::Done);
        let p = last_shelf(&ev);
        assert_eq!((p.done, p.total, p.left, p.failed), (3, 3, 0, 0));
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(fs.log.lock().unwrap().len(), 2);
        assert!(h.progress().is_empty());
        // 全部手元にある棚は読まない
        let p = h.keep("/t", 4, vec![]);
        assert_eq!((p.done, p.state), (4, ShelfState::Done));
        assert_eq!(h.threads(), 0);
    }

    /// 棚: 開いた本が先（棚の読みを止めて譲り、本の後で続ける）・止める（unkeep）と読みかけも止まる
    #[test]
    fn book_preempts_keep_and_unkeep_stops() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, it) = items(&fs, &[("a", 40 * CHUNK as u64, true), ("b", 2 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s", total, it);
        until("棚の a を開く", || fs.open.load(Ordering::SeqCst) == 1);
        let x = fs.add("/c/x.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "x", &x, true, true).unwrap();
        assert_eq!(h.progress()[0].state, ShelfState::Waiting);
        fs.set_gate(true);
        until("x を読み切る", || book_states(&ev, "x").contains(&BookState::Done));
        until("棚が終わる", || h.progress().is_empty());
        let order: Vec<String> = fs.log.lock().unwrap().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(order, ["a.pdf", "x.pdf", "a.pdf", "b.pdf"], "a を止めて x・その後で a を読み直す");
        until("スレッドが抜ける", || h.threads() == 0);
        // 止める
        let (total, it) = items(&fs, &[("c", 40 * CHUNK as u64, true), ("d", 2 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s2", total, it);
        until("c を開く", || fs.log.lock().unwrap().len() == 5);
        h.unkeep("/s2");
        fs.set_gate(true);
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(fs.open.load(Ordering::SeqCst), 0);
        assert!(fs.is_dataless(Path::new("/s/c.pdf")) && fs.is_dataless(Path::new("/s/d.pdf")));
        assert_eq!(last_shelf(&ev).state, ShelfState::Stopped);
    }

    /// 空き容量の守り: 次の本を落とすと下限を下回るなら読まずに止めて LowSpace を知らせる（下限を差し替えて）
    #[test]
    fn keep_stops_on_low_space() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        fs.free.store(100 * CHUNK as u64, Ordering::SeqCst);
        h.set_min_free(90 * CHUNK as u64);
        let (total, it) = items(&fs, &[("a", 5 * CHUNK as u64, true), ("b", 20 * CHUNK as u64, true)]);
        h.keep("/s", total, it);
        until("止まる", || last_shelf(&ev).state == ShelfState::LowSpace);
        let p = last_shelf(&ev);
        assert_eq!((p.done, p.total, p.free), (1, 2, Some(100 * CHUNK as u64)), "a（空き 95 ≥ 90）は落とし、b（空き 80 < 90）で止める");
        assert!(fs.is_dataless(Path::new("/s/b.pdf")));
        until("スレッドが抜ける", || h.threads() == 0);
        assert!(h.progress().is_empty());
        // 開いた本は守りの対象外（利用者が開いた = 読めば落ちる）
        let x = fs.add("/c/x.pdf", 20 * CHUNK as u64, true);
        h.open_book("/c", "x", &x, true, true).unwrap();
        until("x を読み切る", || book_states(&ev, "x").contains(&BookState::Done));
    }

    /// 棚の本がほかで手元に揃っていたら読まずに数える・消えた本は飛ばす
    #[test]
    fn keep_skips_local_and_missing() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, mut it) = items(&fs, &[("a", 2 * CHUNK as u64, true)]);
        fs.files.lock().unwrap().get_mut(Path::new("/s/a.pdf")).unwrap().2 = false;
        it.push(Item { id: "gone".into(), path: "/s/gone.pdf".into(), size: 7 });
        h.keep("/s", total + 1, it);
        until("終わる", || last_shelf(&ev).state == ShelfState::Done);
        let p = last_shelf(&ev);
        assert_eq!((p.done, p.failed, p.left), (1, 1, 0));
        assert!(fs.log.lock().unwrap().is_empty());
    }

    fn shelf_states(ev: &Mutex<Vec<Event>>, root: &str) -> Vec<ShelfState> {
        ev.lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Shelf(p) if p.root == root => Some(p.state),
                _ => None,
            })
            .collect()
    }

    /// 止めた後に「取り寄せ中」を知らせない: 読みが OS の中で 1 秒以上待たされている間に閉じる / 棚を止める → 読みが返った後の刻みを出さない
    #[test]
    fn no_pulling_after_stop() {
        let fs = FakeFs::new();
        let p = fs.add("/c/a.pdf", 50 * CHUNK as u64, true);
        let (h, ev) = hyd(&fs);
        fs.set_gate(false);
        h.open_book("/c", "a", &p, true, true).unwrap();
        until("開く", || fs.open.load(Ordering::SeqCst) == 1);
        std::thread::sleep(TICK + Duration::from_millis(100));
        h.close_book("/c", "a");
        fs.set_gate(true);
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(book_states(&ev, "a"), vec![BookState::Pulling, BookState::Stopped], "閉じた後に取り寄せ中が来た");
        let (total, it) = items(&fs, &[("k", 50 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s", total, it);
        until("棚の本を開く", || fs.open.load(Ordering::SeqCst) == 1);
        std::thread::sleep(TICK + Duration::from_millis(100));
        h.unkeep("/s");
        fs.set_gate(true);
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(shelf_states(&ev, "/s").last(), Some(&ShelfState::Stopped), "止めた後に取り寄せ中が来た: {:?}", shelf_states(&ev, "/s"));
    }

    /// 棚の取り寄せの最中に未ダウンロードの本を開く（状態を問うだけでも）= 棚の読みを止めて待たせる（最初のページの区間を順読みの後ろに並べない）。
    /// その本を閉じたら続きを読む。手元の本を開いても止めない
    #[test]
    fn opening_a_cloud_book_holds_the_shelf() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, it) = items(&fs, &[("a", 40 * CHUNK as u64, true), ("b", 2 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s", total, it);
        until("棚の a を開く", || fs.open.load(Ordering::SeqCst) == 1);
        let local = fs.add("/c/l.pdf", 10, false);
        h.open_book("/c", "l", &local, false, true).unwrap();
        assert_eq!(h.progress()[0].state, ShelfState::Pulling, "手元の本で棚を止めた");
        let x = fs.add("/c/x.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "x", &x, false, true).unwrap();
        assert_eq!(h.progress()[0].state, ShelfState::Waiting, "未ダウンロードの本を開いても棚が止まらない");
        fs.set_gate(true);
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(fs.log.lock().unwrap().len(), 1, "待っている間に棚の本を読んだ");
        assert!(fs.is_dataless(Path::new("/s/a.pdf")) && fs.is_dataless(&x), "状態を問うだけで読んだ");
        h.close_book("/c", "x");
        until("棚が終わる", || last_shelf(&ev).state == ShelfState::Done);
        until("スレッドが抜ける", || h.threads() == 0);
        // 開いた本が揃ったら（閉じる前でも）棚を続ける
        let (total, it) = items(&fs, &[("c", 2 * CHUNK as u64, true)]);
        let y = fs.add("/c/y.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "y", &y, false, true).unwrap();
        h.keep("/s3", total, it);
        assert_eq!(h.progress()[0].state, ShelfState::Waiting);
        h.open_book("/c", "y", &y, true, true).unwrap();
        until("棚が終わる", || h.progress().is_empty());
        assert!(!fs.is_dataless(&y) && !fs.is_dataless(Path::new("/s/c.pdf")));
    }

    /// 読めない本は 1 回だけ試して飛ばし（failed = 1）、次の本へ進む（同じ本を延々と読み直さない）
    #[test]
    fn broken_book_is_skipped_once() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, it) = items(&fs, &[("bad", 2 * CHUNK as u64, true), ("ok", 2 * CHUNK as u64, true)]);
        fs.broken.lock().unwrap().push(PathBuf::from("/s/bad.pdf"));
        h.keep("/s", total, it);
        until("終わる", || last_shelf(&ev).state == ShelfState::Done);
        let p = last_shelf(&ev);
        assert_eq!((p.done, p.failed, p.left), (1, 1, 0));
        let log = fs.log.lock().unwrap().clone();
        assert_eq!(log, vec![PathBuf::from("/s/bad.pdf"), PathBuf::from("/s/ok.pdf")], "読めない本を読み直した");
        assert_eq!(fs.reads.load(Ordering::SeqCst), MAX_ERRORS as usize + 1 + 2);
    }

    /// 空き容量が取れない = 守れない = 落とさずに止める（LowSpace・free = None）
    #[test]
    fn unknown_free_space_stops() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        fs.free_err.store(true, Ordering::SeqCst);
        let (total, it) = items(&fs, &[("a", 2 * CHUNK as u64, true)]);
        h.keep("/s", total, it);
        until("止まる", || last_shelf(&ev).state == ShelfState::LowSpace);
        assert_eq!(last_shelf(&ev).free, None);
        assert!(fs.log.lock().unwrap().is_empty(), "空きが判らないのに読んだ");
    }

    /// keep_if: 始める直前（鍵の中）に still を問う = 切が先に書かれていたら始めない（走査の間に切を押した・起動時の再開）
    #[test]
    fn keep_if_checks_the_setting_last() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let (total, it) = items(&fs, &[("a", 2 * CHUNK as u64, true)]);
        assert!(h.keep_if("/s", total, it.clone(), &|| false).is_none());
        assert_eq!(h.threads(), 0);
        assert!(h.progress().is_empty() && ev.lock().unwrap().is_empty() && fs.log.lock().unwrap().is_empty());
        assert!(h.keep_if("/s", total, it, &|| true).is_some());
        until("終わる", || last_shelf(&ev).state == ShelfState::Done);
    }

    /// held が解ける 3 つの形: ① 開いた本が取り寄せの外で揃った（pdf.js の区間読みで Drive が丸ごと取り寄せた）→ 次の問い合わせで外す
    /// ② 開いた本を残したまま別の（手元の）本が前面に → 外す ③ 後ろのタブの本は状態を問うても立てない・前面でなくなった本は外す
    #[test]
    fn held_is_released_when_not_needed() {
        let fs = FakeFs::new();
        let (h, ev) = hyd(&fs);
        let held_state = |h: &Hydrator| h.progress().first().map(|p| p.state);
        // ①
        let (total, it) = items(&fs, &[("a", 2 * CHUNK as u64, true)]);
        let x = fs.add("/c/x.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "x", &x, false, true).unwrap();
        h.keep("/s", total, it);
        assert_eq!(held_state(&h), Some(ShelfState::Waiting));
        fs.files.lock().unwrap().get_mut(&x).unwrap().2 = false; // 取り寄せの外で揃った
        h.open_book("/c", "x", &x, true, true).unwrap();
        until("① 棚が続く", || h.progress().is_empty());
        until("スレッドが抜ける", || h.threads() == 0);
        // ②
        let (total, it) = items(&fs, &[("b", 2 * CHUNK as u64, true)]);
        let y = fs.add("/c/y.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "y", &y, false, true).unwrap();
        h.keep("/s2", total, it);
        assert_eq!(held_state(&h), Some(ShelfState::Waiting));
        let l = fs.add("/c/l.pdf", 10, false);
        h.open_book("/c", "l", &l, true, true).unwrap();
        until("② 棚が続く", || h.progress().is_empty());
        until("スレッドが抜ける", || h.threads() == 0);
        // ③ 後ろのタブ = 立てない
        let (total, it) = items(&fs, &[("c", 2 * CHUNK as u64, true)]);
        let z = fs.add("/c/z.pdf", 2 * CHUNK as u64, true);
        h.open_book("/c", "z", &z, false, false).unwrap();
        h.keep("/s3", total, it);
        until("③ 棚が止まらない", || h.progress().is_empty());
        until("スレッドが抜ける", || h.threads() == 0);
        // ③' 前面で立てた後に後ろへ回った = 外す
        let (total, it) = items(&fs, &[("d", 2 * CHUNK as u64, true)]);
        h.open_book("/c", "z", &z, false, true).unwrap();
        h.keep("/s4", total, it);
        assert_eq!(held_state(&h), Some(ShelfState::Waiting));
        h.open_book("/c", "z", &z, false, false).unwrap();
        until("③' 棚が続く", || h.progress().is_empty());
        assert!(fs.is_dataless(&z) && fs.is_dataless(&y), "状態を問うだけで読んだ");
        assert_eq!(last_shelf(&ev).state, ShelfState::Done);
    }

    /// 同じ読み手の 2 つの頼みが別のスレッドで逆順に処理されても（Tauri の async command = spawn_blocking・open_book は stat してからロックを
    /// 取る = 画面が素早く続けて頼むと、後の頼みが先にロックを取りうる）、古い頼みで「棚を待たせる印」を変えない。
    /// ① 開いた直後（最初のページの前 = 取り寄せは頼まない）に後ろへ回った: 開いた頼み（front: true）が後から届いて、後ろの本で棚を待たせる
    /// ② 前面→後ろ→前面（取り寄せの読みが止まっている本）: 後ろへの頼み（front: false）が後から届いて、前面の本の印を外す
    #[test]
    fn stale_request_does_not_change_the_hold() {
        let fs = FakeFs::new();
        let (h, _ev) = hyd(&fs);
        let h = Arc::new(h);
        let held_state = |h: &Hydrator| h.progress().first().map(|p| p.state);
        let ob = |h: &Hydrator, path: &Path, start: bool, front: bool, seq: u64| {
            h.open_book_seq("/c", "z", path, start, front, Some(seq)).unwrap();
        };
        // 先の頼み（first）の stat を遅らせ、後の頼み（second）を先に通す
        let reversed = |h: &Arc<Hydrator>, path: &Path, first: (bool, bool, u64), second: (bool, bool, u64)| {
            fs.probe_waiting.store(false, Ordering::SeqCst);
            *fs.probe_hold.lock().unwrap() = Some((path.to_path_buf(), false));
            let (h2, p2) = (h.clone(), path.to_path_buf());
            let t = std::thread::spawn(move || ob(&h2, &p2, first.0, first.1, first.2));
            until("先の頼みが stat で待つ", || fs.probe_waiting.load(Ordering::SeqCst));
            ob(h, path, second.0, second.1, second.2);
            *fs.probe_hold.lock().unwrap() = Some((path.to_path_buf(), true));
            fs.probe_cv.notify_all();
            t.join().unwrap();
        };
        let z = fs.add("/c/z.pdf", 2 * CHUNK as u64, true);
        // ①
        let (total, it) = items(&fs, &[("d", 2 * CHUNK as u64, true)]);
        fs.set_gate(false); // 棚の読みは進ませない（進み具合の状態だけを見る）
        h.keep("/s", total, it);
        until("棚が読み始める", || held_state(&h) == Some(ShelfState::Pulling));
        reversed(&h, &z, (false, true, 1), (false, false, 2));
        assert_ne!(held_state(&h), Some(ShelfState::Waiting), "① 後から届いた古い頼み（開いた = 前面）で、後ろの本が棚を待たせた");
        // ② 前面で待たせている（取り寄せの読みは止まっている）→ 後ろ → 前面
        ob(&h, &z, false, true, 3);
        assert_eq!(held_state(&h), Some(ShelfState::Waiting));
        reversed(&h, &z, (false, false, 4), (false, true, 5));
        assert_eq!(held_state(&h), Some(ShelfState::Waiting), "② 後から届いた古い頼み（後ろへ）で、前面の未ダウンロードの本の棚を待たせる印が外れた");
        fs.set_gate(true);
        h.unkeep("/s");
        h.close_book("/c", "z");
        until("スレッドが抜ける", || h.threads() == 0);
    }

    /// 通し番号は同じ本の頼みどうしでだけ比べる: 本 A を前面で開いたままタブ B へ切り替え、B の頼み（前面・取り寄せ = 番号 2）の stat が遅れて
    /// A の頼み（後ろへ = 番号 3）が先に効いても、B の頼みは捨てない（B の取り寄せが始まり、棚は B を待つ）
    #[test]
    fn another_books_request_is_not_stale() {
        let fs = FakeFs::new();
        let (h, _ev) = hyd(&fs);
        let h = Arc::new(h);
        let held_state = |h: &Hydrator| h.progress().first().map(|p| p.state);
        let a = fs.add("/c/a.pdf", 2 * CHUNK as u64, true);
        let b = fs.add("/c/b.pdf", 2 * CHUNK as u64, true);
        let (total, it) = items(&fs, &[("d", 2 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s", total, it);
        until("棚が読み始める", || held_state(&h) == Some(ShelfState::Pulling));
        h.open_book_seq("/c", "a", &a, true, true, Some(1)).unwrap();
        assert_eq!(held_state(&h), Some(ShelfState::Waiting));
        fs.probe_waiting.store(false, Ordering::SeqCst);
        *fs.probe_hold.lock().unwrap() = Some((b.clone(), false));
        let (h2, b2) = (h.clone(), b.clone());
        let t = std::thread::spawn(move || {
            h2.open_book_seq("/c", "b", &b2, true, true, Some(2)).unwrap();
        });
        until("B の頼みが stat で待つ", || fs.probe_waiting.load(Ordering::SeqCst));
        h.open_book_seq("/c", "a", &a, false, false, Some(3)).unwrap();
        *fs.probe_hold.lock().unwrap() = Some((b.clone(), true));
        fs.probe_cv.notify_all();
        t.join().unwrap();
        let shelf = held_state(&h);
        let (book, held) = {
            let st = h.st();
            (st.book.as_ref().map(|x| x.id.clone()), st.held.as_ref().map(|x| x.1.clone()))
        };
        fs.set_gate(true);
        h.unkeep("/s");
        h.close_book("/c", "a");
        h.close_book("/c", "b");
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(
            (shelf, book.as_deref(), held.as_deref()),
            (Some(ShelfState::Waiting), Some("b"), Some("b")),
            "前面になった別の本 B の頼みが、A の新しい番号で古いとして捨てられた"
        );
    }

    /// 前面の頼みは本をまたいで順に効かせる: 本 A を取り寄せ中に B へ切り替え（B の前面の頼み = 番号 3 の stat が遅れる）、すぐ A へ戻した
    /// （A の前面の頼み = 番号 4 が先に効く）後に B の古い頼みが届いても、後ろへ回った B を取り寄せない（A を取り寄せ続ける）。
    /// 手元にある本 D へ戻した場合も同じ = D の頼み（取り寄せを止める）の後に届いた B の古い頼みで B を取り寄せ始めない
    #[test]
    fn stale_front_request_of_another_book_does_not_take_over() {
        for back_to_local in [false, true] {
            let fs = FakeFs::new();
            let (h, ev) = hyd(&fs);
            let h = Arc::new(h);
            let a = fs.add("/c/a.pdf", 2 * CHUNK as u64, true);
            let b = fs.add("/c/b.pdf", 2 * CHUNK as u64, true);
            let d = fs.add("/c/d.pdf", 2 * CHUNK as u64, false);
            fs.set_gate(false); // 読みは進ませない（どの本を取り寄せているかだけを見る）
            h.open_book_seq("/c", "a", &a, true, true, Some(1)).unwrap();
            assert_eq!(h.current_book(), Some(("/c".into(), "a".into())));
            // A → B: A は後ろへ（番号 2）・B は前面（番号 3 = stat が遅れる）
            h.open_book_seq("/c", "a", &a, false, false, Some(2)).unwrap();
            fs.probe_waiting.store(false, Ordering::SeqCst);
            *fs.probe_hold.lock().unwrap() = Some((b.clone(), false));
            let (h2, b2) = (h.clone(), b.clone());
            let t = std::thread::spawn(move || {
                h2.open_book_seq("/c", "b", &b2, true, true, Some(3)).unwrap();
            });
            until("B の頼みが stat で待つ", || fs.probe_waiting.load(Ordering::SeqCst));
            // B → A（または手元の本 D）: 前面の頼み（番号 4）が先に効く
            if back_to_local {
                h.open_book_seq("/c", "d", &d, true, true, Some(4)).unwrap();
                assert_eq!(h.current_book(), None, "手元の本を開いたら前の本の取り寄せを止める");
            } else {
                h.open_book_seq("/c", "a", &a, true, true, Some(4)).unwrap();
            }
            *fs.probe_hold.lock().unwrap() = Some((b.clone(), true));
            fs.probe_cv.notify_all();
            t.join().unwrap();
            // B が後ろへ回った頼み（番号 5）
            h.open_book_seq("/c", "b", &b, false, false, Some(5)).unwrap();
            let (book, held) = (h.current_book(), h.st().held.clone());
            let pulled_b = ev.lock().unwrap().iter().any(|e| matches!(e, Event::Book { id, state: BookState::Pulling, .. } if id == "b"));
            fs.set_gate(true);
            for id in ["a", "b", "d"] {
                h.close_book("/c", id);
            }
            until("スレッドが抜ける", || h.threads() == 0);
            let want = if back_to_local { None } else { Some(("/c".to_string(), "a".to_string())) };
            assert_eq!(book, want, "local={back_to_local}: 後から届いた B の古い前面の頼みで、後ろの B を取り寄せた");
            assert_eq!(held, want, "local={back_to_local}: 棚を待たせる印");
            assert!(!pulled_b, "local={back_to_local}: B の取り寄せを始めた");
            assert!(!fs.log.lock().unwrap().contains(&b), "local={back_to_local}: B を読んだ");
        }
    }

    /// 閉じた後に届いた古い open（stat で止まっていた）で、閉じた本が棚を待たせる印を立てない: close は stat しない = 先にロックを取りうる
    #[test]
    fn open_arriving_after_close_does_not_hold_the_shelf() {
        let fs = FakeFs::new();
        let (h, _ev) = hyd(&fs);
        let h = Arc::new(h);
        let held_state = |h: &Hydrator| h.progress().first().map(|p| p.state);
        let z = fs.add("/c/z.pdf", 2 * CHUNK as u64, true);
        let (total, it) = items(&fs, &[("d", 2 * CHUNK as u64, true)]);
        fs.set_gate(false);
        h.keep("/s", total, it);
        until("棚が読み始める", || held_state(&h) == Some(ShelfState::Pulling));
        fs.probe_waiting.store(false, Ordering::SeqCst);
        *fs.probe_hold.lock().unwrap() = Some((z.clone(), false));
        let (h2, z2) = (h.clone(), z.clone());
        let t = std::thread::spawn(move || {
            h2.open_book_seq("/c", "z", &z2, false, true, Some(1)).unwrap();
        });
        until("open が stat で待つ", || fs.probe_waiting.load(Ordering::SeqCst));
        h.close_book_seq("/c", "z", Some(2));
        *fs.probe_hold.lock().unwrap() = Some((z.clone(), true));
        fs.probe_cv.notify_all();
        t.join().unwrap();
        let (shelf, held) = (held_state(&h), h.st().held.clone());
        // 閉じてすぐ開き直した（番号 4 が先に効いた）後に届いた古い close（番号 3）は、開き直した本の印を外さない
        h.open_book_seq("/c", "z", &z, false, true, Some(4)).unwrap();
        h.close_book_seq("/c", "z", Some(3));
        let reopened = h.st().held.clone();
        fs.set_gate(true);
        h.unkeep("/s");
        h.close_book("/c", "z");
        until("スレッドが抜ける", || h.threads() == 0);
        assert_eq!(held, None, "閉じた本の古い open で、棚を待たせる印が立った");
        assert_ne!(shelf, Some(ShelfState::Waiting), "閉じた本の古い open で、棚が待たされたまま");
        assert_eq!(reopened, Some(("/c".to_string(), "z".to_string())), "開き直した後に届いた古い close で、待たせる印が外れた");
    }
}
