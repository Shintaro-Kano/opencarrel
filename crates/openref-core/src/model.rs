use serde_json::Value;

/// items の 1 行。GUI（Tauri）は search::ItemDetail の中でそのまま JSON にする（camelCase）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemRow {
    pub id: i64,
    pub key: String,
    pub csl: Value,
    pub starred: bool,
    pub date_added: String,
}

/// CSL-JSON の文字列フィールドを引く
pub fn s<'a>(csl: &'a Value, key: &str) -> Option<&'a str> {
    csl.get(key).and_then(|v| v.as_str())
}

/// DOI の前に付きうる接頭辞（URL 形と `doi:`）。照合用の SQL 索引（`identity::identifier_sql`）も
/// この表から式を作る = 足すと既存 DB の索引の式とずれる（索引が使われなくなる）。
pub const DOI_PREFIXES: [&str; 5] = [
    "https://doi.org/",
    "http://doi.org/",
    "https://dx.doi.org/",
    "http://dx.doi.org/",
    "doi:",
];

/// DOI の表記を揃える（保存・照合の共通形）: 前後の空白を除いて小文字にし、`DOI_PREFIXES` を 1 つだけ剥がし、
/// もう一度空白を除く。妥当性は見ない（`10.` で始まるか等は `identity::doi`）。`%` の URL エンコードは
/// 復号しない（SQL 側の索引の式と同じ結果にするため）。
pub fn normalize_doi(s: &str) -> String {
    let raw = s.trim().to_lowercase();
    DOI_PREFIXES
        .iter()
        .find_map(|prefix| raw.strip_prefix(prefix))
        .unwrap_or(&raw)
        .trim()
        .to_string()
}

/// 保存する DOI の形: `normalize_doi` を変わらなくなるまで繰り返す（`https://doi.org/https://doi.org/10.x` → `10.x`）。
/// 保存値は BibTeX・Word の引用にそのまま出るので接頭辞を残さない。照合（SQL の索引と同じ式）は `normalize_doi` の 1 回のまま。
pub fn normalize_doi_for_storage(s: &str) -> String {
    let mut d = normalize_doi(s);
    loop {
        let next = normalize_doi(&d);
        if next == d {
            return d;
        }
        d = next;
    }
}

/// 題名に混じる JATS/HTML マークアップ（Crossref は `<scp>`・`<sup>`・`<sub>`・`<i>` を生で返す）を剥がし、
/// 実体参照（名前付き・数値 `&#8211;` `&#x2013;`）を戻し、空白を畳む。**比較・表示用**（pdfingest の題名ガード、
/// popup の表示）。保存する CSL 題名には掛けない（`<i>` `<sup>` `<sub>` は citeproc が書式として使う = Crossref の文字列をそのまま保存する）。
/// - `</sup>` `</sub>` 直後の改行入り空白は、続く文字が英大文字なら詰める（Crossref の整形改行
///   "Protocol for\n <sup>18</sup>\n F-PSMA" → "Protocol for 18F-PSMA"。同位体・元素記号は大文字で後続語に密着する一方、
///   "CO<sub>2</sub>\n uptake" のような語境界は小文字で始まるので空白を残す）
/// - 復号はタグ除去の後（`&lt;i&gt;` を生タグにしない）
pub fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut tag = String::new();
    let mut in_tag = false;
    let mut after_supsub = false;
    while let Some(c) = chars.next() {
        if in_tag {
            if c == '>' {
                in_tag = false;
                let t = tag.trim().to_lowercase();
                after_supsub = t == "/sup" || t == "/sub";
                tag.clear();
            } else {
                tag.push(c);
            }
            continue;
        }
        if c == '<' {
            in_tag = true;
            continue;
        }
        if c.is_whitespace() {
            let mut run = String::from(c);
            while let Some(&n) = chars.peek() {
                if n.is_whitespace() {
                    run.push(n);
                    chars.next();
                } else {
                    break;
                }
            }
            let next_upper = chars.peek().map(|n| n.is_ascii_uppercase()).unwrap_or(false);
            if !(after_supsub && run.contains('\n') && next_upper) {
                out.push(' ');
            }
            after_supsub = false;
            continue;
        }
        after_supsub = false;
        out.push(c);
    }
    let out = decode_entities(&out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 名前付き実体参照（`amp`・`lt`・`gt`・`quot`・`apos`・`nbsp` → 空白）と数値参照を復号する
pub fn decode_entities(s: &str) -> String {
    decode_refs(s, true)
}

/// XML / HTML の属性の値の復号: [`decode_entities`] から `&nbsp;` を除いた物（`&nbsp;` はそのまま残る）
pub fn decode_xml_entities(s: &str) -> String {
    decode_refs(s, false)
}

/// 実体参照の復号の本体。`;` を探すのは `&` から 11 バイトの中だけ（`;` は ASCII = バイトで探しても字の途中で切らない）=
/// `;` の無い `&` が並んでも入力の長さに比例した時間で終わる。表に無い物・数にならない物は `&` を 1 つ出して次の字から読む
fn decode_refs(s: &str, nbsp: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let window = &tail.as_bytes()[..tail.len().min(11)];
        let decoded = window.iter().position(|&b| b == b';').and_then(|semi| {
            let c = match &tail[1..semi] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" if nbsp => ' ',
                ent => ent
                    .strip_prefix('#')
                    .and_then(|n| match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse::<u32>().ok(),
                    })
                    .and_then(char::from_u32)?,
            };
            Some((c, semi))
        });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn year(csl: &Value) -> Option<i64> {
    csl.get("issued")?
        .get("date-parts")?
        .get(0)?
        .get(0)?
        .as_i64()
}

pub fn authors(csl: &Value) -> Vec<String> {
    csl.get("author")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .map(|a| {
                    if let Some(l) = a.get("literal").and_then(|v| v.as_str()) {
                        l.to_string()
                    } else {
                        let fam = a.get("family").and_then(|v| v.as_str()).unwrap_or("");
                        let giv = a.get("given").and_then(|v| v.as_str()).unwrap_or("");
                        if giv.is_empty() {
                            fam.to_string()
                        } else {
                            format!("{fam} {giv}")
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 誌名の正規化キー（journal_keys テーブルと誌名チップの照合に使う）。
/// NFKC → 小文字 → 英数字(Unicode)以外は空白 → 連続空白を 1 つ → 先頭の "the " を除去。
/// 実際の書誌で見られる表記ゆれをすべて同じキーに畳む:
///   "Abdom. Radiol. (NY)"（Paperpile）/ "Abdom Radiol (NY)"（PubMed）→ "abdom radiol ny"
///   "Radiographics : a review …, Inc" / "Radiographics: A Review …, Inc" → 同一
///   "Abdominal Radiology (New York)" / "Abdominal radiology (New York)" → 同一
pub fn journal_norm(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let folded: String = s.nfkc().collect::<String>().to_lowercase();
    let mut out = String::with_capacity(folded.len());
    let mut pending_space = false;
    for ch in folded.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        } else {
            pending_space = true;
        }
    }
    match out.strip_prefix("the ") {
        Some(rest) => rest.to_string(),
        None => out,
    }
}

/// item の誌名識別キー群（journal_keys に格納）。同じキーを 1 つでも共有する item 同士を同一誌とみなし、
/// 検索時に推移的に束ねる（print/electronic ISSN の違いは誌名キー経由で、short の有無は full キー経由で繋がる）:
///   "issn:2366-004X"（ISSN は文字列 / 配列 / 区切り文字列のいずれも受ける）
///   "t:<journal_norm(container-title)>"  "t:<journal_norm(container-title-short)>"
pub fn journal_keys(csl: &Value) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut push = |k: String| {
        if !keys.contains(&k) {
            keys.push(k);
        }
    };
    let mut issns: Vec<String> = Vec::new();
    match csl.get("ISSN") {
        Some(Value::String(v)) => issns.push(v.clone()),
        Some(Value::Array(arr)) => issns.extend(arr.iter().filter_map(|v| v.as_str()).map(str::to_string)),
        _ => {}
    }
    for raw in issns {
        for part in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
            let v: String = part.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>().to_uppercase();
            if v.len() >= 8 {
                push(format!("issn:{v}"));
            }
        }
    }
    for field in ["container-title", "container-title-short"] {
        if let Some(t) = s(csl, field) {
            let n = journal_norm(t);
            if !n.is_empty() {
                push(format!("t:{n}"));
            }
        }
    }
    keys
}

/// 筆頭著者の given（著者チップのラベル "Family G" と頭文字絞込に使う）。literal 著者や欠損は None
pub fn first_author_given(csl: &Value) -> Option<String> {
    csl.get("author")
        .and_then(|a| a.as_array())
        .and_then(|arr| arr.first())
        .and_then(|a| a.get("given"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
}

pub fn first_author_family(csl: &Value) -> String {
    csl.get("author")
        .and_then(|a| a.as_array())
        .and_then(|arr| arr.first())
        .map(|a| {
            a.get("family")
                .or_else(|| a.get("literal"))
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string()
        })
        .unwrap_or_else(|| "?".to_string())
}

/// CJK（漢字・かな・半角カナ）判定
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF       // ひらがな・カタカナ
        | 0x3400..=0x4DBF     // CJK 拡張 A
        | 0x4E00..=0x9FFF     // CJK 統合漢字
        | 0xF900..=0xFAFF     // CJK 互換漢字
        | 0xFF66..=0xFF9D     // 半角カナ
        | 0x3005              // 々
    )
}

pub fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

/// CJK 文字を 1 文字 1 トークンに分かち書きする（FTS の cjk 列・query 前処理の共通変換）。
/// 例: "小児の胆道疾患" → "小 児 の 胆 道 疾 患"、"MRI検査" → "MRI 検 査"。
/// index 側と query 側で同じ変換を使うことで、unicode61 のままCJK部分一致（phrase）を成立させる。
pub fn cjk_spaced(s: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut run = String::new();
    for c in s.chars() {
        if is_cjk(c) {
            if !run.is_empty() {
                out.push(std::mem::take(&mut run));
            }
            out.push(c.to_string());
        } else if c.is_whitespace() {
            if !run.is_empty() {
                out.push(std::mem::take(&mut run));
            }
        } else {
            run.push(c);
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out.join(" ")
}

/// char 単位の安全な切り詰め（末尾 …）
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let t: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `;` の無い `&` が並んでも（末尾にだけ `;` があっても）入力の長さに比例した時間で終わる（結果は入力のまま）。
    /// 1 回の呼び出しごとに測る（`;` を残り全部から探すと 1 回で数秒かかる大きさ）
    #[test]
    fn decode_refs_is_linear_in_bare_ampersands() {
        let bare = "&".repeat(500_000);
        let semi = format!("{bare};");
        let entrances: [(&str, fn(&str) -> String); 2] = [("decode_entities", decode_entities), ("decode_xml_entities", decode_xml_entities)];
        for s in [&bare, &semi] {
            for (name, f) in entrances {
                let t = std::time::Instant::now();
                let out = f(s);
                let took = t.elapsed();
                assert_eq!(out, *s, "{name}");
                assert!(took < std::time::Duration::from_secs(1), "{name} 末尾の ; {}: {took:?}", s.ends_with(';'));
            }
        }
    }

    /// 2 つの入口の表: 違うのは `&nbsp;` だけ。`;` は `&` を 0 として位置 10 まで（11 は見ない）・窓の端が字の途中でも panic しない
    #[test]
    fn decode_refs_table_for_both_entrances() {
        for (input, want) in [
            ("a=1&b=2&amp;c=3", "a=1&b=2&c=3"),
            ("&unknown;&amp;", "&unknown;&"),
            ("&amp", "&amp"),
            ("&#39;", "'"),
            ("&#x2F;", "/"),
            ("&#x0000041;", "A"),
            ("&#x00000041;", "&#x00000041;"),
            ("&#xD800;", "&#xD800;"),
            ("&日本語;&amp;", "&日本語;&"),
            ("&あいうえお", "&あいうえお"),
            ("&#x41;日本", "A日本"),
            ("&lt;&gt;&quot;&apos;", "<>\"'"),
            ("&#+65;", "A"),
        ] {
            assert_eq!(decode_entities(input), want, "decode_entities {input:?}");
            assert_eq!(decode_xml_entities(input), want, "decode_xml_entities {input:?}");
        }
        assert_eq!(decode_entities("a&nbsp;b"), "a b");
        assert_eq!(decode_xml_entities("a&nbsp;b"), "a&nbsp;b");
    }

    /// 突き合わせの正: 以前の `decode_entities`（strip_markup の入口）の写し
    fn reference_model(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            let Some(semi) = tail.find(';').filter(|&k| k <= 10) else {
                out.push('&');
                rest = &tail[1..];
                continue;
            };
            let ent = &tail[1..semi];
            let decoded: Option<String> = match ent {
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "quot" => Some("\"".into()),
                "apos" | "#39" => Some("'".into()),
                "nbsp" => Some(" ".into()),
                _ => ent
                    .strip_prefix('#')
                    .and_then(|n| {
                        n.strip_prefix('x')
                            .or_else(|| n.strip_prefix('X'))
                            .map(|h| u32::from_str_radix(h, 16).ok())
                            .unwrap_or_else(|| n.parse::<u32>().ok())
                    })
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
            };
            match decoded {
                Some(d) => {
                    out.push_str(&d);
                    rest = &tail[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// 突き合わせの正: 以前の pdffetch の属性の値の復号（`nbsp` なし）の写し
    fn reference_pdffetch(s: &str) -> String {
        if !s.contains('&') {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            let Some(end) = tail.find(';').filter(|&e| e <= 10) else {
                out.push('&');
                rest = &tail[1..];
                continue;
            };
            let ent = &tail[1..end];
            let decoded = match ent {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                _ => ent
                    .strip_prefix('#')
                    .and_then(|n| {
                        if let Some(h) = n.strip_prefix(['x', 'X']) {
                            u32::from_str_radix(h, 16).ok()
                        } else {
                            n.parse::<u32>().ok()
                        }
                    })
                    .and_then(char::from_u32),
            };
            match decoded {
                Some(c) => {
                    out.push(c);
                    rest = &tail[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn assert_same_as_reference(s: &str) {
        assert_eq!(decode_entities(s), reference_model(s), "decode_entities {s:?}");
        assert_eq!(decode_xml_entities(s), reference_pdffetch(s), "decode_xml_entities {s:?}");
    }

    /// 短い字の列の全数: `&` `;` `#` `x` `X` `+` 数字・英字・和字から長さ 0〜6
    #[test]
    fn decode_refs_matches_reference_on_all_short_strings() {
        const ALPHABET: [char; 10] = ['&', ';', '#', 'x', 'X', '+', '4', '1', 'a', '日'];
        let mut count = 0usize;
        let mut s = String::new();
        fn walk(s: &mut String, left: usize, count: &mut usize) {
            assert_same_as_reference(s);
            *count += 1;
            if left == 0 {
                return;
            }
            for c in ALPHABET {
                s.push(c);
                walk(s, left - 1, count);
                s.pop();
            }
        }
        walk(&mut s, 6, &mut count);
        assert_eq!(count, (0..=6).map(|k| 10usize.pow(k)).sum::<usize>());
    }

    /// 11 バイトの窓の境目: `&` + 頭（`#`・`#x` ほか）+ 詰め物（ASCII・2 / 3 / 4 バイトの字・0 埋めの数字）+ `;` の有無 + 後ろの字
    #[test]
    fn decode_refs_matches_reference_at_window_edge() {
        let heads = ["", "#", "#x", "#X", "#+", "amp", "nbsp"];
        let pieces = ["a", "0", "é", "日", "𝄞"];
        let digits = ["", "41", "65", "D800", "10FFFF", "110000", "1F600"];
        let tails = ["", "x", "&amp;", "日", ";"];
        let mut pads: Vec<String> = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..5 {
            let next: Vec<String> = frontier.iter().flat_map(|p| pieces.iter().map(move |c| format!("{p}{c}"))).collect();
            pads.extend(next.iter().cloned());
            frontier = next;
        }
        for k in 0..=14 {
            for d in digits {
                pads.push(format!("{}{d}", "0".repeat(k)));
            }
        }
        let (mut count, mut semi_at, mut cut_mid_char) = (0usize, std::collections::BTreeSet::new(), false);
        for h in heads {
            for p in &pads {
                for semi in ["", ";"] {
                    for t in tails {
                        let s = format!("&{h}{p}{semi}{t}");
                        assert_same_as_reference(&s);
                        count += 1;
                        if let Some(k) = s.find(';') {
                            semi_at.insert(k);
                        }
                        cut_mid_char |= s.len() > 11 && !s.is_char_boundary(11);
                    }
                }
            }
        }
        assert!([9, 10, 11, 12].iter().all(|k| semi_at.contains(k)), "{semi_at:?}");
        assert!(cut_mid_char);
        assert!(count > 100_000, "{count}");
    }

    #[test]
    fn normalize_doi_strips_one_prefix_case_and_whitespace() {
        // 接頭辞の全種・大小・前後の空白（接頭辞の後ろの空白も）
        for raw in [
            "10.1148/RG.230216",
            " 10.1148/rg.230216\n",
            "https://doi.org/10.1148/rg.230216",
            "HTTPS://DOI.ORG/10.1148/RG.230216",
            "http://doi.org/10.1148/rg.230216",
            "https://dx.doi.org/10.1148/rg.230216",
            "http://dx.doi.org/10.1148/rg.230216",
            "doi:10.1148/rg.230216",
            "DOI: 10.1148/rg.230216",
            "\tdoi:  10.1148/rg.230216 ",
        ] {
            assert_eq!(normalize_doi(raw), "10.1148/rg.230216", "{raw:?}");
        }
        // 剥がすのは 1 つだけ（SQL の索引の式と同じ）・URL エンコードは復号しない・表に無い接頭辞は残す・妥当性は見ない
        assert_eq!(normalize_doi("https://doi.org/doi:10.1/x"), "doi:10.1/x");
        assert_eq!(normalize_doi("https://doi.org/10.1002%2FABC"), "10.1002%2fabc");
        assert_eq!(normalize_doi("https://www.doi.org/10.1/x"), "https://www.doi.org/10.1/x");
        assert_eq!(normalize_doi("doi:"), "");
        assert_eq!(normalize_doi("not a doi"), "not a doi");
    }

    #[test]
    fn normalize_doi_for_storage_strips_until_fixed_point() {
        for raw in [
            "https://doi.org/https://doi.org/10.1148/RG.230216",
            "https://doi.org/http://dx.doi.org/doi: 10.1148/rg.230216",
            "doi:https://doi.org/10.1148/rg.230216",
            " DOI: doi:10.1148/rg.230216 ",
            "10.1148/rg.230216",
        ] {
            assert_eq!(normalize_doi_for_storage(raw), "10.1148/rg.230216", "{raw:?}");
        }
        assert_eq!(normalize_doi_for_storage("doi:doi:"), "");
        // 照合用は 1 回だけ（SQL の索引の式と同じ）
        assert_eq!(normalize_doi("doi:https://doi.org/10.1/x"), "https://doi.org/10.1/x");
    }
}
