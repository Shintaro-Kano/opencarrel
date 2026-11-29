//! 書誌確定済み manifest の書き出し。外部のツール（知識ベースなど）が論文を取り込むとき、
//! 書誌の確定（PubMed・Crossref との照合）をやり直さずに済むよう、確定済みの構造化レコードを出す。
//! 取り込み側の変換はその外部のツールが持つ（OpenCarrel は出すだけ = 一方通行）。

use crate::model;
use serde_json::{json, Value};

pub fn manifest_record(key: &str, csl: &Value, date_added: &str) -> Value {
    let authors: Vec<Value> = csl
        .get("author")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|a| {
                    json!({
                        "family": a.get("family").and_then(|v| v.as_str()),
                        "given": a.get("given").and_then(|v| v.as_str()),
                        "literal": a.get("literal").and_then(|v| v.as_str()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mesh: Vec<&str> = csl
        .pointer("/custom/mesh")
        .and_then(|m| m.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    json!({
        // 取り込み側との契約のため、キー名は改名前のまま（変えると取り込み側が読めなくなる）
        "refract_key": key,
        "pmid": model::s(csl, "PMID"),
        "doi": model::s(csl, "DOI"),
        "pmcid": model::s(csl, "PMCID"),
        "title": model::s(csl, "title"),
        "journal": model::s(csl, "container-title"),
        "journal_abbrev": model::s(csl, "container-title-short"),
        "issn": model::s(csl, "ISSN"),
        "volume": model::s(csl, "volume"),
        "issue": model::s(csl, "issue"),
        "pages": model::s(csl, "page"),
        "year": model::year(csl),
        "abstract": model::s(csl, "abstract"),
        "keywords": model::s(csl, "keyword"),
        "mesh": mesh,
        "authors": authors,
        "paperpile_filename": csl.pointer("/custom/paperpile/filename").and_then(|v| v.as_str()),
        "date_added": date_added,
    })
}
