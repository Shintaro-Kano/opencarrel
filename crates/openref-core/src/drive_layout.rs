//! Drive 互換レイアウトへの PDF 書込。
//! `All Papers/<頭文字>/<著者部> <年> - <題名>.pdf` — Paperpile が書いていた実レイアウトを
//! 実際のファイル名から導出した規約で踏襲する（下流のツールが Drive の配置を読む前提を保つ）:
//! - 著者部: 単著 = `家名` / 二著者 = `A and B` / 3 名以上 = `A et al.`
//! - 題名の `: ` は ` - ` に置換（例: "Meningioma: Molecular…" → "Meningioma - Molecular…"）
//! - ファイル名は 150 字上限・超過分は中間を ` ... ` で省略（字で数える。macOS の APFS と Drive の上限も 255「字」= 和文の 150 字も書ける。
//!   今の mount の名前は 1 バイトも変えない = 下流が今の形を読んでいる）
//! - 頭文字フォルダ: 著者部先頭 1 字を大文字化（CJK はそのまま。例: `中`）
//!
//! `OpenCarrel/Library/` に書く名前（[`library_target`]）= 上の規則 + 末尾に ` [<添付の key>]`・字数の上限は無く
//! バイトだけ・末尾と省略の端の空白とドットを落とす・先頭のドットを落とす（隠しファイルにしない）・頭文字が英数字でなければ `_`・
//! 文字の向きの制御（U+202A〜202E・U+2066〜2069・U+200E / 200F）を落とす（名前の見た目を偽らない）

use crate::{model, CoreError, Result};
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

const MAX_FILENAME_CHARS: usize = 150;
/// ファイル名（拡張子と ` [key]` を含み、衝突の付番 ` (n)` を含まない）の UTF-8 のバイト数の上限
pub const MAX_FILENAME_BYTES: usize = 240;

/// `<著者部> <年> - <題名>`（拡張子・切り詰めの前）と著者部
/// `untitled_if_empty` = 無害化で空になった題名を `Untitled` に（`OpenCarrel/Library/` の名前だけ = 今の mount の名前は変えない）
fn stem_parts(csl: &serde_json::Value, untitled_if_empty: bool) -> (String, String) {
    let name_part = author_part(csl, untitled_if_empty);
    let year = model::year(csl)
        .map(|y| y.to_string())
        .unwrap_or_else(|| "n.d.".into());
    let title = sanitize_with(model::s(csl, "title").unwrap_or("Untitled"), untitled_if_empty);
    let title = if untitled_if_empty && title.is_empty() { "Untitled".to_string() } else { title };
    (format!("{} {} - {}", name_part, year, title), name_part)
}

/// CSL から `<頭文字>/<著者部> <年> - <題名>.pdf` の相対パスを組む（`All Papers` 起点）。今の mount（`mount::detect` の先）の名前
pub fn relative_target(csl: &serde_json::Value) -> (String, String) {
    let (stem, name_part) = stem_parts(csl, false);
    let filename = truncate_middle_chars(&stem, MAX_FILENAME_CHARS - 4) + ".pdf";
    (initial_dir(&name_part), filename)
}

/// `OpenCarrel/Library/All Papers` 起点の `<頭文字>/<著者部> <年> - <題名> [<添付の key>].pdf`。
/// ファイル名全体が [`MAX_FILENAME_BYTES`] 以内・NFC・中間を ` ... ` で省略（文字の境界と結合文字を壊さない）
pub fn library_target(csl: &serde_json::Value, att_key: &str) -> (String, String) {
    let (stem, name_part) = stem_parts(csl, true);
    let suffix = format!(" [{att_key}].pdf");
    let stem = stem.trim_start_matches(['.', ' ']);
    let budget = MAX_FILENAME_BYTES.saturating_sub(suffix.len());
    let cut = truncate_middle_bytes(stem, budget);
    let cut = cut.trim_end_matches(['.', ' ']);
    let initial = name_part
        .chars()
        .next()
        .filter(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "_".into());
    (initial, format!("{cut}{suffix}"))
}

/// bytes を Drive mount の互換レイアウトへ原子的に書き、最終絶対パスを返す。
/// 既存ファイルと衝突したら ` (2)` ` (3)` … を付番する。
/// 同じ名前へ同時に書く呼び手が何本あっても互いを壊さない: 一時ファイルは書き手ごとの別名（create_new）で、
/// 最終名へは「無ければ置く」の rename（[`rename_noreplace`]）で置く = 先を越されたら次の付番へ。
pub fn place_bytes(mount: &Path, csl: &serde_json::Value, bytes: &[u8]) -> Result<PathBuf> {
    let (initial, filename) = relative_target(csl);
    let dir = mount.join("All Papers").join(&initial);
    std::fs::create_dir_all(&dir)?;
    place_named(&dir, &filename, bytes)
}

/// `OpenCarrel/Library/`（`library` = その絶対パス）の `All Papers/<頭文字>/` へ [`library_target`] の名前で書く（付番と原子性は
/// [`place_bytes`] と同じ）。`att_key` = この PDF を記録する添付の行の key（書く前に決めておく）
pub fn place_library(library: &Path, csl: &serde_json::Value, att_key: &str, bytes: &[u8]) -> Result<PathBuf> {
    let (initial, filename) = library_target(csl, att_key);
    // 置き場（root）と Library/ は作り直さない（検査の後にクラウドが外れて空の殻を作る、を防ぐ）= 1 段ずつ create_dir で
    // All Papers/<頭文字>/ だけを作る。Library/ が無ければ NotFound（呼び手は managed へ降格する）
    let mut dir = library.to_path_buf();
    for seg in ["All Papers", initial.as_str()] {
        dir.push(seg);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {}
            Err(e) => return Err(e.into()),
        }
    }
    place_named(&dir, &filename, bytes)
}

/// 既にある `dir` に `filename` で原子的に置く（衝突は ` (n)` を付番）。フォルダは作らない（呼び手が作る）
fn place_named(dir: &Path, filename: &str, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write;
    let dir = dir.to_path_buf();
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(".openref-{:016x}.openreftmp", fastrand::u64(..)));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let written = file.write_all(bytes);
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    let stem = filename.strip_suffix(".pdf").unwrap_or(&filename);
    for n in 1u32.. {
        let dest = if n == 1 { dir.join(filename) } else { dir.join(format!("{stem} ({n}).pdf")) };
        if dest.exists() {
            continue;
        }
        // File Provider 配下でも同一ディレクトリ内 rename は原子的に通る
        match rename_noreplace(&tmp, &dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(CoreError::Io(e));
            }
        }
    }
    unreachable!()
}

/// `from` を `to` へ rename する。`to` が既にあれば上書きせず `AlreadyExists`。
/// macOS は `renamex_np(RENAME_EXCL)`（原子的）。EEXIST 以外の失敗（Drive の File Provider が RENAME_EXCL を扱えない等。
/// 実機の Drive で何が返るかは未確認）は「無ければ rename」（従来の動き = 確認と rename の間は原子的でない）に落とす
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_noreplace_with(from, to, rename_excl)
}

/// [`rename_noreplace`] の本体。`excl` = 原子的な「無ければ rename」（試験で失敗を差し込む）
fn rename_noreplace_with(
    from: &Path,
    to: &Path,
    excl: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match excl(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {}
        Err(e) => {
            // 実機の Drive が返す errno を見るため、プロセスで 1 回だけ記録する
            static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!(
                    "openref: renamex_np(RENAME_EXCL) が失敗したので確認 + rename に切り替えます ({}): {e} (errno {:?})",
                    to.display(),
                    e.raw_os_error()
                );
            }
        }
    }
    if to.exists() {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
    }
    std::fs::rename(from, to)
}

/// 原子的な「無ければ rename」。macOS 以外は Unsupported（黙って従来の動きへ）
fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let f = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let t = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: どちらも NUL 終端の C 文字列で、呼び出しの間生きている
        if unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) } == 0 {
            return Ok(());
        }
        Err(std::io::Error::last_os_error())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (from, to);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

/// `strip_bidi` = 向きの制御を空と見なす前に落とす（`OpenCarrel/Library/` の名前だけ = 制御文字だけの著者は Unknown に）
fn author_part(csl: &serde_json::Value, strip_bidi: bool) -> String {
    let families: Vec<String> = csl
        .get("author")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    a.get("family")
                        .or_else(|| a.get("literal"))
                        .and_then(|v| v.as_str())
                        .map(|s| sanitize_with(s, strip_bidi))
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    match families.len() {
        0 => "Unknown".into(),
        1 => families[0].clone(),
        2 => format!("{} and {}", families[0], families[1]),
        _ => format!("{} et al.", families[0]),
    }
}

fn initial_dir(name_part: &str) -> String {
    name_part
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "U".into())
}

/// ファイル名成分の無害化: `: ` → ` - `、パス区切り・禁止文字を除去、空白を畳む。NFC 正規化。
/// [`sanitize_component`] の前に、`strip_bidi` なら向きの制御を落とす
fn sanitize_with(s: &str, strip_bidi: bool) -> String {
    if strip_bidi {
        sanitize_component(&s.chars().filter(|&c| !bidi_control(c)).collect::<String>())
    } else {
        sanitize_component(s)
    }
}

fn sanitize_component(s: &str) -> String {
    let s: String = s.nfc().collect();
    let s = s.replace(": ", " - ").replace(':', " - ");
    let s: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            '<' | '>' | '|' | '"' | '*' | '?' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c == ' ' {
            if !prev_space {
                out.push(c);
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out.trim().trim_end_matches('.').trim().to_string()
}

/// 文字の向きの制御（埋め込み・上書き・隔離・LRM / RLM）
fn bidi_control(c: char) -> bool {
    matches!(c as u32, 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
}

/// 今の mount の名前の中間省略（前の版と同じ = 字で数える・前の版の名前から 1 バイトも変えない）
fn truncate_middle_chars(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    let keep = max_chars - 5; // " ... "
    let head = keep / 2 + keep % 2;
    let tail = keep / 2;
    let mut out: String = chars[..head].iter().collect();
    out.push_str(" ... ");
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// 切り口に置けない字（前の字に付く物 = 結合文字・異体字セレクタ・肌の色・ZWJ）
fn clings(c: char) -> bool {
    unicode_normalization::char::is_combining_mark(c)
        || matches!(c as u32, 0x200C | 0x200D | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

/// `OpenCarrel/Library/` の名前の中間省略: UTF-8 のバイト数 `max_bytes` に収める（頭と尾を残し ` ... ` を挿む）。切り口は字の境界で、
/// 結合文字・ZWJ の列を切り離さない（頭の次が前に付く字・頭が ZWJ で終わる・尾が前に付く字か ZWJ の直後で始まる、を避ける）。
/// 切り口に接する空白とドットは落とす
fn truncate_middle_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let keep_b = max_bytes.saturating_sub(5); // " ... "
    let (head_b, tail_b) = (keep_b / 2 + keep_b % 2, keep_b / 2);
    let mut h = 0; // 頭の字数
    let mut hb = 0;
    while h < chars.len() && hb + chars[h].len_utf8() <= head_b {
        hb += chars[h].len_utf8();
        h += 1;
    }
    let mut t = chars.len(); // 尾の始まり
    let mut tb = 0;
    while t > h && tb + chars[t - 1].len_utf8() <= tail_b {
        tb += chars[t - 1].len_utf8();
        t -= 1;
    }
    // 縮めるだけ = 上限は守られる。2 つの条件は互いに効く（ZWJ を外すと、その前の肌の色が次の字になる）= どちらも成り立たなくなるまで
    while h > 0 && (h < chars.len() && clings(chars[h]) || chars[h - 1] == '\u{200D}') {
        h -= 1;
    }
    while t < chars.len() && (clings(chars[t]) || chars[t - 1] == '\u{200D}') {
        t += 1;
    }
    let head: String = chars[..h].iter().collect();
    let tail: String = chars[t..].iter().collect();
    format!("{} ... {}", head.trim_end_matches(['.', ' ']), tail.trim_start_matches(['.', ' ']))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// renamex_np が EEXIST 以外（EPERM / EACCES / EXDEV / EIO 等）で失敗 → 「無ければ rename」に落ちて置ける。
    /// EEXIST はそのまま AlreadyExists（次の付番へ）・落ちた先が既存の名前なら AlreadyExists（上書きしない）
    #[test]
    fn rename_noreplace_falls_back_unless_eexist() {
        let dir = std::env::temp_dir().join(format!("openref-excl-{}-{}", std::process::id(), crate::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.tmp"), dir.join("a.pdf"));
        for errno in [libc::EPERM, libc::EACCES, libc::EXDEV, libc::EIO, libc::ENOTSUP, libc::EINVAL] {
            std::fs::write(&from, b"x").unwrap();
            std::fs::remove_file(&to).ok();
            rename_noreplace_with(&from, &to, |_, _| Err(std::io::Error::from_raw_os_error(errno))).unwrap();
            assert_eq!(std::fs::read(&to).unwrap(), b"x", "errno {errno}");
            assert!(!from.exists());
            // 落ちた先でも既存の名前は上書きしない
            std::fs::write(&from, b"y").unwrap();
            let e = rename_noreplace_with(&from, &to, |_, _| Err(std::io::Error::from_raw_os_error(errno))).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&to).unwrap(), b"x");
        }
        // EEXIST は落とさない（rename しない）
        std::fs::remove_file(&to).ok();
        let e = rename_noreplace_with(&from, &to, |_, _| Err(std::io::Error::from_raw_os_error(libc::EEXIST))).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(from.exists() && !to.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 同じ名前へ同時に書く 8 本: 8 つの別名（原名 + (2)〜(8)）に各自の中身が入り、一時ファイルが残らない
    /// （従来は確認と rename の間が原子的でなく、一時ファイル名も共有 = 上書き・欠落が起きた）
    #[test]
    fn place_bytes_concurrent_same_name_never_clobbers() {
        let mount = std::env::temp_dir().join(format!("openref-place-{}-{}", std::process::id(), crate::keys::new_key()));
        let csl = json!({"title": "Race", "author": [{"family": "Kato"}], "issued": {"date-parts": [[2026]]}});
        for _round in 0..5 {
            std::fs::remove_dir_all(&mount).ok();
            let bar = std::sync::Arc::new(std::sync::Barrier::new(8));
            let hs: Vec<_> = (0..8u8)
                .map(|i| {
                    let (mount, csl, bar) = (mount.clone(), csl.clone(), bar.clone());
                    std::thread::spawn(move || {
                        let bytes = vec![i; 200_000];
                        bar.wait();
                        (place_bytes(&mount, &csl, &bytes).unwrap(), bytes)
                    })
                })
                .collect();
            let placed: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
            let mut names: Vec<_> = placed.iter().map(|(p, _)| p.clone()).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), 8);
            for (p, bytes) in &placed {
                assert_eq!(&std::fs::read(p).unwrap(), bytes);
            }
            let dir = mount.join("All Papers/K");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 8, "一時ファイルが残っていない");
            assert!(dir.join("Kato 2026 - Race.pdf").exists() && dir.join("Kato 2026 - Race (8).pdf").exists());
        }
        std::fs::remove_dir_all(&mount).ok();
    }

    #[test]
    fn filename_rules_from_observed_layout() {
        // 3 名以上 = et al.・`: ` → ` - `
        let (dir, f) = relative_target(&json!({
            "title": "Meningioma: Molecular updates and imaging correlates",
            "author": [{"family":"Soni"},{"family":"A"},{"family":"B"}],
            "issued": {"date-parts": [[2025]]}
        }));
        assert_eq!(dir, "S");
        assert_eq!(f, "Soni et al. 2025 - Meningioma - Molecular updates and imaging correlates.pdf");

        // 二著者 = A and B
        let (_, f) = relative_target(&json!({
            "title": "Chest CT imaging",
            "author": [{"family":"Tanabe"},{"family":"Hirai"}],
            "issued": {"date-parts": [[2026]]}
        }));
        assert_eq!(f, "Tanabe and Hirai 2026 - Chest CT imaging.pdf");

        // 単著・CJK（頭文字フォルダは 1 字そのまま）
        let (dir, f) = relative_target(&json!({
            "title": "小児脳腫瘍 update―診断から治療まで―",
            "author": [{"family":"原田"}],
            "issued": {"date-parts": [[2026]]}
        }));
        assert_eq!(dir, "原");
        assert_eq!(f, "原田 2026 - 小児脳腫瘍 update―診断から治療まで―.pdf");

        // 小文字前置詞は大文字化して頭文字に（de Toledo-Mendes → D）
        let (dir, _) = relative_target(&json!({
            "title": "Mapping nodal metastasis",
            "author": [{"family":"de Toledo-Mendes"},{"family":"X"},{"family":"Y"}],
            "issued": {"date-parts": [[2025]]}
        }));
        assert_eq!(dir, "D");

        // 著者なし・年なし
        let (dir, f) = relative_target(&json!({"title": "Some report"}));
        assert_eq!(dir, "U");
        assert_eq!(f, "Unknown n.d. - Some report.pdf");
    }

    #[test]
    fn long_title_truncates_middle_at_150() {
        let long = "X".repeat(300);
        let (_, f) = relative_target(&json!({
            "title": long,
            "author": [{"family":"Mou"},{"family":"A"},{"family":"B"}],
            "issued": {"date-parts": [[2025]]}
        }));
        assert_eq!(f.chars().count(), 150);
        assert!(f.contains(" ... "));
        assert!(f.ends_with(".pdf"));
        assert!(f.starts_with("Mou et al. 2025 - "));
    }

    /// 今の mount の経路の名前は前の版と同じ（字で数える 150 字・バイトでは切らない・切り口もずらさない）: 和文 75 字はそのまま
    /// （255 バイトを超える）・146 字を超える入力は頭 71 字 + ` ... ` + 尾 70 字。結合文字の前でも字の数どおりに切る。実際に書ける
    #[test]
    fn legacy_names_stay_as_before() {
        let mount = std::env::temp_dir().join(format!("openref-jp-{}-{}", std::process::id(), crate::keys::new_key()));
        let t75 = "膵".repeat(70) + "の画像診断";
        let csl = json!({"title": t75, "author": [{"family":"佐藤"}], "issued": {"date-parts": [[2024]]}});
        let (_, f) = relative_target(&csl);
        assert_eq!(f, format!("佐藤 2024 - {t75}.pdf"));
        assert!(f.len() > 240, "{} バイト", f.len());
        assert_eq!(place_bytes(&mount, &csl, b"%PDF").unwrap().file_name().unwrap().to_str().unwrap(), f);
        // 146 字を超える: 前の版の中間省略（字で 71 + 70）と同じ（q + U+0301 は合成済みの字が無い = NFC でも 2 字のまま・
        // 頭の 71 字目の後が結合文字でも前の版と同じく字の数で切る）
        for long in ["膵".repeat(200), format!("{}{}", "q\u{301}".repeat(80), "膵".repeat(80))] {
            let csl = json!({"title": long, "author": [{"family":"佐藤"}], "issued": {"date-parts": [[2024]]}});
            let stem: Vec<char> = format!("佐藤 2024 - {long}").chars().collect();
            let want: String = stem[..71].iter().collect::<String>() + " ... " + &stem[stem.len() - 70..].iter().collect::<String>() + ".pdf";
            let (_, f) = relative_target(&csl);
            assert_eq!(f, want);
            assert_eq!(f.chars().count(), 150);
            assert_eq!(place_bytes(&mount, &csl, b"%PDF").unwrap().file_name().unwrap().to_str().unwrap(), f);
        }
        std::fs::remove_dir_all(&mount).ok();
    }

    /// `OpenCarrel/Library/` の名前: ` [key]` が末尾・240 バイト以内・NFC・字が壊れない・実際に書ける。
    /// 和文 120 字・絵文字と結合文字・著者なし年なし・末尾がドットと空白・禁止文字・先頭のドット・題名が無害化で空
    #[test]
    fn library_names_fit_and_keep_characters() {
        let dir = std::env::temp_dir().join(format!("openref-libname-{}-{}", std::process::id(), crate::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap(); // = 置き場の Library/（place_library は作らない）
        let emoji = "🧑‍⚕️👩🏽‍🔬 cafe\u{301} e\u{301}\u{302} 🇯🇵 ".repeat(12);
        let nfd_title = "がぎぐ".nfd().collect::<String>().repeat(40);
        let cases = [
            json!({"title": "膵".repeat(120), "author": [{"family":"佐藤"},{"family":"鈴木"},{"family":"高橋"}], "issued": {"date-parts": [[2024]]}}),
            json!({"title": emoji, "author": [{"family":"Émile"}], "issued": {"date-parts": [[2023]]}}),
            json!({"title": nfd_title, "author": [{"family":"ガ".nfd().collect::<String>()}]}),
            json!({"title": "No author no year"}),
            json!({"title": "Ends with dots and spaces . . .   ", "author": [{"family":"Kato"}]}),
            json!({"title": "a: b / c \\ d < e > f | g \" h * i ? j", "author": [{"family":"Kato"}], "issued": {"date-parts": [[2020]]}}),
            json!({"title": "x", "author": [{"literal":".NET Foundation"}]}),
            json!({"title": "???", "author": [{"family":"Kato"}]}),
            json!({"title": "invoice\u{202E}fdp.exe\u{2066}x\u{2069}\u{200F}", "author": [{"family":"Kato"}]}),
            json!({"title": format!("{} end.", "あ".repeat(300) + "   ...  "), "author": [{"family":"Ito"}]}),
        ];
        for csl in &cases {
            let key = crate::keys::new_key();
            let (initial, name) = library_target(csl, &key);
            assert!(name.len() <= MAX_FILENAME_BYTES, "{} バイト: {name}", name.len());
            assert!(initial.len() + 1 + name.len() <= MAX_FILENAME_BYTES + 13, "{initial}");
            assert!(name.ends_with(&format!(" [{key}].pdf")), "{name}");
            assert_eq!(name.nfc().collect::<String>(), name, "NFC でない: {name}");
            assert!(!name.starts_with('.') && !name.starts_with(' '), "{name}");
            let stem = name.strip_suffix(&format!(" [{key}].pdf")).unwrap();
            assert!(!stem.ends_with('.') && !stem.ends_with(' ') && !stem.is_empty(), "末尾: {name:?}");
            assert!(!name.chars().any(|c| matches!(c, ':' | '/' | '\\' | '<' | '>' | '|' | '"' | '*' | '?')), "{name}");
            assert!(!name.chars().any(|c| matches!(c as u32, 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069)), "向きの制御: {name:?}");
            if let Some((h, t)) = stem.split_once(" ... ") {
                // 切り口: 結合文字・ZWJ・肌の色で始まらない / ZWJ で終わらない・空白とドットで接しない
                assert!(!t.chars().next().is_some_and(clings), "尾が結合文字で始まる: {t:?}");
                assert!(!h.ends_with('\u{200D}') && !h.ends_with([' ', '.']) && !t.starts_with([' ', '.']), "{stem:?}");
            }
            assert!(initial == "_" || initial.chars().all(char::is_alphanumeric), "{initial}");
            let p = place_library(&dir, csl, &key, b"%PDF").unwrap();
            assert_eq!(p.file_name().unwrap().to_str().unwrap(), name);
        }
        let (i, n) = library_target(&cases[3], "AB12CD34");
        assert_eq!((i.as_str(), n.as_str()), ("U", "Unknown n.d. - No author no year [AB12CD34].pdf"));
        assert_eq!(library_target(&cases[4], "K").1, "Kato n.d. - Ends with dots and spaces [K].pdf");
        assert_eq!(library_target(&cases[5], "K").1, "Kato 2020 - a - b - c - d e f g h i j [K].pdf");
        assert_eq!(library_target(&cases[6], "K"), ("_".into(), "NET Foundation n.d. - x [K].pdf".into()));
        assert_eq!(library_target(&cases[7], "K").1, "Kato n.d. - Untitled [K].pdf");
        // 文字の向きの制御は落とす（名前の見た目を偽らない）
        assert_eq!(library_target(&cases[8], "K").1, "Kato n.d. - invoicefdp.exex [K].pdf");
        // 向きの制御だけの題名・著者 = Untitled / Unknown（名前の欄を空にしない）
        let only = json!({"title": "\u{202E}\u{2066}", "author": [{"family": "\u{200F}"}]});
        assert_eq!(library_target(&only, "K"), ("U".into(), "Unknown n.d. - Untitled [K].pdf".into()));
        // 和文の長い題名は頭と尾が残る（` ... ` で省略）
        let jp = library_target(&cases[0], "K").1;
        assert!(jp.starts_with("佐藤 et al. 2024 - 膵") && jp.contains(" ... ") && jp.ends_with("膵 [K].pdf"), "{jp}");
        // 同じ書誌を 2 つ添付しても別の名前（key が違う）・同じ key なら付番
        let a = place_library(&dir, &cases[0], "AAAAAAAA", b"1").unwrap();
        let b = place_library(&dir, &cases[0], "BBBBBBBB", b"2").unwrap();
        let c = place_library(&dir, &cases[0], "AAAAAAAA", b"3").unwrap();
        assert!(a != b && a != c && b != c);
        assert!(c.to_string_lossy().ends_with("[AAAAAAAA] (2).pdf"), "{c:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 置き場の Library/ が消えていたら（クラウドが外れた）作り直さずに Err・置き場そのものも作らない。All Papers/ が無いだけなら作る
    #[test]
    fn place_library_never_recreates_root() {
        let base = std::env::temp_dir().join(format!("openref-noroot-{}-{}", std::process::id(), crate::keys::new_key()));
        let csl = json!({"title": "T", "author": [{"family":"Kato"}]});
        let lib = base.join("OpenCarrel/Library");
        assert!(place_library(&lib, &csl, "K", b"%PDF").is_err());
        assert!(!base.join("OpenCarrel").exists(), "置き場を作り直した");
        std::fs::create_dir_all(&lib).unwrap();
        let p = place_library(&lib, &csl, "K", b"%PDF").unwrap();
        assert_eq!(p, lib.join("All Papers/K/Kato n.d. - T [K].pdf"));
        std::fs::remove_dir_all(&base).ok();
    }

    /// 切り口の総当たり: 上限を 1 バイトずつ変えて、頭が「前に付く字」の前で切れない（頭の次の字が結合文字・頭が ZWJ で終わる、が無い）・
    /// 尾が前に付く字で始まらない・ZWJ の直後で始まらない・切り口に空白とドットが接しない・上限を守る
    #[test]
    fn truncate_cut_edges_sweep() {
        // 試験の側の判定（本体の clings を使わない = 本体を壊したら気づく）: 結合文字（一般カテゴリ M）・ZWJ・異体字セレクタ・肌の色
        let attaches = |c: char| {
            unicode_normalization::char::is_combining_mark(c) || ['\u{200D}', '\u{FE0F}', '\u{1F3FB}', '\u{1F3FC}', '\u{1F3FD}', '\u{1F3FE}', '\u{1F3FF}'].contains(&c)
        };
        let samples = [
            "e\u{301}x\u{308}\u{323}a\u{301} ".repeat(30),
            "👩🏽‍🔬🧑‍⚕️👨‍👩‍👧 ".repeat(20),
            "a\u{200D}b\u{200D}c\u{200D}".repeat(40),
            "ab. c .. d  ".repeat(30),
            "が".nfd().collect::<String>().repeat(80).nfc().collect::<String>() + &"k\u{301}".repeat(60),
        ];
        for s in &samples {
            let chars: Vec<char> = s.chars().collect();
            for budget in 12..s.len().min(160) {
                let out = truncate_middle_bytes(s, budget);
                assert!(out.len() <= budget, "{budget}: {} > {budget}", out.len());
                let Some((h, t)) = out.split_once(" ... ") else { continue };
                assert!(s.starts_with(h) && s.ends_with(t), "{budget}: 頭と尾が元の一部でない");
                let hc = h.chars().count();
                let ts = chars.len() - t.chars().count(); // 元の中の尾の始まり
                assert!(!chars.get(hc).is_some_and(|&c| attaches(c)), "{budget}: 頭の次が前に付く字: {h:?}");
                assert!(!h.ends_with('\u{200D}'), "{budget}: 頭が ZWJ で終わる: {h:?}");
                assert!(!t.chars().next().is_some_and(attaches), "{budget}: 尾が前に付く字で始まる: {t:?}");
                assert!(t.is_empty() || chars[ts - 1] != '\u{200D}', "{budget}: 尾が ZWJ の直後で始まる: {t:?}");
                assert!(!h.ends_with([' ', '.']) && !t.starts_with([' ', '.']), "{budget}: {out:?}");
            }
        }
    }

    #[test]
    fn sanitize_slashes_and_quotes() {
        let (_, f) = relative_target(&json!({
            "title": "PI-RADS/LI-RADS \"v2\" <update>?",
            "author": [{"family":"Kato"}],
            "issued": {"date-parts": [[2024]]}
        }));
        assert_eq!(f, "Kato 2024 - PI-RADS-LI-RADS v2 update.pdf");
    }
}
