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
/// DB ロックは件数と user_version を読む間だけ（ロックはどの口も spawn_blocking の中で取る = 待つ要求が tokio の worker を塞がない）。
/// VBA の GetRaw は curl -f で、500 だと本文（原因）が捨てられて「接続できません」と誤診される → ここだけは DB が
/// 読めなくても 200 を返し、読めなかった値を null・`"ok": false`・`"error"` で示す（診断はこの JSON をそのまま表示する）。
/// 健全時の応答は従来とバイト一致
async fn api_status(State(st): State<Arc<St>>) -> Response {
    let (items, db_version) = tokio::task::spawn_blocking(move || {
        let db = st.db();
        (
            crate::live_item_count(&db).map_err(|e| e.to_string()),
            db.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string()),
        )
    })
    .await
    .unwrap_or_else(|e| (Err(e.to_string()), Err(e.to_string())));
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
    let res = tokio::task::spawn_blocking(move || {
        // DB を読み終えたらロックを離してから、スタイルのファイルを読む
        let (dir, p) = {
            let db = st.db();
            (citestyle::styles_dir(&db), citestyle::prefs(&db))
        };
        let p = match p {
            Ok(p) => p,
            // 既定スタイルに畳まない（ダイアログが app の既定と違うものを「既定」と表示する）
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))),
        };
        (StatusCode::OK, Json(json!({
            "styles": citestyle::installed(&dir),
            "current": p["style"],
            "doi_always": p["doi_always"],
        })))
    })
    .await;
    res.unwrap_or_else(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))))
}

async fn api_search(
    State(st): State<Arc<St>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let query = q.get("q").cloned().unwrap_or_default();
    // 引用候補は書誌（title / 著者 / 誌名 / abstract）だけで引く（本文 hit = その著者を引用しているだけの論文は、抜粋を出せない
    // Word 側では誤引用のもとになる）。年・DOI・PMID の仕分けは Note の文献の引用と同じ（search::cite_search）
    let listed = tokio::task::spawn_blocking(move || search::cite_search(&st.db(), &query, 20)).await;
    let rows = match listed {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return db_error("検索できません", e),
        Err(e) => return db_error("検索できません", e),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|it| {
            let c = &it.csl;
            json!({
                "key": it.key,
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
    let res = tokio::task::spawn_blocking(move || -> openref_core::Result<serde_json::Map<String, Value>> {
        let keys = &keys[..keys.len().min(500)];
        let db = st.db();
        // 蔵書に無い key は応答に載せない = ダイアログが「蔵書に見つかりません」と出す。DB のエラーは 500
        let mut found = search::get_by_keys(&db, keys)?;
        let mut out = serde_json::Map::new();
        for k in keys {
            if let Some(item) = found.remove(k) {
                out.insert(k.clone(), item.csl);
            }
        }
        Ok(out)
    })
    .await;
    match res {
        Ok(Ok(out)) => Json(Value::Object(out)).into_response(),
        Ok(Err(e)) => db_error("蔵書を読めません", e),
        Err(e) => db_error("蔵書を読めません", e),
    }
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

    /// /api/search の応答の形（items の各行の鍵）は変えない。年・DOI・PMID でも引ける・ゴミ箱は出ない
    #[tokio::test(flavor = "multi_thread")]
    async fn api_search_shape_and_year_doi_pmid() {
        let st = test_st();
        let key = add_one(&st);
        let csl = json!({
            "type": "article-journal",
            "title": "Pancreatic cancer genetics",
            "author": [{"family": "Stoffel", "given": "B"}],
            "container-title": "Gut",
            "container-title-short": "Gut",
            "issued": {"date-parts": [[2018]]},
            "DOI": "10.1000/word.test",
            "PMID": "12345678",
        });
        let key2 = {
            let mut db = st.db();
            ingest::add_item(&mut db, &resolver::Resolved { csl, retracted: None, source: "test", warnings: vec![] }).unwrap().key
        };
        let port = serve(st.clone()).await;
        let get = |q: &str| {
            let path = format!("/api/search?q={q}");
            async move {
                let (c, b) = call(port, "GET", path, String::new()).await;
                assert_eq!(c, 200, "{b}");
                let v: serde_json::Value = serde_json::from_str(&b).unwrap();
                v["items"].as_array().unwrap().to_vec()
            }
        };
        let items = get("Stoffel%202018").await;
        assert_eq!(items.len(), 1);
        let mut ks: Vec<&str> = items[0].as_object().unwrap().keys().map(String::as_str).collect();
        ks.sort();
        assert_eq!(ks, ["csl", "first_author", "journal", "key", "title", "year"]);
        assert_eq!(
            (items[0]["key"].as_str(), items[0]["title"].as_str(), items[0]["first_author"].as_str(), items[0]["year"].as_i64(), items[0]["journal"].as_str()),
            (Some(key2.as_str()), Some("Pancreatic cancer genetics"), Some("Stoffel"), Some(2018), Some("Gut"))
        );
        assert_eq!(items[0]["csl"]["DOI"], "10.1000/word.test");
        let only = |v: Vec<serde_json::Value>| v.iter().map(|it| it["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(only(get("Stoffel%202023").await), [key.as_str()]);
        assert_eq!(only(get("doi:%2010.1000/word.test").await), [key2.as_str()]);
        assert_eq!(only(get("12345678").await), [key2.as_str()]);
        assert!(get("10.9999/none").await.is_empty());
        assert_eq!(get("").await.len(), 2, "空 = 新しい順");
        openref_core::edit::trash(&st.db(), &key2).unwrap();
        assert!(get("12345678").await.is_empty(), "ゴミ箱は出ない");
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

    /// /api/items は先頭の 500 件だけを返す（501 件目は蔵書にあっても載らない）
    #[tokio::test(flavor = "multi_thread")]
    async fn api_items_returns_first_500_keys() {
        let st = test_st();
        let keys: Vec<String> = (0..501).map(|i| format!("K{i:07}")).collect();
        {
            let db = st.db();
            for k in &keys {
                db.conn.execute("INSERT INTO items (key, csl) VALUES (?1, '{\"title\":\"t\"}')", [k]).unwrap();
            }
        }
        let port = serve(st).await;
        let (c, b) = call(port, "POST", "/api/items".into(), json!({"keys": keys}).to_string()).await;
        assert_eq!(c, 200, "{b}");
        let v: Value = serde_json::from_str(&b).unwrap();
        let m = v.as_object().unwrap();
        assert_eq!(m.len(), 500);
        assert!(m.contains_key(&keys[499]) && !m.contains_key(&keys[500]), "501 件目は載らない");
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

    /// Word の口のうち DB を読む 6 つ: ロックを待つ要求が worker を全部塞いでも、DB を使わない /word/dialog.css は 2 秒以内に 200。
    /// /word/v2/dialog は器の無い場所（/nonexistent）を指す = 離した後は起動せずに 200 + ERR。
    /// `OPENREF_DIALOG_APP` で器を差し替えている環境では本物を起動しうるので、その口だけ回さない
    #[test]
    fn word_endpoints_waiting_for_db_do_not_block_workers() {
        use crate::capture_contract::{assert_no_worker_blocked, probe_while_db_locked, Ask};
        let st = test_st();
        let vba = "X-OpenRef: word\r\nContent-Type: application/x-www-form-urlencoded\r\n";
        let mut slow = vec![
            Ask { method: "GET", path: "/api/status", headers: "", body: b"", code: 200 },
            Ask { method: "GET", path: "/api/styles", headers: "", body: b"", code: 200 },
            Ask { method: "GET", path: "/api/search?q=pancreatic", headers: "", body: b"", code: 200 },
            Ask { method: "POST", path: "/api/items", headers: "Content-Type: application/json\r\n", body: b"{\"keys\":[]}", code: 200 },
            Ask { method: "POST", path: "/word/v2/prefs", headers: vba, body: b"", code: 200 },
        ];
        if openref_core::env_os("DIALOG_APP").is_none() {
            slow.push(Ask { method: "POST", path: "/word/v2/dialog", headers: vba, body: b"{\"kind\":\"cite\"}", code: 200 });
        } else {
            eprintln!("OPENREF_DIALOG_APP が設定されている = /word/v2/dialog は回さない（本物の器を起動しうる）");
        }
        let expect: Vec<(&str, u16)> = slow.iter().map(|a| (a.path, a.code)).collect();
        let fast = Ask { method: "GET", path: "/word/dialog.css", headers: "", body: b"", code: 200 };
        let got = probe_while_db_locked(
            st.clone(),
            |port| router(st.clone(), port, std::path::Path::new("/nonexistent")),
            "localhost",
            fast,
            slow,
        );
        assert_no_worker_blocked("/word/dialog.css", 200, &expect, &got);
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
