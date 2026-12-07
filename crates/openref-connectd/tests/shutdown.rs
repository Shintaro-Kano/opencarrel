//! 合図（SIGTERM・SIGINT）での終わり方: 受付を止め、処理中の要求に応えてから終了コード 0 で終わる。
//! 本物のバイナリを、一時フォルダの DB・HOME・TMPDIR と空きポート 2 つで起動して確かめる（環境は子プロセスにだけ渡す）。
//! 子は試験が途中で落ちても Drop で kill して wait する。

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// 起動を待つ上限（遅い機械でも落ちないよう長めに）
const START_TIMEOUT: Duration = Duration::from_secs(60);

struct Daemon {
    child: Child,
    dir: PathBuf,
    port: u16,
    word_port: u16,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Daemon {
    /// 起動して両方の口が受け付けるまで待つ。空きポートを取った後に他へ取られて起動できなかったら、ポートを変えてやり直す
    fn start(name: &str) -> Daemon {
        let mut last = String::new();
        for attempt in 0..5 {
            let dir = std::env::temp_dir().join(format!("openref-connectd-shutdown-{name}-{}-{attempt}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["data", "home", "tmp"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            let (port, word_port) = (free_port(), free_port());
            let log = File::create(dir.join("connectd.log")).unwrap();
            let child = Command::new(env!("CARGO_BIN_EXE_openref-connectd"))
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir.join("home"))
                .env("TMPDIR", dir.join("tmp"))
                .env("OPENREF_DB", dir.join("data").join("openref.sqlite"))
                .env("OPENREF_CONNECTD_PORT", port.to_string())
                .env("OPENREF_WORD_PORT", word_port.to_string())
                .env("OPENREF_PDFTOTEXT", "off")
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .expect("connectd を起動できない");
            let mut d = Daemon { child, dir, port, word_port };
            let deadline = Instant::now() + START_TIMEOUT;
            loop {
                if let Ok(Some(st)) = d.child.try_wait() {
                    last = format!("起動中に終わった（{st}）: {}", d.log());
                    break;
                }
                if status_ok(d.port) && TcpStream::connect(("127.0.0.1", d.word_port)).is_ok() {
                    return d;
                }
                if Instant::now() > deadline {
                    panic!("{} 秒待っても起動しない: {}", START_TIMEOUT.as_secs(), d.log());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        panic!("5 回起動し直しても起動しない: {last}");
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("connectd.log")).unwrap_or_default()
    }

    fn signal(&self, sig: &str) {
        let ok = Command::new("/bin/kill").arg(format!("-{sig}")).arg(self.child.id().to_string()).status().unwrap().success();
        assert!(ok, "kill -{sig} が失敗した");
    }

    /// 終わるまで待つ（上限を過ぎたら None）
    fn wait_exit(&mut self, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return Some(st);
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 合図の後、両方の口が新しい接続を断るまで待つ（上限内に断れば true）
    fn refuses_new_connections(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let a = TcpStream::connect(("127.0.0.1", self.port)).is_err();
            let b = TcpStream::connect(("127.0.0.1", self.word_port)).is_err();
            if a && b {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port()
}

/// GET /capture/status が 200 を返すか
fn status_ok(port: u16) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let req = format!("GET /capture/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out.starts_with("HTTP/1.1 200")
}

fn exits_zero_on(sig: &str) {
    let mut d = Daemon::start(sig);
    d.signal(sig);
    let st = d.wait_exit(Duration::from_secs(3));
    assert_eq!(st.and_then(|s| s.code()), Some(0), "{sig} の後 3 秒以内に終了コード 0 で終わらない（{st:?}）: {}", d.log());
}

#[test]
fn sigterm_exits_zero() {
    exits_zero_on("TERM");
}

#[test]
fn sigint_exits_zero() {
    exits_zero_on("INT");
}

/// 1 つの接続で、keep-alive の GET /capture/status を通してから、POST /capture/pdf を本体の途中まで送った状態を作る。
/// GET の応答 = サーバがこの接続を受け付け終えた。`Expect: 100-continue` への 100 = サーバが要求の頭を読み、処理が本体を読み始めた。
/// どちらも応答を待つので、時間の仮定（sleep）に頼らない。返すのは接続・その読み手・本体の残り
fn start_partial_pdf_post(d: &Daemon) -> (TcpStream, BufReader<TcpStream>, Vec<u8>) {
    // 文字の無い PDF = 識別子もタイトル検索も無い（外へ通信しない）= 一時フォルダの DB に要確認の文献として入る
    let pdf = openref_core::pdftools::minimal_pdf("", None);
    let mut s = TcpStream::connect(("127.0.0.1", d.port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());

    write!(s, "GET /capture/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", d.port).unwrap();
    let (status, headers) = read_head(&mut r);
    assert!(status.starts_with("HTTP/1.1 200"), "keep-alive の GET が通らない: {status}: {}", d.log());
    let len: usize = header(&headers, "content-length").and_then(|v| v.parse().ok()).expect("GET の応答に Content-Length が無い");
    let mut body = vec![0; len];
    r.read_exact(&mut body).unwrap();

    write!(
        s,
        "POST /capture/pdf?title=Shutdown%20test HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        d.port,
        pdf.len()
    )
    .unwrap();
    let (status, _) = read_head(&mut r);
    assert!(status.starts_with("HTTP/1.1 100"), "POST の頭に 100 Continue が返らない: {status}: {}", d.log());
    let split = 16.min(pdf.len() - 1);
    s.write_all(&pdf[..split]).unwrap();
    s.flush().unwrap();
    (s, r, pdf[split..].to_vec())
}

/// 応答の状態行と頭を読む（本体は読まない）
fn read_head(r: &mut BufReader<TcpStream>) -> (String, Vec<(String, String)>) {
    let mut status = String::new();
    r.read_line(&mut status).unwrap();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    (status.trim_end().to_string(), headers)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// 本体を途中まで送った POST /capture/pdf の途中で SIGTERM → 新しい接続は断る・残りを送れば応答が返る → 終了コード 0
#[test]
fn sigterm_finishes_inflight_request() {
    let mut d = Daemon::start("inflight");
    let (mut s, mut r, rest) = start_partial_pdf_post(&d);

    d.signal("TERM");
    assert!(d.refuses_new_connections(Duration::from_secs(3)), "SIGTERM の後も新しい接続を受けた: {}", d.log());
    assert!(d.child.try_wait().unwrap().is_none(), "処理中の要求があるのに先に終わった: {}", d.log());

    let sent = s.write_all(&rest).and_then(|_| s.flush());
    let mut out = String::new();
    let read = r.read_to_string(&mut out);
    assert!(
        sent.is_ok() && read.is_ok() && out.starts_with("HTTP/1.1 200"),
        "処理中の要求に応えずに終わった（送信 {sent:?}・受信 {read:?}・応答 {:?}）: {}",
        out.lines().next(),
        d.log()
    );
    assert!(out.contains("\"status\":\"stub\""), "要確認の文献として入っていない: {out}");
    let st = d.wait_exit(Duration::from_secs(5));
    assert_eq!(st.and_then(|s| s.code()), Some(0), "応答の後に終了コード 0 で終わらない（{st:?}）: {}", d.log());
}

/// 本体の残りが来ないまま SIGTERM → 処理中の要求を待つのは 10 秒まで = 9 秒より後・15 秒以内に、残して終了コード 0 で終わる
#[test]
fn sigterm_gives_up_on_stalled_request() {
    let mut d = Daemon::start("stalled");
    let (_s, _r, _rest) = start_partial_pdf_post(&d);

    let t0 = Instant::now();
    d.signal("TERM");
    let st = d.wait_exit(Duration::from_secs(15));
    let took = t0.elapsed();
    assert_eq!(st.and_then(|s| s.code()), Some(0), "止まった要求を残して 15 秒以内に終了コード 0 で終わらない（{st:?}・{took:?}）: {}", d.log());
    assert!(took > Duration::from_secs(9), "止まった要求を待たずに終わった（{took:?}）: {}", d.log());
    assert!(d.log().contains("残して終わります"), "上限で終わった行がログに無い: {}", d.log());
}
