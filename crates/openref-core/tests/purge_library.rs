//! 完全に削除で置き場の PDF を消す: 消えるのは、消される添付の行が指していた、今の置き場の `Library/` の中
//! （実体で）・名前の末尾がその添付自身の key・通常のファイル、を全部満たす物だけ。DB を確定してからファイルを消す
use openref_core::{carrel_root, edit, Db};
use std::path::{Path, PathBuf};

struct F {
    dir: PathBuf,
    root: PathBuf,
    db: Db,
}
impl Drop for F {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl F {
    fn new(tag: &str) -> F {
        let dir = std::env::temp_dir().join(format!("openref-purge-{tag}-{}-{}", std::process::id(), openref_core::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let root = dir.join("OpenCarrel");
        carrel_root::ensure_layout(&root, "dev").unwrap();
        let db = Db::open(&dir.join("app/openref.sqlite")).unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        F { dir, root, db }
    }
    fn file(&self, p: &Path) -> PathBuf {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"%PDF").unwrap();
        p.to_path_buf()
    }
    /// item（ゴミ箱の中）に添付を 1 つ
    fn item_with(&self, item: &str, att: &str, path: &Path) {
        self.db.conn.execute("INSERT INTO items (key, csl, deleted_at) VALUES (?1, '{\"title\":\"T\"}', datetime('now'))", [item]).unwrap();
        let id = self.db.conn.last_insert_rowid();
        self.db
            .conn
            .execute("INSERT INTO attachments (key, item_id, mode, path) VALUES (?1, ?2, 'linked', ?3)", rusqlite::params![att, id, path.to_string_lossy()])
            .unwrap();
    }
    fn ap(&self, name: &str) -> PathBuf {
        self.root.join("Library/All Papers/S").join(name)
    }
}

/// 消える（付番つきも）・ゴミ箱に入れるだけでは消えない
#[test]
fn own_library_pdf_is_removed() {
    let f = F::new("own");
    let a = f.file(&f.ap("Smith 2020 - T [ATT00001].pdf"));
    let b = f.file(&f.ap("Smith 2020 - T [ATT00002] (2).pdf"));
    f.db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', '{}')", []).unwrap();
    f.db.conn.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATT00001', 1, 'linked', ?1)", [a.to_string_lossy()]).unwrap();
    f.db.conn.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATT00002', 1, 'linked', ?1)", [b.to_string_lossy()]).unwrap();
    edit::trash(&f.db, "ITEM0001").unwrap();
    assert!(a.exists() && b.exists(), "ゴミ箱に入れるだけで消した");
    let p = edit::purge(&f.db, "ITEM0001").unwrap();
    assert_eq!((p.files_removed, p.files_kept, p.files_unreachable), (2, 0, 0));
    assert!(!a.exists() && !b.exists());
}

/// 残る: key が違う名前・置き場の外（Paperpile/ も）・symlink・別の行が指している
#[test]
fn other_files_are_kept() {
    let f = F::new("keep");
    let wrong = f.file(&f.ap("Smith 2020 - T [OTHERKEY].pdf"));
    f.item_with("ITEM0001", "ATT00001", &wrong);
    let outside = f.file(&f.dir.join("Paperpile/All Papers/S/Smith 2020 - T [ATT00002].pdf"));
    f.item_with("ITEM0002", "ATT00002", &outside);
    let target = f.file(&f.dir.join("elsewhere/real.pdf"));
    let link = f.ap("Link [ATT00003].pdf");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    f.item_with("ITEM0003", "ATT00003", &link);
    let shared = f.file(&f.ap("Shared [ATT00004].pdf"));
    f.item_with("ITEM0004", "ATT00004", &shared);
    f.db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0005', '{}')", []).unwrap();
    let id: i64 = f.db.conn.last_insert_rowid();
    f.db.conn.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATT00005', ?1, 'linked', ?2)", rusqlite::params![id, shared.to_string_lossy()]).unwrap();
    // 置き場の中を symlink で指す置き場の外の名前（実体は置き場の外）
    let outer = f.file(&f.dir.join("outer/X [ATT00006].pdf"));
    std::fs::create_dir_all(f.root.join("Library/All Papers/L")).unwrap();
    std::os::unix::fs::symlink(f.dir.join("outer"), f.root.join("Library/All Papers/O")).unwrap();
    f.item_with("ITEM0006", "ATT00006", &f.root.join("Library/All Papers/O/X [ATT00006].pdf"));
    for k in ["ITEM0001", "ITEM0002", "ITEM0003", "ITEM0004", "ITEM0006"] {
        let p = edit::purge(&f.db, k).unwrap();
        assert_eq!((p.files_removed, p.files_kept), (0, 1), "{k}");
    }
    assert!(wrong.exists() && outside.exists() && target.exists() && std::fs::symlink_metadata(&link).is_ok() && shared.exists() && outer.exists());
}

/// 置き場が見えない → 消さずに結果（files_unreachable）に出す
#[test]
fn unreachable_root_keeps_and_reports() {
    let f = F::new("unreach");
    let a = f.file(&f.ap("Smith 2020 - T [ATT00001].pdf"));
    f.item_with("ITEM0001", "ATT00001", &a);
    let moved = f.dir.join("moved");
    std::fs::rename(&f.root, &moved).unwrap();
    let p = edit::purge(&f.db, "ITEM0001").unwrap();
    std::fs::rename(&moved, &f.root).unwrap();
    assert_eq!((p.files_removed, p.files_unreachable), (0, 1));
    assert!(a.exists());
}

/// DB の commit の前に落ちた（削除が失敗した）→ ファイルは残る
#[test]
fn failure_before_commit_keeps_file() {
    let f = F::new("fail");
    let a = f.file(&f.ap("Smith 2020 - T [ATT00001].pdf"));
    f.item_with("ITEM0001", "ATT00001", &a);
    f.db.conn.execute_batch("CREATE TEMP TRIGGER no_delete BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'injected'); END;").unwrap();
    assert!(edit::purge(&f.db, "ITEM0001").is_err());
    assert!(a.exists(), "DB を確定する前にファイルを消した");
    let n: i64 = f.db.conn.query_row("SELECT count(*) FROM attachments", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

/// 同じファイルを別の綴り（NFD）で指す行・ゴミ箱の中の別の文献の行があれば消さない
#[test]
fn shared_by_nfd_or_trashed_row_is_kept() {
    use unicode_normalization::UnicodeNormalization;
    let f = F::new("nfd");
    let s = f.file(&f.ap("S [ATTSH001].pdf"));
    f.item_with("ITEMSH01", "ATTSH001", &s);
    f.item_with("ITEMSH02", "ATTSH002", &s);
    assert_eq!(edit::purge(&f.db, "ITEMSH01").unwrap().files_removed, 0);
    assert!(s.exists());
    let n = f.file(&f.root.join("Library/All Papers/が/がん 2019 - ガイド [ATTNF001].pdf"));
    f.item_with("ITEMNF01", "ATTNF001", &n);
    let nfd: String = n.to_string_lossy().nfd().collect();
    assert_ne!(nfd, n.to_string_lossy());
    f.db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEMNF02', '{}')", []).unwrap();
    let id = f.db.conn.last_insert_rowid();
    f.db.conn.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('ATTNF002', ?1, 'linked', ?2)", rusqlite::params![id, nfd]).unwrap();
    let p = edit::purge(&f.db, "ITEMNF01").unwrap();
    assert_eq!((p.files_removed, p.files_kept), (0, 1));
    assert!(n.exists());
}
