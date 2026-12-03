//! 蔵書の同期を周期で回す（core `dbsync::cycle`）。自分の接続を別の糸で開く = HTTP の応答を止めない（DB の排他は IMMEDIATE と
//! busy_timeout・置き場のファイルは手元のロック）。同期が切の間は DB を 1 回読むだけで置き場に触らない。
//! 置き場が見えない間は黙って待つ（状態が変わったときだけログに 1 行）。取込の書き込みが済んだら早めに 1 回回す
//! （router に登録した POST の成功だけ = 未知のパスの 200 {} では回さない）

use axum::extract::{MatchedPath, Request};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use openref_core::dbsync::cycle::{spawn, Pace};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::time::Duration;

/// 何もなければこの間隔で回す
pub const PERIOD: Duration = Duration::from_secs(45);
/// 書き込みの後に起こされても、前の周期の始まりからこれだけ空ける
pub const MIN_GAP: Duration = Duration::from_secs(5);

static WAKE: OnceLock<Sender<()>> = OnceLock::new();

/// 周期の糸を立てる（失敗は握りつぶさずログへ。取込と Word の口は止めない）
pub fn start(db_path: PathBuf) {
    let on = |r: &openref_core::dbsync::cycle::CycleReport| {
        if let Some(l) = &r.log {
            eprintln!("openref-connectd: {l}");
        }
    };
    match spawn(db_path, Pace { period: PERIOD, min_gap: MIN_GAP }, on) {
        Ok(tx) => {
            let _ = WAKE.set(tx);
        }
        Err(e) => eprintln!("openref-connectd: 同期の糸を立てられません: {e}"),
    }
}

/// 早めに 1 回回す（糸が無ければ何もしない）
pub fn wake() {
    if let Some(t) = WAKE.get() {
        let _ = t.send(());
    }
}

/// 書き込みの口（router に登録した POST）が成功したら同期を起こす。未知のパス（fallback の 200 {}）では起こさない
pub async fn wake_after_write(req: Request, next: Next) -> Response {
    let write = req.method() == Method::POST && req.extensions().get::<MatchedPath>().is_some();
    #[allow(unused_mut)]
    let mut res = next.run(req).await;
    if write && res.status().is_success() {
        wake();
        #[cfg(test)]
        res.headers_mut().insert(TEST_WOKE, axum::http::HeaderValue::from_static("1"));
    }
    res
}

/// 試験だけが見る印（この要求で同期を起こした）
#[cfg(test)]
const TEST_WOKE: &str = "x-openref-test-woke";

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use axum::Router;
    use std::io::{Read, Write};

    async fn serve(app: Router) -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

    /// 1 往復の POST（status と、同期を起こしたか）
    async fn post_to(port: u16, path: &str) -> (u16, bool) {
        let path = path.to_string();
        tokio::task::spawn_blocking(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let req = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            s.write_all(req.as_bytes()).unwrap();
            let mut raw = String::new();
            let _ = s.read_to_string(&mut raw);
            let head = raw.split("\r\n\r\n").next().unwrap_or_default().to_ascii_lowercase();
            let code: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
            (code, head.contains(TEST_WOKE))
        })
        .await
        .unwrap()
    }

    /// 本物の router: 未知のパスの POST（fallback の 200 {}）では同期を起こさない
    #[tokio::test]
    async fn unknown_post_does_not_wake() {
        let st = std::sync::Arc::new(crate::St { db: std::sync::Mutex::new(openref_core::Db::open_in_memory().unwrap()) });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = crate::connector_router(st, port);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (code, woke) = post_to(port, "/no/such/route").await;
        assert_eq!(code, 200, "前提: 未知のパスは fallback の 200");
        assert!(!woke, "未知のパスの POST で同期を起こした");
    }

    /// 同じ層: 登録した POST の成功だけが起こす（未知のパス・失敗は起こさない）
    #[tokio::test]
    async fn only_registered_successful_posts_wake() {
        let app = Router::new()
            .route("/w", post(|| async { "ok" }))
            .route("/bad", post(|| async { (axum::http::StatusCode::BAD_REQUEST, "no") }))
            .fallback(|| async { "{}" })
            .layer(axum::middleware::from_fn(wake_after_write));
        let port = serve(app).await;
        assert_eq!(post_to(port, "/w").await, (200, true));
        assert_eq!(post_to(port, "/bad").await, (400, false));
        assert_eq!(post_to(port, "/elsewhere").await, (200, false));
    }
}
