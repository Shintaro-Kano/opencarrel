//! Drive mount と DB の差分スキャン（報告のみ）。
//! Paperpile との併用期に、Paperpile 側で足された新論文を検出する。

use crate::{Db, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug)]
pub struct SyncReport {
    pub mount_pdfs: usize,
    pub linked: usize,
    pub new_files: Vec<String>,
    pub orphans: Vec<String>,
    /// 列挙が 0 件なのに linked 添付の実体 stat は通る = OS が readdir を拒否している
    /// （macOS TCC / File Provider）。この状態では新規検出は機能しない。
    pub enumeration_blocked: bool,
}

pub fn scan(db: &Db, mount: &Path) -> Result<SyncReport> {
    // mount 側: 全 PDF（NFC 正規化した絶対パス → 表示用相対パス）
    let mut mount_files: Vec<(String, String)> = Vec::new();
    let file_entry = |p: &Path| -> (String, String) {
        (p.to_string_lossy().nfc().collect(), p.strip_prefix(mount).unwrap_or(p).to_string_lossy().to_string())
    };
    for entry in walkdir::WalkDir::new(mount).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .map_or(false, |e| e.eq_ignore_ascii_case("pdf"))
        {
            mount_files.push(file_entry(entry.path()));
        }
    }

    // File Provider（Drive for Desktop）配下は環境によって readdir 列挙が空になることがある。
    // その場合は find(1) に fallback（直接 stat は常に通るため existence 判定には影響しない）。
    if mount_files.is_empty() {
        for line in find_pdfs(mount) {
            mount_files.push(file_entry(Path::new(&line)));
        }
        if !mount_files.is_empty() {
            eprintln!("(note) ディレクトリ列挙が空だったため find(1) fallback を使用");
        }
    }

    // DB 側: linked 添付
    let mut stmt = db
        .conn
        .prepare("SELECT path FROM attachments WHERE mode = 'linked'")?;
    let linked: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let linked_nfc: HashSet<String> = linked.iter().map(|p| p.nfc().collect()).collect();

    let mut new_files: Vec<String> = mount_files
        .iter()
        .filter(|(abs, _)| !linked_nfc.contains(abs))
        .map(|(_, rel)| rel.clone())
        .collect();
    new_files.sort();

    // 実体の有無は生のパスで 1 回だけ調べる（orphans と列挙ブロックの判定で使い回す）
    let exists: Vec<bool> = linked.iter().map(|p| Path::new(p.as_str()).exists()).collect();
    let orphans: Vec<String> = linked
        .iter()
        .zip(&exists)
        .filter(|(_, e)| !**e)
        .map(|(p, _)| p.clone())
        .collect();

    // 列挙 0 件でも mount 配下の linked 実体が stat できる場合は「列挙ブロック」と判定。
    // 配下かどうかは両辺を NFC にして成分で比べる（文字列の前方一致だと `<mount>2/…` も拾う）
    let mount_nfc = PathBuf::from(mount.to_string_lossy().nfc().collect::<String>());
    let enumeration_blocked = mount_files.is_empty()
        && linked
            .iter()
            .zip(&exists)
            .any(|(p, e)| *e && Path::new(&p.nfc().collect::<String>()).starts_with(&mount_nfc));
    let new_files = if enumeration_blocked { Vec::new() } else { new_files };

    Ok(SyncReport {
        mount_pdfs: mount_files.len(),
        linked: linked.len(),
        new_files,
        orphans,
        enumeration_blocked,
    })
}

/// find(1) で mount 配下の PDF を列挙する（拡張子は walkdir 側と同じく大小無視 = `.PDF` も拾う）。find が失敗すれば空
fn find_pdfs(mount: &Path) -> Vec<String> {
    match std::process::Command::new("/usr/bin/find").arg(mount).args(["-type", "f", "-iname", "*.pdf"]).output() {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_fallback_ignores_extension_case() {
        let dir = std::env::temp_dir().join(format!("openref-sync-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("All Papers/K")).unwrap();
        for f in ["All Papers/K/a.pdf", "All Papers/K/B.PDF", "All Papers/c.Pdf", "All Papers/note.txt", "All Papers/pdf"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut got: Vec<String> = find_pdfs(&dir)
            .iter()
            .map(|p| Path::new(p).strip_prefix(&dir).unwrap().to_string_lossy().to_string())
            .collect();
        got.sort();
        assert_eq!(got, ["All Papers/K/B.PDF", "All Papers/K/a.pdf", "All Papers/c.Pdf"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// linked の行を path だけで入れた in-memory の DB
    fn db_with_linked(paths: &[String]) -> Db {
        let db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{\"title\":\"x\",\"type\":\"article-journal\"}')")
            .unwrap();
        for (i, p) in paths.iter().enumerate() {
            db.conn
                .execute(
                    "INSERT INTO attachments (key, item_id, mode, path) VALUES (?1, 1, 'linked', ?2)",
                    rusqlite::params![format!("ATT{i:05}"), p],
                )
                .unwrap();
        }
        db
    }

    /// 列挙が 0 件で、mount の下の linked の実体が見える = 列挙ブロック。DB の path が NFD・mount が NFC でも同じフォルダと見る
    #[test]
    fn enumeration_blocked_matches_mount_across_normalization() {
        let base = std::env::temp_dir().join(format!("openref-sync-nfd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mount = base.join("マイドライブ".nfc().collect::<String>());
        std::fs::create_dir_all(mount.join("All Papers")).unwrap();
        // 列挙に掛からない実体（.pdf でない）= 列挙 0 件のまま stat だけ通る状態を作る
        let file = mount.join("All Papers").join("a.bin");
        std::fs::write(&file, b"x").unwrap();
        let nfd: String = file.to_string_lossy().nfd().collect();
        assert_ne!(nfd, file.to_string_lossy(), "NFD と NFC で字が違う名前で試す");
        let db = db_with_linked(&[nfd]);
        let r = scan(&db, &mount).unwrap();
        assert_eq!(r.mount_pdfs, 0);
        assert!(r.orphans.is_empty());
        assert!(r.enumeration_blocked);
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// 名前の頭が同じだけの隣のフォルダ（`<mount>2/…`）の実体は、mount の下と見ない
    #[test]
    fn enumeration_blocked_ignores_sibling_with_same_prefix() {
        let base = std::env::temp_dir().join(format!("openref-sync-sib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mount = base.join("Paperpile");
        std::fs::create_dir_all(&mount).unwrap();
        let sibling = base.join("Paperpile2");
        std::fs::create_dir_all(&sibling).unwrap();
        let file = sibling.join("a.bin");
        std::fs::write(&file, b"x").unwrap();
        let db = db_with_linked(&[file.to_string_lossy().to_string()]);
        let r = scan(&db, &mount).unwrap();
        assert_eq!(r.mount_pdfs, 0);
        assert!(!r.enumeration_blocked);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
