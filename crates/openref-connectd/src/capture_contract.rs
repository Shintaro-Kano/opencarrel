//! `/capture/*` の応答契約（Capture 拡張 = extension/popup.js が読む形）を cargo test で固定する。
//! main と同じ `connector_router` を一時ディレクトリの DB で 127.0.0.1 の空きポートに立て、素の HTTP/1.1 で叩く。
//! ネット不要の枝だけ（resolver・Crossref の検索を呼ぶ枝は `capture_save_unlocked` の resolve / search 引数で差し替える）。
//! 固定するもの = 各枝の HTTP status code・応答 JSON のキー集合・区分値（status / created / existing 等）。値の全一致は見ない。
//! - 拡張が読むキー（popup.js の grep）: status・key・doi・has_pdf・retraction・trashed・reason・doi_check・bytes・error・
//!   source（fetch-oa の成功 = ネットが要るので対象外）・title・first_author・year・journal・items・collections[].id / path / n_items
//!   （409 は HTTP の status code で見分け、found_doi は読まない）
//! - 拡張は読まないが応答の契約として固定するキー: found_doi・warnings・filename・ok・app・version
//! - :23119 の body 上限（`CONNECTOR_BODY_LIMIT`）: ちょうど上限の body は受け、1 byte 超えると 413。上限が大きいのは PDF を受ける
//!   attachment・pdf だけ（ほかの口は axum の既定の 2 MiB）
//! - DB のロックを待つ要求が tokio の worker を塞がない（DB を使わない口は応え続ける）
//! - 外した Zotero Connector 互換（`/connector` 配下）: どのパス・メソッドでも 404 + {error}（fallback の 200 {} に落ちない）。
//!   404 を契約として固定する（要件は「非 200 の明示のエラー」。別の code に変えるならこの試験も意図して変える）

use super::*;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::PathBuf;

/// 一時ディレクトリの DB（添付は DB と同階層の storage/ = managed。in-memory DB は managed 添付ができない）。drop で消す
struct TempLib {
    dir: PathBuf,
    st: Arc<St>,
}

impl Drop for TempLib {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_lib(name: &str) -> TempLib {
    let dir = std::env::temp_dir().join(format!("openref-capture-contract-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = Db::open(&dir.join("openref.sqlite")).unwrap();
    // 新しい DB は managed（drive だと Google Drive へ書く）
    assert_eq!(db.pdf_write_mode().unwrap(), "managed");
    let st = Arc::new(St { db: Mutex::new(db) });
    TempLib { dir, st }
}

async fn serve(st: Arc<St>) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = connector_router(st, port);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

/// 1 往復（Connection: close）。本文は JSON として解く（解けなければ生のまま panic に出す）
async fn call(port: u16, method: &'static str, path: &str, ctype: &'static str, body: Vec<u8>) -> (u16, Value) {
    let (code, _head, v) = call_full(port, method, path, ctype, body).await;
    (code, v)
}

/// `call` と同じ 1 往復で、応答ヘッダ（status 行を含む生の文字列）も返す
async fn call_full(port: u16, method: &'static str, path: &str, ctype: &'static str, body: Vec<u8>) -> (u16, String, Value) {
    let path = path.to_string();
    tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(&body);
        s.write_all(&req).unwrap();
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let at = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("応答にヘッダの終わりが無い");
        let head = String::from_utf8_lossy(&raw[..at]).to_string();
        let code: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let rest = &raw[at + 4..];
        let v: Value = serde_json::from_slice(rest)
            .unwrap_or_else(|e| panic!("{path}: 応答が JSON でない（{e}）: {head}\n{}", String::from_utf8_lossy(rest)));
        (code, head, v)
    })
    .await
    .unwrap()
}

async fn get_json(port: u16, path: &str) -> (u16, Value) {
    call(port, "GET", path, "application/json", Vec::new()).await
}

async fn post_json(port: u16, path: &str, body: Value) -> (u16, Value) {
    call(port, "POST", path, "application/json", body.to_string().into_bytes()).await
}

async fn post_pdf(port: u16, path: &str, bytes: &[u8]) -> (u16, Value) {
    call(port, "POST", path, "application/pdf", bytes.to_vec()).await
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object().unwrap_or_else(|| panic!("object でない: {v}")).keys().cloned().collect()
}

fn set(ks: &[&str]) -> BTreeSet<String> {
    ks.iter().map(|k| k.to_string()).collect()
}

/// status code とキー集合の一致（ctx = 失敗時に枝を示す）
fn shape(ctx: &str, got: &(u16, Value), code: u16, ks: &[&str]) {
    assert_eq!(got.0, code, "{ctx}: status code: {}", got.1);
    assert_eq!(keys(&got.1), set(ks), "{ctx}: キー集合: {}", got.1);
}

/// `summarize_item` の形（/capture/save と /capture/pdf の共通戻り値）
const ITEM: [&str; 9] = ["key", "status", "title", "first_author", "year", "journal", "doi", "has_pdf", "retraction"];

fn with(base: &[&'static str], extra: &[&'static str]) -> Vec<&'static str> {
    base.iter().chain(extra).copied().collect()
}

fn add(st: &St, doi: Option<&str>, pmid: Option<&str>, title: &str) -> String {
    let mut csl = json!({ "type": "article-journal", "title": title,
        "author": [{ "family": "Brandao", "given": "A" }], "issued": { "date-parts": [[2026]] }, "container-title": "J Test" });
    if let Some(d) = doi {
        csl["DOI"] = json!(d);
    }
    if let Some(p) = pmid {
        csl["PMID"] = json!(p);
    }
    let mut db = st.db();
    ingest::add_item(&mut db, &resolver::Resolved { csl, retracted: None, source: "test", warnings: vec![] }).unwrap().key
}

fn pdf(text: &str) -> Vec<u8> {
    openref_core::pdftools::minimal_pdf(text, None)
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_status_and_collections() {
    let lib = temp_lib("status");
    let parent = openref_core::collections::create_collection(&lib.st.db(), "Parent", None).unwrap();
    let child = openref_core::collections::create_collection(&lib.st.db(), "Child", Some(parent)).unwrap();
    let key = add(&lib.st, Some("10.1234/s"), None, "Status paper");
    edit::add_to_collection(&lib.st.db(), &key, child).unwrap();
    let port = serve(lib.st.clone()).await;

    let r = get_json(port, "/capture/status").await;
    shape("status", &r, 200, &["ok", "app", "version", "items"]);
    assert_eq!(r.1["ok"], true);
    assert_eq!(r.1["app"], "openref");
    assert_eq!(r.1["items"], 1);

    let r = get_json(port, "/capture/collections").await;
    shape("collections", &r, 200, &["collections"]);
    let cols = r.1["collections"].as_array().unwrap();
    assert_eq!(cols.len(), 2);
    for c in cols {
        assert_eq!(keys(c), set(&["id", "path", "n_items"]), "{c}");
    }
    let c = cols.iter().find(|c| c["id"] == child).unwrap();
    assert_eq!(c["path"], "Parent/Child");
    assert_eq!(c["n_items"], 1);

    // DB が読めない: /capture/status は 200 のまま items=null + error（ok は true のまま = 接続自体は成功）
    // /capture/collections は 500 + {error}（空の一覧に畳まない）
    lib.st.db().conn.execute_batch("DROP TABLE items_fts; DROP TABLE collection_items; DROP TABLE collections; DROP TABLE items;").unwrap();
    let r = get_json(port, "/capture/status").await;
    shape("status（DB 不可）", &r, 200, &["ok", "app", "version", "items", "error"]);
    assert_eq!(r.1["ok"], true);
    assert_eq!(r.1["items"], Value::Null);
    let r = get_json(port, "/capture/collections").await;
    shape("collections（DB 不可）", &r, 500, &["error"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_save_contract() {
    let lib = temp_lib("save");
    let cid = openref_core::collections::create_collection(&lib.st.db(), "Inbox", None).unwrap();
    let k_doi = add(&lib.st, Some("10.1234/abc"), None, "Existing by DOI");
    let k_pmid = add(&lib.st, None, Some("31234567"), "Existing by PMID");
    let port = serve(lib.st.clone()).await;
    let save = with(&ITEM, &["warnings"]);

    // 既存一致（resolver を呼ばない）: 前後空白は capture_save の trim・大文字小文字は照合側（find_duplicate の normalize_doi）が吸収
    // + collection_id でフォルダへ
    let r = post_json(port, "/capture/save", json!({ "doi": " 10.1234/ABC ", "collection_id": cid })).await;
    shape("save existing(doi)", &r, 200, &save);
    assert_eq!(r.1["status"], "existing");
    assert_eq!(r.1["key"], k_doi.as_str());
    assert_eq!(r.1["doi"], "10.1234/abc");
    assert_eq!(r.1["has_pdf"], false);
    assert_eq!(r.1["retraction"], Value::Null);
    assert_eq!(r.1["warnings"], json!([]));
    let c = get_json(port, "/capture/collections").await;
    assert_eq!(c.1["collections"][0]["n_items"], 1, "{}", c.1);

    let r = post_json(port, "/capture/save", json!({ "pmid": "31234567" })).await;
    shape("save existing(pmid)", &r, 200, &save);
    assert_eq!(r.1["status"], "existing");
    assert_eq!(r.1["key"], k_pmid.as_str());

    // 識別子なし・題名あり・書誌メタなし: 題名のみの document + 「要確認」+ reason（resolver も Crossref の検索も呼ばない）
    let save_reason = with(&save, &["reason"]);
    let r = post_json(port, "/capture/save", json!({ "title": "Page title", "url": "https://example.org/p" })).await;
    shape("save created(題名のみ)", &r, 200, &save_reason);
    assert_eq!(r.1["status"], "created");
    assert_eq!(r.1["doi"], Value::Null);
    assert_eq!(r.1["warnings"], json!([]));
    assert!(r.1["reason"].as_str().unwrap().contains("書誌メタ"), "{}", r.1);
    assert!(pdfingest::is_review_stub(&lib.st.db(), r.1["key"].as_str().unwrap()).unwrap());
    // 書誌メタに題名が無い（著者・年だけ）: 検索しない = 同じ枝（ネットに出ない）
    let ev = json!({ "authors": { "value": ["Brandão, Alice"], "source": "citation_author" }, "date": { "value": "2026", "source": "citation_date" } });
    let r = post_json(port, "/capture/save", json!({ "title": "Page title 2", "evidence": ev })).await;
    shape("save created(題名のみ・題名のない書誌メタ)", &r, 200, &save_reason);
    assert_eq!(r.1["title"], "Page title 2");
    // 識別子があれば書誌メタは見ない（reason は付かない）
    let ev = json!({ "title": { "value": "Another title of a long enough length", "source": "citation_title" } });
    let r = post_json(port, "/capture/save", json!({ "doi": "10.1234/abc", "evidence": ev })).await;
    shape("save existing(doi・書誌メタ付き)", &r, 200, &save);
    assert_eq!(r.1["key"], k_doi.as_str());

    // 識別子も題名も無い・JSON でない本文 = 422 {error}
    shape("save 識別子なし", &post_json(port, "/capture/save", json!({ "url": "https://example.org/q" })).await, 422, &["error"]);
    let r = call(port, "POST", "/capture/save", "application/json", b"not json".to_vec()).await;
    shape("save JSON でない", &r, 422, &["error"]);

    // resolver を通る新規（継ぎ目で差し替え）: 同じキー集合 + warnings に resolver の警告
    let v = capture_save_unlocked(
        &lib.st,
        SaveReq { doi: Some("10.1234/new".into()), pmid: None, title: None, url: None, collection_id: None, evidence: Default::default() },
        |_| {
            Ok(resolver::Resolved {
                csl: json!({ "type": "article-journal", "title": "New", "DOI": "10.1234/new" }),
                retracted: Some("Retraction in: X".into()),
                source: "stub",
                warnings: vec!["PubMed の照合に失敗".into()],
            })
        },
        |_, _| panic!("識別子のある保存で Crossref の検索"),
    )
    .unwrap();
    shape("save created(resolver)", &(200, v.clone()), 200, &save);
    assert_eq!(v["status"], "created");
    assert_eq!(v["retraction"], "Retraction in: X");
    assert_eq!(v["warnings"], json!(["PubMed の照合に失敗"]));

    // 識別子なし・書誌メタあり（Crossref の検索と resolver を継ぎ目で差し替え）: 結べた新規・結べた既存・結べない・検索の失敗。
    // どれも save + reason のキー集合
    let t = "Imaging of Deep Endometriosis Involving Lateral Pelvic Structures";
    let ev_req = |tag: &str| SaveReq {
        doi: None,
        pmid: None,
        title: Some(format!("og {tag}")),
        url: Some("https://example.org/e".into()),
        collection_id: None,
        evidence: pdfingest::PageEvidence { title: Some(t.into()), first_author: Some("Brandão, Alice".into()), year: Some(2026) },
    };
    let cand = |doi: &str| resolver::Candidate {
        doi: doi.into(),
        title: t.into(),
        year: Some(2026),
        first_author_family: Some("Brandão".into()),
        kind: Some("journal-article".into()),
    };
    let found = |doi: &'static str| {
        move |_: &resolver::AddInput| {
            Ok(resolver::Resolved {
                csl: json!({ "type": "article-journal", "title": t, "DOI": doi }),
                retracted: None,
                source: "stub",
                warnings: vec![],
            })
        }
    };
    let v = capture_save_unlocked(&lib.st, ev_req("a"), found("10.1148/rg.250127"), |_, _| Ok(vec![cand("10.1148/rg.250127")])).unwrap();
    shape("save created(書誌メタで結べた)", &(200, v.clone()), 200, &save_reason);
    assert_eq!((v["status"].as_str(), v["doi"].as_str()), (Some("created"), Some("10.1148/rg.250127")));
    // 結べた DOI が登録済み → resolver を呼ばずに existing
    let v = capture_save_unlocked(&lib.st, ev_req("b"), |_| panic!("登録済みの DOI で resolver"), |_, _| Ok(vec![cand("10.1234/abc")])).unwrap();
    shape("save existing(書誌メタで結べた・登録済み)", &(200, v.clone()), 200, &save_reason);
    assert_eq!((v["status"].as_str(), v["key"].as_str()), (Some("existing"), Some(k_doi.as_str())));
    let v = capture_save_unlocked(&lib.st, ev_req("d"), |_| panic!("結べないのに resolver"), |_, _| Ok(vec![])).unwrap();
    shape("save created(書誌メタで結べない)", &(200, v.clone()), 200, &save_reason);
    // 題名はページの題名（書誌メタの題名は保存しない）
    assert_eq!((v["status"].as_str(), v["doi"].as_str(), v["title"].as_str()), (Some("created"), None, Some("og d")));
    let v = capture_save_unlocked(&lib.st, ev_req("e"), |_| panic!("検索の失敗で resolver"), |_, _| Err(openref_core::CoreError::Http("crossref search: https://api.crossref.org/works?x: status code 503".into())))
        .unwrap();
    shape("save created(検索の失敗)", &(200, v.clone()), 200, &save_reason);
    assert!(v["reason"].as_str().unwrap().contains("HTTP 503"), "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_attachment_contract() {
    let lib = temp_lib("attachment");
    let key = add(&lib.st, Some("10.1234/att"), None, "Attachment paper");
    let no_doi = add(&lib.st, None, None, "Paper without DOI");
    let port = serve(lib.st.clone()).await;
    let att = ["status", "bytes", "filename", "doi_check"];
    let q = |k: &str, source: &str| format!("/capture/attachment?key={k}&source={source}&via=page");

    shape("attachment key なし", &post_pdf(port, "/capture/attachment", &pdf("x")).await, 400, &["error"]);
    shape("attachment PDF でない", &call(port, "POST", &q(&key, "meta"), "application/pdf", b"<html>".to_vec()).await, 422, &["error"]);
    shape("attachment 無い key", &post_pdf(port, &q("NOSUCHKEY", "meta"), &pdf("x")).await, 404, &["error"]);

    // 照合一致 → 201 attached・doi_check match
    let first = pdf("Attachment paper doi:10.1234/att");
    let r = post_pdf(port, &q(&key, "meta"), &first).await;
    shape("attachment attached", &r, 201, &att);
    assert_eq!(r.1["status"], "attached");
    assert_eq!(r.1["doi_check"], "match");
    assert_eq!(r.1["bytes"], first.len());
    // 同じファイル → 200 skipped
    let r = post_pdf(port, &q(&key, "meta"), &first).await;
    shape("attachment skipped", &r, 200, &["status", "reason"]);
    assert_eq!(r.1["status"], "skipped");
    // 別ファイル → 201 attached_additional
    let r = post_pdf(port, &q(&key, "self"), &pdf("Second copy https://doi.org/10.1234/att")).await;
    shape("attachment attached_additional", &r, 201, &att);
    assert_eq!(r.1["status"], "attached_additional");
    assert_eq!(r.1["doi_check"], "match");
    // 宣言所在で目的 DOI が見つからない → 添付して doi_check unknown
    let r = post_pdf(port, &q(&key, "meta"), &pdf("Declared location without any identifier")).await;
    shape("attachment unknown", &r, 201, &att);
    assert_eq!(r.1["doi_check"], "unknown");
    // 別 DOI だけ → 409 mismatch + found_doi
    let r = post_pdf(port, &q(&key, "meta"), &pdf("Other paper doi:10.9999/other")).await;
    shape("attachment mismatch", &r, 409, &["status", "found_doi", "error"]);
    assert_eq!(r.1["status"], "mismatch");
    assert_eq!(r.1["found_doi"], "10.9999/other");
    // ページ上の .pdf リンク（source=link）で目的 DOI を確認できない → 422 unverified
    let r = post_pdf(port, &q(&key, "link"), &pdf("Instructions for authors")).await;
    shape("attachment unverified", &r, 422, &["status", "error"]);
    assert_eq!(r.1["status"], "unverified");
    // item に DOI が無い（照合不能）・宣言所在 → 添付・doi_check null
    let r = post_pdf(port, &q(&no_doi, ""), &pdf("Paper without DOI body")).await;
    shape("attachment unchecked", &r, 201, &att);
    assert_eq!(r.1["status"], "attached");
    assert_eq!(r.1["doi_check"], Value::Null);

    // 添付後の /capture/save は has_pdf=true（popup が PDF 経路を飛ばす枝）
    let r = post_json(port, "/capture/save", json!({ "doi": "10.1234/att" })).await;
    shape("save has_pdf", &r, 200, &with(&ITEM, &["warnings"]));
    assert_eq!(r.1["has_pdf"], true);
}

/// DB の異常を黙って「未登録」「同一ファイルなし」に落とさない。正常時の応答の形は上の契約のまま。
/// 異常は表を改名して起こす（items = 登録済みの照合が失敗・attachments = 添付の照合が失敗）
#[tokio::test(flavor = "multi_thread")]
async fn capture_db_errors_are_not_silent() {
    // 添付の照合（md5）が失敗 → 500 + error（② の照合・③ の添付へ進まない）。has_pdf の読みの失敗は保存の応答を壊さない
    let lib = temp_lib("dberr-att");
    let key = add(&lib.st, Some("10.1234/dberr"), None, "DB error paper");
    lib.st.db().conn.execute_batch("ALTER TABLE attachments RENAME TO attachments_gone").unwrap();
    let port = serve(lib.st.clone()).await;
    let r = post_pdf(port, &format!("/capture/attachment?key={key}&source=meta&via=page"), &pdf("DB error paper doi:10.1234/dberr")).await;
    shape("attachment md5 照合の失敗", &r, 500, &["error"]);
    assert!(r.1["error"].as_str().unwrap().contains("添付済みのファイルを照合できません"), "{}", r.1);
    let r = post_json(port, "/capture/save", json!({ "doi": "10.1234/dberr" })).await;
    shape("save existing（has_pdf を読めない）", &r, 200, &with(&ITEM, &["warnings"]));
    assert_eq!(r.1["has_pdf"], false);

    // 登録済みかの照合が失敗 → resolver を呼ばず Err（HTTP では 422 + error）
    let lib = temp_lib("dberr-save");
    lib.st.db().conn.execute_batch("ALTER TABLE items RENAME TO items_gone").unwrap();
    let req = SaveReq { doi: Some("10.1234/dberr".into()), pmid: None, title: None, url: None, collection_id: None, evidence: Default::default() };
    let e = capture_save_unlocked(&lib.st, req, |_| panic!("照合に失敗したのに resolver"), |_, _| panic!("識別子のある保存で検索")).unwrap_err();
    assert!(e.contains("登録済みかを確かめられません"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_pdf_contract() {
    let lib = temp_lib("pdf");
    let cid = openref_core::collections::create_collection(&lib.st.db(), "Inbox", None).unwrap();
    let key = add(&lib.st, Some("10.1234/p"), None, "Pdf paper");
    let port = serve(lib.st.clone()).await;

    shape("pdf PDF でない", &call(port, "POST", "/capture/pdf", "application/pdf", b"<html>".to_vec()).await, 422, &["error"]);

    // テキスト層なし（識別子も題名検索の材料も無い = ネットに出ない）→ 要確認 stub + reason・collection_id でフォルダへ
    let blank = pdf("");
    let r = post_pdf(port, &format!("/capture/pdf?collection_id={cid}&title=Tab%20title&url=https%3A%2F%2Fexample.org%2Fa.pdf"), &blank).await;
    shape("pdf stub", &r, 200, &with(&ITEM, &["reason"]));
    assert_eq!(r.1["status"], "stub");
    assert_eq!(r.1["has_pdf"], true);
    let stub = r.1["key"].as_str().unwrap().to_string();
    let c = get_json(port, "/capture/collections").await;
    assert_eq!(c.1["collections"][0]["n_items"], 1, "{}", c.1);
    // 同じ PDF → duplicate（相手が要確認 stub なので reason で案内）
    let r = post_pdf(port, "/capture/pdf", &blank).await;
    shape("pdf duplicate(stub)", &r, 200, &with(&ITEM, &["reason"]));
    assert_eq!(r.1["status"], "duplicate");
    assert_eq!(r.1["key"], stub.as_str());

    // 本文を読めない PDF → stub（解決失敗の理由を reason に）
    let r = post_pdf(port, "/capture/pdf", b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n").await;
    shape("pdf stub(抽出不可)", &r, 200, &with(&ITEM, &["reason"]));
    assert_eq!(r.1["status"], "stub");

    // 通常の item に添付済みの PDF → duplicate（reason なし）
    let body = pdf("Pdf paper doi:10.1234/p");
    assert_eq!(post_pdf(port, &format!("/capture/attachment?key={key}&source=meta"), &body).await.0, 201);
    let r = post_pdf(port, "/capture/pdf", &body).await;
    shape("pdf duplicate", &r, 200, &ITEM);
    assert_eq!(r.1["status"], "duplicate");
    assert_eq!(r.1["key"], key.as_str());

    // 相手がゴミ箱内 → trashed の最小形（+ 相手が要確認 stub なら reason）
    edit::trash(&lib.st.db(), &stub).unwrap();
    let r = post_pdf(port, "/capture/pdf", &blank).await;
    shape("pdf duplicate(ゴミ箱)", &r, 200, &["key", "status", "trashed", "reason"]);
    assert_eq!(r.1["status"], "duplicate");
    assert_eq!(r.1["trashed"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_fetch_oa_and_fallback_contract() {
    let lib = temp_lib("fetchoa");
    let key = add(&lib.st, Some("10.1234/oa"), None, "Oa paper");
    let port = serve(lib.st.clone()).await;

    shape("fetch-oa key なし", &post_json(port, "/capture/fetch-oa", json!({})).await, 400, &["error"]);
    shape("fetch-oa JSON でない", &call(port, "POST", "/capture/fetch-oa", "application/json", b"x".to_vec()).await, 400, &["error"]);
    // ネットに出る前に失敗する枝: 無い key・既に PDF がある item → 422 {error}
    shape("fetch-oa 無い key", &post_json(port, "/capture/fetch-oa", json!({ "key": "NOSUCHKEY" })).await, 422, &["error"]);
    assert_eq!(post_pdf(port, &format!("/capture/attachment?key={key}&source=meta"), &pdf("Oa paper doi:10.1234/oa")).await.0, 201);
    shape("fetch-oa 添付済み", &post_json(port, "/capture/fetch-oa", json!({ "key": key })).await, 422, &["error"]);

    // 未知のエンドポイントは 200 {}（寛容に受けてログ）
    shape("fallback", &get_json(port, "/capture/unknown").await, 200, &[]);
}

/// body 上限の要求を 1 本送り、status code だけ返す（413 の本文は JSON でない）。body は 1 MiB の塊を繰り返して書く
/// （上限ぶんを手元に確保しない）。サーバが 413 を返して読むのをやめたら書き込みは失敗しうる → 応答は別スレッドで読む
async fn post_sized(port: u16, path: &'static str, len: usize) -> u16 {
    tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut r = s.try_clone().unwrap();
        let reader = std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = r.read_to_end(&mut raw);
            raw
        });
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/pdf\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(head.as_bytes()).unwrap();
        let mut chunk = vec![b' '; 1 << 20];
        chunk[..4].copy_from_slice(b"%PDF");
        let mut left = len;
        while left > 0 {
            let n = left.min(chunk.len());
            if s.write_all(&chunk[..n]).is_err() {
                break;
            }
            chunk[..4].copy_from_slice(b"    ");
            left -= n;
        }
        let raw = reader.join().unwrap();
        let head = String::from_utf8_lossy(&raw[..raw.len().min(64)]).to_string();
        head.split(' ').nth(1).unwrap_or_else(|| panic!("応答が無い: {head:?}")).parse().unwrap()
    })
    .await
    .unwrap()
}

/// :23119 の body 上限: ちょうど上限の body は extractor を通って handler に届き（key が無いので 400 = 413 ではない）、
/// 1 byte 超えると axum が 413。上限の削除・縮小をここで検出する（値は本番の定数をそのまま使う）
#[tokio::test(flavor = "multi_thread")]
async fn capture_body_limit() {
    let lib = temp_lib("limit");
    let port = serve(lib.st.clone()).await;
    assert_eq!(post_sized(port, "/capture/attachment", CONNECTOR_BODY_LIMIT).await, 400, "上限ちょうどは受ける");
    assert_eq!(post_sized(port, "/capture/attachment", CONNECTOR_BODY_LIMIT + 1).await, 413, "上限超えは 413");
}

/// 上限の大きい口は PDF を受ける 2 つ（attachment・pdf）だけ。ほかの口（save・fetch-oa）は axum の既定の 2 MiB:
/// ちょうど 2 MiB は handler に届き（JSON でない本文 = save は 422・fetch-oa は key が無いので 400）、1 byte 超えると 413。
/// PDF の 2 つは 2 MiB を超えても handler に届く（読むだけの蔵書にして 409 = 取込に進まない）
#[tokio::test(flavor = "multi_thread")]
async fn capture_body_limit_per_route() {
    const MIB2: usize = 2 * 1024 * 1024;
    let lib = temp_lib("limit-route");
    let port = serve(lib.st.clone()).await;
    assert_eq!(post_sized(port, "/capture/save", MIB2 + 1).await, 413, "save: 2 MiB 超えは 413");
    assert_eq!(post_sized(port, "/capture/save", MIB2).await, 422, "save: ちょうど 2 MiB は handler に届く");
    assert_eq!(post_sized(port, "/capture/fetch-oa", MIB2 + 1).await, 413, "fetch-oa: 2 MiB 超えは 413");
    assert_eq!(post_sized(port, "/capture/fetch-oa", MIB2).await, 400, "fetch-oa: ちょうど 2 MiB は handler に届く");
    lib.st.db().conn.execute_batch("UPDATE sync_gate SET enabled = 1, readonly = 1 WHERE id = 1").unwrap();
    assert_eq!(post_sized(port, "/capture/pdf", MIB2 + 1).await, 409, "pdf: 2 MiB を超えても handler に届く");
    assert_eq!(post_sized(port, "/capture/attachment?key=K", MIB2 + 1).await, 409, "attachment: 2 MiB を超えても handler に届く");
    assert_eq!(post_sized(port, "/capture/pdf", CONNECTOR_BODY_LIMIT).await, 409, "pdf: 上限ちょうどは handler に届く");
    assert_eq!(post_sized(port, "/capture/pdf", CONNECTOR_BODY_LIMIT + 1).await, 413, "pdf: 上限超えは 413");
}

/// std のソケットで送る要求 1 本（Host と Content-Length・Connection: close は送るときに付ける）。
/// headers = 追加のヘッダ行（それぞれ `\r\n` で終える）・code = ロックが無いときに返るはずの status
pub(crate) struct Ask {
    pub method: &'static str,
    pub path: &'static str,
    pub headers: &'static str,
    pub body: &'static [u8],
    pub code: u16,
}

/// 素の HTTP/1.1 を std のソケットで 1 往復し、status code を返す（limit 以内に応答の頭を読めなければ None）
fn send_std(port: u16, host: &str, a: &Ask, limit: std::time::Duration) -> Option<u16> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(limit)).ok()?;
    s.set_write_timeout(Some(limit)).ok()?;
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {host}:{port}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
        a.method,
        a.path,
        a.headers,
        a.body.len()
    )
    .into_bytes();
    req.extend_from_slice(a.body);
    s.write_all(&req).ok()?;
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    String::from_utf8_lossy(&raw).split(' ').nth(1)?.parse().ok()
}

/// 口 1 つぶんの結果: DB のロックを握っている間に `fast` が 2 秒で返した status・ロックを離した後に 3 本が返した status
pub(crate) struct Probed {
    pub path: &'static str,
    pub fast: Option<u16>,
    pub slow: Vec<Option<u16>>,
}

/// DB のロックを待つ要求が tokio の worker を塞がないことを確かめる型（取込の口と Word の口が使う）。
/// worker 2 本の runtime に make(port) の router を 1 つ立て、`slow`（DB を読む口）を 1 つずつ順に回す: 別スレッドが DB のロックを
/// 握る → その口を 3 本 → 500 ms → DB を使わない `fast` が 2 秒で返した status を取る → 離す → 3 本の status を集める。
/// worker が全部塞がると tokio の送り手もタイマーも進まないので、送り手は std のソケットを別スレッドで回し、読みに上限を付ける。
/// 落ちる道でもロックを離し、送り手のスレッドを join してから次の口へ進み、最後に runtime を閉じる（表明は呼び手がする）
pub(crate) fn probe_while_db_locked(
    st: Arc<St>,
    make: impl FnOnce(u16) -> Router,
    host: &'static str,
    fast: Ask,
    slow: Vec<Ask>,
) -> Vec<Probed> {
    use std::time::Duration;
    let long = Duration::from_secs(60);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let app = make(port);
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(l, app).await.unwrap()
    });
    // 立ち上がりを待つ（ロックを握る前は応える）
    let warm = send_std(port, host, &fast, long);
    let fast = Arc::new(fast);
    let mut out = Vec::new();
    for a in slow {
        let a = Arc::new(a);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let st2 = st.clone();
        let holder = std::thread::spawn(move || {
            let g = st2.db();
            let _ = locked_tx.send(());
            // 離す合図か、送り手が消えたら離す
            let _ = release_rx.recv();
            drop(g);
        });
        let _ = locked_rx.recv();
        let senders: Vec<_> = (0..3)
            .map(|_| {
                let a = a.clone();
                std::thread::spawn(move || send_std(port, host, &a, long))
            })
            .collect();
        // 3 本が handler に着くのを待つ（足りないと worker を塞ぐ道でも fast が通りうる = 塞がない道の表明には効かない）
        std::thread::sleep(Duration::from_millis(500));
        let fast_code = send_std(port, host, &fast, Duration::from_secs(2));
        let _ = release_tx.send(());
        let _ = holder.join();
        let slow_codes: Vec<Option<u16>> = senders.into_iter().map(|h| h.join().unwrap_or(None)).collect();
        out.push(Probed { path: a.path, fast: fast_code, slow: slow_codes });
    }
    rt.shutdown_timeout(Duration::from_secs(5));
    assert_eq!(warm, Some(fast.code), "ロックを握る前に {} が応えない", fast.path);
    out
}

/// `probe_while_db_locked` の結果の表明: ロックを待つ間に `fast` が返らなかった口を全部挙げて落ちる。離した後は 3 本とも今までの status
pub(crate) fn assert_no_worker_blocked(fast: &str, fast_code: u16, slow: &[(&str, u16)], got: &[Probed]) {
    let blocked: Vec<String> = got
        .iter()
        .filter(|p| p.fast != Some(fast_code))
        .map(|p| format!("{}（{fast} = {:?}）", p.path, p.fast))
        .collect();
    assert!(blocked.is_empty(), "DB のロックを待つ要求が worker を塞ぎ、{fast} が 2 秒で応えない口: {}", blocked.join("・"));
    assert_eq!(got.len(), slow.len());
    for (p, (path, code)) in got.iter().zip(slow) {
        assert_eq!(p.slow, vec![Some(*code); 3], "{path}: ロックを離した後の status");
    }
}

/// 取込の口のうち DB を読む 6 つ: ロックを待つ要求が worker を全部塞いでも、DB を使わない /connector は 2 秒以内に 404。
/// POST は外へ出ず蔵書を変えない入力（離した後は今までどおりの 4xx）
#[test]
fn capture_endpoints_waiting_for_db_do_not_block_workers() {
    let lib = temp_lib("blocked-worker");
    let json = "Content-Type: application/json\r\n";
    let pdf = "Content-Type: application/pdf\r\n";
    let slow = vec![
        Ask { method: "GET", path: "/capture/status", headers: "", body: b"", code: 200 },
        Ask { method: "GET", path: "/capture/collections", headers: "", body: b"", code: 200 },
        Ask { method: "POST", path: "/capture/save", headers: json, body: b"{}", code: 422 },
        Ask { method: "POST", path: "/capture/attachment", headers: pdf, body: b"%PDF-1.4", code: 400 },
        Ask { method: "POST", path: "/capture/pdf", headers: pdf, body: b"not a pdf", code: 422 },
        Ask { method: "POST", path: "/capture/fetch-oa", headers: json, body: b"{}", code: 400 },
    ];
    let expect: Vec<(&str, u16)> = slow.iter().map(|a| (a.path, a.code)).collect();
    let fast = Ask { method: "GET", path: "/connector", headers: "", body: b"", code: 404 };
    let got = probe_while_db_locked(lib.st.clone(), |port| connector_router(lib.st.clone(), port), "127.0.0.1", fast, slow);
    assert_no_worker_blocked("/connector", 404, &expect, &got);
    assert_eq!(live_item_count(&lib.st.db()).unwrap(), 0, "蔵書を変えない入力");
}

/// 読むだけの蔵書の 409 は、ほかの断り（key なし 400・PDF でない 422）より先（重なった入力でも 409）
#[tokio::test(flavor = "multi_thread")]
async fn readonly_refusal_comes_first() {
    let lib = temp_lib("readonly-order");
    lib.st.db().conn.execute_batch("UPDATE sync_gate SET enabled = 1, readonly = 1 WHERE id = 1").unwrap();
    let port = serve(lib.st.clone()).await;
    let msg = openref_core::dbsync::READONLY_MSG;
    for (ctx, r) in [
        ("attachment key なし + PDF でない", call(port, "POST", "/capture/attachment", "application/pdf", b"<html>".to_vec()).await),
        ("attachment key なし", post_pdf(port, "/capture/attachment", &pdf("x")).await),
        ("attachment 無い key + PDF でない", call(port, "POST", "/capture/attachment?key=NOSUCHKEY", "application/pdf", b"<html>".to_vec()).await),
        ("pdf PDF でない", call(port, "POST", "/capture/pdf", "application/pdf", b"<html>".to_vec()).await),
        ("fetch-oa key なし", post_json(port, "/capture/fetch-oa", json!({})).await),
        ("fetch-oa JSON でない", call(port, "POST", "/capture/fetch-oa", "application/json", b"x".to_vec()).await),
        ("save 識別子も題名もなし", post_json(port, "/capture/save", json!({})).await),
    ] {
        shape(ctx, &r, 409, &["error"]);
        assert_eq!(r.1["error"], msg, "{ctx}");
    }
    // 書ける蔵書に戻すと、同じ入力は今までの断り（400 → 422 の順）
    lib.st.db().conn.execute_batch("UPDATE sync_gate SET readonly = 0 WHERE id = 1").unwrap();
    shape("attachment key なし + PDF でない", &call(port, "POST", "/capture/attachment", "application/pdf", b"<html>".to_vec()).await, 400, &["error"]);
    shape("attachment 無い key + PDF でない", &call(port, "POST", "/capture/attachment?key=NOSUCHKEY", "application/pdf", b"<html>".to_vec()).await, 422, &["error"]);
}

/// Zotero Connector 互換は 3.0.0 で外した: 旧 route 12 本（ping は GET / POST）も、`/connector` 配下の
/// 未知のパスも、どのメソッドでも 404 + {error}（理由に Capture 拡張の案内）。Zotero を名乗るヘッダは付けない。
/// fallback（200 {}）に落ちると Zotero Connector には保存が成功したように見える = ここで検出する。
/// 旧 saveItems に item を送っても DB に書かない。`/connector` 配下でないパス（/connectorX・/capture/unknown）の fallback は今のまま
#[tokio::test(flavor = "multi_thread")]
async fn connector_paths_are_gone() {
    let lib = temp_lib("connector-gone");
    let port = serve(lib.st.clone()).await;
    let item = json!({ "sessionID": "s1", "items": [{ "itemType": "journalArticle", "title": "Probe", "DOI": "10.1234/probe" }] });
    let mut cases: Vec<(&'static str, String)> = vec![("GET", "/connector/ping".into())];
    for p in [
        "ping", "getSelectedCollection", "saveItems", "saveAttachment?sessionID=s1", "saveStandaloneAttachment",
        "hasAttachmentResolvers", "saveAttachmentFromResolver", "saveSnapshot", "updateSession", "sessionProgress",
        "delaySync", "getClientHostnames",
    ] {
        cases.push(("POST", format!("/connector/{p}")));
    }
    for (m, p) in [("GET", "/connector"), ("GET", "/connector/"), ("POST", "/connector/noSuchThing"), ("GET", "/connector/a/b"),
        ("PUT", "/connector/saveItems"), ("DELETE", "/connector/ping"), ("OPTIONS", "/connector/ping"), ("GET", "/connector/ping?x=1"),
        ("GET", "/connector/ping/"), ("POST", "/connector/saveItems/")]
    {
        cases.push((m, p.into()));
    }
    for (m, p) in &cases {
        let (code, head, v) = call_full(port, m, p, "application/json", item.to_string().into_bytes()).await;
        assert_eq!(code, 404, "{m} {p}: 外した口は 404: {v}");
        assert_eq!(keys(&v), set(&["error"]), "{m} {p}: {v}");
        assert!(v["error"].as_str().unwrap().contains("Capture"), "{m} {p}: 理由に代わりの案内: {v}");
        assert!(!head.to_ascii_lowercase().contains("x-zotero"), "{m} {p}: Zotero を名乗らない: {head}");
    }
    // HEAD は本文が無い（JSON を読まない）: status 行だけ見る
    let code = tokio::task::spawn_blocking(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(format!("HEAD /connector/ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        String::from_utf8_lossy(&raw).split(' ').nth(1).unwrap_or("").to_string()
    })
    .await
    .unwrap();
    assert_eq!(code, "404", "HEAD /connector/ping も 404");
    let n: i64 = lib.st.db().conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "旧 saveItems は DB に書かない");

    // /connector 配下でない未知のパスは今までどおり fallback の 200 {}
    shape("fallback(/connectorX)", &get_json(port, "/connectorX").await, 200, &[]);
    shape("fallback(/capture/unknown)", &post_json(port, "/capture/unknown", json!({})).await, 200, &[]);
    // /capture/* の応答ヘッダは今のまま（X-Zotero-Version を付ける）
    let (code, head, v) = call_full(port, "GET", "/capture/status", "application/json", Vec::new()).await;
    assert_eq!(code, 200, "{v}");
    let head = head.to_ascii_lowercase();
    assert!(head.contains("x-zotero-version: 7.0.15"), "{head}");
    assert!(head.contains("x-zotero-connector-api-version: 3"), "{head}");
}

/// 生の要求を 1 回の write で送って (status, 本文) を返す。403 はサーバが本文を読まずに閉じうるので、
/// write の RST・EPIPE と read の RST は読めた分で解釈する（応答の頭が無ければ panic）
async fn raw(port: u16, req: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || {
        use std::io::ErrorKind;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        if let Err(e) = s.write_all(req.as_bytes()) {
            assert!(matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe), "write: {e}");
        }
        let mut out = Vec::new();
        if let Err(e) = s.read_to_end(&mut out) {
            assert_eq!(e.kind(), ErrorKind::ConnectionReset, "read: {e}");
        }
        let out = String::from_utf8_lossy(&out).to_string();
        let (head, body) = out.split_once("\r\n\r\n").unwrap_or_else(|| panic!("応答の頭が無い: {out:?}"));
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.to_string())
    })
    .await
    .unwrap()
}

/// headers = Host を含む追加のヘッダ行（それぞれ `\r\n` で終える）
fn req(method: &str, path: &str, headers: &str, ctype: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\n{headers}Content-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// 全ての口は Host が 127.0.0.1 / localhost + bind したポートの要求だけ・Origin は無いか chrome-extension:// だけ。
/// 403 の本文は {error} の 1 行（拡張は error をそのまま出す）
#[tokio::test(flavor = "multi_thread")]
async fn capture_rejects_foreign_host_and_origin() {
    let lib = temp_lib("guard");
    let port = serve(lib.st.clone()).await;
    let host = format!("Host: 127.0.0.1:{port}\r\n");
    let items = |lib: &TempLib| -> i64 { lib.st.db().conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap() };
    let forbidden = |ctx: &str, (code, body): (u16, String), needle: &str| {
        assert_eq!(code, 403, "{ctx}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{ctx}: JSON でない（{e}）: {body}"));
        assert_eq!(keys(&v), set(&["error"]), "{ctx}: {v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains(needle) && !e.contains('\n'), "{ctx}: 原因の 1 行: {e}");
    };

    // 他サイトのページからの単純 POST（text/plain の JSON = preflight なし）: 本文を読まずに 403・DB に書かない。
    // 本文は識別子も題名も無い物 = 検査が外れて handler に届いても、通信せずに 422 で返る（外部へ出ない・403 でないので試験が落ちる）
    let save = json!({ "url": "https://evil.example/page" }).to_string();
    let r = raw(port, req("POST", "/capture/save", &format!("{host}Origin: https://evil.example\r\n"), "text/plain", &save)).await;
    forbidden("他サイトの Origin の POST", r, "Origin \"https://evil.example\" is not allowed");
    // PDF でない本文 = handler に届いても取込も通信もせずに 422
    let r = raw(port, req("POST", "/capture/pdf", &format!("{host}Origin: null\r\n"), "application/pdf", "not a pdf")).await;
    forbidden("Origin: null", r, "Origin \"null\"");
    // 未知のパス（fallback の 200 {}）・外した口（404）も検査の後ろ
    let r = raw(port, req("POST", "/capture/unknown", &format!("{host}Origin: https://evil.example\r\n"), "text/plain", "{}")).await;
    forbidden("fallback への他サイトの POST", r, "Origin");
    assert_eq!(items(&lib), 0, "403 の要求は DB に書かない");

    // DNS rebinding を模した Host（他サイトの名前のまま 127.0.0.1 へ）・別ポート・ポートなし・Host なし
    for (ctx, h) in [
        ("rebinding", format!("Host: attacker.example:{port}\r\n")),
        ("別ポート", "Host: 127.0.0.1:1\r\n".to_string()),
        ("ポートなし", "Host: localhost\r\n".to_string()),
        ("Host なし", String::new()),
    ] {
        let r = raw(port, req("GET", "/capture/status", &h, "application/json", "")).await;
        forbidden(ctx, r, if h.is_empty() { "Host header is missing" } else { "is not allowed" });
    }
    let r = raw(port, req("POST", "/capture/save", &format!("Host: attacker.example:{port}\r\n"), "text/plain", &save)).await;
    forbidden("rebinding の POST", r, "attacker.example");
    assert_eq!(items(&lib), 0);

    // 通る物: Origin なし（curl・install.sh）・chrome-extension://（Capture 拡張）・localhost:<port>
    for (ctx, h) in [
        ("curl 相当（127.0.0.1・Origin なし）", host.clone()),
        ("localhost:<port>", format!("Host: localhost:{port}\r\n")),
        ("拡張の Origin", format!("{host}Origin: chrome-extension://abcdefghijklmnopabcdefghijklmnop\r\n")),
    ] {
        let (code, body) = raw(port, req("GET", "/capture/status", &h, "application/json", "")).await;
        assert_eq!(code, 200, "{ctx}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["ok"], json!(true), "{ctx}: {v}");
    }
    // 拡張の Origin の POST は handler まで届く（未知のパスの 200 {}・PDF でない body の 4xx = 検査の 403 ではない）
    let ext = format!("{host}Origin: chrome-extension://abcdefghijklmnopabcdefghijklmnop\r\n");
    let (code, body) = raw(port, req("POST", "/capture/unknown", &ext, "application/json", "{}")).await;
    assert_eq!((code, body.as_str()), (200, "{}"));
    let (code, body) = raw(port, req("POST", "/capture/pdf", &ext, "application/pdf", "not a pdf")).await;
    assert!(code != 403 && code >= 400, "PDF でない body は handler の 4xx: {code} {body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_refuses_writes_when_readonly() {
    // 読むだけで繋いでいる蔵書: 保存・添付・PDF・取り寄せの口は通信の前に 409 + 断りの文。状態と一覧は読める
    // 入力は、断りが無くても外へ出ない物にしてある（保存 = 登録済みの DOI で existing・PDF = PDF でない本体で 422・
    // 取り寄せ = 無い key で見つからない・添付 = 手元の照合だけ）
    let lib = temp_lib("readonly");
    let key = add(&lib.st, Some("10.1234/ro"), None, "Readonly paper");
    lib.st.db().conn.execute_batch("UPDATE sync_gate SET enabled = 1, readonly = 1 WHERE id = 1").unwrap();
    let port = serve(lib.st.clone()).await;
    let msg = openref_core::dbsync::READONLY_MSG;
    let r = post_json(port, "/capture/save", json!({ "doi": "10.1234/ro" })).await;
    shape("save", &r, 409, &["error"]);
    assert_eq!(r.1["error"], msg, "save");
    let r = post_pdf(port, &format!("/capture/attachment?key={key}&source=meta&via=page"), &pdf("Readonly paper doi:10.1234/ro")).await;
    shape("attachment", &r, 409, &["error"]);
    assert_eq!(r.1["error"], msg, "attachment");
    let r = call(port, "POST", "/capture/pdf", "application/pdf", b"<html>readonly</html>".to_vec()).await;
    shape("pdf", &r, 409, &["error"]);
    assert_eq!(r.1["error"], msg, "pdf");
    let r = post_json(port, "/capture/fetch-oa", json!({ "key": "NOSUCHKEY" })).await;
    shape("fetch-oa", &r, 409, &["error"]);
    assert_eq!(r.1["error"], msg, "fetch-oa");
    assert_eq!(live_item_count(&lib.st.db()).unwrap(), 1);
    assert_eq!(lib.st.db().conn.query_row("SELECT COUNT(*) FROM attachments", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    let r = get_json(port, "/capture/status").await;
    shape("status", &r, 200, &["ok", "app", "version", "items"]);
    let r = get_json(port, "/capture/collections").await;
    assert_eq!(r.0, 200);
}
