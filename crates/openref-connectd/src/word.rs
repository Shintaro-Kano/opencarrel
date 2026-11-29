//! Word 連携（OpenRef for Word = Startup テンプレート OpenRef.dotm + OpenRef Dialog.app）の HTTPS 配信。
//! 自己署名 cert（rcgen 生成・初回のみ user が Keychain 信頼）で https://localhost:23120 に
//! ダイアログのページ（引用の検索・設定・通知）と蔵書 API を配信する。VBA の API（/word/v2/*）は word_v2.rs。
//! アセットはビルド時にバイナリへ埋め込む（word/ ディレクトリが SSOT）。ページの fetch は同一オリジン（/api/*）。
//! 全ての口は Host が `localhost:<ポート>` / `127.0.0.1:<ポート>` の要求だけを通す（guard.rs）。

use crate::St;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use openref_core::{citestyle, model, search};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

macro_rules! word_asset {
    ($p:expr) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../word/", $p)).as_slice()
    };
}

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

/// word_port = 待受ポート（Startup テンプレート版のダイアログの URL・アプレットの起点に使う）。
/// app_dir = DB の置き場（ダイアログの器 `word/OpenRef Dialog.app` の既定の場所）
pub fn router(st: Arc<St>, word_port: u16, app_dir: &std::path::Path) -> Router {
    Router::new()
        // ダイアログ（引用の検索・設定・通知。OpenRef Dialog.app の WKWebView が開く）
        .route("/word/cite-dialog.html", get(|| async { asset(word_asset!("cite-dialog.html"), HTML) }))
        .route("/word/cite-dialog.js", get(|| async { asset(word_asset!("cite-dialog.js"), JS) }))
        .route("/word/settings-dialog.html", get(|| async { asset(word_asset!("settings-dialog.html"), HTML) }))
        .route("/word/settings-dialog.js", get(|| async { asset(word_asset!("settings-dialog.js"), JS) }))
        .route("/word/notice.html", get(|| async { asset(word_asset!("notice.html"), HTML) }))
        .route("/word/notice.js", get(|| async { asset(word_asset!("notice.js"), JS) }))
        .route("/word/dialog-common.js", get(|| async { asset(word_asset!("dialog-common.js"), JS) }))
        .route("/word/dialog.css", get(|| async { asset(word_asset!("dialog.css"), CSS) }))
        // 通知ダイアログのロゴ（PNG。Cache-Control ヘッダは付けない）
        .route("/word/assets/icon-80.png", get(|| async { ([("content-type", "image/png")], word_asset!("assets/icon-80.png")) }))
        .route("/api/status", get(api_status))
        .route("/api/styles", get(api_styles))
        .route("/api/search", get(api_search))
        .route("/api/items", post(api_items))
        .with_state(st.clone())
        // Startup テンプレート版（OpenRef.dotm・VBA）の API
        .merge(crate::word_v2::router(st, word_port, app_dir))
        // 全ての口に Host の検査（word_port = 実際に bind したポート）
        .layer(axum::middleware::from_fn_with_state(crate::guard::Guard::word(word_port), crate::guard::layer))
}

/// ページ・JS・CSS は no-store（connectd を更新したら次に開くダイアログから新しいものが動く）
fn asset(bytes: &'static [u8], ctype: &'static str) -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            ("content-type", ctype),
            ("cache-control", "no-store, must-revalidate"),
        ],
        bytes,
    )
}

/// DB が読めないときの応答 = 500 + `{error}`（ダイアログの「検索できません: HTTP 500」に出る。/api/status だけは別扱い）。
/// 「該当なし」「蔵書に見つかりません」「0 件」に化けさせない
fn db_error(what: &str, e: impl std::fmt::Display) -> Response {
    let msg = format!("{what}: {e}");
    eprintln!("openref-connectd: {msg}");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": msg }))).into_response()
}

/// 診断（VBA の ORCmd の Show Diagnostics）: デーモンの版・蔵書件数（ゴミ箱外）・DB の migration 版。
/// DB ロックは件数と user_version を読む間だけ。
/// VBA の GetRaw は curl -f で、500 だと本文（原因）が捨てられて「接続できません」と誤診される → ここだけは DB が
/// 読めなくても 200 を返し、読めなかった値を null・`"ok": false`・`"error"` で示す（診断はこの JSON をそのまま表示する）。
/// 健全時の応答は従来とバイト一致
async fn api_status(State(st): State<Arc<St>>) -> Response {
    let (items, db_version) = {
        let db = st.db();
        (
            crate::live_item_count(&db).map_err(|e| e.to_string()),
            db.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string()),
        )
    };
    let mut body = json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "items": items.as_ref().ok(),
        "db_version": db_version.as_ref().ok(),
    });
    let errs: Vec<String> = [("cannot read item count", items.err()), ("cannot read db version", db_version.err())]
        .into_iter()
        .filter_map(|(what, e)| e.map(|e| format!("{what}: {e}")))
        .collect();
    if !errs.is_empty() {
        // 診断は VBA が MacJapanese で読んで表示する = 印字可能な ASCII だけにする
        // （非 ASCII・制御文字・JSON で \ が付く " と、MacJapanese で化ける \ ~ は ? に）
        let msg: String = errs
            .join(" / ")
            .chars()
            .map(|c| if (c.is_ascii_graphic() || c == ' ') && !matches!(c, '\\' | '~' | '"') { c } else { '?' })
            .collect();
        eprintln!("openref-connectd: /api/status: {msg}");
        body["ok"] = json!(false);
        body["error"] = json!(msg);
    }
    Json(body).into_response()
}

/// Word のスタイル一覧 = 同梱 4 種 + app で導入したもの。current / doi_always = app の既定（新規文書の初期値）
async fn api_styles(State(st): State<Arc<St>>) -> impl IntoResponse {
    let db = st.db();
    let dir = citestyle::styles_dir(&db);
    let p = match citestyle::prefs(&db) {
        Ok(p) => p,
        // 既定スタイルに畳まない（ダイアログが app の既定と違うものを「既定」と表示する）
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
    };
    (StatusCode::OK, Json(json!({
        "styles": citestyle::installed(&dir),
        "current": p["style"],
        "doi_always": p["doi_always"],
    })))
}

async fn api_search(
    State(st): State<Arc<St>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").cloned().unwrap_or_default();
    let db = st.db();
    let listed = search::list_items(
        &db,
        &search::ListFilter {
            search: if query.trim().is_empty() { None } else { Some(query) },
            limit: 20,
            // 引用候補は書誌（title / 著者 / 誌名 / abstract）だけで引く。本文 hit（その著者を引用しているだけの論文）は
            // 抜粋を出せない Word 側では誤引用のもとになるので外す
            metadata_only: true,
            ..Default::default()
        },
    );
    let rows = match listed {
        Ok(r) => r,
        Err(e) => return db_error("検索できません", e),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|li| {
            let c = &li.item.csl;
            json!({
                "key": li.item.key,
                "title": model::s(c, "title"),
                "first_author": model::first_author_family(c),
                "year": model::year(c),
                "journal": model::s(c, "container-title-short").or_else(|| model::s(c, "container-title")),
                "csl": c,
            })
        })
        .collect();
    Json(json!({ "items": items })).into_response()
}

async fn api_items(State(st): State<Arc<St>>, body: axum::body::Bytes) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let keys: Vec<String> = payload
        .get("keys")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let db = st.db();
    let mut out = serde_json::Map::new();
    for k in keys.iter().take(500) {
        // 蔵書に無い key（Ok(None)）は応答に載せない = ダイアログが「蔵書に見つかりません」と出す。DB のエラーは 500
        match search::get_by_key(&db, k) {
            Ok(Some(item)) => {
                out.insert(k.clone(), item.csl);
            }
            Ok(None) => {}
            Err(e) => return db_error("蔵書を読めません", e),
        }
    }
    Json(Value::Object(out)).into_response()
}

// ---------- TLS（自己署名 localhost cert） ----------

pub struct TlsPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// cert/key を生成 or 再利用。置き場所は DB と同じ Application Support 配下。
/// 鍵は所有者だけが読める（0600）: 新しく作るときは開く時点で 0600、既にある鍵の権限が緩ければここで 0600 に直す
/// （証明書は作り直さない = 利用者がキーチェーンに入れた信頼をそのまま使う）。
/// 既にある鍵を締められない（他人の持ち物など）ときは、原因つきの警告を stderr に 1 行出して起動を続ける（読めれば Word の口は動く）
pub fn ensure_cert(app_dir: &std::path::Path) -> Result<TlsPaths, String> {
    let (paths, warning) = ensure_cert_with(app_dir, |p, perm| std::fs::set_permissions(p, perm))?;
    if let Some(w) = warning {
        eprintln!("openref-connectd: 警告: {w}（Word 配信はこのまま起動します）");
    }
    Ok(paths)
}

/// `ensure_cert` の本体。set_perm = 権限を変える関数（試験は失敗する物に差し替える）。
/// 戻り値の 2 つ目 = 既にある鍵を締められなかった理由（起動は止めない）
fn ensure_cert_with(
    app_dir: &std::path::Path,
    set_perm: impl Fn(&std::path::Path, std::fs::Permissions) -> std::io::Result<()>,
) -> Result<(TlsPaths, Option<String>), String> {
    let dir = app_dir.join("certs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let cert_path = dir.join("openref-localhost.pem");
    let key_path = dir.join("openref-localhost.key.pem");
    if cert_path.exists() && key_path.exists() {
        let warning = tighten_key(&key_path, set_perm).err();
        return Ok((TlsPaths { cert: cert_path, key: key_path }, warning));
    }
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
        .map_err(|e| e.to_string())?;
    std::fs::write(&cert_path, ck.cert.pem()).map_err(|e| e.to_string())?;
    write_private(&key_path, ck.key_pair.serialize_pem().as_bytes())?;
    eprintln!(
        "openref-connectd: 自己署名 cert を生成しました → {}\n  Word で使うには一度だけ信頼登録:\n  security add-trusted-cert -r trustRoot -k \"$HOME/Library/Keychains/login.keychain-db\" \"{}\"",
        cert_path.display(),
        cert_path.display()
    );
    Ok((TlsPaths { cert: cert_path, key: key_path }, None))
}

/// 鍵を 0600 で新しく書く（残っている旧い鍵は消してから作る = 旧いファイルの緩い権限を引き継がない）
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let what = |e: std::io::Error| format!("鍵を書けません {}: {e}", path.display());
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(what(e)),
    }
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map_err(what)?;
    f.write_all(bytes).map_err(what)
}

/// 既にある鍵の権限が所有者以外に開いていれば 0600 に直す
fn tighten_key(
    path: &std::path::Path,
    set_perm: impl Fn(&std::path::Path, std::fs::Permissions) -> std::io::Result<()>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).map_err(|e| format!("鍵の権限を確かめられません {}: {e}", path.display()))?.permissions().mode();
    if mode & 0o077 != 0 {
        set_perm(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("鍵の権限を 0600 に直せません {}: {e}", path.display()))?;
        eprintln!("openref-connectd: 鍵の権限を {:o} → 600 に直しました: {}", mode & 0o777, path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openref_core::{ingest, resolver, Db};
    use std::io::{Read, Write};
    use std::sync::Mutex;

    fn test_st() -> Arc<St> {
        Arc::new(St {
            db: Mutex::new(Db::open_in_memory().unwrap()),
        })
    }

    async fn serve(st: Arc<St>) -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = router(st, port, std::path::Path::new("/nonexistent"));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

    /// 素の HTTP/1.1 を 1 往復（TLS なしの router に直接）。本文は解かず生のまま返す（JSON の部分一致だけ見る）。
    /// 要求は 1 回の write で送る
    async fn call(port: u16, method: &'static str, path: String, body: String) -> (u16, String) {
        tokio::task::spawn_blocking(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s.write_all(req.as_bytes()).unwrap();
            let mut raw = Vec::new();
            let _ = s.read_to_end(&mut raw);
            let raw = String::from_utf8_lossy(&raw).to_string();
            let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
            (head.split(' ').nth(1).unwrap().parse().unwrap(), rest.to_string())
        })
        .await
        .unwrap()
    }

    /// /api/status の応答のキー集合（整列済み）。値は各テストが見る
    fn status_keys(b: &str) -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(b).unwrap();
        let mut ks: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        ks.sort();
        ks
    }

    fn add_one(st: &St) -> String {
        let csl = json!({
            "type": "article-journal",
            "title": "Pancreatic cancer: changing epidemiology",
            "author": [{"family": "Stoffel", "given": "Elena M"}],
            "container-title": "Gastroenterology",
            "issued": {"date-parts": [[2023, 2]]},
        });
        let mut db = st.db();
        ingest::add_item(&mut db, &resolver::Resolved { csl, retracted: None, source: "test", warnings: vec![] }).unwrap().key
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn api_ok_on_healthy_db() {
        let st = test_st();
        let key = add_one(&st);
        let port = serve(st).await;
        let (c, b) = call(port, "GET", "/api/status".into(), String::new()).await;
        assert_eq!(c, 200, "{b}");
        assert!(b.contains("\"items\":1") && b.contains("\"db_version\":") && !b.contains("\"db_version\":null") && b.contains("\"ok\":true") && !b.contains("error"), "{b}");
        assert_eq!(status_keys(&b), ["db_version", "items", "ok", "version"], "{b}");
        let (c, b) = call(port, "GET", "/api/search?q=pancreatic".into(), String::new()).await;
        assert_eq!(c, 200, "{b}");
        assert!(b.contains(&key), "{b}");
        // 該当なしは 200 の空配列（DB エラーとは別）
        let (c, b) = call(port, "GET", "/api/search?q=zzzznothing".into(), String::new()).await;
        assert_eq!(c, 200, "{b}");
        assert!(b.contains("\"items\":[]"), "{b}");
        // 蔵書に無い key は 200 で応答に載らない（ダイアログが「蔵書に見つかりません」と出す枝）
        let body = json!({"keys": [key, "no-such-key"]}).to_string();
        let (c, b) = call(port, "POST", "/api/items".into(), body).await;
        assert_eq!(c, 200, "{b}");
        assert!(b.contains(&key) && !b.contains("no-such-key"), "{b}");
        let (c, b) = call(port, "GET", "/api/styles".into(), String::new()).await;
        assert_eq!(c, 200, "{b}");
    }

    /// DB が読めないとき（テーブルが無い）は 200 の「該当なし」「0 件」でなく 500 + {error}
    #[tokio::test(flavor = "multi_thread")]
    async fn api_returns_500_when_db_is_broken() {
        let st = test_st();
        let key = add_one(&st);
        st.db().conn.execute_batch("DROP TABLE items_fts; DROP TABLE items;").unwrap();
        let port = serve(st).await;
        for (m, path, body) in [
            ("GET", "/api/search?q=pancreatic", String::new()),
            ("GET", "/api/search?q=", String::new()),
            ("POST", "/api/items", json!({"keys": [key]}).to_string()),
        ] {
            let (c, b) = call(port, m, path.into(), body).await;
            assert_eq!(c, 500, "{path}: {b}");
            assert!(b.contains("\"error\""), "{path}: {b}");
            assert!(!b.contains("\"items\":[]"), "{path}: {b}");
        }
        // /api/status だけは 200 のまま（VBA の curl -f が本文を捨てるため）。読めない値は null・ok:false・error で示す
        let (c, b) = call(port, "GET", "/api/status".into(), String::new()).await;
        assert_eq!(c, 200, "{b}");
        assert!(b.contains("\"ok\":false") && b.contains("\"error\":\"cannot read item count: ") && b.contains("\"items\":null"), "{b}");
        assert!(b.contains("\"version\"") && b.contains("\"db_version\":"), "{b}");
        assert_eq!(status_keys(&b), ["db_version", "error", "items", "ok", "version"], "{b}");
    }

    /// 生の要求を 1 往復（Host を含むヘッダ行を自分で書く）。403 は本文を読まずに閉じうる = RST は読めた分で解釈
    async fn raw(port: u16, head: String, body: String) -> (u16, String) {
        tokio::task::spawn_blocking(move || {
            use std::io::ErrorKind;
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let req = format!("{head}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            if let Err(e) = s.write_all(req.as_bytes()) {
                assert!(matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe), "write: {e}");
            }
            let mut out = Vec::new();
            if let Err(e) = s.read_to_end(&mut out) {
                assert_eq!(e.kind(), ErrorKind::ConnectionReset, "read: {e}");
            }
            let out = String::from_utf8_lossy(&out).to_string();
            let (h, b) = out.split_once("\r\n\r\n").unwrap_or_else(|| panic!("応答の頭が無い: {out:?}"));
            (h.split(' ').nth(1).unwrap().parse().unwrap(), b.to_string())
        })
        .await
        .unwrap()
    }

    /// Word の口: dotm の curl と Dialog.app が使う Host（localhost:<port>）は今までどおり・Origin は見ない。
    /// 別の名前・別ポート・Host なしは 403 + `ERR\t<原因>`（ASCII の 1 行）
    #[tokio::test(flavor = "multi_thread")]
    async fn host_guard_on_word_port() {
        let st = test_st();
        add_one(&st);
        let port = serve(st).await;
        let lh = format!("Host: localhost:{port}\r\n");
        // 今までどおり通る: 診断・検索・静的ページ・VBA の API（X-OpenRef: word）・同一オリジンのダイアログの fetch
        for (m, path, extra, body) in [
            ("GET", "/api/status", "", ""),
            ("GET", "/api/search?q=pancreatic", "Origin: https://localhost:PORT\r\n", ""),
            ("POST", "/api/items", "Origin: https://localhost:PORT\r\nContent-Type: application/json\r\n", "{\"keys\":[]}"),
            ("GET", "/word/cite-dialog.html", "", ""),
            ("GET", "/word/dialog-common.js", "", ""),
            ("POST", "/word/v2/prefs", "X-OpenRef: word\r\nContent-Type: application/x-www-form-urlencoded\r\n", ""),
        ] {
            let extra = extra.replace("PORT", &port.to_string());
            let (c, b) = raw(port, format!("{m} {path} HTTP/1.1\r\n{lh}{extra}"), body.to_string()).await;
            assert_eq!(c, 200, "{m} {path}: {b}");
        }
        let (c, _) = raw(port, format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"), String::new()).await;
        assert_eq!(c, 200, "127.0.0.1:<port> も通る");
        // X-OpenRef の検査は今までどおり（Host の検査の後ろ）
        let (c, b) = raw(port, format!("POST /word/v2/prefs HTTP/1.1\r\n{lh}"), String::new()).await;
        assert_eq!((c, b.as_str()), (403, "ERR\tX-OpenRef: word header required"));
        // 止まる物
        for (ctx, h) in [
            ("rebinding", format!("Host: attacker.example:{port}\r\n")),
            ("別ポート", "Host: localhost:23120\r\n".to_string()),
            ("ポートなし", "Host: localhost\r\n".to_string()),
            ("Host なし", String::new()),
        ] {
            for path in ["/api/status", "/word/cite-dialog.html", "/word/v2/prefs"] {
                let (c, b) = raw(port, format!("GET {path} HTTP/1.1\r\n{h}X-OpenRef: word\r\n"), String::new()).await;
                assert_eq!(c, 403, "{ctx} {path}: {b}");
                assert!(b.starts_with("ERR\tforbidden: ") && !b.contains('\n') && b.is_ascii(), "{ctx} {path}: {b:?}");
                assert!(b.contains(&format!("localhost:{port}")), "{ctx} {path}: 通る形を示す: {b}");
            }
        }
    }

    fn mode(p: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// 新しく作る鍵は 0600（umask が緩くても）・証明書は今までどおり読める権限
    #[test]
    fn new_key_is_owner_only() {
        let dir = std::env::temp_dir().join(format!("openref-cert-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = ensure_cert(&dir).unwrap();
        assert_eq!(mode(&t.key), 0o600);
        assert!(std::fs::read_to_string(&t.key).unwrap().contains("PRIVATE KEY"));
        assert!(std::fs::read_to_string(&t.cert).unwrap().contains("BEGIN CERTIFICATE"));
        // 鍵だけ消えていたら作り直す（緩い旧い鍵が残っていても 0600 の新しいファイルになる）
        std::fs::remove_file(&t.cert).unwrap();
        std::fs::write(&t.key, "old").unwrap();
        std::fs::set_permissions(&t.key, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let t = ensure_cert(&dir).unwrap();
        assert_eq!(mode(&t.key), 0o600);
        assert!(std::fs::read_to_string(&t.key).unwrap().contains("PRIVATE KEY"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 既にある鍵の権限が緩ければ起動時に 0600 へ直す。証明書と鍵の中身は変えない（信頼の登録をやり直させない）
    #[test]
    fn existing_loose_key_is_tightened_without_regenerating() {
        let dir = std::env::temp_dir().join(format!("openref-cert-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = ensure_cert(&dir).unwrap();
        let (cert0, key0) = (std::fs::read(&t.cert).unwrap(), std::fs::read(&t.key).unwrap());
        for loose in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(&t.key, std::os::unix::fs::PermissionsExt::from_mode(loose)).unwrap();
            let t2 = ensure_cert(&dir).unwrap();
            assert_eq!(mode(&t2.key), 0o600, "{loose:o}");
            assert_eq!(std::fs::read(&t2.cert).unwrap(), cert0, "証明書は作り直さない");
            assert_eq!(std::fs::read(&t2.key).unwrap(), key0, "鍵の中身も変えない");
        }
        // 既に厳しい権限（0400）は緩めない
        std::fs::set_permissions(&t.key, std::os::unix::fs::PermissionsExt::from_mode(0o400)).unwrap();
        ensure_cert(&dir).unwrap();
        assert_eq!(mode(&t.key), 0o400);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 既にある鍵を締められない（他人の持ち物の 0644 など = 試験では権限の変更を失敗させて真似る）ときも Ok を返し、
    /// 原因つきの警告を返す（ensure_cert が stderr に出す）= Word の口ごと止めない。鍵と証明書には触らない
    #[test]
    fn untightenable_key_warns_and_keeps_going() {
        let dir = std::env::temp_dir().join(format!("openref-cert-deny-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let t = ensure_cert(&dir).unwrap();
        std::fs::set_permissions(&t.key, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let (cert0, key0) = (std::fs::read(&t.cert).unwrap(), std::fs::read(&t.key).unwrap());
        let deny = |_: &std::path::Path, _: std::fs::Permissions| -> std::io::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Operation not permitted"))
        };
        let (t2, warning) = ensure_cert_with(&dir, deny).expect("締められなくても Ok");
        let w = warning.expect("警告が返る");
        assert!(w.contains("鍵の権限を 0600 に直せません") && w.contains("Operation not permitted") && w.contains("openref-localhost.key.pem"), "{w}");
        assert_eq!((t2.cert, t2.key.clone()), (t.cert.clone(), t.key.clone()));
        assert_eq!(mode(&t.key), 0o644);
        assert_eq!((std::fs::read(&t.cert).unwrap(), std::fs::read(&t.key).unwrap()), (cert0, key0));
        // 締める必要が無い（0600）なら権限の変更を呼ばず、警告も無い
        std::fs::set_permissions(&t.key, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        assert!(ensure_cert_with(&dir, deny).unwrap().1.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// settings が読めない DB では /api/styles は既定に畳まず 500（prefs の Err）
    #[tokio::test(flavor = "multi_thread")]
    async fn api_styles_returns_500_when_settings_is_broken() {
        let st = test_st();
        st.db().conn.execute_batch("DROP TABLE settings;").unwrap();
        let port = serve(st).await;
        let (c, b) = call(port, "GET", "/api/styles".into(), String::new()).await;
        assert_eq!(c, 500, "{b}");
        assert!(b.contains("\"error\""), "{b}");
    }
}
