mod crossref;
mod isho;
mod pubmed;

pub use crossref::{parse_candidates, search_bibliographic, Candidate};
pub(crate) use crossref::with_crossref_gate;

use crate::{CoreError, Result};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum AddInput {
    Pmid(String),
    Doi(String),
}

/// resolver の出力 = 正準 CSL-JSON + 撤回情報 + 由来 + 警告
pub struct Resolved {
    pub csl: Value,
    pub retracted: Option<String>,
    /// 書誌の取得元（resolver = pubmed / doi.org / isho-ris。resolver の外で作るものは capture・pdf-import 等。旧版で保存した item には connector が残る）
    pub source: &'static str,
    /// 書誌は取れたが経路に欠けがあった（普段は空）。今は「DOI → PubMed の照合が失敗して doi.org で代用した」だけ
    /// = PMID・抄録・MeSH・撤回を見ていない。入口（MCP・CLI・GUI・connectd・PDF 取込）が利用者へ出す
    pub warnings: Vec<String>,
}

/// PMID / DOI / PubMed URL / doi.org URL を解釈する。一覧の追加欄・CLI・MCP・Note の文献の照合と登録が、どれもこの 1 つで読む。
/// - 前後の空白と `<>`・文の終わりの句読点（`.` `,` `;` `。` `、`・釣り合わない `)`）を外す
/// - 前置き `doi:` / `pmid:` は大小を問わず、後ろを下の 2 つで読む。前置きと中身が食い違う入力（`doi:36804602`）はもう一方として読まずにエラー
/// - 素の DOI の字はそのまま（`?` `#` `%` も DOI の字でありうる）
/// - URL は scheme と host の大小を問わず、host で見分ける。doi.org の URL は `?` `#` から後ろを落として `%xx` を戻す（UTF-8 になるときだけ）
/// 誌面 URL の meta タグ抽出と title 検索は未対応（誠実にエラーで案内）。byte の位置で切らない（非 ASCII で panic しない）
pub fn parse_input(raw: &str) -> Result<AddInput> {
    let t = trim_input(raw);
    if t.is_empty() {
        return Err(CoreError::BadInput("空入力".into()));
    }
    let unreadable = || CoreError::BadInput(format!("PMID / DOI / PubMed URL / doi.org URL として解釈できません: {t}"));
    // 前置きの後ろも素の数字・素の DOI・URL として読む（誌面から貼った `doi: https://doi.org/…`）。前置きと同じ種類になるときだけ採る。
    // 後ろの DOI の大小は変えない（素の DOI と同じ）
    if let Some(rest) = strip_prefix_ci(t, "doi:").map(str::trim) {
        return match read_id(rest) {
            Ok(d @ AddInput::Doi(_)) => Ok(d),
            _ => Err(unreadable()),
        };
    }
    if let Some(rest) = strip_prefix_ci(t, "pmid:").map(str::trim) {
        return match read_id(rest) {
            Ok(p @ AddInput::Pmid(_)) => Ok(p),
            _ => Err(unreadable()),
        };
    }
    read_id(t)
}

/// 前置きを外した後の読み = 素の数字・素の DOI・PubMed / doi.org の URL
fn read_id(t: &str) -> Result<AddInput> {
    let is_pmid = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let is_doi = |s: &str| s.starts_with("10.") && s.contains('/');
    if is_pmid(t) {
        return Ok(AddInput::Pmid(t.to_string()));
    }
    if is_doi(t) {
        return Ok(AddInput::Doi(t.to_string()));
    }
    if let Some(rest) = strip_prefix_ci(t, "https://").or_else(|| strip_prefix_ci(t, "http://")) {
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host = host.to_ascii_lowercase();
        if host == "pubmed.ncbi.nlm.nih.gov" {
            let digits: String = path.strip_prefix('/').unwrap_or("").chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Ok(AddInput::Pmid(digits));
            }
        }
        if host == "doi.org" || host.ends_with(".doi.org") {
            let doi = path.trim_start_matches('/').split(['?', '#']).next().unwrap_or("");
            // 戻すと UTF-8 にならない `%xx` は戻さない（U+FFFD を DOI に入れない）
            let doi = percent_encoding::percent_decode_str(doi).decode_utf8().unwrap_or(std::borrow::Cow::Borrowed(doi));
            // 戻した `%20` `%0A` は DOI の字ではない = 端の空白を落としてから末尾の `/` を外す
            let doi = doi.trim().trim_end_matches('/');
            if is_doi(doi) {
                return Ok(AddInput::Doi(doi.to_string()));
            }
        }
        return Err(CoreError::BadInput(format!(
            "誌面 URL からの抽出は未対応です。PMID / DOI / PubMed URL / doi.org URL を入力してください: {t}"
        )));
    }
    Err(CoreError::BadInput(format!("PMID / DOI / PubMed URL / doi.org URL として解釈できません: {t}")))
}

/// 貼った URL の `<…>` と、文の中から拾ったときの句読点・閉じ括弧（`…30183-5).`）を外す。DOI の中の釣り合った括弧は残す
fn trim_input(raw: &str) -> &str {
    let t = raw.trim();
    // `<` で始まる入力だけ、句読点の内側の `>` も外す（`<URL>.`）。素の DOI の末尾の字には触らない
    let angled = t.starts_with('<');
    let mut t = t.trim_start_matches('<').trim_end_matches('>').trim();
    // 外すのは末尾の `)` だけ = `(` の数は変わらない。数え直さないので長い入力でも線形
    let opens = t.matches('(').count();
    let mut closes = t.matches(')').count();
    loop {
        let before = t.len();
        t = t.trim_end_matches(['.', ',', ';', '。', '、']).trim_end();
        if angled {
            t = t.trim_end_matches('>').trim_end();
        }
        if closes > opens {
            if let Some(s) = t.strip_suffix(')') {
                t = s;
                closes -= 1;
            }
        }
        if t.len() == before {
            return t;
        }
    }
}

/// 大小を問わずに前置きを外す（`str::get` = 前置きの長さが字の境目でなくても panic しない）
fn strip_prefix_ci<'a>(t: &'a str, prefix: &str) -> Option<&'a str> {
    t.get(..prefix.len()).filter(|h| h.eq_ignore_ascii_case(prefix)).and_then(|_| t.get(prefix.len()..))
}

/// `resolve` の取得先（本番 = `NET`。テストはネットを使わない関数に差し替える = 分岐は同じ `resolve_with` を通る）
struct Sources {
    find_pmid_by_doi: fn(&str) -> Result<Option<String>>,
    fetch_by_pmid: fn(&str) -> Result<Resolved>,
    fetch_by_doi: fn(&str) -> Result<Resolved>,
    fetch_isho: fn(&str) -> Result<Resolved>,
}

const NET: Sources = Sources {
    find_pmid_by_doi: pubmed::find_pmid_by_doi,
    fetch_by_pmid: pubmed::fetch_by_pmid,
    fetch_by_doi: crossref::fetch_by_doi,
    fetch_isho: isho::fetch,
};

/// 書誌解決: PMID → PubMed efetch。DOI → PubMed 照合を先行（abstract/MeSH が濃い）、
/// 非収載なら doi.org content negotiation（Crossref/DataCite。医書.jp は公式 RIS）へ fallback。
/// PubMed の照合そのものが失敗した（429 の再試行切れ・NCBI 障害）ときも doi.org へ落ちるが、非収載とは分けて
/// `warnings` に理由を残し（stderr にも出す）、doi.org も失敗したら最終エラー文に PubMed の理由を連結する
pub fn resolve(input: &AddInput) -> Result<Resolved> {
    resolve_with(&NET, input)
}

fn resolve_with(net: &Sources, input: &AddInput) -> Result<Resolved> {
    let d = match input {
        AddInput::Pmid(p) => return (net.fetch_by_pmid)(p),
        AddInput::Doi(d) => d,
    };
    // Ok(None) = PubMed 非収載（警告なし）。Err = 照合の失敗 = 収載かどうか分からない
    let pubmed_err = match (net.find_pmid_by_doi)(d) {
        Ok(Some(pmid)) => return (net.fetch_by_pmid)(&pmid),
        Ok(None) => None,
        Err(e) => {
            // connectd のログ・GUI の stderr・enrich / refresh の裏経路にも残す（呼び手が warnings を見なくても辿れる）
            eprintln!("resolver: DOI {d}: PubMed の照合に失敗 → doi.org へ: {e}");
            Some(e)
        }
    };
    let fallback = match (net.fetch_by_doi)(d) {
        Ok(resolved) => Ok(resolved),
        Err(primary) if isho::canonical_doi(d).is_some() => (net.fetch_isho)(d)
            .map_err(|fallback| CoreError::Http(format!("{primary} / {fallback}"))),
        Err(error) => Err(error),
    };
    let Some(pe) = pubmed_err else { return fallback };
    match fallback {
        Ok(mut r) => {
            let by = if r.source == "isho-ris" { "医書.jp" } else { "doi.org" };
            // 利用者向けの 1 文なので理由は短く（URL を含む全文は上の eprintln だけ）。再取得の入口は今は CLI だけ
            r.warnings.push(format!(
                "PubMed の照合に失敗（{}）→ {by} の書誌で代用（PMID・抄録・MeSH・撤回は未確認。後で再取得 = CLI の openref refresh）",
                short_reason(&pe)
            ));
            Ok(r)
        }
        Err(e) => Err(CoreError::Http(format!("PubMed の照合に失敗（{pe}）/ doi.org でも解決できません（{e}）"))),
    }
}

/// 通信の失敗を利用者向けの短い理由にする（ureq のエラー文 = 「<what>: <URL>: status code N」「<what>: <URL>: Connection Failed: …」）。
/// connectd の `/capture/save` も Crossref 検索の失敗の理由（要確認の import_note）に使う
pub fn short_reason(e: &CoreError) -> String {
    let CoreError::Http(m) = e else {
        return match e {
            CoreError::Json(_) | CoreError::Parse(_) => "応答を読めない".into(),
            other => other.to_string(),
        };
    };
    if let Some(code) = regex::Regex::new(r"status code (\d{3})").unwrap().captures(m) {
        return match &code[1] {
            "429" => "HTTP 429・再試行切れ".into(),
            c => format!("HTTP {c}"),
        };
    }
    for (needle, why) in [("Dns Failed", "名前解決できない"), ("timed out", "時間切れ"), ("Connection Failed", "接続できない")] {
        if m.contains(needle) {
            return why.into();
        }
    }
    // 想定外の形: URL だけ落として短く
    let s = regex::Regex::new(r"https?://\S*[^\s:]").unwrap().replace_all(m, "…");
    crate::model::truncate_chars(s.trim(), 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs() {
        assert_eq!(
            parse_input("36804602").unwrap(),
            AddInput::Pmid("36804602".into())
        );
        assert_eq!(
            parse_input("https://pubmed.ncbi.nlm.nih.gov/36804602/").unwrap(),
            AddInput::Pmid("36804602".into())
        );
        assert_eq!(
            parse_input("PMID: 12345").unwrap(),
            AddInput::Pmid("12345".into())
        );
        assert_eq!(
            parse_input("10.1053/j.gastro.2023.02.012").unwrap(),
            AddInput::Doi("10.1053/j.gastro.2023.02.012".into())
        );
        assert_eq!(
            parse_input("https://doi.org/10.1148/rg.230216").unwrap(),
            AddInput::Doi("10.1148/rg.230216".into())
        );
        // `doi:` の前置き（大小・空白を問わない・後ろの DOI の大小は保つ = 素の DOI と同じ）
        for raw in ["doi:10.1148/rg.230216", "DOI: 10.1148/rg.230216", " Doi:10.1148/rg.230216 "] {
            assert_eq!(parse_input(raw).unwrap(), AddInput::Doi("10.1148/rg.230216".into()), "{raw:?}");
        }
        assert_eq!(parse_input("doi:10.1148/RG.230216").unwrap(), AddInput::Doi("10.1148/RG.230216".into()));
        for raw in ["doi:", "doi: hello", "doi:10.1148", "doi:36804602", "ドイ:10.1/x"] {
            assert!(parse_input(raw).is_err(), "{raw:?}");
        }
        assert!(parse_input("hello world").is_err());
        // 誌面 URL は未対応（doi.org を含まない URL）
        assert!(parse_input("https://www.ajronline.org/doi/10.2214/AJR.24.31234").is_err());
    }

    const WORD_ERR: &str = "PMID / DOI / PubMed URL / doi.org URL として解釈できません: ";
    const URL_ERR: &str = "誌面 URL からの抽出は未対応です。PMID / DOI / PubMed URL / doi.org URL を入力してください: ";

    /// 一覧の追加欄・CLI・MCP・Note の照合と登録が同じ読み方をする（前処理・前置きと host の大小・doi.org の URL の後ろ）。
    /// 食い違った行を全部並べてから落とす
    #[test]
    fn inputs_read_the_same_everywhere() {
        let doi = |s: &str| Ok(AddInput::Doi(s.into()));
        let pmid = |s: &str| Ok(AddInput::Pmid(s.into()));
        let err = |prefix: &'static str| Err(prefix);
        let rows: Vec<(&str, std::result::Result<AddInput, &str>)> = vec![
            // 前置きと中身が食い違う入力は、もう一方として読まない
            ("doi:36804602", err(WORD_ERR)),
            ("pmid: 10.1/x", err(WORD_ERR)),
            ("Pmid:", err(WORD_ERR)),
            // 前置きの後ろも素の数字・素の DOI・URL として読み、前置きと同じ種類になるときだけ採る（前置きは 1 段だけ）
            ("doi: https://doi.org/10.1148/radiol.2020200230", doi("10.1148/radiol.2020200230")),
            ("doi: https://doi.org/10.1/a", doi("10.1/a")),
            ("DOI:https://dx.doi.org/10.1%2Fa?x#y", doi("10.1/a")),
            ("pmid: https://pubmed.ncbi.nlm.nih.gov/123/", pmid("123")),
            ("doi: https://pubmed.ncbi.nlm.nih.gov/123/", err(WORD_ERR)),
            ("pmid: https://doi.org/10.1/a", err(WORD_ERR)),
            ("doi: https://example.com/10.1/a", err(WORD_ERR)),
            ("doi:doi:10.1/a", err(WORD_ERR)),
            ("pmid:pmid:123", err(WORD_ERR)),
            // host を見る（URL のどこかにある doi.org/ の字の並びを DOI と読まない）
            ("https://example.com/?x=doi.org/10.1/a", err(URL_ERR)),
            ("https://notdoi.org/10.1/a", err(URL_ERR)),
            ("https://doi.org@example.com/10.1/a", err(URL_ERR)),
            // `/` の無い DOI は通さない
            ("https://doi.org/10.1148", err(URL_ERR)),
            ("https://doi.org/10.1148/", err(URL_ERR)),
            ("https://doi.org/10.1148%2F", err(URL_ERR)),
            // doi.org の URL: `?` `#` から後ろを落とし、`%xx` を戻す・scheme と host の大小を問わない
            ("https://doi.org/10.1/a?utm=x#y", doi("10.1/a")),
            ("HTTPS://DX.DOI.ORG/10.1000%2FABC-1", doi("10.1000/ABC-1")),
            ("https://doi.org/10.1/%E3%81%82", doi("10.1/あ")),
            ("https://doi.org/10.1/%zz%", doi("10.1/%zz%")),
            // 戻すと UTF-8 にならない `%xx` は戻さない（U+FFFD を DOI に入れない）
            ("https://doi.org/10.1/%FF", doi("10.1/%FF")),
            ("https://doi.org/10.1/%E3%81?x", doi("10.1/%E3%81")),
            // 戻した `%20` `%0A` は DOI の端の空白 = 落としてから末尾の `/` を外す
            ("https://doi.org/10.1148/radiol.2020200230%20", doi("10.1148/radiol.2020200230")),
            ("https://doi.org/10.1148/radiol.2020200230%0A", doi("10.1148/radiol.2020200230")),
            ("https://doi.org/10.1/a/%20", doi("10.1/a")),
            // 素の DOI の字は変えない（SICI 形 = 途中の `;` `<` `>`・末尾の `#`・`?` `%` も）
            (
                "10.1002/(SICI)1096-9071(199601)48:1<53::AID-JMV9>3.0.CO;2-K",
                doi("10.1002/(SICI)1096-9071(199601)48:1<53::AID-JMV9>3.0.CO;2-K"),
            ),
            (
                "10.1002/(SICI)1097-4636(199706)35:4<429::AID-JBM5>3.0.CO;2-#",
                doi("10.1002/(SICI)1097-4636(199706)35:4<429::AID-JBM5>3.0.CO;2-#"),
            ),
            ("10.1/a?b=1%2F#c", doi("10.1/a?b=1%2F#c")),
            // 前処理: 空白・`<>`・文の終わりの句読点・開きより多い `)`（DOI の中の括弧は残す）
            ("  https://doi.org/10.1000%2FABC-1?utm=x#top ", doi("10.1000/ABC-1")),
            ("https://dx.doi.org/10.1000/abc-1#frag", doi("10.1000/abc-1")),
            ("<https://doi.org/10.1000/abc-1>", doi("10.1000/abc-1")),
            ("<https://doi.org/10.1/a>.", doi("10.1/a")),
            ("<10.1/a>,", doi("10.1/a")),
            ("doi: 10.1000/abc-1", doi("10.1000/abc-1")),
            ("DOI:10.1000/abc-1", doi("10.1000/abc-1")),
            ("https://pubmed.ncbi.nlm.nih.gov/123456/?from=x", pmid("123456")),
            ("liver", err(WORD_ERR)),
            ("HTTPS://DOI.ORG/10.1000/ABC-1", doi("10.1000/ABC-1")),
            ("https://Pubmed.NCBI.nlm.nih.gov/123456/", pmid("123456")),
            ("Pmid: 123456", pmid("123456")),
            ("10.1000/abc-1.", doi("10.1000/abc-1")),
            ("10.1/a;", doi("10.1/a")),
            ("10.1/a(b)", doi("10.1/a(b)")),
            // `<` で始まらない入力は、句読点の内側の `>` を外さない
            ("10.1/a>.", doi("10.1/a>")),
            ("（https://doi.org/10.1000/abc-1）。", err(WORD_ERR)),
            ("https://doi.org/10.1016/S0140-6736(20)30183-5).", doi("10.1016/S0140-6736(20)30183-5")),
            ("10.1016/S0140-6736(20)30183-5", doi("10.1016/S0140-6736(20)30183-5")),
            ("(PMID: 123456)、", err(WORD_ERR)),
            ("日本語の題名", err(WORD_ERR)),
            ("é: x", err(WORD_ERR)),
            ("ドイ:", err(WORD_ERR)),
        ];
        let mut wrong = Vec::new();
        for (raw, want) in rows {
            let got = parse_input(raw);
            let same = match (&got, &want) {
                (Ok(g), Ok(w)) => g == w,
                (Err(CoreError::BadInput(m)), Err(p)) => m.starts_with(p),
                _ => false,
            };
            if !same {
                wrong.push(format!("{raw:?}: {got:?}・期待 {want:?}"));
            }
        }
        assert!(wrong.is_empty(), "読み違い {} 件:\n{}", wrong.len(), wrong.join("\n"));
        // エラーの文の後ろは前処理の後の入力
        let msg = |raw: &str| parse_input(raw).unwrap_err().to_string();
        assert!(msg("doi:36804602").ends_with(&format!("{WORD_ERR}doi:36804602")));
        assert!(msg(" <https://example.com/x> ").ends_with(&format!("{URL_ERR}https://example.com/x")));
        assert!(msg("https://example.com/x). ").ends_with(&format!("{URL_ERR}https://example.com/x")));
    }

    /// 字の切り出しで panic しない（非 ASCII・絵文字・壊れた `%`・とても長い入力）
    #[test]
    fn odd_inputs_do_not_panic() {
        let long = "a".repeat(100_000);
        let odd = [
            String::new(), " ".into(), "<".into(), ">".into(), "<>".into(), ")".into(), ".".into(), "。".into(),
            "😀".into(), "😀)".into(), "doi:😀".into(), "pmid:😀".into(), "ｄｏｉ:10.1/x".into(), "é:".into(),
            "https://".into(), "https://😀".into(), "https://😀/10.1/a".into(), "https://doi.org".into(),
            "https://doi.org/".into(), "https://doi.org/%".into(), "https://doi.org/10.1/%E3%8".into(),
            "https://doi.org/10.1/%FF".into(), "https://pubmed.ncbi.nlm.nih.gov/".into(), "httpś://doi.org/10.1/a".into(),
            ")".repeat(100_000), format!("{}.", "(".repeat(100_000)), format!("https://doi.org/10.1/{}", "%".repeat(100_000)),
            format!("😀{long}"),
        ];
        for raw in &odd {
            let _ = parse_input(raw);
        }
        // 長い PMID / DOI もそのまま読める（assert_eq! でなく assert! = 落ちたときに 10 万字の値を並べない）
        assert!(parse_input(&"1".repeat(100_000)).unwrap() == AddInput::Pmid("1".repeat(100_000)), "長い PMID");
        assert!(parse_input(&format!("10.1/{long}")).unwrap() == AddInput::Doi(format!("10.1/{long}")), "長い DOI");
        let parens = format!("10.1/{long}{}", ")".repeat(100_000));
        assert!(parse_input(&parens).unwrap() == AddInput::Doi(format!("10.1/{long}")), "長い DOI の末尾の釣り合わない `)`");
        for raw in ["", "  ", "<>", ".", " 。、 "] {
            assert!(matches!(parse_input(raw), Err(CoreError::BadInput(m)) if m == "空入力"), "{raw:?}");
        }
    }

    // ---- resolve_with: DOI 経路の分岐（ネットなし）----

    fn fake(source: &'static str) -> Result<Resolved> {
        Ok(Resolved { csl: serde_json::json!({ "title": source }), retracted: None, source, warnings: vec![] })
    }
    fn pubmed_ok(_: &str) -> Result<Resolved> {
        fake("pubmed")
    }
    fn doi_ok(_: &str) -> Result<Resolved> {
        fake("doi.org")
    }
    fn doi_down(_: &str) -> Result<Resolved> {
        Err(CoreError::Http("doi.org negotiation (x): status code 503".into()))
    }
    fn isho_ok(_: &str) -> Result<Resolved> {
        fake("isho-ris")
    }
    fn not_called(d: &str) -> Result<Resolved> {
        panic!("呼ばれないはず: {d}")
    }
    fn esearch_429(_: &str) -> Result<Option<String>> {
        Err(CoreError::Http("esearch: status code 429".into()))
    }
    const DOI: &str = "10.1148/rg.230216";

    fn net(
        find: fn(&str) -> Result<Option<String>>,
        by_pmid: fn(&str) -> Result<Resolved>,
        by_doi: fn(&str) -> Result<Resolved>,
    ) -> Sources {
        Sources { find_pmid_by_doi: find, fetch_by_pmid: by_pmid, fetch_by_doi: by_doi, fetch_isho: not_called }
    }

    #[test]
    fn doi_on_pubmed_has_no_warning() {
        let n = net(|_| Ok(Some("36804602".into())), pubmed_ok, not_called);
        let r = resolve_with(&n, &AddInput::Doi(DOI.into())).unwrap();
        assert_eq!((r.source, r.warnings.len()), ("pubmed", 0));
    }

    #[test]
    fn doi_not_on_pubmed_falls_back_without_warning() {
        let n = net(|_| Ok(None), not_called, doi_ok);
        let r = resolve_with(&n, &AddInput::Doi(DOI.into())).unwrap();
        assert_eq!(r.source, "doi.org");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    #[test]
    fn pubmed_failure_falls_back_with_warning() {
        let n = net(esearch_429, not_called, doi_ok);
        let r = resolve_with(&n, &AddInput::Doi(DOI.into())).unwrap();
        assert_eq!(r.source, "doi.org");
        assert_eq!(
            r.warnings,
            vec!["PubMed の照合に失敗（HTTP 429・再試行切れ）→ doi.org の書誌で代用（PMID・抄録・MeSH・撤回は未確認。後で再取得 = CLI の openref refresh）".to_string()]
        );
    }

    #[test]
    fn pubmed_failure_with_isho_fallback_names_isho() {
        let n = Sources { find_pmid_by_doi: esearch_429, fetch_by_pmid: not_called, fetch_by_doi: doi_down, fetch_isho: isho_ok };
        let r = resolve_with(&n, &AddInput::Doi("10.18885/CI.0000001234".into())).unwrap();
        assert_eq!(r.source, "isho-ris");
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("→ 医書.jp の書誌で代用"), "{:?}", r.warnings);
    }

    #[test]
    fn both_failures_are_in_the_error() {
        let n = net(esearch_429, not_called, doi_down);
        let e = resolve_with(&n, &AddInput::Doi(DOI.into())).err().unwrap().to_string();
        assert_eq!(
            e,
            "HTTP error: PubMed の照合に失敗（HTTP error: esearch: status code 429）/ doi.org でも解決できません（HTTP error: doi.org negotiation (x): status code 503）"
        );
        // 非収載 + doi.org の失敗は今までどおり doi.org のエラーだけ
        let n = net(|_| Ok(None), not_called, doi_down);
        let e = resolve_with(&n, &AddInput::Doi(DOI.into())).err().unwrap().to_string();
        assert_eq!(e, "HTTP error: doi.org negotiation (x): status code 503");
    }

    /// 警告の理由は URL を含まない短い語（実物の ureq のエラー文で）
    #[test]
    fn short_reason_drops_urls() {
        let url = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi?db=pubmed&term=%2210.1148%2Fx%22%5BDOI%5D&retmode=json&tool=openref";
        let http = |m: String| CoreError::Http(m);
        assert_eq!(short_reason(&http(format!("esearch: {url}: status code 429"))), "HTTP 429・再試行切れ");
        assert_eq!(short_reason(&http(format!("esearch: {url}: status code 503"))), "HTTP 503");
        assert_eq!(
            short_reason(&http(format!("esearch: {url}: Connection Failed: Connect error: Operation not permitted (os error 1)"))),
            "接続できない"
        );
        assert_eq!(short_reason(&http(format!("esearch: {url}: Dns Failed: resolve dns name"))), "名前解決できない");
        assert_eq!(short_reason(&http(format!("esearch: {url}: Network Error: timed out reading response"))), "時間切れ");
        assert_eq!(short_reason(&http(format!("esearch: {url}: Too Many Redirects"))), "esearch: …: Too Many Redirects");
        let json = serde_json::from_str::<Value>("{").unwrap_err();
        assert_eq!(short_reason(&CoreError::Json(json)), "応答を読めない");
    }

    #[test]
    fn pmid_goes_straight_to_pubmed() {
        let n = net(|_| panic!("esearch は呼ばない"), pubmed_ok, not_called);
        let r = resolve_with(&n, &AddInput::Pmid("1".into())).unwrap();
        assert_eq!((r.source, r.warnings.len()), ("pubmed", 0));
    }
}
