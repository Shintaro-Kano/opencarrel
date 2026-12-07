//! 本棚の EPUB: zip を項目ごとに読む（全量を読まない = 数百 MB の本でも中央ディレクトリと要る項目だけ）・目録（OPF）・目次（nav / NCX）・
//! DRM の判定。本の中身（XHTML）はここでは解釈しない = 画面がスクリプトを止めて描く。zip はファイルに展開しない（名前は照合にだけ使う）

use crate::{CoreError, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 1 項目の上限（展開後）。本文・画像・フォントの 1 つずつ。超える物は読まない（zip bomb を開かない）
pub const ENTRY_MAX: u64 = 64 * 1024 * 1024;
/// 目録・目次・container.xml の上限
const META_MAX: u64 = 8 * 1024 * 1024;
/// 中央ディレクトリの上限（項目数と大きさ）
const CD_MAX_ENTRIES: u64 = 200_000;
const CD_MAX_BYTES: u64 = 64 * 1024 * 1024;

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::BadInput(msg.into())
}

fn broken(why: &str) -> CoreError {
    bad(format!("EPUB を読めません: {why}"))
}

#[derive(Clone, Debug)]
struct Entry {
    method: u16,
    flags: u16,
    comp: u64,
    size: u64,
    offset: u64,
}

/// zip の索引（中央ディレクトリだけを読んだ物）
#[derive(Debug)]
pub struct Zip {
    path: PathBuf,
    entries: HashMap<String, Entry>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(a)
}

fn read_at(f: &mut File, at: u64, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(at))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).map_err(|_| broken("途中で切れています"))?;
    Ok(buf)
}

impl Zip {
    /// 中央ディレクトリを読む（ZIP64 も）。zip でない・切れている = Err（理由の文）
    pub fn open(path: &Path) -> Result<Zip> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        if len < 22 {
            return Err(broken("zip ではありません"));
        }
        let tail_len = len.min(22 + 65535) as usize;
        let tail = read_at(&mut f, len - tail_len as u64, tail_len)?;
        let eocd = (0..=tail_len - 22).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50).ok_or_else(|| broken("zip ではないか、途中で切れています"))?;
        let mut count = u16_at(&tail, eocd + 10) as u64;
        let mut cd_size = u32_at(&tail, eocd + 12) as u64;
        let mut cd_off = u32_at(&tail, eocd + 16) as u64;
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
            // ZIP64: EOCD の直前に locator（20 byte）
            let at = (len - tail_len as u64 + eocd as u64).checked_sub(20).ok_or_else(|| broken("ZIP64 の目印がありません"))?;
            let loc = read_at(&mut f, at, 20)?;
            if u32_at(&loc, 0) != 0x0706_4b50 {
                return Err(broken("ZIP64 の目印がありません"));
            }
            let rec = read_at(&mut f, u64_at(&loc, 8), 56)?;
            if u32_at(&rec, 0) != 0x0606_4b50 {
                return Err(broken("ZIP64 の目録が壊れています"));
            }
            count = u64_at(&rec, 32);
            cd_size = u64_at(&rec, 40);
            cd_off = u64_at(&rec, 48);
        }
        if count > CD_MAX_ENTRIES || cd_size > CD_MAX_BYTES || cd_off.checked_add(cd_size).is_none_or(|e| e > len) {
            return Err(broken("zip の目録が壊れているか大きすぎます"));
        }
        let cd = read_at(&mut f, cd_off, cd_size as usize)?;
        let mut entries = HashMap::new();
        let mut i = 0usize;
        for _ in 0..count {
            if i + 46 > cd.len() || u32_at(&cd, i) != 0x0201_4b50 {
                return Err(broken("zip の目録が壊れています"));
            }
            let flags = u16_at(&cd, i + 8);
            let method = u16_at(&cd, i + 10);
            let mut comp = u32_at(&cd, i + 20) as u64;
            let mut size = u32_at(&cd, i + 24) as u64;
            let (n, x, c) = (u16_at(&cd, i + 28) as usize, u16_at(&cd, i + 30) as usize, u16_at(&cd, i + 32) as usize);
            let mut offset = u32_at(&cd, i + 42) as u64;
            if i + 46 + n + x + c > cd.len() {
                return Err(broken("zip の目録が壊れています"));
            }
            let name = String::from_utf8_lossy(&cd[i + 46..i + 46 + n]).into_owned();
            // ZIP64 の追加欄（0x0001）: 0xFFFFFFFF の欄だけが順に入る
            let mut extra = &cd[i + 46 + n..i + 46 + n + x];
            while extra.len() >= 4 {
                let (id, sz) = (u16_at(extra, 0), u16_at(extra, 2) as usize);
                let body = &extra[4..(4 + sz).min(extra.len())];
                if id == 0x0001 {
                    let mut k = 0;
                    for v in [&mut size, &mut comp, &mut offset] {
                        if *v == 0xFFFF_FFFF && k + 8 <= body.len() {
                            *v = u64_at(body, k);
                            k += 8;
                        }
                    }
                }
                extra = &extra[(4 + sz).min(extra.len())..];
            }
            i += 46 + n + x + c;
            if !name.ends_with('/') {
                entries.insert(name, Entry { method, flags, comp, size, offset });
            }
        }
        Ok(Zip { path: path.to_path_buf(), entries })
    }

    pub fn has(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// 項目の中身（展開後 limit byte まで）。無い・暗号化（zip のパスワード）・未対応の圧縮・大きすぎ = Err
    pub fn read(&self, name: &str, limit: u64) -> Result<Vec<u8>> {
        let e = self.entries.get(name).ok_or_else(|| CoreError::NotFound(format!("本の中に無い項目です: {name}")))?;
        if e.flags & 1 != 0 {
            return Err(bad(format!("暗号化された項目は読めません: {name}")));
        }
        if e.size > limit {
            return Err(bad(format!("項目が大きすぎます（{} MB を超える）: {name}", limit / (1024 * 1024))));
        }
        let mut f = File::open(&self.path)?;
        let head = read_at(&mut f, e.offset, 30)?;
        if u32_at(&head, 0) != 0x0403_4b50 {
            return Err(broken("項目の見出しが壊れています"));
        }
        let start = e.offset + 30 + u16_at(&head, 26) as u64 + u16_at(&head, 28) as u64;
        f.seek(SeekFrom::Start(start))?;
        let raw = (&mut f).take(e.comp);
        let mut out = Vec::with_capacity(e.size.min(limit) as usize);
        match e.method {
            0 => {
                raw.take(limit + 1).read_to_end(&mut out)?;
            }
            8 => {
                flate2::read::DeflateDecoder::new(raw).take(limit + 1).read_to_end(&mut out).map_err(|_| broken(&format!("項目を展開できません: {name}")))?;
            }
            m => return Err(bad(format!("未対応の圧縮（{m}）の項目です: {name}"))),
        }
        if out.len() as u64 > limit {
            return Err(bad(format!("項目が大きすぎます（{} MB を超える）: {name}", limit / (1024 * 1024))));
        }
        if (out.len() as u64) < e.size {
            return Err(broken(&format!("項目が途中で切れています: {name}")));
        }
        Ok(out)
    }

    fn text(&self, name: &str) -> Result<String> {
        let b = self.read(name, META_MAX)?;
        let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b);
        Ok(String::from_utf8_lossy(b).into_owned())
    }
}

/// 開いた zip の索引を少しだけ覚える（項目ごとの呼び出しで中央ディレクトリを読み直さない）。鍵 = パス + mtime + 大きさ
static OPEN: Mutex<Vec<((PathBuf, i64, u64), Arc<Zip>)>> = Mutex::new(Vec::new());
const OPEN_MAX: usize = 4;

/// 索引（覚えていればそれ）
pub fn zip_of(path: &Path) -> Result<Arc<Zip>> {
    let m = std::fs::metadata(path)?;
    let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
    let key = (path.to_path_buf(), mtime, m.len());
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = open.iter().position(|(k, _)| *k == key) {
        let hit = open.remove(i);
        let z = hit.1.clone();
        open.push(hit);
        return Ok(z);
    }
    drop(open); // 読む間は鍵を持たない
    let z = Arc::new(Zip::open(path)?);
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    open.retain(|(k, _)| k.0 != key.0);
    open.push((key, z.clone()));
    if open.len() > OPEN_MAX {
        open.remove(0);
    }
    Ok(z)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct TocItem {
    pub label: String,
    /// zip の中のパス（+ `#断片`）
    pub href: String,
    pub children: Vec<TocItem>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct SpineItem {
    /// zip の中のパス
    pub href: String,
    pub linear: bool,
}

/// 本の目録（画面が読む物）
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Info {
    pub title: String,
    /// "reflowable" | "pre-paginated"
    pub layout: String,
    /// ページ送りの向き "ltr" | "rtl"（無ければ null = 画面が本文の書字方向で決める）
    pub dir: Option<String>,
    pub spine: Vec<SpineItem>,
    pub toc: Vec<TocItem>,
    /// 表紙の画像（zip の中のパス）
    pub cover: Option<String>,
    /// zip の中のパス → media-type（manifest の物）
    pub types: HashMap<String, String>,
}

/// 相対の href を zip の中のパスへ（base = 参照する側のファイルのパス）。`..` で外へ出る・絶対 URL は None。%xx はほどく
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.contains("://") || href.starts_with('/') || href.starts_with("data:") {
        return None;
    }
    let (path, frag) = match href.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (href, None),
    };
    let path = path.split('?').next().unwrap_or("");
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
    let mut segs: Vec<&str> = match base.rfind('/') {
        Some(i) => base[..i].split('/').collect(),
        None => vec![],
    };
    if decoded.is_empty() {
        segs = base.split('/').collect(); // 断片だけ = 同じファイル
    } else {
        for s in decoded.split('/') {
            match s {
                "" | "." => {}
                ".." => {
                    segs.pop()?;
                }
                s => segs.push(s),
            }
        }
    }
    let joined = segs.join("/");
    Some(match frag {
        Some(f) if !f.is_empty() => format!("{joined}#{f}"),
        _ => joined,
    })
}

/// 目次の入れ子の上限（これより深い段は捨てる）
const TOC_MAX_DEPTH: usize = 32;

/// 要素の入れ子の上限（本の目録・目次の深さはこれで足りる。深い XML は roxmltree と目次の再帰がスタックを使い切る = アプリごと落ちる）
const XML_MAX_DEPTH: usize = 256;

/// 要素の入れ子がこれより深いか（荒い走査: `<x>` で 1 段・`</x>` で戻る・`<x/>`・`<!…>`・`<?…?>` は数えない）
fn too_deep(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    let (mut depth, mut i) = (0usize, 0usize);
    while i < b.len() {
        if b[i] == b'<' {
            // 注釈・CDATA・処理命令の中は飛ばす（roxmltree は中を要素として読まない）
            let mut skipped = false;
            for (open, close) in [(&b"<!--"[..], &b"-->"[..]), (&b"<![CDATA["[..], &b"]]>"[..]), (&b"<?"[..], &b"?>"[..])] {
                if b[i..].starts_with(open) {
                    i = b[i..].windows(close.len()).position(|w| w == close).map_or(b.len(), |p| i + p + close.len());
                    skipped = true;
                    break;
                }
            }
            if skipped {
                continue;
            }
            match b.get(i + 1) {
                Some(b'/') => depth = depth.saturating_sub(1),
                // <!DOCTYPE … [ … ]> 等の宣言 = 角括弧の外の > まで飛ばす（引用符の中は数えない）
                Some(b'!') => {
                    let (mut j, mut brackets, mut quote) = (i + 2, 0i32, 0u8);
                    while j < b.len() && !(quote == 0 && brackets <= 0 && b[j] == b'>') {
                        // 宣言の中の注釈・処理命令の中の引用符は数えない
                        if quote == 0 {
                            if let Some(close) = [(&b"<!--"[..], &b"-->"[..]), (&b"<?"[..], &b"?>"[..])].iter().find(|(o, _)| b[j..].starts_with(o)).map(|(_, c)| *c) {
                                j = b[j..].windows(close.len()).position(|w| w == close).map_or(b.len(), |p| j + p + close.len());
                                continue;
                            }
                        }
                        match (quote, b[j]) {
                            (0, q @ (b'"' | b'\'')) => quote = q,
                            (q, c) if q != 0 && c == q => quote = 0,
                            (0, b'[') => brackets += 1,
                            (0, b']') => brackets -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    if j >= b.len() {
                        return false;
                    }
                    i = j;
                }
                None => {}
                Some(_) => {
                    // タグの終わり = 引用符の外の `>`（属性の値の中の `>` は XML で書ける）。終わりが無い = ここで止める
                    // （roxmltree が壊れた XML として断る・後ろを毎回探し直さない = 入力の長さに比例）
                    let mut j = i + 1;
                    let mut quote = 0u8;
                    while j < b.len() && !(quote == 0 && b[j] == b'>') {
                        match (quote, b[j]) {
                            (0, q @ (b'"' | b'\'')) => quote = q,
                            (q, c) if q != 0 && c == q => quote = 0,
                            _ => {}
                        }
                        j += 1;
                    }
                    if j >= b.len() {
                        return false;
                    }
                    if b[j - 1] != b'/' {
                        depth += 1;
                        if depth > max {
                            return true;
                        }
                    }
                    i = j;
                }
            }
        }
        i += 1;
    }
    false
}

/// DOCTYPE に内部の宣言（`[…]`）があるか。EPUB の container / OPF / NCX / nav には要らない = あれば読まない
/// （内部の注釈や処理命令の中の引用符で入れ子の検査を狂わせる道を、宣言ごと無くす）。外部 ID の引用符の中の `[` `>` は数えない
fn has_internal_subset(s: &str) -> bool {
    let b = s.as_bytes();
    let mut from = 0;
    while let Some(p) = b[from..].windows(9).position(|w| w.eq_ignore_ascii_case(b"<!DOCTYPE")) {
        let mut j = from + p + 9;
        let mut quote = 0u8;
        while j < b.len() {
            match (quote, b[j]) {
                (0, b'[') => return true,
                (0, b'>') => break,
                (0, q @ (b'"' | b'\'')) => quote = q,
                (q, c) if q != 0 && c == q => quote = 0,
                _ => {}
            }
            j += 1;
        }
        from = j.min(b.len());
        if from >= b.len() {
            break;
        }
    }
    false
}

/// XML の解釈。実体の宣言（`<!ENTITY`）は読まない（billion laughs = 数 KB の目録で数 GB に膨らむ）・入れ子が深すぎる物も読まない。
/// DOCTYPE だけの物は通す（allow_dtd）
fn parse_xml(s: &str) -> std::result::Result<roxmltree::Document<'_>, String> {
    if s.as_bytes().windows(8).any(|w| w.eq_ignore_ascii_case(b"<!ENTITY")) {
        return Err("実体の宣言（<!ENTITY）を含む XML は読みません".into());
    }
    if has_internal_subset(s) {
        return Err("DOCTYPE の内部の宣言（[…]）を含む XML は読みません".into());
    }
    if too_deep(s, XML_MAX_DEPTH) {
        return Err(format!("要素の入れ子が {XML_MAX_DEPTH} 段より深い XML は読みません"));
    }
    roxmltree::Document::parse_with_options(s, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }).map_err(|e| e.to_string())
}

fn html_entities(s: &str) -> String {
    [("&nbsp;", "&#160;"), ("&ensp;", "&#8194;"), ("&emsp;", "&#8195;"), ("&thinsp;", "&#8201;"), ("&mdash;", "&#8212;"), ("&ndash;", "&#8211;"), ("&hellip;", "&#8230;"), ("&copy;", "&#169;"), ("&reg;", "&#174;"), ("&middot;", "&#183;")]
        .iter()
        .fold(s.to_string(), |acc, (a, b)| acc.replace(a, b))
}

fn text_of(n: roxmltree::Node) -> String {
    let t: String = n.descendants().filter(|d| d.is_text()).map(|d| d.text().unwrap_or("")).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// nav 文書の目次（`<nav epub:type="toc">` の ol/li/a）
fn toc_from_nav(z: &Zip, nav: &str) -> Option<Vec<TocItem>> {
    let raw = html_entities(&z.text(nav).ok()?);
    let doc = parse_xml(&raw).ok()?;
    let is_toc = |n: &roxmltree::Node| n.has_tag_name("nav") && n.attributes().any(|a| a.name() == "type" && a.value().split_whitespace().any(|v| v == "toc"));
    let navel = doc.descendants().find(is_toc).or_else(|| doc.descendants().find(|n| n.has_tag_name("nav")))?;
    fn walk(ol: roxmltree::Node, base: &str, depth: usize) -> Vec<TocItem> {
        if depth > TOC_MAX_DEPTH {
            return vec![];
        }
        ol.children()
            .filter(|n| n.has_tag_name("li"))
            .filter_map(|li| {
                let a = li.children().find(|n| n.has_tag_name("a") || n.has_tag_name("span"))?;
                let href = a.attribute("href").and_then(|h| resolve(base, h)).unwrap_or_default();
                let children = li.children().find(|n| n.has_tag_name("ol")).map(|o| walk(o, base, depth + 1)).unwrap_or_default();
                let label = text_of(a);
                (!label.is_empty() || !children.is_empty()).then_some(TocItem { label, href, children })
            })
            .collect()
    }
    let ol = navel.descendants().find(|n| n.has_tag_name("ol"))?;
    let items = walk(ol, nav, 0);
    (!items.is_empty()).then_some(items)
}

/// NCX の目次（navMap/navPoint）
fn toc_from_ncx(z: &Zip, ncx: &str) -> Option<Vec<TocItem>> {
    let raw = z.text(ncx).ok()?;
    let doc = parse_xml(&raw).ok()?;
    fn walk(parent: roxmltree::Node, base: &str, depth: usize) -> Vec<TocItem> {
        if depth > TOC_MAX_DEPTH {
            return vec![];
        }
        parent
            .children()
            .filter(|n| n.has_tag_name("navPoint"))
            .map(|p| {
                let label = p.children().find(|n| n.has_tag_name("navLabel")).map(text_of).unwrap_or_default();
                let href = p.children().find(|n| n.has_tag_name("content")).and_then(|c| c.attribute("src")).and_then(|h| resolve(base, h)).unwrap_or_default();
                TocItem { label, href, children: walk(p, base, depth + 1) }
            })
            .collect()
    }
    let map = doc.descendants().find(|n| n.has_tag_name("navMap"))?;
    let items = walk(map, ncx, 0);
    (!items.is_empty()).then_some(items)
}

/// フォントの難読化（IDPF・Adobe）= DRM ではない（字は既定のフォントで出る）
const FONT_OBFUSCATION: [&str; 2] = ["http://www.idpf.org/2008/embedding", "http://ns.adobe.com/pdf/enc#RC"];

/// META-INF/encryption.xml で暗号化された項目（フォントの難読化は除く）。集合 = spine・表紙との照合が数に比例（Vec の contains は spine × 参照の 2 乗）
fn encrypted(z: &Zip) -> Result<HashSet<String>> {
    if !z.has("META-INF/encryption.xml") {
        return Ok(HashSet::new());
    }
    let raw = z.text("META-INF/encryption.xml")?;
    let Ok(doc) = parse_xml(&raw) else {
        return Err(bad("DRM で保護された本は読めません（暗号化の目録を解釈できません）"));
    };
    // 参照の祖先の EncryptedData のどれか 1 つでも暗号化（直下の EncryptionMethod がフォントの難読化でない・無い）なら塞ぐ
    // （閉じる側 = 入れ子の内側が難読化でも外が暗号化なら塞ぐ）。文書を 1 回だけなめ、祖先ごとの結果は節ごとに覚える
    // = EncryptedData を深く入れ子にしても・兄弟が多くても参照の数と節の数に比例（EncryptedData ごとに中をなめ直すと
    // 「入れ子の深さ × 参照の数」・直下の要素を参照ごとに数え直すと「兄弟の数 × 参照の数」）
    let mut locks: HashMap<roxmltree::NodeId, bool> = HashMap::new(); // 節 → その節と祖先に暗号化の EncryptedData があるか
    let mut out = HashSet::new();
    for r in doc.descendants().filter(|n| n.has_tag_name("CipherReference")) {
        let mut path = vec![];
        let mut cur = r.parent();
        let mut base = false;
        while let Some(n) = cur {
            if let Some(v) = locks.get(&n.id()) {
                base = *v;
                break;
            }
            path.push(n);
            cur = n.parent();
        }
        for n in path.into_iter().rev() {
            if n.has_tag_name("EncryptedData") {
                let alg = n.children().find(|c| c.has_tag_name("EncryptionMethod")).and_then(|m| m.attribute("Algorithm")).unwrap_or("");
                base |= !FONT_OBFUSCATION.contains(&alg);
            }
            locks.insert(n.id(), base);
        }
        if base {
            if let Some(u) = r.attribute("URI").and_then(|u| resolve("", u)) {
                out.insert(u);
            }
        }
    }
    Ok(out)
}

/// 本の目録を読む。DRM（本文が暗号化）・目録が無い / 壊れている = Err（画面に出す理由の文）。
/// 解釈は大きなスタックの別の thread で（入れ子の検査をすり抜けた XML があっても、呼び手の thread = spawn_blocking の 2 MiB を使い切らない）
pub fn info(z: &Zip) -> Result<Info> {
    std::thread::scope(|sc| match std::thread::Builder::new().name("epub-info".into()).stack_size(64 * 1024 * 1024).spawn_scoped(sc, || info_in(z)) {
        Ok(h) => h.join().unwrap_or_else(|_| Err(broken("目録を読む途中で止まりました"))),
        Err(e) => Err(CoreError::Io(e)),
    })
}

fn info_in(z: &Zip) -> Result<Info> {
    let container = z.text("META-INF/container.xml").map_err(|_| broken("META-INF/container.xml がありません（EPUB ではないか壊れています）"))?;
    let cdoc = parse_xml(&container).map_err(|e| broken(&format!("container.xml を解釈できません（{e}）")))?;
    let opf_path = cdoc
        .descendants()
        .find(|n| n.has_tag_name("rootfile") && n.attribute("media-type").is_none_or(|m| m == "application/oebps-package+xml"))
        .and_then(|n| n.attribute("full-path"))
        .and_then(|p| resolve("", p))
        .ok_or_else(|| broken("目録（OPF）の場所がありません"))?;
    let opf = z.text(&opf_path).map_err(|_| broken("目録（OPF）がありません"))?;
    let doc = parse_xml(&opf).map_err(|e| broken(&format!("目録（OPF）を解釈できません（{e}）")))?;

    let mut by_id: HashMap<&str, (String, String, String)> = HashMap::new(); // id → (path, media-type, properties)
    let mut types = HashMap::new();
    for it in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let (Some(id), Some(href)) = (it.attribute("id"), it.attribute("href")) else { continue };
        let Some(path) = resolve(&opf_path, href) else { continue };
        let mt = it.attribute("media-type").unwrap_or("").to_string();
        types.insert(path.clone(), mt.clone());
        by_id.insert(id, (path, mt, it.attribute("properties").unwrap_or("").to_string()));
    }
    let spine_el = doc.descendants().find(|n| n.has_tag_name("spine")).ok_or_else(|| broken("目録（OPF）に読む順（spine）がありません"))?;
    let spine: Vec<SpineItem> = spine_el
        .children()
        .filter(|n| n.has_tag_name("itemref"))
        .filter_map(|r| {
            let (path, _, _) = by_id.get(r.attribute("idref")?)?;
            Some(SpineItem { href: path.clone(), linear: r.attribute("linear") != Some("no") })
        })
        .collect();
    if spine.is_empty() {
        return Err(broken("読む順（spine）が空です"));
    }
    let locked = encrypted(z)?;
    if spine.iter().any(|s| locked.contains(&s.href)) {
        return Err(bad("DRM で保護された本は読めません（本文が暗号化されています）"));
    }

    let meta = |name: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name("meta") && n.attribute("property") == Some(name))
            .and_then(|n| n.text())
            .map(|t| t.trim().to_string())
    };
    let title = doc.descendants().find(|n| n.has_tag_name("title") && n.tag_name().namespace() == Some("http://purl.org/dc/elements/1.1/")).map(text_of).unwrap_or_default();
    let layout = if meta("rendition:layout").as_deref() == Some("pre-paginated") { "pre-paginated" } else { "reflowable" };
    let dir = spine_el.attribute("page-progression-direction").filter(|d| *d == "rtl" || *d == "ltr").map(str::to_string);

    let cover = by_id
        .values()
        .find(|(_, _, p)| p.split_whitespace().any(|x| x == "cover-image"))
        .map(|(p, _, _)| p.clone())
        .or_else(|| {
            let id = doc.descendants().find(|n| n.has_tag_name("meta") && n.attribute("name") == Some("cover"))?.attribute("content")?;
            by_id.get(id).filter(|(_, mt, _)| mt.starts_with("image/")).map(|(p, _, _)| p.clone())
        })
        .filter(|p| z.has(p) && !locked.contains(p));

    let nav = by_id.values().find(|(_, _, p)| p.split_whitespace().any(|x| x == "nav")).map(|(p, _, _)| p.clone());
    let ncx = spine_el.attribute("toc").and_then(|id| by_id.get(id)).map(|(p, _, _)| p.clone()).or_else(|| by_id.values().find(|(_, mt, _)| mt == "application/x-dtbncx+xml").map(|(p, _, _)| p.clone()));
    let toc = nav.and_then(|n| toc_from_nav(z, &n)).or_else(|| ncx.and_then(|n| toc_from_ncx(z, &n))).unwrap_or_default();

    Ok(Info { title, layout: layout.into(), dir, spine, toc, cover, types })
}

/// 表紙の画像を tmp に書く（拡張子は media-type から）。無い = None
pub fn extract_cover(path: &Path, tmp: &Path) -> std::result::Result<PathBuf, String> {
    let z = zip_of(path).map_err(|e| e.to_string())?;
    let i = info(&z).map_err(|e| e.to_string())?;
    let c = i.cover.ok_or("目録に表紙の画像がありません")?;
    let ext = match i.types.get(&c).map(String::as_str) {
        Some("image/png") => "png",
        Some("image/gif") => "gif",
        Some("image/webp") => "webp",
        _ => "jpg",
    };
    let bytes = z.read(&c, ENTRY_MAX).map_err(|e| e.to_string())?;
    let out = tmp.join(format!("cover.{ext}"));
    std::fs::write(&out, bytes).map_err(|e| e.to_string())?;
    Ok(out)
}

/// 試験の道具（app の試験は feature test-support で使う。小さな zip を組むだけ・本番のビルドには入らない）
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod tests_support {
    use std::io::Write;
    use std::path::Path;

    /// 試験用の zip を組む（全部 DEFLATE）
    pub fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let e: Vec<(&str, &[u8], bool)> = entries.iter().map(|(n, d)| (*n, *d, true)).collect();
        super::write_zip(path, &e);
    }

    pub(super) fn deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }
}

/// 試験用の zip を書く（STORED と DEFLATE・CRC は 0 = 読み手は CRC を見ない）。entries = (名前, 中身, 圧縮するか)
#[cfg(any(test, feature = "test-support"))]
fn write_zip(path: &Path, entries: &[(&str, &[u8], bool)]) {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data, deflate) in entries {
        let (method, body) = if *deflate { (8u16, tests_support::deflate(data)) } else { (0u16, data.to_vec()) };
        let off = out.len() as u32;
        let hdr = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes());
            }
            h.extend(20u16.to_le_bytes());
            h.extend(0x0800u16.to_le_bytes());
            h.extend(method.to_le_bytes());
            h.extend([0u8; 4]);
            h.extend(0u32.to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            if central {
                h.extend([0u8; 10]); // comment 長・disk・内部属性・外部属性
                h.extend(off.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        out.extend(hdr(0x0403_4b50, false));
        out.extend(&body);
        cd.extend(hdr(0x0201_4b50, true));
    }
    let cd_off = out.len() as u32;
    out.extend(&cd);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((cd.len() as u32).to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 試験用の zip を組む（STORED と DEFLATE）。entries = (名前, 中身, 圧縮するか)
    pub(crate) fn make_zip(path: &Path, entries: &[(&str, &[u8], bool)]) {
        super::write_zip(path, entries);
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("openref-epub-{tag}-{}-{:x}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    pub(crate) const CONTAINER: &[u8] = br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

    fn opf(extra_meta: &str, spine_attr: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title> 吾輩は 猫 </dc:title>{extra_meta}</metadata>
<manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="cv" href="img/c%20v.png" media-type="image/png" properties="cover-image"/>
<item id="a" href="text/a.xhtml" media-type="application/xhtml+xml"/><item id="b" href="text/b.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine{spine_attr}><itemref idref="a"/><itemref idref="b" linear="no"/><itemref idref="missing"/></spine></package>"#
        )
    }
    const NAV: &[u8] = "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"landmarks\"><ol><li><a href=\"x.xhtml\">x</a></li></ol></nav><nav epub:type=\"toc\"><ol><li><a href=\"text/a.xhtml\">第一章&nbsp;はじまり</a><ol><li><a href=\"text/a.xhtml#s2\">節 二</a></li></ol></li><li><a href=\"text/b.xhtml\">第二章</a></li></ol></nav></body></html>".as_bytes();

    /// 目録: 題名・spine（manifest に無い idref は飛ばす・linear）・目次（nav の toc・&nbsp;・入れ子・断片）・表紙（%20 をほどく）・種類・向き・固定レイアウト
    #[test]
    fn info_reads_the_package() {
        let d = tmp("info");
        let p = d.0.join("a.epub");
        let o = opf(r#"<meta property="rendition:layout">pre-paginated</meta>"#, r#" page-progression-direction="rtl""#);
        make_zip(&p, &[("mimetype", b"application/epub+zip", false), ("META-INF/container.xml", CONTAINER, true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/nav.xhtml", NAV, true), ("OEBPS/img/c v.png", b"PNG", false), ("OEBPS/text/a.xhtml", b"<html/>", true), ("OEBPS/text/b.xhtml", b"<html/>", true)]);
        let z = Zip::open(&p).unwrap();
        let i = info(&z).unwrap();
        assert_eq!(i.title, "吾輩は 猫");
        assert_eq!((i.layout.as_str(), i.dir.as_deref()), ("pre-paginated", Some("rtl")));
        assert_eq!(i.spine, vec![SpineItem { href: "OEBPS/text/a.xhtml".into(), linear: true }, SpineItem { href: "OEBPS/text/b.xhtml".into(), linear: false }]);
        assert_eq!(i.cover.as_deref(), Some("OEBPS/img/c v.png"));
        assert_eq!(i.types["OEBPS/text/a.xhtml"], "application/xhtml+xml");
        assert_eq!(i.toc.len(), 2);
        assert_eq!((i.toc[0].label.as_str(), i.toc[0].href.as_str()), ("第一章 はじまり", "OEBPS/text/a.xhtml"));
        assert_eq!(i.toc[0].children[0].href, "OEBPS/text/a.xhtml#s2");
        assert_eq!(z.read("OEBPS/text/a.xhtml", ENTRY_MAX).unwrap(), b"<html/>");
        let tmpd = d.0.join("t");
        std::fs::create_dir_all(&tmpd).unwrap();
        assert_eq!(std::fs::read(extract_cover(&p, &tmpd).unwrap()).unwrap(), b"PNG");
    }

    /// NCX の目次（nav が無い EPUB 2）・meta name=cover・向き / レイアウトの既定
    #[test]
    fn info_falls_back_to_ncx_and_meta_cover() {
        let d = tmp("ncx");
        let p = d.0.join("b.epub");
        let o = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>NCX</dc:title><meta name="cover" content="img"/></metadata>
<manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="img" href="c.jpg" media-type="image/jpeg"/><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine toc="ncx"><itemref idref="a"/></spine></package>"#;
        let ncx = r#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap><navPoint id="1"><navLabel><text>一</text></navLabel><content src="a.xhtml#x"/><navPoint id="2"><navLabel><text>二</text></navLabel><content src="a.xhtml"/></navPoint></navPoint></navMap></ncx>"#;
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, false), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/toc.ncx", ncx.as_bytes(), true), ("OEBPS/c.jpg", b"J", false), ("OEBPS/a.xhtml", b"<html/>", false)]);
        let i = info(&Zip::open(&p).unwrap()).unwrap();
        assert_eq!((i.layout.as_str(), i.dir), ("reflowable", None));
        assert_eq!(i.cover.as_deref(), Some("OEBPS/c.jpg"));
        assert_eq!(i.toc, vec![TocItem { label: "一".into(), href: "OEBPS/a.xhtml#x".into(), children: vec![TocItem { label: "二".into(), href: "OEBPS/a.xhtml".into(), children: vec![] }] }]);
    }

    /// DRM: 本文が encryption.xml に載る = 理由の文で Err。フォントの難読化だけなら読める
    #[test]
    fn drm_is_refused_but_font_obfuscation_is_not() {
        let d = tmp("drm");
        let enc = |alg: &str, uri: &str| format!(r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData><enc:EncryptionMethod Algorithm="{alg}"/><enc:CipherData><enc:CipherReference URI="{uri}"/></enc:CipherData></enc:EncryptedData></encryption>"#);
        let o = opf("", "");
        for (alg, uri, ok) in [("http://www.w3.org/2001/04/xmlenc#aes128-cbc", "OEBPS/text/a.xhtml", false), ("http://www.idpf.org/2008/embedding", "OEBPS/text/a.xhtml", true), ("http://www.w3.org/2001/04/xmlenc#aes128-cbc", "OEBPS/fonts/f.otf", true)] {
            let p = d.0.join("d.epub");
            let e = enc(alg, uri);
            make_zip(&p, &[("META-INF/container.xml", CONTAINER, false), ("META-INF/encryption.xml", e.as_bytes(), false), ("OEBPS/content.opf", o.as_bytes(), false), ("OEBPS/text/a.xhtml", b"x", false), ("OEBPS/text/b.xhtml", b"x", false)]);
            let r = info(&Zip::open(&p).unwrap());
            assert_eq!(r.is_ok(), ok, "{alg} {uri}: {r:?}");
            if !ok {
                assert!(r.unwrap_err().to_string().contains("DRM で保護された本は読めません"));
            }
        }
    }

    /// DRM の照合が spine × 暗号化の参照の 2 乗にならない（表紙の退路は GEN_LOCK を握ったまま info を呼ぶ = 遅いと本棚の表紙が全部止まる）。
    /// 再現 = itemref 8 万 + spine と一致しない CipherReference 8 万が debug で 28 秒（Vec の contains）。ここは 5 万ずつで 4 秒以内
    #[test]
    fn drm_check_is_linear_in_spine_and_references() {
        let d = tmp("drm-quad");
        let p = d.0.join("q.epub");
        let n = 50_000;
        let o = format!(r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata/><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine>{}</spine></package>"#, r#"<itemref idref="a"/>"#.repeat(n));
        let refs: String = (0..n).map(|i| format!(r#"<CipherReference URI="OEBPS/z{i}.xhtml"/>"#)).collect();
        let e = format!(r#"<encryption><EncryptedData><EncryptionMethod Algorithm="x"/>{refs}</EncryptedData></encryption>"#);
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("META-INF/encryption.xml", e.as_bytes(), true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/a.xhtml", b"<html/>", true)]);
        let t = std::time::Instant::now();
        let i = info(&Zip::open(&p).unwrap()).unwrap();
        assert_eq!(i.spine.len(), n);
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "spine {n} x 参照 {n} に {:?}", t.elapsed());
    }

    /// EncryptedData を深く入れ子にしても・直下の兄弟が多くても参照の数に比例（再現 = 250 段の一番下に一致しない参照 2 万で
    /// debug 4.5 秒・EncryptedData ごとに中をなめ直していた / 直下に要素 4 万 + 参照 4 万を参照ごとに数え直すと 8 秒）。ここはどちらも
    /// 4 秒以内。どれか 1 つの祖先が暗号化なら塞ぐ（閉じる側）・EncryptionMethod が無い / 孫にしか無い = 暗号化
    #[test]
    fn nested_encrypted_data_is_linear() {
        let d = tmp("drm-nest");
        let p = d.0.join("n.epub");
        let n = 40_000;
        let refs: String = (0..n).map(|i| format!(r#"<CipherReference URI="OEBPS/z{i}.xhtml"/>"#)).collect();
        let e = format!(r#"<encryption>{}<EncryptionMethod Algorithm="x"/>{refs}{}</encryption>"#, "<EncryptedData>".repeat(250), "</EncryptedData>".repeat(250));
        let o = opf("", "");
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("META-INF/encryption.xml", e.as_bytes(), true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/text/a.xhtml", b"x", true), ("OEBPS/text/b.xhtml", b"x", true)]);
        let t = std::time::Instant::now();
        assert!(info(&Zip::open(&p).unwrap()).is_ok());
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "入れ子 250 × 参照 {n} に {:?}", t.elapsed());
        // 直下に EncryptionMethod の無い要素と参照が 4 万ずつ
        let wide = format!(r#"<encryption><EncryptedData>{}{refs}</EncryptedData></encryption>"#, "<Foo/>".repeat(n));
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("META-INF/encryption.xml", wide.as_bytes(), true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/text/a.xhtml", b"x", true), ("OEBPS/text/b.xhtml", b"x", true)]);
        let t = std::time::Instant::now();
        assert!(info(&Zip::open(&p).unwrap()).is_ok());
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "直下の要素 {n} × 参照 {n} に {:?}", t.elapsed());
        // 外か内のどちらかが暗号化 = 塞ぐ・両方が難読化 = 読める。EncryptionMethod が無い / 孫にしか無い = 暗号化と見なして塞ぐ
        let alg = "http://www.idpf.org/2008/embedding";
        for (outer, inner, ok) in [("x", alg, false), (alg, "x", false), (alg, alg, true)] {
            let e = format!(r#"<encryption><EncryptedData><EncryptionMethod Algorithm="{outer}"/><EncryptedData><EncryptionMethod Algorithm="{inner}"/><CipherReference URI="OEBPS/text/a.xhtml"/></EncryptedData></EncryptedData></encryption>"#);
            make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("META-INF/encryption.xml", e.as_bytes(), true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/text/a.xhtml", b"x", true), ("OEBPS/text/b.xhtml", b"x", true)]);
            assert_eq!(info(&Zip::open(&p).unwrap()).is_ok(), ok, "外 {outer} / 内 {inner}");
        }
        for e in [
            r#"<encryption><EncryptedData><CipherData><CipherReference URI="OEBPS/text/a.xhtml"/></CipherData></EncryptedData></encryption>"#.to_string(),
            format!(r#"<encryption><EncryptedData><KeyInfo><EncryptionMethod Algorithm="{alg}"/></KeyInfo><CipherData><CipherReference URI="OEBPS/text/a.xhtml"/></CipherData></EncryptedData></encryption>"#),
        ] {
            make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("META-INF/encryption.xml", e.as_bytes(), true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/text/a.xhtml", b"x", true), ("OEBPS/text/b.xhtml", b"x", true)]);
            assert!(info(&Zip::open(&p).unwrap()).is_err(), "EncryptionMethod が直下に無いのに読めた: {e}");
        }
    }

    /// 壊れた物: zip でない・途中で切れた・目録が無い = 理由の文で Err（落ちない）。大きすぎる項目・無い項目も Err
    #[test]
    fn broken_books_give_reasons() {
        let d = tmp("broken");
        let p = d.0.join("x.epub");
        std::fs::write(&p, b"PK\x03\x04 not a zip").unwrap();
        assert!(Zip::open(&p).unwrap_err().to_string().contains("EPUB を読めません"));
        std::fs::write(&p, b"").unwrap();
        assert!(Zip::open(&p).is_err());
        let o = opf("", "");
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, true), ("OEBPS/content.opf", o.as_bytes(), true), ("OEBPS/text/a.xhtml", &[b'a'; 5000], true)]);
        let full = std::fs::read(&p).unwrap();
        std::fs::write(&p, &full[..full.len() / 2]).unwrap();
        assert!(Zip::open(&p).unwrap_err().to_string().contains("EPUB を読めません"));
        std::fs::write(&p, &full).unwrap();
        let z = Zip::open(&p).unwrap();
        assert!(z.read("OEBPS/text/a.xhtml", 100).unwrap_err().to_string().contains("大きすぎます"));
        assert!(matches!(z.read("nope", 100), Err(CoreError::NotFound(_))));
        make_zip(&p, &[("mimetype", b"application/epub+zip", false)]);
        assert!(info(&Zip::open(&p).unwrap()).unwrap_err().to_string().contains("container.xml"));
    }

    /// 悪い XML: 実体の宣言（billion laughs）は展開せずに理由の文で Err・深い入れ子は 2 MiB のスタック（spawn_blocking と同じ）でも
    /// 落ちずに目次が空になる（目録は読める）・暗号化された表紙は表紙にしない
    #[test]
    fn hostile_xml_is_refused_without_blowing_up() {
        let d = tmp("hostile");
        let p = d.0.join("h.epub");
        let a = "a".repeat(30_000);
        let b = "&a;".repeat(250);
        let laughs = format!(r#"<?xml version="1.0"?><!DOCTYPE c [<!ENTITY a "{a}"><!ENTITY b "{b}">]><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="{}"/></rootfiles></container>"#, "&b;".repeat(40));
        make_zip(&p, &[("META-INF/container.xml", laughs.as_bytes(), true)]);
        let t0 = std::time::Instant::now();
        let e = info(&Zip::open(&p).unwrap()).unwrap_err().to_string();
        assert!(e.contains("<!ENTITY") && t0.elapsed().as_secs() < 5, "{e}");

        let deep = format!(r#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>{}{}</navMap></ncx>"#, r#"<navPoint id="n"><navLabel><text>x</text></navLabel><content src="a.xhtml"/>"#.repeat(20_000), "</navPoint>".repeat(20_000));
        let o = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf"><metadata/><manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="c" href="c.png" media-type="image/png" properties="cover-image"/><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine toc="ncx"><itemref idref="a"/></spine></package>"#;
        let enc = r#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData><enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/><enc:CipherData><enc:CipherReference URI="OEBPS/c.png"/></enc:CipherData></enc:EncryptedData></encryption>"#;
        make_zip(&p, &[("META-INF/container.xml", CONTAINER, false), ("META-INF/encryption.xml", enc.as_bytes(), false), ("OEBPS/content.opf", o.as_bytes(), false), ("OEBPS/toc.ncx", deep.as_bytes(), true), ("OEBPS/c.png", b"x", false), ("OEBPS/a.xhtml", b"<html/>", false)]);
        let p2 = p.clone();
        let got = std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(move || info(&Zip::open(&p2).unwrap()).map(|i| (i.toc.len(), i.cover))).unwrap().join().unwrap().unwrap();
        assert_eq!(got, (0, None), "深い目次を読んだ / 暗号化された表紙を表紙にした");
        assert!(too_deep(&"<a>".repeat(300), 256) && !too_deep(&"<a/><b>x</b>".repeat(1000), 256) && !too_deep("<a><!-- <b> --><?p?></a>", 1));
        // 属性の値の中の `>`・`/>` で自己終了に見せかけない
        assert!(too_deep(&r#"<navPoint q="/>">"#.repeat(300), 256) && too_deep(&"<n q='a>b/'>".repeat(300), 256));
        // 閉じないタグ = 止める（長さの 2 乗にならない）
        let t0 = std::time::Instant::now();
        assert!(!too_deep(&"<a</".repeat(2_000_000), 256));
        assert!(t0.elapsed().as_secs_f32() < 2.0, "閉じないタグで遅い: {:?}", t0.elapsed());
        let p3 = d.0.join("q.epub");
        let quoted = format!(r#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>{}</navMap></ncx>"#, r#"<navPoint q="/>">"#.repeat(30_000));
        make_zip(&p3, &[("META-INF/container.xml", CONTAINER, false), ("OEBPS/content.opf", o.as_bytes(), false), ("OEBPS/toc.ncx", quoted.as_bytes(), true), ("OEBPS/a.xhtml", b"<html/>", false)]);
        let toc = std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(move || info(&Zip::open(&p3).unwrap()).map(|i| i.toc.len())).unwrap().join().unwrap().unwrap();
        assert_eq!(toc, 0, "引用符の中の > で深さの検査をすり抜けた");
        // 処理命令・DOCTYPE の内部の中の </x> で深さを減らさない
        assert!(too_deep(&"<navPoint><?p </x>?>".repeat(300), 256), "処理命令の中で数えた");
        assert!(too_deep(&format!("<!DOCTYPE x [ <!ELEMENT a (b)> ]>{}", "<a>".repeat(300)), 256));
        // DOCTYPE の内部の注釈・処理命令の中の引用符で数え損ねない・内部の宣言は解釈しない
        for decl in ["<!DOCTYPE c [<!-- ' -->]>", "<!DOCTYPE c [<?p ' ?>]>"] {
            assert!(too_deep(&format!("{decl}<c>{}' ]>", "<a>".repeat(300)), 256), "{decl}");
            assert!(has_internal_subset(decl));
        }
        assert!(!has_internal_subset(r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "x[y>z"><html/>"#) && !has_internal_subset("<!doctype html><p>[x]</p>"));
        assert!(has_internal_subset(r#"<!doctype c SYSTEM "a>b" [ ]>"#));
        let p5 = d.0.join("dtd.epub");
        let dtd = format!("<!DOCTYPE c [<!-- ' -->]><container>{}' ]>{}</container>", "<a>".repeat(400), "</a>".repeat(400));
        make_zip(&p5, &[("META-INF/container.xml", dtd.as_bytes(), false)]);
        let e = info(&Zip::open(&p5).unwrap()).unwrap_err().to_string();
        assert!(e.contains("container.xml"), "{e}");
        let p4 = d.0.join("pi.epub");
        let pi = format!(r#"<?xml version="1.0"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>{}</navMap></ncx>"#, "<navPoint><?p </x>?>".repeat(30_000));
        make_zip(&p4, &[("META-INF/container.xml", CONTAINER, false), ("OEBPS/content.opf", o.as_bytes(), false), ("OEBPS/toc.ncx", pi.as_bytes(), true), ("OEBPS/a.xhtml", b"<html/>", false)]);
        let toc = std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(move || info(&Zip::open(&p4).unwrap()).map(|i| i.toc.len())).unwrap().join().unwrap().unwrap();
        assert_eq!(toc, 0, "処理命令で深さの検査をすり抜けた");
    }

    /// 実物での手動試験: OPENREF_EPUB_DIR の *.epub の目録を出す（中身は外に出さない）
    #[test]
    #[ignore]
    fn real_epubs() {
        let dir = PathBuf::from(std::env::var("OPENREF_EPUB_DIR").expect("OPENREF_EPUB_DIR"));
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let r = Zip::open(&e.path()).and_then(|z| info(&z));
            if let (Ok(i), Some(out)) = (&r, std::env::var_os("OPENREF_EPUB_JSON")) {
                let stem = e.path().file_stem().unwrap().to_string_lossy().into_owned();
                std::fs::write(Path::new(&out).join(format!("{stem}.json")), serde_json::to_string(i).unwrap()).unwrap();
            }
            match r {
                Ok(i) => println!("{}: {} {} {:?} spine {} toc {} cover {:?}", e.file_name().to_string_lossy(), i.title, i.layout, i.dir, i.spine.len(), i.toc.len(), i.cover),
                Err(err) => println!("{}: Err {err}", e.file_name().to_string_lossy()),
            }
        }
    }

    /// 相対 href の解決: `..`・断片・%xx・外へ出る / 絶対 URL / data: は None
    #[test]
    fn resolve_stays_inside() {
        assert_eq!(resolve("OEBPS/text/a.xhtml", "../img/b.png").as_deref(), Some("OEBPS/img/b.png"));
        assert_eq!(resolve("OEBPS/text/a.xhtml", "b.xhtml#x").as_deref(), Some("OEBPS/text/b.xhtml#x"));
        assert_eq!(resolve("OEBPS/text/a.xhtml", "#x").as_deref(), Some("OEBPS/text/a.xhtml#x"));
        assert_eq!(resolve("OEBPS/a.xhtml", "c%20d.png").as_deref(), Some("OEBPS/c d.png"));
        assert_eq!(resolve("", "OEBPS/content.opf").as_deref(), Some("OEBPS/content.opf"));
        for h in ["../../x", "https://e.invalid/x", "/etc/passwd", "data:image/png;base64,AA", ""] {
            assert_eq!(resolve("OEBPS/a.xhtml", h), None, "{h}");
        }
    }
}
