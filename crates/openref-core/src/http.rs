//! 外部 HTTP の定型: 経路ごとの agent・UA・応答本文の文字列化・429 の再試行。
//!
//! agent は経路ごとに 1 つを**プロセスで共有**する（OnceLock）が、**接続は使い回さない**（`max_idle_connections(0)` = 要求ごとに
//! 新しい TCP / TLS）。ureq 2 の接続プールには idle の期限が無く、再利用の前の生存確認は 1 回の peek だけ = 常駐プロセス
//! （connectd・app・MCP）でスリープやネットワークの切替の後に死んだ接続を掴むと、POST は送り直されず GET も RST で失敗しうる
//! （書誌の解決では esearch の失敗が doi.org の書誌への黙った格下げになる）。ureq の `cookies` feature は有効でない
//! （Cargo.lock の ureq の依存に cookie_store が無い）ので、共有しても要求ごとに送るヘッダは変わらない。
//!
//! 送り先ごとの門（E-utilities の `EUTILS_THROTTLE`・Crossref の `CROSSREF_GATE`）は resolver に置いたまま。ここは門を知らず、
//! 呼び手が渡す `pace` を各送信の直前に呼ぶだけ。新版の確認（update.rs）はここを使わない（版を名乗る UA・接続 5 秒・
//! URL ごとの https_only = 別の agent）。
//!
//! 外部 URL 用の agent（`fetch_agent_no_redirect`）は名前を引いた結果も検査する（`PublicOnly`）: 引いたアドレスに内部アドレス
//! （`is_internal_ip`）が 1 つでもあれば接続しない = 公開の名前が 127.0.0.1 や社内のアドレスを返しても辿らない。
//! agent はプロキシを使わない（`AgentBuilder::proxy` も `try_proxy_from_env` も呼ばない）ので、引くのは常に相手の名前。

use crate::{CoreError, Result};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::OnceLock;
use std::time::Duration;

/// 書誌（resolver = E-utilities・doi.org・api.crossref.org の検索・医書.jp）と引用スタイル（citestyle）の UA。
/// 版を出さない（update.rs が「固定の `openref/0.1 (…)` = 版が分からない」を前提に書いている）
const UA: &str = "openref/0.1 (personal reference manager)";
/// PDF 取得（pdffetch = PMC の S3・Unpaywall・Crossref link[]・出版社ページ）の UA。連絡先 URL つき
const UA_FETCH: &str = "openref/0.1 (personal reference manager; +https://openref.unitedradiology.jp)";

/// 書誌・引用スタイルの agent（timeout 30 s・リダイレクトは ureq 既定の追従）
pub(crate) fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| no_pool().timeout(Duration::from_secs(30)).user_agent(UA).build())
}

/// PDF 取得の agent（timeout 60 s・ureq 既定の追従）。URL を自前で組む固定ホスト（PMC の S3・Unpaywall・api.crossref.org）用
pub(crate) fn fetch_agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| no_pool().timeout(Duration::from_secs(60)).user_agent(UA_FETCH).build())
}

/// PDF 取得の agent・リダイレクトを追わない（timeout 60 s）。外部 URL 用 = pdffetch の `http_get` が各ホップを SSRF 検査して手で追う。
/// 名前を引いた結果に内部アドレスがあれば接続しない（`PublicOnly`）
pub(crate) fn fetch_agent_no_redirect() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| no_redirect_builder().resolver(PublicOnly(std_lookup)).build())
}

fn no_redirect_builder() -> ureq::AgentBuilder {
    no_pool().timeout(Duration::from_secs(60)).redirects(0).user_agent(UA_FETCH)
}

// ---------- 取得先のアドレスの検査 ----------

/// 内部アドレスか（取得先として辿らない）。IPv4 = loopback・private・link-local・CGNAT 100.64/10・0/8・224 以上
/// （multicast・予約・broadcast）・文書用。IPv6 = `::1`・`::`・link-local `fe80::/10`・site-local `fec0::/10`・
/// ULA `fc00::/7`・multicast `ff00::/8`・文書用 `2001:db8::/32`・IPv4-mapped / IPv4-compatible の中身が内部の物。
/// pdffetch の URL の検査（IPv4 リテラル）と、名前を引いた後の検査（`PublicOnly`）が同じこの規則を使う
pub(crate) fn is_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_internal_v4(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() {
                return true;
            }
            let seg = v6.segments();
            // IPv4-mapped（::ffff:a.b.c.d）と IPv4-compatible（::a.b.c.d・廃止済みだが OS によっては v4 へ届く）は中身の v4 で判定
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_internal_v4(v4);
            }
            if seg[..6] == [0, 0, 0, 0, 0, 0] {
                return is_internal_v4(Ipv4Addr::from(((seg[6] as u32) << 16) | seg[7] as u32));
            }
            (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (seg[0] & 0xffc0) == 0xfec0 // site-local fec0::/10（廃止済み）
                || (seg[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (seg[0] & 0xff00) == 0xff00 // multicast ff00::/8
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // 文書用 2001:db8::/32
        }
    }
}

fn is_internal_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || o[0] >= 224
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64/10
}

/// 名前を引いた結果に内部アドレスがあったときのエラー（`io::Error` の中身。`blocked_reason` が取り出して診断の文にする）
#[derive(Debug)]
pub(crate) struct BlockedAddr {
    host: String,
    addr: IpAddr,
}

impl std::fmt::Display for BlockedAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "内部アドレスへ名前解決される取得先は辿りません（{} → {}）", self.host, self.addr)
    }
}

impl std::error::Error for BlockedAddr {}

/// 名前を引いて、内部アドレスが 1 つでもあれば拒む resolver（公開と内部の混在も拒む = どちらへ繋ぐかを OS に任せない）。
/// 中の `L` は実際に引く関数（本物は `std_lookup`。試験は差し替える）
struct PublicOnly<L>(L);

impl<L> ureq::Resolver for PublicOnly<L>
where
    L: Fn(&str) -> std::io::Result<Vec<SocketAddr>> + Send + Sync,
{
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        let addrs = (self.0)(netloc)?;
        if let Some(a) = addrs.iter().find(|a| is_internal_ip(a.ip())) {
            let host = netloc.rsplit_once(':').map_or(netloc, |(h, _)| h);
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                BlockedAddr { host: host.to_string(), addr: a.ip() },
            ));
        }
        Ok(addrs)
    }
}

/// ureq の既定の resolver と同じ引き方（`ToSocketAddrs`）
fn std_lookup(netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
    netloc.to_socket_addrs().map(|it| it.collect())
}

/// 送信の失敗が `PublicOnly` で拒んだ物なら、その理由（「内部アドレスへ名前解決される取得先は辿りません（host → addr）」）
pub(crate) fn blocked_reason(e: &ureq::Error) -> Option<String> {
    if !matches!(e, ureq::Error::Transport(_)) {
        return None;
    }
    let io = std::error::Error::source(e)?.downcast_ref::<std::io::Error>()?;
    io.get_ref()?.downcast_ref::<BlockedAddr>().map(|b| b.to_string())
}

/// 接続を使い回さない builder（モジュール冒頭の理由）
fn no_pool() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().max_idle_connections(0).max_idle_connections_per_host(0)
}

/// 送った結果（`call()` / `send_form()` の戻り）を本文の文字列にする。送信の失敗（4xx / 5xx を含む）は `on_err` が文言にし、
/// 本文の読み出しの失敗はその `to_string()`
pub(crate) fn text(
    sent: std::result::Result<ureq::Response, ureq::Error>,
    on_err: impl FnOnce(ureq::Error) -> String,
) -> std::result::Result<String, String> {
    sent.map_err(on_err)?.into_string().map_err(|e| e.to_string())
}

/// 429（E-utilities は 3 req/s 超・Crossref も混雑時）なら 1s, 2s 待って最大 2 回再試行。成功したら本文を文字列で返す。
/// PDF 一括取込では 1 件あたり esearch+efetch の 2 連打になり、素のままでは実測で 429 が出た（今は EUTILS_THROTTLE が要求ごとに空ける）。
/// `pace` = 各送信（再試行を含む）の直前に呼ぶ待ち（E-utilities は `EUTILS_THROTTLE`・Crossref は `CROSSREF_GATE` が渡す）。
pub(crate) fn call_with_retry_paced(req: ureq::Request, what: &str, pace: impl Fn()) -> Result<String> {
    let mut attempt: u64 = 0;
    loop {
        pace();
        match req.clone().call() {
            Ok(r) => return r.into_string().map_err(|e| CoreError::Http(e.to_string())),
            Err(ureq::Error::Status(429, _)) if attempt < 2 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(1000 * attempt));
            }
            Err(e) => return Err(CoreError::Http(format!("{what}: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 127.0.0.1 の使い捨てサーバ。`responses` を順に 1 つずつ返し、受けた要求（頭 + 本文）のバイト列と、受けた接続の数を返す
    fn serve(responses: Vec<&'static str>) -> (String, std::thread::JoinHandle<(Vec<String>, usize)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            let mut conns = 0;
            let mut left = responses.into_iter().peekable();
            while left.peek().is_some() {
                let (stream, _) = listener.accept().unwrap();
                conns += 1;
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut w = stream;
                // 1 本の接続で続けて来る要求（keep-alive）も受ける。相手が閉じたら次の接続へ
                while let Some(resp) = left.peek() {
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap() == 0 {
                            break;
                        }
                        head.push_str(&line);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    if head.is_empty() {
                        break;
                    }
                    let len = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|v| v.trim().to_string()))
                        .map(|v| v.parse::<usize>().unwrap())
                        .unwrap_or(0);
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).unwrap();
                    reqs.push(head + &String::from_utf8(body).unwrap());
                    w.write_all(resp.as_bytes()).unwrap();
                    w.flush().unwrap();
                    let close = resp.contains("Connection: close");
                    left.next();
                    if close {
                        break;
                    }
                }
            }
            (reqs, conns)
        });
        (base, h)
    }

    const OK_CLOSE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    /// 試験のローカルサーバ（127.0.0.1）へ送るための、`fetch_agent_no_redirect` と同じ設定で名前の検査だけを外した agent。
    /// 試験のビルドにだけある（本物の agent は 127.0.0.1 へ繋がない = `no_redirect_agent_refuses_loopback`）
    fn loopback_no_redirect() -> &'static ureq::Agent {
        static A: OnceLock<ureq::Agent> = OnceLock::new();
        A.get_or_init(|| no_redirect_builder().build())
    }

    /// 以前の各モジュールが要求ごとに組んでいた agent（pubmed.rs・citestyle.rs・pdffetch.rs の写し）と、共有の agent が
    /// 同じ要求のバイト列（要求行・Host・UA・Accept・Accept-Encoding・本文）を送ること
    #[test]
    fn shared_agents_send_the_same_bytes_as_the_old_per_request_builders() {
        let old_resolver = || {
            ureq::AgentBuilder::new()
                .timeout(std::time::Duration::from_secs(30))
                .user_agent("openref/0.1 (personal reference manager)")
                .build()
        };
        let old_fetch = || {
            ureq::AgentBuilder::new()
                .timeout(std::time::Duration::from_secs(60))
                .user_agent("openref/0.1 (personal reference manager; +https://openref.unitedradiology.jp)")
                .build()
        };
        let old_no_redirect = || {
            ureq::AgentBuilder::new()
                .timeout(std::time::Duration::from_secs(60))
                .redirects(0)
                .user_agent("openref/0.1 (personal reference manager; +https://openref.unitedradiology.jp)")
                .build()
        };
        let (base, h) = serve(vec![OK_CLOSE; 8]);
        let get = |a: &ureq::Agent| {
            a.get(&format!("{base}/works"))
                .query("q", "a b")
                .set("Accept", "application/vnd.citationstyles.csl+json")
                .call()
                .unwrap()
                .into_string()
                .unwrap()
        };
        let post = |a: &ureq::Agent| {
            a.post(&format!("{base}/bib/download"))
                .send_form(&[("doi", "10.18885/CI.0000000000"), ("format", "0")])
                .unwrap()
                .into_string()
                .unwrap()
        };
        get(&old_resolver());
        get(agent());
        post(&old_resolver());
        post(agent());
        get(&old_fetch());
        get(fetch_agent());
        get(&old_no_redirect());
        get(loopback_no_redirect());
        let (reqs, _) = h.join().unwrap();
        assert_eq!(reqs.len(), 8);
        for pair in reqs.chunks(2) {
            assert_eq!(pair[0], pair[1], "旧の agent と共有の agent で要求が違う");
        }
        assert!(reqs[0].contains("\r\nUser-Agent: openref/0.1 (personal reference manager)\r\n"), "{}", reqs[0]);
        assert!(reqs[2].ends_with("\r\n\r\ndoi=10.18885%2FCI.0000000000&format=0"), "{}", reqs[2]);
        for r in &reqs[4..] {
            assert!(
                r.contains("\r\nUser-Agent: openref/0.1 (personal reference manager; +https://openref.unitedradiology.jp)\r\n"),
                "{r}"
            );
        }
    }

    /// リダイレクトの扱いは経路ごとに旧と同じ: no_redirect は 3xx をそのまま返し（pdffetch が Location を検査して手で追う）・他は追う
    #[test]
    fn only_the_no_redirect_agent_stops_at_3xx() {
        let (base, h) = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            OK_CLOSE,
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            OK_CLOSE,
        ]);
        let r = loopback_no_redirect().get(&format!("{base}/start")).call().unwrap();
        assert_eq!((r.status(), r.header("Location")), (302, Some("/next")));
        assert_eq!(fetch_agent().get(&format!("{base}/start")).call().unwrap().into_string().unwrap(), "ok");
        assert_eq!(agent().get(&format!("{base}/start")).call().unwrap().into_string().unwrap(), "ok");
        let (reqs, _) = h.join().unwrap();
        let lines: Vec<&str> = reqs.iter().map(|r| r.lines().next().unwrap()).collect();
        assert_eq!(
            lines,
            ["GET /start HTTP/1.1", "GET /start HTTP/1.1", "GET /next HTTP/1.1", "GET /start HTTP/1.1", "GET /next HTTP/1.1"]
        );
    }

    /// 共有の agent でも接続は使い回さない（旧の要求ごとの agent と同じ = 要求ごとに新しい接続）。サーバが keep-alive を許しても
    #[test]
    fn shared_agents_do_not_reuse_connections() {
        for a in [agent(), fetch_agent(), loopback_no_redirect()] {
            let (base, h) = serve(vec![
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na",
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nb",
            ]);
            let x = text(a.get(&format!("{base}/1")).call(), |e| e.to_string()).unwrap();
            let y = text(a.get(&format!("{base}/2")).call(), |e| e.to_string()).unwrap();
            assert_eq!((x.as_str(), y.as_str()), ("a", "b"));
            assert_eq!(h.join().unwrap().1, 2, "2 要求が 2 本の接続に分かれる");
        }
    }

    /// `text` の文言: 送信の失敗は `on_err`（Status も渡る）
    #[test]
    fn text_maps_status_through_on_err() {
        let (base, h) = serve(vec!["HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"]);
        let e = text(agent().get(&format!("{base}/x")).call(), |e| match e {
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            e => e.to_string(),
        });
        assert_eq!(e, Err("HTTP 404".to_string()));
        h.join().unwrap();
    }

    /// 再試行: 429 は待って送り直し・`pace` は送信（再試行を含む）ごとに 1 回・429 以外の失敗は `what:` を前に付けて即返す
    #[test]
    fn retry_paces_every_send() {
        let (base, h) = serve(vec![
            "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            OK_CLOSE,
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let paced = AtomicUsize::new(0);
        let pace = || {
            paced.fetch_add(1, Ordering::SeqCst);
        };
        let body = call_with_retry_paced(agent().get(&format!("{base}/a")), "esearch", pace).unwrap();
        assert_eq!((body.as_str(), paced.load(Ordering::SeqCst)), ("ok", 2));
        let e = call_with_retry_paced(agent().get(&format!("{base}/b")), "efetch", pace).unwrap_err();
        assert_eq!(paced.load(Ordering::SeqCst), 3);
        assert!(matches!(&e, CoreError::Http(m) if m.starts_with("efetch: ")), "{e}");
        assert_eq!(h.join().unwrap().0.len(), 3);
    }

    // ---------- 取得先のアドレスの検査 ----------

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn internal_ip_table() {
        for bad in [
            // IPv4（pdffetch の URL の検査と同じ規則）
            "127.0.0.1", "127.255.255.254", "10.0.0.1", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.169.254",
            "100.64.0.1", "100.127.255.255", "0.0.0.0", "0.1.2.3", "255.255.255.255", "224.0.0.1", "240.0.0.1",
            "192.0.2.1", "198.51.100.1", "203.0.113.1",
            // IPv6
            "::1", "::", "fe80::1", "febf:ffff::1", "fec0::1", "fc00::1", "fd12:3456::1", "ff02::1", "ff05::2", "2001:db8::1",
            "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:169.254.169.254", "::127.0.0.1", "::10.1.2.3",
        ] {
            assert!(is_internal_ip(ip(bad)), "{bad} は内部");
        }
        for good in [
            "8.8.8.8", "1.1.1.1", "172.32.0.1", "100.128.0.1", "100.63.255.255", "11.0.0.1", "223.255.255.254", "198.18.0.1",
            "2606:4700:4700::1111", "2001:4860:4860::8888", "fe00::1", "fbff::1", "64:ff9b::808:808", "::ffff:8.8.8.8", "::8.8.8.8",
        ] {
            assert!(!is_internal_ip(ip(good)), "{good} は公開");
        }
    }

    fn sa(s: &str) -> SocketAddr {
        SocketAddr::new(ip(s), 443)
    }

    /// 引いた結果に内部アドレスが 1 つでもあれば拒む・公開だけなら引いた結果をそのまま返す
    #[test]
    fn public_only_resolver() {
        use ureq::Resolver;
        let fixed = |addrs: Vec<SocketAddr>| PublicOnly(move |_: &str| Ok(addrs.clone()));
        let blocked = |r: std::io::Result<Vec<SocketAddr>>| {
            let e = r.unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
            e.get_ref().unwrap().downcast_ref::<BlockedAddr>().unwrap().to_string()
        };
        // 127.0.0.1 を返す名前
        let m = blocked(fixed(vec![sa("127.0.0.1")]).resolve("rebind.example.org:443"));
        assert_eq!(m, "内部アドレスへ名前解決される取得先は辿りません（rebind.example.org → 127.0.0.1）");
        // 公開 + 内部の混在（順序によらず）
        assert!(blocked(fixed(vec![sa("93.184.216.34"), sa("10.0.0.5")]).resolve("mixed.example.org:443")).contains("10.0.0.5"));
        assert!(blocked(fixed(vec![sa("10.0.0.5"), sa("93.184.216.34")]).resolve("mixed.example.org:443")).contains("10.0.0.5"));
        // IPv6 の内部（AAAA だけ内部・mapped）
        assert!(blocked(fixed(vec![sa("93.184.216.34"), sa("::1")]).resolve("v6.example.org:443")).contains("::1"));
        assert!(blocked(fixed(vec![sa("fd00::5")]).resolve("ula.example.org:443")).contains("fd00::5"));
        assert!(blocked(fixed(vec![sa("::ffff:192.168.0.1")]).resolve("m.example.org:443")).contains("::ffff:192.168.0.1"));
        // 公開だけ
        let ok = vec![sa("93.184.216.34"), sa("2606:2800:220:1:248:1893:25c8:1946")];
        assert_eq!(fixed(ok.clone()).resolve("pub.example.org:443").unwrap(), ok);
        // 引く関数の失敗はそのまま
        let failing = PublicOnly(|_: &str| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "nx")));
        assert_eq!(failing.resolve("nx.example.org:443").unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    /// 差し替えた resolver の agent で実際に送ると、接続の前に止まり、pdffetch が出す診断の文が取り出せる
    /// （公開の名前が試験のサーバ = 127.0.0.1 を返す = DNS rebinding の模型。サーバには 1 本も届かない）
    #[test]
    fn blocked_send_never_connects_and_explains() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let a = no_redirect_builder()
            .resolver(PublicOnly(move |_: &str| Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])))
            .build();
        let e = a.get(&format!("http://pub.example.org:{port}/x.pdf")).call().unwrap_err();
        assert_eq!(
            blocked_reason(&e).as_deref(),
            Some("内部アドレスへ名前解決される取得先は辿りません（pub.example.org → 127.0.0.1）"),
            "{e}"
        );
        assert!(listener.accept().is_err(), "接続は来ていない");
        // 拒んだ物でない失敗は None（呼び手は今までの文言のまま）
        let other = ureq::Error::Status(404, ureq::Response::new(404, "Not Found", "").unwrap());
        assert_eq!(blocked_reason(&other), None);
    }

    /// 本物の外部 URL 用の agent は、試験のローカルサーバ（127.0.0.1 のリテラル）にも繋がない
    #[test]
    fn no_redirect_agent_refuses_loopback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let e = fetch_agent_no_redirect().get(&format!("{base}/x")).call().unwrap_err();
        assert!(blocked_reason(&e).is_some_and(|m| m.contains("127.0.0.1")), "{e}");
        assert!(listener.accept().is_err(), "接続は来ていない");
        // 書誌と固定ホストの agent は今までどおり（名前の検査を入れていない）
        let (base, h) = serve(vec![OK_CLOSE, OK_CLOSE]);
        assert_eq!(agent().get(&format!("{base}/a")).call().unwrap().into_string().unwrap(), "ok");
        assert_eq!(fetch_agent().get(&format!("{base}/b")).call().unwrap().into_string().unwrap(), "ok");
        h.join().unwrap();
    }
}
