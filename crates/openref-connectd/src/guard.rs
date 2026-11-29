//! 両ポート（:23119 の取込・:23120 の Word）の全ての口に掛ける要求の検査。
//!
//! - Host: `localhost:<bind したポート>` か `127.0.0.1:<bind したポート>` だけを通す（DNS rebinding で
//!   他サイトの名前のまま 127.0.0.1 へ来た要求を止める）。HTTP/2 は Host ヘッダの代わりに `:authority`
//!   （URI の authority）で来るので、両方を見る。どちらも無い要求・別名・別ポートは 403。
//! - Origin（取込の口だけ）: ヘッダが無い（curl・install.sh などブラウザ以外）か `chrome-extension://` で
//!   始まる（Capture 拡張）要求だけを通す。他サイトのページからの POST（応答は読めなくても登録と PDF の
//!   書込はできてしまう）を止める。
//!   Word の口は Origin を見ない: ダイアログのページは同一オリジンから来る・書く口（/word/v2/*）は独自ヘッダが
//!   要る（他サイトからは preflight で止まる）・/api/* は読むだけで CORS を返さない（他サイトは応答を読めない）。
//!
//! 403 の本文は原因の 1 行（取込の口 = `{"error": …}`・Word の口 = `ERR\t…`）。stderr にも 1 行残す。

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::Arc;

/// 検査の設定。port = 実際に bind したポート
#[derive(Clone, Copy)]
pub struct Guard {
    pub port: u16,
    /// 取込の口（Origin も見る・403 の本文は JSON）か Word の口か
    pub capture: bool,
}

impl Guard {
    pub fn capture(port: u16) -> Arc<Guard> {
        Arc::new(Guard { port, capture: true })
    }
    pub fn word(port: u16) -> Arc<Guard> {
        Arc::new(Guard { port, capture: false })
    }
}

/// 要求の頭（URI とヘッダ）を検査する。Err = 403 の理由（印字可能な ASCII の 1 行）
pub fn check(g: &Guard, uri: &Uri, headers: &HeaderMap) -> Result<(), String> {
    let allowed = |h: &str| {
        let Some((name, port)) = h.rsplit_once(':') else { return false };
        (name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1") && port == g.port.to_string()
    };
    let expect = format!("allowed: localhost:{p} or 127.0.0.1:{p}", p = g.port);
    let mut seen = false;
    if let Some(a) = uri.authority() {
        seen = true;
        if !allowed(a.as_str()) {
            return Err(format!("forbidden: host \"{}\" is not allowed ({expect})", shown(a.as_str())));
        }
    }
    for v in headers.get_all(header::HOST) {
        seen = true;
        let h = v.to_str().unwrap_or("");
        if !allowed(h) {
            return Err(format!("forbidden: host \"{}\" is not allowed ({expect})", shown(h)));
        }
    }
    if !seen {
        return Err(format!("forbidden: Host header is missing ({expect})"));
    }
    if g.capture {
        for v in headers.get_all(header::ORIGIN) {
            let o = v.to_str().unwrap_or("");
            if !o.starts_with("chrome-extension://") {
                return Err(format!(
                    "forbidden: Origin \"{}\" is not allowed (only the OpenRef Capture extension and non-browser clients)",
                    shown(o)
                ));
            }
        }
    }
    Ok(())
}

/// 理由に載せる相手の値: 印字可能な ASCII（`\` `~` `"` を除く）以外は `?`・長ければ切る
/// （Word の口の本文は VBA が MacJapanese で読むので、ASCII の外と化ける字を出さない）
fn shown(s: &str) -> String {
    let mut out: String = s
        .chars()
        .take(100)
        .map(|c| if (c.is_ascii_graphic() || c == ' ') && !matches!(c, '\\' | '~' | '"') { c } else { '?' })
        .collect();
    if s.chars().count() > 100 {
        out.push_str("...");
    }
    out
}

/// router 全体に `axum::middleware::from_fn_with_state(Guard::…, guard::layer)` で掛ける
pub async fn layer(State(g): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    match check(&g, req.uri(), req.headers()) {
        Ok(()) => next.run(req).await,
        Err(why) => {
            eprintln!("openref-connectd: 403 {} {} (port {}): {why}", req.method(), req.uri().path(), g.port);
            if g.capture {
                (StatusCode::FORBIDDEN, Json(json!({ "error": why }))).into_response()
            } else {
                (StatusCode::FORBIDDEN, [("content-type", "text/plain; charset=us-ascii")], format!("ERR\t{why}"))
                    .into_response()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn hm(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(k.clone(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn rel() -> Uri {
        "/capture/status".parse().unwrap()
    }

    #[test]
    fn host_must_be_loopback_name_and_bound_port() {
        let g = Guard { port: 23119, capture: true };
        for ok in ["127.0.0.1:23119", "localhost:23119", "LocalHost:23119"] {
            assert_eq!(check(&g, &rel(), &hm(&[(header::HOST, ok)])), Ok(()), "{ok}");
        }
        for bad in [
            "evil.example:23119",
            "localhost",
            "127.0.0.1",
            "localhost:23120",
            "127.0.0.1:80",
            "localhost.:23119",
            "[::1]:23119",
            "127.0.0.2:23119",
            "sub.localhost:23119",
            "",
        ] {
            let e = check(&g, &rel(), &hm(&[(header::HOST, bad)])).unwrap_err();
            assert!(e.contains("is not allowed") && e.contains("localhost:23119"), "{bad}: {e}");
        }
        // Host が無い
        let e = check(&g, &rel(), &HeaderMap::new()).unwrap_err();
        assert!(e.contains("Host header is missing"), "{e}");
        // 別のポートで bind したなら、そのポートだけ
        let g2 = Guard { port: 23191, capture: true };
        assert!(check(&g2, &rel(), &hm(&[(header::HOST, "127.0.0.1:23191")])).is_ok());
        assert!(check(&g2, &rel(), &hm(&[(header::HOST, "127.0.0.1:23119")])).is_err());
    }

    /// HTTP/2（curl の https・WKWebView）は Host ヘッダが無く、URI の authority で来る
    #[test]
    fn http2_authority_is_checked() {
        let g = Guard { port: 23120, capture: false };
        let ok: Uri = "https://localhost:23120/word/v2/render".parse().unwrap();
        assert_eq!(check(&g, &ok, &HeaderMap::new()), Ok(()));
        let bad: Uri = "https://evil.example:23120/api/status".parse().unwrap();
        assert!(check(&g, &bad, &HeaderMap::new()).unwrap_err().contains("evil.example:23120"));
        // authority と Host が食い違えば、どちらかが外れた時点で 403
        assert!(check(&g, &ok, &hm(&[(header::HOST, "evil.example:23120")])).is_err());
        // HTTP/1.1 の absolute-form（GET http://evil/ HTTP/1.1）も authority で止まる
        let abs: Uri = "http://evil.example:23120/api/status".parse().unwrap();
        assert!(check(&g, &abs, &hm(&[(header::HOST, "localhost:23120")])).is_err());
    }

    #[test]
    fn origin_only_on_capture_port() {
        let host = (header::HOST, "127.0.0.1:23119");
        let g = Guard { port: 23119, capture: true };
        assert!(check(&g, &rel(), &hm(&[host.clone()])).is_ok());
        assert!(check(&g, &rel(), &hm(&[host.clone(), (header::ORIGIN, "chrome-extension://abcdefghijklmnop")])).is_ok());
        for bad in ["https://evil.example", "null", "http://127.0.0.1:23119", "moz-extension://x", "chrome-extension:/x"] {
            let e = check(&g, &rel(), &hm(&[host.clone(), (header::ORIGIN, bad)])).unwrap_err();
            assert!(e.contains("Origin") && e.contains("not allowed"), "{bad}: {e}");
        }
        // Word の口は Origin を見ない（同一オリジンのダイアログのページ）
        let w = Guard { port: 23120, capture: false };
        let wh = (header::HOST, "localhost:23120");
        assert!(check(&w, &rel(), &hm(&[wh.clone(), (header::ORIGIN, "https://localhost:23120")])).is_ok());
    }

    #[test]
    fn shown_value_is_ascii_and_short() {
        assert_eq!(shown("a\\b~c\"d\u{3042}\te"), "a?b?c?d??e");
        let long = "x".repeat(150);
        assert_eq!(shown(&long), format!("{}...", "x".repeat(100)));
    }
}
