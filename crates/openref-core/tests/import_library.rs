//! 移行（Paperpile / Zotero）のコピー先 = 置き場 `OpenCarrel/Library/All Papers/`（置き場があるとき）。
//! 置き場あり / なし / 見えない の 3 通りのコピー先・もう一度流しても二重にコピーしない・前の版で storage/ にコピー済みの移行を
//! 置き場の設定の後に流しても二重にしない・止めた後に孤児を残さない・**移行元のフォルダの全項目（名前・大きさ・mtime）が前後で不変**
use openref_core::{
    carrel_root,
    import::{self, apply, files::AttachmentRoots, AttachmentMode, ImportSource},
    Db,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

struct F {
    dir: PathBuf,
    /// 移行元のフォルダ（書き出しの JSON と PDF）
    export: PathBuf,
    db: PathBuf,
    root: PathBuf,
}

impl Drop for F {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl F {
    fn new(records: Value) -> Self {
        let dir = std::env::temp_dir().join(format!("openref-implib-{}-{}", std::process::id(), openref_core::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let export = dir.join("export");
        std::fs::create_dir_all(&export).unwrap();
        std::fs::write(export.join("library.json"), records.to_string()).unwrap();
        Self { db: dir.join("app/openref.sqlite"), root: dir.join("roots/OpenCarrel"), export, dir }
    }
    fn pdf(&self, name: &str, bytes: &[u8]) {
        let p = self.export.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
    fn input(&self) -> import::ImportInput {
        import::paperpile::read_input(&self.export.join("library.json"), ImportSource { id: "lib".into(), format: "paperpile".into() }).unwrap()
    }
    fn roots(&self) -> AttachmentRoots {
        AttachmentRoots::new(std::slice::from_ref(&self.export)).unwrap()
    }
    /// 置き場を作って設定する（`ensure_layout` = 選んだときと同じ形）
    fn set_root(&self) {
        carrel_root::ensure_layout(&self.root, "dev-test").unwrap();
        let db = Db::open(&self.db).unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &self.root.to_string_lossy()).unwrap();
    }
    fn plan(&self, mode: AttachmentMode) -> import::plan::ImportPlan {
        apply::prepare(&self.db, &self.input(), &self.roots(), mode).unwrap()
    }
    fn run_with(&self, mode: AttachmentMode, cancel: &AtomicBool, mut progress: impl FnMut(&apply::Progress)) -> apply::ImportReport {
        let input = self.input();
        let plan = self.plan(mode);
        apply::execute(&self.db, &self.export.join("library.json"), &input, &plan, &self.roots(), cancel, |p| progress(p)).unwrap()
    }
    fn run(&self, mode: AttachmentMode) -> apply::ImportReport {
        self.run_with(mode, &AtomicBool::new(false), |_| {})
    }
    fn rows(&self) -> Vec<(String, String, String, Option<String>)> {
        let db = Db::open(&self.db).unwrap();
        let mut st = db.conn.prepare("SELECT key, mode, path, md5 FROM attachments ORDER BY id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }
    fn scalar(&self, sql: &str) -> i64 {
        Db::open(&self.db).unwrap().conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// フォルダの全項目（相対パス・種類・大きさ・mtime の ns）= 前後で比べる
fn listing(dir: &Path) -> Vec<(String, bool, u64, i128)> {
    let mut out = Vec::new();
    for e in walkdir_all(dir) {
        let m = std::fs::symlink_metadata(&e).unwrap();
        let mt = m.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i128;
        out.push((e.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), m.is_dir(), if m.is_dir() { 0 } else { m.len() }, mt));
    }
    out.sort();
    out
}

fn walkdir_all(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out
}

/// 置き場の `All Papers/` の下のファイル（隠しを含む = 一時ファイルの残りも数える）
fn library_files(root: &Path) -> Vec<PathBuf> {
    let ap = root.join("Library/All Papers");
    if !ap.exists() {
        return Vec::new();
    }
    let mut v: Vec<PathBuf> = walkdir_all(&ap).into_iter().filter(|p| p.is_file()).collect();
    v.sort();
    v
}

fn md5(p: &Path) -> String {
    format!("{:x}", md5::compute(std::fs::read(p).unwrap()))
}

fn records() -> Value {
    json!([
        {"_id":"one","title":"Meningioma: Molecular Features","author":[{"first":"Ann","last":"Smith"}],"published":{"year":"2020"},
         "attachments":[{"_id":"a","filename":"a.pdf"},{"_id":"b","filename":"sub/b.pdf"}]},
        {"_id":"two","title":"胆道の画像診断","author":[{"first":"太郎","last":"山田"}],"published":{"year":"2019"},
         "attachments":[{"_id":"c","filename":"c.pdf"}]},
        {"_id":"three","title":"No PDF"}
    ])
}

fn fixture() -> F {
    let f = F::new(records());
    f.pdf("a.pdf", b"%PDF-1.4 a");
    f.pdf("sub/b.pdf", b"%PDF-1.4 bbbb");
    f.pdf("c.pdf", b"%PDF-1.4 cc");
    f
}

/// 置き場なし: 今までどおり storage/ の managed（置き場の欄は空）
#[test]
fn no_root_copies_into_storage_as_before() {
    let f = fixture();
    let before = listing(&f.export);
    let plan = f.plan(AttachmentMode::Copy);
    assert_eq!(plan.library_dir, None);
    f.run(AttachmentMode::Copy);
    let rows = f.rows();
    assert_eq!(rows.len(), 3);
    let storage = f.db.parent().unwrap().join("storage");
    assert!(rows.iter().all(|r| r.1 == "managed" && Path::new(&r.2).starts_with(&storage)), "{rows:?}");
    assert!(!f.root.exists());
    assert_eq!(listing(&f.export), before, "移行元のフォルダが変わった");
}

/// 置き場あり: `Library/All Papers/<頭文字>/<名前> [<添付の key>].pdf` へ linked・md5 が元と同じ・storage/ を作らない・
/// もう一度流しても二重にコピーしない（行も置き場のファイルも増えない・コピーの控えも増えない）・移行元は不変
#[test]
fn root_copies_into_library_linked_and_rerun_does_not_copy_again() {
    let f = fixture();
    f.set_root();
    let before = listing(&f.export);
    let plan = f.plan(AttachmentMode::Copy);
    assert_eq!(plan.library_dir.as_deref(), Some(f.root.join("Library").as_path()));
    assert!(plan.library_display.as_deref().is_some_and(|d| d.ends_with("OpenCarrel/Library")), "{:?}", plan.library_display);
    let report = f.run(AttachmentMode::Copy);
    assert!(report.notices.iter().all(|n| !n.contains("Mac 内")), "{:?}", report.notices);
    let rows = f.rows();
    assert_eq!(rows.len(), 3);
    let lib = f.root.join("Library/All Papers");
    for (key, mode, path, row_md5) in &rows {
        let p = Path::new(path);
        assert_eq!(mode, "linked");
        assert!(p.starts_with(&lib), "{path}");
        assert!(p.file_name().unwrap().to_string_lossy().ends_with(&format!(" [{key}].pdf")), "{path}");
        assert_eq!(p.parent().unwrap().parent().unwrap(), lib);
        assert_eq!(row_md5.as_deref(), Some(md5(p).as_str()));
    }
    let names: Vec<String> = rows.iter().map(|r| Path::new(&r.2).file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n.starts_with("Smith 2020 - Meningioma - Molecular Features [")), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("山田 2019 - 胆道の画像診断 [")), "{names:?}");
    assert!(!f.db.parent().unwrap().join("storage").exists(), "置き場があるのに storage/ を作った");
    let files = library_files(&f.root);
    assert_eq!(files.len(), 3, "{files:?}");
    let ledger = f.scalar("SELECT count(*) FROM import_files");
    // もう一度（2 回）流す: 行・ファイル・控えが増えない・状態は existing
    for _ in 0..2 {
        let again = f.run(AttachmentMode::Copy);
        assert_eq!(f.rows(), rows);
        assert_eq!(library_files(&f.root), files);
        assert_eq!(f.scalar("SELECT count(*) FROM import_files"), ledger, "二重にコピーした（控えが増えた）");
        let st: Vec<&str> = again.results.iter().flat_map(|r| r.attachments.iter().map(|a| a.status.as_str())).collect();
        assert!(st.iter().all(|s| *s == "existing"), "{st:?}");
    }
    assert_eq!(listing(&f.export), before, "移行元のフォルダが変わった");
}

/// 置き場が見えない（設定はあるがフォルダが無い）: storage/ へ降格して報告（notices）に書く・置き場は作らない
#[test]
fn unreachable_root_demotes_to_storage_and_says_so() {
    let f = fixture();
    {
        let db = Db::open(&f.db).unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &f.root.to_string_lossy()).unwrap();
    }
    let before = listing(&f.export);
    let plan = f.plan(AttachmentMode::Copy);
    assert_eq!(plan.library_dir, None);
    assert!(plan.warnings.iter().any(|w| w.contains("見えない") && w.contains("Mac 内")), "{:?}", plan.warnings);
    let report = f.run(AttachmentMode::Copy);
    assert!(report.notices.iter().any(|w| w.contains("見えない") && w.contains("Mac 内")), "{:?}", report.notices);
    // フォルダの名前がふつう（OpenCarrel）= 括弧で同じ語を並べない
    assert!(report.notices.iter().chain(&plan.warnings).all(|w| !w.contains("（OpenCarrel）")), "{:?} {:?}", plan.warnings, report.notices);
    let storage = f.db.parent().unwrap().join("storage");
    assert!(f.rows().iter().all(|r| r.1 == "managed" && Path::new(&r.2).starts_with(&storage)));
    assert!(!f.root.exists(), "見えない置き場を作った");
    assert_eq!(listing(&f.export), before);
}

/// 置き場が事前確認の後に見えなくなった（実行のときに見直す）: storage/ へ降格・報告に書く
#[test]
fn root_vanishing_after_preview_demotes_at_execute() {
    let f = fixture();
    f.set_root();
    let input = f.input();
    let plan = f.plan(AttachmentMode::Copy);
    assert!(plan.library_dir.is_some());
    std::fs::rename(&f.root, f.dir.join("roots/moved")).unwrap();
    let report = apply::execute(&f.db, &f.export.join("library.json"), &input, &plan, &f.roots(), &AtomicBool::new(false), |_| {}).unwrap();
    assert!(report.notices.iter().any(|w| w.contains("Mac 内")), "{:?}", report.notices);
    assert!(f.rows().iter().all(|r| r.1 == "managed"));
    assert!(!f.root.exists());
}

/// 前の版で storage/ にコピー済みの移行 → 置き場を設定 → もう一度流す: 既にある添付はそのまま（storage/ の managed）・
/// 置き場へはコピーしない（まとめるのは「まとめる」の役目）
#[test]
fn storage_copies_from_before_are_kept_when_root_is_set_later() {
    let f = fixture();
    f.run(AttachmentMode::Copy);
    let rows = f.rows();
    let ledger = f.scalar("SELECT count(*) FROM import_files");
    f.set_root();
    let before = listing(&f.export);
    f.run(AttachmentMode::Copy);
    assert_eq!(f.rows(), rows);
    assert_eq!(library_files(&f.root), Vec::<PathBuf>::new(), "置き場へ二重にコピーした");
    assert_eq!(f.scalar("SELECT count(*) FROM import_files"), ledger);
    assert_eq!(listing(&f.export), before);
}

/// リンクを選んだ移行は置き場があってもコピーしない（元を指す linked・置き場にも storage/ にも書かない）
#[test]
fn link_mode_with_root_writes_nothing() {
    let f = fixture();
    f.set_root();
    let before = listing(&f.export);
    f.run(AttachmentMode::Link);
    assert!(f.rows().iter().all(|r| r.1 == "linked" && Path::new(&r.2).starts_with(&f.export)));
    assert!(library_files(&f.root).is_empty());
    assert!(!f.db.parent().unwrap().join("storage").exists());
    assert_eq!(listing(&f.export), before);
}

/// コピーの途中で止める → 置き場に一時ファイルも書きかけも残らない（片付けは置き場の名前の規則で確かめる）→ もう一度流すと
/// 残りだけ進み、ファイルは添付ごとに 1 つ
#[test]
fn cancel_during_library_copy_leaves_no_orphans_and_resumes() {
    let f = F::new(records());
    let mut big = b"%PDF-".to_vec();
    big.resize(300_000, b'x');
    f.pdf("a.pdf", &big);
    f.pdf("sub/b.pdf", b"%PDF-1.4 bbbb");
    f.pdf("c.pdf", b"%PDF-1.4 cc");
    f.set_root();
    let before = listing(&f.export);
    let cancel = AtomicBool::new(false);
    let report = f.run_with(AttachmentMode::Copy, &cancel, |p| {
        if p.phase == "copy" && p.bytes > 0 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(report.state, "cancelled");
    assert_eq!(f.scalar("SELECT count(*) FROM import_files WHERE state IN ('planned','ready')"), 0, "片付けていない控え");
    assert!(library_files(&f.root).is_empty(), "孤児: {:?}", library_files(&f.root));
    f.run(AttachmentMode::Copy);
    let rows = f.rows();
    assert_eq!(rows.len(), 3);
    assert_eq!(library_files(&f.root).len(), 3, "{:?}", library_files(&f.root));
    assert!(rows.iter().all(|r| r.1 == "linked" && Path::new(&r.2).is_file()));
    assert_eq!(listing(&f.export), before);
}

/// 実行の途中で落ちた（コピーを置いた後・行を書く前）回の控えは、次の回の片付けで消える（置き場の名前の規則で確かめる）
#[test]
fn interrupted_library_copy_is_cleaned_on_next_run() {
    let f = fixture();
    f.set_root();
    // 落ちた回を再現: 置き場に控えどおりのコピーを置き、控えを ready で残す（行は無い）
    let report = f.run(AttachmentMode::Copy);
    assert_eq!(f.rows().len(), 3);
    let db = Db::open(&f.db).unwrap();
    let (key, path): (String, String) = db.conn.query_row("SELECT key, path FROM attachments ORDER BY id LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let orphan_key = "ZZZZ2345";
    let orphan = Path::new(&path).parent().unwrap().join(format!("Orphan 2020 - X [{orphan_key}].pdf"));
    std::fs::copy(&path, &orphan).unwrap();
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(&orphan).unwrap();
    let staging = orphan.parent().unwrap().join(format!(".{orphan_key}.openref-import.part"));
    db.conn
        .execute(
            "INSERT INTO import_files(run_id,key,path,staging_path,sha256,owns_staging,file_device,file_inode,state) VALUES(?1,?2,?3,?4,'x',1,?5,?6,'ready')",
            rusqlite::params![report.run_id, orphan_key, orphan.to_string_lossy(), staging.to_string_lossy(), m.dev().to_string(), m.ino().to_string()],
        )
        .unwrap();
    drop(db);
    let _ = key;
    f.run(AttachmentMode::Copy);
    assert!(!orphan.exists(), "孤児のコピーが残った");
    assert_eq!(library_files(&f.root).len(), 3);
    assert_eq!(f.scalar(&format!("SELECT count(*) FROM import_files WHERE key='{orphan_key}' AND state='cleaned'")), 1);
}

/// 既にある文献に、置き場の中の同じ中身の PDF が（移行の外で）付いている → 移行のコピーで付け替えない（置き場の中に孤児を作らない）
#[test]
fn existing_library_attachment_is_not_relocated_to_a_new_copy() {
    let f = F::new(json!([{"_id":"one","title":"Paper","doi":"10.5555/abc","attachments":[{"_id":"a","filename":"a.pdf"}]}]));
    f.pdf("a.pdf", b"%PDF-1.4 same bytes");
    f.set_root();
    let lib = f.root.join("Library");
    let placed = {
        let db = Db::open(&f.db).unwrap();
        let csl = json!({"title":"Paper","DOI":"10.5555/abc"});
        db.conn.execute("INSERT INTO items (key, csl) VALUES ('ITEM0001', ?1)", [csl.to_string()]).unwrap();
        let id = db.conn.last_insert_rowid();
        let p = openref_core::drive_layout::place_library(&lib, &csl, "ATTK0001", b"%PDF-1.4 same bytes").unwrap();
        db.conn
            .execute(
                "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES ('ATTK0001', ?1, 'pdf', 'linked', ?2, ?3)",
                rusqlite::params![id, p.to_string_lossy(), md5(&p)],
            )
            .unwrap();
        p
    };
    let report = f.run(AttachmentMode::Copy);
    let rows = f.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, placed.to_string_lossy(), "置き場の中の添付を別のコピーへ付け替えた: {report:?}");
    assert_eq!(library_files(&f.root), vec![placed]);
}

/// 書けない・見えない置き場・片付けの控え・付け替えの名前に対する守り
mod regressions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// 置き場は見えるが書けない（All Papers が 555）→ storage/ へ降格して notices に書く（1 件ごとの失敗にしない）
    #[test]
    fn unwritable_library_demotes() {
        let f = fixture();
        f.set_root();
        let ap = f.root.join("Library/All Papers");
        std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o555)).unwrap();
        let before = listing(&f.export);
        let rep = f.run(AttachmentMode::Copy);
        std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(rep.notices.iter().any(|n| n.starts_with("OpenCarrel フォルダに書けないため、移行の PDF は Mac 内")), "{:?}", rep.notices);
        let storage = f.db.parent().unwrap().join("storage");
        let rows = f.rows();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.1 == "managed" && Path::new(&r.2).starts_with(&storage)), "{rows:?}");
        assert!(rep.results.iter().flat_map(|r| &r.attachments).all(|a| a.status == "copied"));
        assert_eq!(listing(&f.export), before);
    }

    /// 実行の途中で置き場が書けなくなった → その 1 件から storage/ へ降格（失敗にしない）・報告に書く
    #[test]
    fn library_becoming_unwritable_mid_run_demotes() {
        let f = fixture();
        f.set_root();
        let ap = f.root.join("Library/All Papers");
        let cancel = AtomicBool::new(false);
        let mut n = 0;
        let rep = f.run_with(AttachmentMode::Copy, &cancel, |p| {
            if p.phase == "committed" {
                n += 1;
                if n == 1 {
                    std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o555)).unwrap();
                }
            }
        });
        std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let st: Vec<&str> = rep.results.iter().flat_map(|r| r.attachments.iter().map(|a| a.status.as_str())).collect();
        assert!(st.iter().all(|s| *s == "copied"), "{st:?} {:?}", rep.notices);
        assert!(rep.notices.iter().any(|n| n.contains("書けない")), "{:?}", rep.notices);
        let rows = f.rows();
        let modes: Vec<&str> = rows.iter().map(|r| if r.1 == "linked" { "lib" } else { "st" }).collect();
        assert!(modes.contains(&"lib") && modes.contains(&"st"), "{modes:?}");
    }

    /// 置き場へコピー済み → 置き場が見えなくなった → もう一度流す = 置き場の中を指す行を storage/ の新しいコピーへ付け替えない
    #[test]
    fn rerun_while_root_unreachable_keeps_library_rows() {
        let f = fixture();
        f.set_root();
        f.run(AttachmentMode::Copy);
        let rows = f.rows();
        let moved = f.dir.join("roots/moved");
        std::fs::rename(&f.root, &moved).unwrap();
        f.run(AttachmentMode::Copy);
        let after = f.rows();
        std::fs::rename(&moved, &f.root).unwrap();
        assert_eq!(after, rows, "置き場の中を指す行を付け替えた");
        let storage = f.db.parent().unwrap().join("storage");
        let left: Vec<_> = if storage.exists() { walkdir_all(&storage).into_iter().filter(|p| p.is_file()).collect() } else { vec![] };
        assert!(left.is_empty(), "使われないコピーが storage/ に残った: {left:?}");
    }

    /// 片付けの控えの検査 = 置き場の名前の規則（Library/All Papers/<x>/… [key].pdf + 同じフォルダの .<key>.openref-import.part）に
    /// 合わない控えの行は、所有の印（inode）が合っていても消さない
    #[test]
    fn cleanup_does_not_trust_ledger_paths_outside_the_rule() {
        let f = fixture();
        f.set_root();
        let report = f.run(AttachmentMode::Copy);
        let victim_dir = f.dir.join("user-docs");
        std::fs::create_dir_all(&victim_dir).unwrap();
        let key = "QQQQ2345";
        let victim = victim_dir.join(format!("My notes [{key}].pdf"));
        std::fs::write(&victim, b"user's own file").unwrap();
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&victim).unwrap();
        let db = Db::open(&f.db).unwrap();
        db.conn
            .execute(
                "INSERT INTO import_files(run_id,key,path,staging_path,sha256,owns_staging,file_device,file_inode,state) VALUES(?1,?2,?3,?4,'x',1,?5,?6,'ready')",
                rusqlite::params![report.run_id, key, victim.to_string_lossy(), victim_dir.join(format!(".{key}.openref-import.part")).to_string_lossy(), m.dev().to_string(), m.ino().to_string()],
            )
            .unwrap();
        drop(db);
        let rep = f.run(AttachmentMode::Copy);
        assert!(victim.exists(), "置き場の規則に合わない控えのファイルを消した");
        assert!(rep.warnings.iter().any(|w| w.contains(key)), "{:?}", rep.warnings);
    }

    /// 置き場は見える・置き場の中のコピーを利用者が消した → もう一度流すと置き場の新しいコピーへ繋ぎ直す（今までの repair）。
    /// ファイルがあるとき（storage/ のコピーで付け替えない）は rerun_while_root_unreachable_… と existing_library_attachment_… が見る
    #[test]
    fn repair_deleted_library_copy_when_visible() {
        let f = fixture();
        f.set_root();
        f.run(AttachmentMode::Copy);
        let rows = f.rows();
        std::fs::remove_file(&rows[0].2).unwrap();
        let rep = f.run(AttachmentMode::Copy);
        let after = f.rows();
        assert!(Path::new(&after[0].2).is_file(), "消えたコピーが直らない: {:?}", rep.results);
        assert!(after[0].2.starts_with(&*f.root.join("Library/All Papers").to_string_lossy()));
        assert_eq!(after[0].0, rows[0].0);
        assert_eq!(&after[1..], &rows[1..], "ほかの行が変わった");
        assert_eq!(library_files(&f.root).len(), 3);
    }

    /// 置き場のコピーへ付け替えた行のファイル名の [key] は行の key・その文献を完全に削除するとファイルも消える
    #[test]
    fn repaired_library_copy_is_named_after_the_row_key() {
        let f = fixture();
        f.set_root();
        f.run(AttachmentMode::Copy);
        let rows = f.rows();
        std::fs::remove_file(&rows[0].2).unwrap();
        f.run(AttachmentMode::Copy);
        let row = f.rows().into_iter().find(|r| r.0 == rows[0].0).unwrap();
        assert!(row.2.ends_with(&format!(" [{}].pdf", row.0)), "名前の key が行の key と違う: {}", row.2);
        assert!(Path::new(&row.2).is_file());
        assert_eq!(f.scalar("SELECT count(*) FROM import_files WHERE state IN ('planned','ready')"), 0);
        let db = Db::open(&f.db).unwrap();
        let item: String = db.conn.query_row("SELECT i.key FROM items i JOIN attachments a ON a.item_id = i.id WHERE a.key = ?1", [&row.0], |r| r.get(0)).unwrap();
        openref_core::edit::trash(&db, &item).unwrap();
        openref_core::edit::purge(&db, &item).unwrap();
        assert!(!Path::new(&row.2).exists(), "完全に削除で付け替えたファイルが残った");
    }

    /// リンクの移行の行を、置き場へのコピーの移行で付け替えたときも名前の [key] は行の key
    #[test]
    fn linked_row_relocated_into_library_is_named_after_the_row_key() {
        let f = fixture();
        f.run(AttachmentMode::Link);
        let before = f.rows();
        f.set_root();
        f.run(AttachmentMode::Copy);
        let after = f.rows();
        assert_eq!(after.iter().map(|r| &r.0).collect::<Vec<_>>(), before.iter().map(|r| &r.0).collect::<Vec<_>>());
        for r in &after {
            assert!(r.2.starts_with(&*f.root.join("Library/All Papers").to_string_lossy()) && r.2.ends_with(&format!(" [{}].pdf", r.0)), "{r:?}");
            assert!(Path::new(&r.2).is_file());
        }
        assert_eq!(library_files(&f.root).len(), 3, "{:?}", library_files(&f.root));
    }
}
