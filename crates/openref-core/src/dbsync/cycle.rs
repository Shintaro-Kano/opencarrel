//! 常駐（connectd・.app）が回す同期の 1 周期と、周期の糸。
//! 切の間は DB を 1 回読むだけで置き場に触らない（`run` の始め）。置き場が未設定・見えない・別のプロセスが回している間は黙って待つ
//! （エラーにしない・理由は状態にだけ出る）。自動の pack と片付けは `run` の中。ログに書く行は前の周期と違うときだけ返す。

use super::run::{run, RunReport};
use crate::Db;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 1 周期の結果
#[derive(Debug, Clone, Serialize)]
pub struct CycleReport {
    /// off（切）/ waiting（置き場が未設定・見えない・別のプロセスが同期中）/ ok / error
    pub outcome: String,
    pub reason: Option<String>,
    /// 取り込んだ行の数（表を書き換えたかもしれない）
    pub applied: usize,
    /// 置き場に出した log の数
    pub published: usize,
    /// ログに書く 1 行（前の周期と状態・理由が変わったときだけ）
    pub log: Option<String>,
    /// 同期の 1 回の状態の名前（off / unset / unreachable / busy / stopped / readonly / ok / failed）
    pub state: String,
}

/// 前の周期の状態（同じ行を毎周期ログに書かない）
#[derive(Debug, Default)]
pub struct Ticker {
    last: Option<(String, Option<String>)>,
}

impl Ticker {
    fn note(&mut self, outcome: &str, reason: Option<&str>) -> Option<String> {
        let now = (outcome.to_string(), reason.map(str::to_string));
        if self.last.as_ref() == Some(&now) {
            return None;
        }
        self.last = Some(now);
        Some(match (outcome, reason) {
            ("off", _) => "同期: 切".to_string(),
            ("ok", None) => "同期: 揃えました".to_string(),
            ("ok", Some(r)) => format!("同期: 揃えました（{r}）"),
            ("waiting", Some(r)) => format!("同期: 待っています（{r}）"),
            ("waiting", None) => "同期: 待っています".to_string(),
            (_, Some(r)) => format!("同期: 止まっています（{r}）"),
            (_, None) => "同期: 止まっています".to_string(),
        })
    }
}

fn classify(rep: &RunReport) -> &'static str {
    match rep.state.as_str() {
        "off" => "off",
        "unset" | "unreachable" | "busy" => "waiting",
        "ok" | "readonly" => "ok",
        _ => "error",
    }
}

/// 同期の 1 周期（`run` を呼び、結果を仕分ける。失敗は Err にせず `error` で返す）
pub fn cycle(db: &Db, t: &mut Ticker) -> CycleReport {
    match run(db) {
        Ok(rep) => {
            let outcome = classify(&rep);
            // 別のプロセスが回している周期は、前の状態を変えない（交互に回る間にログが増えない）
            let log = if rep.state == "busy" { None } else { t.note(outcome, rep.reason.as_deref()) };
            CycleReport {
                outcome: outcome.into(),
                reason: rep.reason.clone(),
                applied: rep.merged.applied,
                published: rep.published.len(),
                log,
                state: rep.state.clone(),
            }
        }
        Err(e) => {
            let why = e.to_string();
            let log = t.note("error", Some(&why));
            CycleReport { outcome: "error".into(), reason: Some(why), applied: 0, published: 0, log, state: "failed".into() }
        }
    }
}

/// 既にある DB だけを開く（無ければ作らない = 動かした・戻した DB の場所に空の DB を作らない）
pub fn open_existing(path: &std::path::Path) -> std::result::Result<Db, String> {
    if !path.is_file() {
        return Err(format!("DB が見つかりません: {}", path.display()));
    }
    Db::open(path).map_err(|e| format!("DB を開けません: {e}"))
}

/// 周期の糸の決まり
#[derive(Debug, Clone)]
pub struct Pace {
    /// 何もなければこの間隔で回す
    pub period: Duration,
    /// 起こされても、前の周期の始まりからこれだけ空ける
    pub min_gap: Duration,
}

/// 自分の接続で DB を開き、周期ごと（と起こされたとき）に同期を 1 回回す糸を立てる。戻り値に `()` を送ると早めに回る。
/// DB はこの糸の中で開く（呼び手の接続を取らない = HTTP や画面を止めない・他の接続のコミットとして画面の再読み込みに見える）。
/// `on` は周期ごとに結果を受ける（ログに書く・状態を覚える）。送り手が全部落ちたら糸は終わる。
/// 1 周期の中のパニックは失敗の周期として扱い、次の周期で DB を開き直す（糸は死なない）
pub fn spawn(db_path: PathBuf, pace: Pace, on: impl FnMut(&CycleReport) + Send + 'static) -> std::io::Result<mpsc::Sender<()>> {
    spawn_with(db_path, pace, on, cycle)
}

/// パニックの中身の字（`panic!` の文・無ければ固定の文）
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "理由不明".into())
}

/// 周期の糸（`step` = 1 周期。試験は落ちる周期を差し込む）
fn spawn_with(
    db_path: PathBuf,
    pace: Pace,
    mut on: impl FnMut(&CycleReport) + Send + 'static,
    mut step: impl FnMut(&Db, &mut Ticker) -> CycleReport + Send + 'static,
) -> std::io::Result<mpsc::Sender<()>> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::Builder::new().name("dbsync".into()).spawn(move || {
        let mut ticker = Ticker::default();
        let mut db: Option<Db> = None;
        loop {
            let started = Instant::now();
            if db.is_none() {
                match open_existing(&db_path) {
                    Ok(d) => db = Some(d),
                    Err(why) => {
                        let log = ticker.note("error", Some(&why));
                        on(&CycleReport { outcome: "error".into(), reason: Some(why), applied: 0, published: 0, log, state: "failed".into() });
                    }
                }
            }
            if let Some(d) = &db {
                let rep = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(d, &mut ticker))) {
                    Ok(r) => r,
                    Err(p) => {
                        let why = format!("同期の 1 回が途中で落ちました（{}）", panic_text(p.as_ref()));
                        let log = ticker.note("error", Some(&why));
                        CycleReport { outcome: "error".into(), reason: Some(why), applied: 0, published: 0, log, state: "failed".into() }
                    }
                };
                if rep.state == "failed" {
                    db = None; // 開き直す（DB の置き換え・壊れた接続から立ち直る）。止まっている状態では開き直さない
                }
                on(&rep);
            }
            // 次の周期まで待つ（起こされたら、前の始まりから min_gap を空けて回す）
            match rx.recv_timeout(pace.period) {
                Ok(()) => {
                    let wait = pace.min_gap.saturating_sub(started.elapsed());
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                    while rx.try_recv().is_ok() {}
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    })?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_state_is_logged_once() {
        let mut t = Ticker::default();
        assert!(t.note("waiting", Some("見えない")).is_some());
        assert!(t.note("waiting", Some("見えない")).is_none());
        assert!(t.note("ok", None).is_some());
        assert!(t.note("ok", None).is_none());
        assert!(t.note("waiting", Some("見えない")).is_some());
    }

    /// 1 周期の中のパニックで糸が死なない: 失敗の周期として受け、次の周期で開き直して回り続ける
    #[test]
    fn panic_in_a_cycle_does_not_kill_the_thread() {
        let dir = std::env::temp_dir().join(format!("openref-cycle-panic-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("openref.sqlite");
        drop(Db::open(&path).unwrap());
        let (got_tx, got) = mpsc::channel::<CycleReport>();
        let mut n = 0;
        let step = move |d: &Db, t: &mut Ticker| {
            n += 1;
            if n == 1 {
                panic!("試験の落ちる周期");
            }
            cycle(d, t)
        };
        let pace = Pace { period: Duration::from_millis(20), min_gap: Duration::ZERO };
        let wake = spawn_with(path, pace, move |r| drop(got_tx.send(r.clone())), step).unwrap();
        let first = got.recv_timeout(Duration::from_secs(10)).expect("最初の周期の結果が来ない");
        assert_eq!(first.outcome, "error");
        assert!(first.reason.as_deref().is_some_and(|r| r.contains("試験の落ちる周期")), "{:?}", first.reason);
        let second = got.recv_timeout(Duration::from_secs(10)).expect("パニックの後に糸が回らない");
        assert_eq!(second.outcome, "off", "開き直した次の周期が回らない");
        let third = got.recv_timeout(Duration::from_secs(10)).expect("パニックの後に糸が回り続けない");
        assert_eq!(third.outcome, "off");
        drop(wake);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_cycle_touches_nothing() {
        let db = Db::open_in_memory().unwrap();
        let mut t = Ticker::default();
        let r = cycle(&db, &mut t);
        assert_eq!(r.outcome, "off");
        assert!(r.log.is_some());
        let r = cycle(&db, &mut t);
        assert!(r.log.is_none(), "切の周期を毎回ログに書いた");
    }
}
