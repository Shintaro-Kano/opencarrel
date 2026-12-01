//! 置き場 `opencarrel_root`（あれば新しい PDF は `<root>/Library/All Papers/` へ）の書き先を、添付の入口（edit::attach_auto_bytes = 取り込み・添付・自動取得・
//! Capture が通る attach_auto_extracted）と Capture の pdffetch::attach_verified で確かめる。
//! OPENREF_MOUNT（プロセス全体の env）を使う試験は 1 本だけ（ほかの試験は置き場を設定する = mount を見ない）。
use openref_core::{carrel_root, edit, ingest, pdffetch, resolver::Resolved, search, Db};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn resolved(title: &str) -> Resolved {
    Resolved {
        csl: json!({
            "type": "article-journal", "title": title,
            "author": [{"family": "Suzuki"}, {"family": "Tanaka"}, {"family": "Ito"}],
            "issued": {"date-parts": [[2024]]},
        }),
        retracted: None,
        source: "test",
        warnings: vec![],
    }
}

/// フォルダの中のファイルの一覧（相対パス → (大きさ, mtime)）
fn listing(dir: &Path) -> BTreeMap<String, (u64, std::time::SystemTime)> {
    walkdir(dir)
        .into_iter()
        .map(|p| {
            let m = std::fs::metadata(&p).unwrap();
            (p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), (m.len(), m.modified().unwrap()))
        })
        .collect()
}
fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.push(p.clone());
            out.extend(walkdir(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn att_row(db: &Db, id: i64) -> (String, String, String) {
    db.conn.query_row("SELECT key, mode, path FROM attachments WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
}

#[test]
fn root_redirects_new_pdfs_and_never_touches_paperpile() {
    let base = std::env::temp_dir().join(format!("openref-carrel-attach-{}-{:x}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&base).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    // 偽の Paperpile（既存の PDF 1 本）
    let paperpile = base.join("drive/Paperpile");
    std::fs::create_dir_all(paperpile.join("All Papers/O")).unwrap();
    std::fs::write(paperpile.join("All Papers/O/Old 2020 - Existing.pdf"), b"%PDF old").unwrap();
    std::env::set_var("OPENREF_MOUNT", &paperpile);
    let mut db = Db::open(&base.join("app/openref.sqlite")).unwrap();

    // ① 置き場なし・managed = storage/（今までどおり）
    let k = ingest::add_item(&mut db, &resolved("Managed before")).unwrap().key;
    let a = edit::attach_auto_bytes(&db, &k, "m.pdf", b"%PDF managed").unwrap();
    assert!(matches!(&a.placement, edit::Placement::Managed(p) if p.starts_with(base.join("app/storage"))), "{:?}", a.placement);
    let managed_path = att_row(&db, a.id).2;

    // ② 置き場なし・drive = 今の mount（Paperpile）の今の名前（変えない）
    db.set_setting("pdf_write_mode", "drive").unwrap();
    let k2 = ingest::add_item(&mut db, &resolved("Drive before")).unwrap().key;
    let a = edit::attach_auto_bytes(&db, &k2, "d.pdf", b"%PDF drive").unwrap();
    let legacy = paperpile.join("All Papers/S/Suzuki et al. 2024 - Drive before.pdf");
    assert!(matches!(&a.placement, edit::Placement::Drive(p) if p == &legacy), "{:?}", a.placement);
    std::fs::remove_file(&legacy).unwrap(); // 試験の後片付け（以後の一覧の比較の基準を作る前）
    db.conn.execute("DELETE FROM attachments WHERE id = ?1", [a.id]).unwrap();

    // 置き場を選ぶ（drive のまま = pdf_write_mode に依らないことを見る）
    let before = listing(&paperpile);
    let roots = base.join("roots");
    std::fs::create_dir_all(&roots).unwrap();
    let m = std::sync::Mutex::new(db);
    let lock = || m.lock().map_err(|_| openref_core::CoreError::BadInput("lock".into()));
    let chosen = carrel_root::choose(&lock, &roots, &base).unwrap();
    let root = roots.join("OpenCarrel");
    assert_eq!(chosen.root, root);
    let db = m.into_inner().unwrap();

    // ③ 置き場あり = <root>/Library/All Papers/<頭文字>/<名前> [<添付の key>].pdf・linked・絶対パス・行の key と名前の key が同じ
    let mut db = db;
    let k3 = ingest::add_item(&mut db, &resolved("膵癌の画像診断: 総説")).unwrap().key;
    let a = edit::attach_auto_bytes(&db, &k3, "x.pdf", b"%PDF root").unwrap();
    let (att_key, mode, path) = att_row(&db, a.id);
    let want = root.join(format!("Library/All Papers/S/Suzuki et al. 2024 - 膵癌の画像診断 - 総説 [{att_key}].pdf"));
    assert!(matches!(&a.placement, edit::Placement::Library(p) if p == &want), "{:?}", a.placement);
    assert_eq!((mode.as_str(), PathBuf::from(&path)), ("linked", want.clone()));
    assert_eq!(std::fs::read(&want).unwrap(), b"%PDF root");
    // 同じ文献にもう 1 本 = 別の名前
    let b = edit::attach_auto_bytes(&db, &k3, "y.pdf", b"%PDF root 2").unwrap();
    assert_ne!(att_row(&db, b.id).2, path);

    // ④ Capture の入口（connectd の /capture/attachment = pdffetch::attach_verified の AddAnother）も同じ書き先と名前
    let k4 = ingest::add_item(&mut db, &resolved("Captured")).unwrap().key;
    let body = b"%PDF captured";
    let r = pdffetch::attach_verified(&db, &k4, "c.pdf", body, &pdffetch::md5_hex(body), None, pdffetch::ExistingPdf::AddAnother, None).unwrap();
    let pdffetch::VerifiedAttach::Attached { attached, .. } = r else { panic!("添付されない") };
    let (ck, cm, cp) = att_row(&db, attached.id);
    assert_eq!((cm.as_str(), PathBuf::from(cp)), ("linked", root.join(format!("Library/All Papers/S/Suzuki et al. 2024 - Captured [{ck}].pdf"))));

    // ⑤ 置き場が見えない（クラウドが未マウント）= managed へ降格して理由を返す・Paperpile にも置き場にも書かない
    let hidden = roots.join("OpenCarrel.away");
    std::fs::rename(&root, &hidden).unwrap();
    let k5 = ingest::add_item(&mut db, &resolved("While away")).unwrap().key;
    let a = edit::attach_auto_bytes(&db, &k5, "w.pdf", b"%PDF away").unwrap();
    match &a.placement {
        edit::Placement::ManagedFallback { path, reason } => {
            assert!(path.starts_with(base.join("app/storage")), "{path:?}");
            assert!(reason.contains("OpenCarrel") && reason.contains("見えない"), "{reason}");
            assert!(!reason.contains(&*base.to_string_lossy()), "画面の文にフルパスを出さない: {reason}");
        }
        other => panic!("降格していない: {other:?}"),
    }
    assert!(!root.exists(), "見えない置き場を作り直さない");
    // ⑥ 戻ったら元の書き先に戻る
    std::fs::rename(&hidden, &root).unwrap();
    let a = edit::attach_auto_bytes(&db, &k5, "w2.pdf", b"%PDF back").unwrap();
    assert!(matches!(&a.placement, edit::Placement::Library(p) if p.starts_with(root.join("Library/All Papers"))), "{:?}", a.placement);

    // Paperpile の中は ③〜⑥ の間 1 つも変わっていない（名前・大きさ・mtime。フォルダの mtime も）
    assert_eq!(listing(&paperpile), before, "Paperpile の中が変わった");

    // ⑦ 置き場を外す（空の値）= 今までどおり drive の mount へ
    db.set_setting(carrel_root::KEY_ROOT, "").unwrap();
    let a = edit::attach_auto_bytes(&db, &k5, "w3.pdf", b"%PDF legacy again").unwrap();
    assert!(matches!(&a.placement, edit::Placement::Drive(p) if p.starts_with(&paperpile)), "{:?}", a.placement);
    std::fs::remove_file(att_row(&db, a.id).2).unwrap();
    db.conn.execute("DELETE FROM attachments WHERE id = ?1", [a.id]).unwrap();
    db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();

    // 既にある添付は全部開ける（storage/ の managed）
    assert!(Path::new(&managed_path).is_file());
    let d = search::item_detail(&db, &k).unwrap().unwrap();
    assert!(d.attachments.iter().all(|a| a.exists));

    std::env::remove_var("OPENREF_MOUNT");
    let _ = std::fs::remove_dir_all(&base);
}

/// 置き場は見えるが書けない（All Papers が 0555）= managed へ降格・行は 1 本（storage/ の managed）・置き場に一時ファイルを残さない
#[test]
fn unwritable_root_falls_back_to_managed() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("openref-carrel-ro-{}-{:x}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&base).unwrap();
    let base = std::fs::canonicalize(&base).unwrap();
    let mut db = Db::open(&base.join("app/openref.sqlite")).unwrap();
    let root = base.join("OpenCarrel");
    carrel_root::ensure_layout(&root, "dev").unwrap();
    db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
    let ap = root.join("Library/All Papers");
    // 頭文字のフォルダはある（一時ファイルの作成で失敗する形）+ All Papers も書けない
    std::fs::create_dir_all(ap.join("S")).unwrap();
    for d in [ap.join("S"), ap.clone()] {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let k = ingest::add_item(&mut db, &resolved("Read only")).unwrap().key;
    let r = edit::attach_auto_bytes(&db, &k, "r.pdf", b"%PDF ro");
    for d in [ap.clone(), ap.join("S")] {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let a = r.expect("書けない置き場でも添付は成り立つ（降格）");
    match &a.placement {
        edit::Placement::ManagedFallback { path, reason } => {
            assert!(path.starts_with(base.join("app/storage")), "{path:?}");
            assert!(reason.contains("書けない"), "{reason}");
        }
        other => panic!("降格していない: {other:?}"),
    }
    let rows: Vec<(String, String)> = db
        .conn
        .prepare("SELECT mode, path FROM attachments")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "managed");
    assert_eq!(walkdir(&ap), vec![ap.join("S")], "置き場に何か残った");
    let _ = std::fs::remove_dir_all(&base);
}
