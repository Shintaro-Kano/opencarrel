//! 実 DB の写しでの確かめ: scratch の DB 1 つで、置き場 opencarrel_root を選ぶ前と後に
//! ① 既存の添付が全部開ける（パスが実在し開ける。手元のファイルは全部読む・Paperpile の中は開くだけ = Drive の取り寄せを起こさない）
//! ② 新しい PDF の書き先と名前 ③ 見張るフォルダ（Paperpile）の一覧（名前・大きさ・mtime）が前後で同じ、を確かめて JSON で出す。
//! 本番の DB には触らない（OPENREF_CARREL_SCRATCH_DB に写しを渡す。pdf_write_mode は呼び手が managed に直してから）。
//!
//! 走らせ方（1 回 = 1 つの DB）:
//!   OPENREF_CARREL_SCRATCH_DB=<写し> OPENREF_CARREL_SCRATCH_ROOT_PARENT=<置き場を作る親> [OPENREF_CARREL_SCRATCH_WATCH=<Paperpile>] [OPENREF_CARREL_SCRATCH_MODE_AFTER=drive]
//!   [OPENREF_CARREL_SCRATCH_WATCH_WHOLE=1（選ぶ前の書き込みも含めて全体で不変を求める）] [OPENREF_MOUNT=<偽の mount>] cargo test -p openref-core --test carrel_root_scratch -- --ignored --nocapture
use openref_core::{carrel_root, edit, ingest, resolver::Resolved, Db};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

fn env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn listing(dir: &Path) -> BTreeMap<String, (u64, i128)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
            let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
            out.insert(p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), (m.len(), mtime));
            if m.is_dir() {
                stack.push(p);
            }
        }
    }
    out
}

/// 既存の添付: (件数, 開けない物の一覧)。watch（Paperpile）の中は開くだけ・それ以外は全部読む
fn check_existing(db: &Db, watch: Option<&Path>, skip: &[i64]) -> (usize, Vec<String>) {
    let mut stmt = db.conn.prepare("SELECT id, path FROM attachments ORDER BY id").unwrap();
    let rows: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    let mut bad = vec![];
    let mut n = 0;
    for (id, path) in rows {
        if skip.contains(&id) {
            continue;
        }
        n += 1;
        let p = Path::new(&path);
        let r = std::fs::File::open(p).and_then(|mut f| {
            if watch.is_some_and(|w| p.starts_with(w)) {
                Ok(())
            } else {
                let mut buf = vec![];
                f.read_to_end(&mut buf).map(|_| ())
            }
        });
        if let Err(e) = r {
            bad.push(format!("{id} {path}: {e}"));
        }
    }
    (n, bad)
}

fn new_item(db: &mut Db, title: &str) -> String {
    let r = Resolved {
        csl: json!({"type": "article-journal", "title": title, "author": [{"family": "佐藤"}, {"family": "鈴木"}], "issued": {"date-parts": [[2025]]}}),
        retracted: None,
        source: "test",
        warnings: vec![],
    };
    ingest::add_item(db, &r).unwrap().key
}

fn placement(p: &edit::Placement) -> serde_json::Value {
    match p {
        edit::Placement::Drive(x) => json!({"kind": "drive", "path": x}),
        edit::Placement::Library(x) => json!({"kind": "library", "path": x}),
        edit::Placement::Managed(x) => json!({"kind": "managed", "path": x}),
        edit::Placement::ManagedFallback { path, reason } => json!({"kind": "managed_fallback", "path": path, "reason": reason}),
    }
}

#[test]
#[ignore = "scratch の DB の写しが要る（OPENREF_CARREL_SCRATCH_DB）"]
fn scratch_before_and_after_root() {
    let db_path = env("OPENREF_CARREL_SCRATCH_DB").expect("OPENREF_CARREL_SCRATCH_DB");
    let parent = env("OPENREF_CARREL_SCRATCH_ROOT_PARENT").expect("OPENREF_CARREL_SCRATCH_ROOT_PARENT");
    let watch = env("OPENREF_CARREL_SCRATCH_WATCH");
    let home = env("HOME").unwrap();
    let mut db = Db::open(&db_path).unwrap();
    let mode = db.pdf_write_mode().unwrap();
    assert!(
        mode == "managed" || env("OPENREF_MOUNT").is_some(),
        "drive のままの写しに本物の mount で書かない（pdf_write_mode={mode}・OPENREF_MOUNT 未設定）"
    );
    let watch_before = watch.as_deref().map(listing);
    let (n0, bad0) = check_existing(&db, watch.as_deref(), &[]);

    // 置き場を選ぶ前の新しい PDF（今までどおりの書き先）
    let k1 = new_item(&mut db, &format!("{}の画像診断: 選ぶ前", "膵".repeat(110)));
    let a1 = edit::attach_auto_bytes(&db, &k1, "before.pdf", b"%PDF-1.4 before").unwrap();
    let mut added = vec![a1.id];
    // 選ぶ前の書き込み（drive の写しなら今の mount へ書く = それは今までどおり）の後の一覧 = ここから後は変わらないこと
    let watch_mid = watch.as_deref().map(listing);

    // 置き場を選ぶ
    let m = std::sync::Mutex::new(db);
    let chosen = carrel_root::choose(|| m.lock().map_err(|_| openref_core::CoreError::BadInput("lock".into())), &parent, &home).unwrap();
    let mut db = m.into_inner().unwrap();
    if let Some(after) = std::env::var("OPENREF_CARREL_SCRATCH_MODE_AFTER").ok().filter(|v| !v.is_empty()) {
        db.set_setting("pdf_write_mode", &after).unwrap();
    }
    let k2 = new_item(&mut db, &format!("{}の画像診断: 選んだ後 🧑‍⚕️ café", "膵".repeat(110)));
    let a2 = edit::attach_auto_bytes(&db, &k2, "after.pdf", b"%PDF-1.4 after").unwrap();
    added.push(a2.id);
    let a3 = edit::attach_auto_bytes(&db, &k2, "after2.pdf", b"%PDF-1.4 after 2").unwrap();
    added.push(a3.id);
    let rows: Vec<(String, String, String)> = added[1..]
        .iter()
        .map(|id| db.conn.query_row("SELECT key, mode, path FROM attachments WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap())
        .collect();
    let lib = chosen.root.join("Library/All Papers");
    let names_ok = rows.iter().all(|(k, mode, path)| {
        let p = Path::new(path);
        let name = p.file_name().unwrap().to_str().unwrap();
        mode == "linked" && p.starts_with(&lib) && name.ends_with(&format!(" [{k}].pdf")) && name.len() <= 240 && p.is_file()
    });
    let (n1, bad1) = check_existing(&db, watch.as_deref(), &added);
    let watch_after = watch.as_deref().map(listing);
    let report = json!({
        "db": db_path, "mode_before": mode, "mode_after": db.pdf_write_mode().unwrap(),
        "existing_before": {"count": n0, "unopenable": bad0},
        "existing_after": {"count": n1, "unopenable": bad1},
        "new_before_root": placement(&a1.placement),
        "root": chosen.root, "mark": chosen.mark.code(),
        "new_after_root": [placement(&a2.placement), placement(&a3.placement)],
        "new_after_names_ok": names_ok,
        "watch": watch, "watch_files": watch_before.as_ref().map(BTreeMap::len),
        "watch_unchanged_whole_run": watch_before == watch_after,
        "watch_unchanged_after_root": watch_mid == watch_after,
    });
    println!("CARREL-SCRATCH-REPORT {}", serde_json::to_string_pretty(&report).unwrap());
    assert!(bad0.is_empty() && bad1.is_empty(), "開けない添付がある");
    assert_eq!(n0, n1);
    assert!(names_ok, "置き場の後の名前・場所が違う");
    assert!(matches!(a2.placement, edit::Placement::Library(_)));
    assert_eq!(watch_mid, watch_after, "置き場を選んだ後に見張るフォルダの中が変わった");
    if std::env::var("OPENREF_CARREL_SCRATCH_WATCH_WHOLE").is_ok_and(|v| v == "1") {
        assert_eq!(watch_before, watch_after, "見張るフォルダの中が変わった（全体）");
    }
}
