//! 「まとめる」: 偽のデータで、次の通りを確かめる。
//! storage/ だけ・linked が混ざる・元が一部無い・同じ元を 2 つの添付が指す・0 件 / 途中で止める・kill・繋ぎ直しの直前で落ちる /
//! 同時の書き込み（消す・足す・item の編集）/ md5 が合わない（元が変わる・コピーが壊れる・行の md5 と違う）・空きが足りない
use openref_core::{carrel_root, consolidate, Db};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct F {
    dir: PathBuf,
    home: PathBuf,
    db_path: PathBuf,
    root: PathBuf,
    db: Mutex<Db>,
}

impl Drop for F {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn md5(p: &Path) -> String {
    format!("{:x}", md5::compute(std::fs::read(p).unwrap()))
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out.sort();
    out
}

/// フォルダの全項目（相対パス・大きさ・mtime の ns）
fn listing(dir: &Path) -> Vec<(String, u64, u128)> {
    walk(dir)
        .into_iter()
        .map(|p| {
            let m = std::fs::symlink_metadata(&p).unwrap();
            let mt = m.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            (p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), if m.is_dir() { 0 } else { m.len() }, mt)
        })
        .collect()
}

/// 前後で同じであるべき物: 添付の key・md5・全文の行数・注釈とノートの行数・item の数
#[derive(Debug, PartialEq)]
struct Shape {
    att: Vec<(String, Option<String>)>,
    fulltext: i64,
    annotations: i64,
    notes: i64,
    items: i64,
}

impl F {
    fn new(tag: &str) -> F {
        let dir = std::env::temp_dir().join(format!("openref-cons-{tag}-{}-{}", std::process::id(), openref_core::keys::new_key()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let home = dir.join("home");
        let db_path = home.join("Library/Application Support/OpenRef/openref.sqlite");
        let db = Db::open(&db_path).unwrap();
        let root = home.join("OpenCarrel");
        carrel_root::ensure_layout(&root, "dev-test").unwrap();
        db.set_setting(carrel_root::KEY_ROOT, &root.to_string_lossy()).unwrap();
        F { dir, home, db_path, root, db: Mutex::new(db) }
    }
    fn lock<'a>(&'a self) -> impl Fn() -> openref_core::Result<std::sync::MutexGuard<'a, Db>> + 'a {
        || self.db.lock().map_err(|_| openref_core::CoreError::BadInput("lock".into()))
    }
    fn storage(&self) -> PathBuf {
        self.db_path.parent().unwrap().join("storage")
    }
    fn paperpile(&self) -> PathBuf {
        self.home.join("Library/CloudStorage/GoogleDrive-x/マイドライブ/Paperpile")
    }
    fn file(&self, p: &Path, bytes: &[u8]) -> PathBuf {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
        p.to_path_buf()
    }
    /// item を 1 つ（題名・著者・年）
    fn item(&self, key: &str, title: &str) -> i64 {
        let db = self.db.lock().unwrap();
        let csl = serde_json::json!({"title": title, "author":[{"family":"Smith","given":"A"}], "issued":{"date-parts":[[2020]]}});
        db.conn.execute("INSERT INTO items (key, csl) VALUES (?1, ?2)", rusqlite::params![key, csl.to_string()]).unwrap();
        let id = db.conn.last_insert_rowid();
        db.conn.execute("INSERT INTO notes (key, item_id, author, content_md) VALUES (?1, ?2, 'user', 'メモ')", rusqlite::params![format!("N{key}"), id]).unwrap();
        id
    }
    /// 添付を 1 つ（md5 は実物から・本文と注釈を付ける）
    fn att(&self, item: i64, key: &str, mode: &str, path: &Path, with_md5: bool) {
        let db = self.db.lock().unwrap();
        let m = if with_md5 && path.exists() { Some(md5(path)) } else { None };
        db.conn
            .execute(
                "INSERT INTO attachments (key, item_id, kind, mode, path, md5) VALUES (?1, ?2, 'pdf', ?3, ?4, ?5)",
                rusqlite::params![key, item, mode, path.to_string_lossy(), m],
            )
            .unwrap();
        let id = db.conn.last_insert_rowid();
        db.conn.execute("INSERT INTO fulltext (attachment_id, text) VALUES (?1, ?2)", rusqlite::params![id, format!("本文 {key} meningioma")]).unwrap();
        db.conn
            .execute(
                "INSERT INTO annotations (key, attachment_id, author, kind, comment) VALUES (?1, ?2, 'user', 'note', 'c')",
                rusqlite::params![format!("A{key}"), id],
            )
            .unwrap();
    }
    fn shape(&self) -> Shape {
        let db = self.db.lock().unwrap();
        let c = |sql: &str| -> i64 { db.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let mut st = db.conn.prepare("SELECT key, md5 FROM attachments ORDER BY key").unwrap();
        let att = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        Shape {
            att,
            fulltext: c("SELECT count(*) FROM fulltext"),
            annotations: c("SELECT count(*) FROM annotations"),
            notes: c("SELECT count(*) FROM notes"),
            items: c("SELECT count(*) FROM items"),
        }
    }
    fn rows(&self) -> Vec<(String, String, String, Option<String>)> {
        let db = self.db.lock().unwrap();
        let mut st = db.conn.prepare("SELECT key, mode, path, md5 FROM attachments ORDER BY key").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }
    fn path_of(&self, key: &str) -> String {
        self.db.lock().unwrap().conn.query_row("SELECT path FROM attachments WHERE key = ?1", [key], |r| r.get(0)).unwrap()
    }
    fn fts_hits(&self) -> i64 {
        self.db.lock().unwrap().conn.query_row("SELECT count(*) FROM fulltext_fts WHERE fulltext_fts MATCH 'meningioma'", [], |r| r.get(0)).unwrap()
    }
    fn lib(&self) -> PathBuf {
        self.root.join("Library")
    }
    /// 置き場の All Papers の下のファイル（隠しも = 一時ファイルの残りを数える）
    fn lib_files(&self) -> Vec<PathBuf> {
        walk(&self.lib().join("All Papers")).into_iter().filter(|p| p.is_file()).collect()
    }
    fn run(&self) -> consolidate::Report {
        self.run_hooks(&consolidate::Hooks::default())
    }
    fn run_hooks(&self, hooks: &consolidate::Hooks) -> consolidate::Report {
        consolidate::run_with(self.lock(), &self.home, &AtomicBool::new(false), |_| {}, hooks).unwrap()
    }
    fn preview(&self) -> consolidate::Preview {
        consolidate::preview(self.lock(), &self.home).unwrap()
    }
    fn ledger(&self) -> PathBuf {
        self.db_path.parent().unwrap().join("consolidate-ledger.jsonl")
    }
    /// 全部の添付が置き場の中・実在・md5 が行と合う・名前の末尾が [key]
    fn assert_all_inside(&self) {
        for (key, mode, path, m) in self.rows() {
            let p = Path::new(&path);
            assert_eq!(mode, "linked", "{key}");
            assert!(p.starts_with(self.lib().join("All Papers")), "{key}: {path}");
            assert!(p.is_file(), "{key}: {path}");
            assert_eq!(m.as_deref(), Some(md5(p).as_str()), "{key}");
            assert!(p.file_name().unwrap().to_string_lossy().contains(&format!("[{key}]")), "{path}");
        }
    }
    fn assert_no_orphans(&self) {
        let referenced: std::collections::HashSet<String> = self.rows().into_iter().map(|r| r.2).collect();
        for f in self.lib_files() {
            assert!(referenced.contains(&*f.to_string_lossy()), "孤児: {}", f.display());
        }
        assert!(!self.ledger().exists(), "控えが残った: {}", std::fs::read_to_string(self.ledger()).unwrap_or_default());
    }
}

/// 混ざった蔵書: storage/ の managed 2・Paperpile/ の linked 2（うち 1 つは同じ元を 2 つの添付が指す）・Drive の OpenRef/All Papers 1・
/// その他の場所 1・元が無い 1・既に置き場の中 1
fn mixed(f: &F) {
    let i1 = f.item("I0000001", "Meningioma: Molecular Features");
    let i2 = f.item("I0000002", "胆道の画像診断");
    let i3 = f.item("I0000003", "Third");
    let s1 = f.file(&f.storage().join("M0000001/a.pdf"), b"%PDF-1.4 storage one");
    let s2 = f.file(&f.storage().join("M0000002/b.pdf"), b"%PDF-1.4 storage two two");
    f.att(i1, "M0000001", "managed", &s1, true);
    f.att(i2, "M0000002", "managed", &s2, false); // md5 の無い行
    let pp = f.file(&f.paperpile().join("All Papers/S/Smith 2020 - X.pdf"), b"%PDF-1.4 paperpile");
    f.att(i1, "P0000001", "linked", &pp, true);
    f.att(i3, "P0000002", "linked", &pp, true); // 同じ元
    let or = f.file(&f.home.join("Library/CloudStorage/GoogleDrive-x/マイドライブ/OpenRef/All Papers/S/y.pdf"), b"%PDF-1.4 openref");
    f.att(i2, "O0000001", "linked", &or, true);
    let other = f.file(&f.home.join("Documents/papers/z.pdf"), b"%PDF-1.4 other place");
    f.att(i3, "X0000001", "linked", &other, true);
    f.att(i3, "G0000001", "linked", &f.home.join("Documents/gone.pdf"), false);
    let inside = f.file(&f.lib().join("All Papers/S/Smith 2020 - In [L0000001].pdf"), b"%PDF-1.4 inside");
    f.att(i3, "L0000001", "linked", &inside, true);
}

/// 下見の数字（何も書かない）→ 実行 → 前後の形が同じ・全部置き場の中・元は 1 つも変わらない・写しがある・もう一度流すと 0 件
#[test]
fn mixed_library_preview_run_and_idempotent() {
    let f = F::new("mixed");
    mixed(&f);
    let pp_before = listing(&f.paperpile());
    let st_before = listing(&f.storage());
    let docs_before = listing(&f.home.join("Documents"));
    let shape = f.shape();
    let lib_before = listing(&f.lib());
    let pv = f.preview();
    assert_eq!(listing(&f.lib()), lib_before, "下見が置き場に書いた");
    assert_eq!((pv.attachments, pv.inside, pv.targets, pv.missing.len()), (8, 1, 6, 1));
    let by: Vec<(consolidate::Origin, usize)> = pv.by_origin.iter().map(|o| (o.origin, o.count)).collect();
    use consolidate::Origin::*;
    assert_eq!(by, vec![(Internal, 2), (Openref, 1), (Paperpile, 2), (Other, 1)]);
    let sizes: u64 = [20u64, 24, 18, 18, 16, 20].iter().sum();
    assert_eq!(pv.bytes, sizes);
    assert_eq!(pv.need_bytes, sizes);
    assert_eq!(pv.reusable, 0);
    assert!(pv.missing[0].reason.contains("見つかりません") && pv.missing[0].key == "G0000001");
    assert!(pv.enough_space);
    assert_eq!(pv.root, "~/OpenCarrel");
    assert!(pv.sources.iter().any(|s| s.origin == Paperpile && s.display.ends_with("/Paperpile") && !s.display.contains("GoogleDrive-x")));
    let r = f.run();
    assert_eq!((r.consolidated, r.reused, r.inside, r.cancelled), (6, 0, 1, false));
    assert_eq!(r.skipped.len(), 1);
    assert!(r.skipped[0].key == "G0000001");
    let bp = r.backup_path.clone().unwrap();
    assert!(Path::new(&bp).file_name().unwrap().to_string_lossy().starts_with("pre-consolidate-") && Path::new(&bp).is_file());
    // 前後の形（key・md5 の無かった行は md5 が入る・全文・注釈・ノート）
    let after = f.shape();
    assert_eq!(after.att.iter().map(|a| &a.0).collect::<Vec<_>>(), shape.att.iter().map(|a| &a.0).collect::<Vec<_>>());
    for ((k, b), (_, a)) in shape.att.iter().zip(&after.att) {
        if b.is_some() {
            assert_eq!(a, b, "{k} の md5 が変わった");
        }
    }
    assert_eq!((after.fulltext, after.annotations, after.notes, after.items), (shape.fulltext, shape.annotations, shape.notes, shape.items));
    assert_eq!(f.fts_hits(), 8, "全文の索引が変わった");
    // 元が無い 1 件は元を指したまま・それ以外は置き場
    assert_eq!(f.path_of("G0000001"), f.home.join("Documents/gone.pdf").to_string_lossy());
    {
        let db = f.db.lock().unwrap();
        db.conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
    }
    f.assert_all_inside();
    // 同じ元を指す 2 つの添付は別々のファイル（それぞれの key の名前）
    assert_ne!(f.path_of("P0000001"), f.path_of("P0000002"));
    assert_eq!(md5(Path::new(&f.path_of("P0000001"))), md5(Path::new(&f.path_of("P0000002"))));
    // 元は 1 つも変わらない（名前・大きさ・mtime）
    assert_eq!(listing(&f.paperpile()), pp_before);
    assert_eq!(listing(&f.storage()), st_before);
    assert_eq!(listing(&f.home.join("Documents")), docs_before);
    f.assert_no_orphans();
    // もう一度: 何もしない
    let r2 = f.run();
    assert_eq!((r2.consolidated, r2.inside, r2.skipped.len()), (0, 7, 0));
    assert_eq!(r2.backup_path, None);
}

/// storage/ の managed だけの蔵書
#[test]
fn managed_only_library() {
    let f = F::new("managed");
    for n in 1..=4 {
        let it = f.item(&format!("I000000{n}"), &format!("Title {n}"));
        let p = f.file(&f.storage().join(format!("M000000{n}/f{n}.pdf")), format!("%PDF managed {n}").as_bytes());
        f.att(it, &format!("M000000{n}"), "managed", &p, true);
    }
    let before = listing(&f.storage());
    let shape = f.shape();
    let r = f.run();
    assert_eq!((r.consolidated, r.skipped.len()), (4, 0));
    assert_eq!(f.shape(), shape);
    f.assert_all_inside();
    assert_eq!(listing(&f.storage()), before, "storage/ の元が変わった");
    assert!(r.sources.iter().any(|s| s.origin == consolidate::Origin::Internal));
    f.assert_no_orphans();
}

/// 0 件の蔵書: 下見も実行も 0・写しを取らない・置き場に何も書かない
#[test]
fn empty_library() {
    let f = F::new("empty");
    let pv = f.preview();
    assert_eq!((pv.attachments, pv.targets, pv.bytes), (0, 0, 0));
    let r = f.run();
    assert_eq!((r.consolidated, r.skipped.len(), r.backup_path.is_none()), (0, 0, true));
    assert!(f.lib_files().is_empty());
    assert!(!f.db_path.parent().unwrap().join("backup").exists());
}

/// 置き場が未設定・見えない → 始めない（何も書かない）
#[test]
fn no_root_or_unreachable_refuses() {
    let f = F::new("noroot");
    mixed(&f);
    f.db.lock().unwrap().set_setting(carrel_root::KEY_ROOT, "").unwrap();
    let e = consolidate::preview(f.lock(), &f.home).unwrap_err().to_string();
    assert!(e.contains("設定されていません"), "{e}");
    let moved = f.dir.join("moved");
    std::fs::rename(&f.root, &moved).unwrap();
    f.db.lock().unwrap().set_setting(carrel_root::KEY_ROOT, &f.root.to_string_lossy()).unwrap();
    let e = consolidate::run(f.lock(), &f.home, &AtomicBool::new(false), |_| {}).unwrap_err().to_string();
    assert!(e.contains("OpenCarrel フォルダが使えない") && e.contains("見えない"), "{e}");
    assert!(!f.root.exists(), "見えない置き場を作った");
}

/// 空きが足りない → 始めない（写しも置き場のファイルも作らない・DB はそのまま）
#[test]
fn not_enough_space_refuses_before_writing() {
    let f = F::new("space");
    mixed(&f);
    let rows = f.rows();
    let hooks = consolidate::Hooks { free_bytes: Some(1 << 20), ..Default::default() };
    assert!(!consolidate::preview_with(f.lock(), &f.home, &hooks).unwrap().enough_space);
    let e = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &hooks).unwrap_err().to_string();
    assert!(e.contains("空きが足りない"), "{e}");
    assert_eq!(f.rows(), rows);
    assert!(f.lib_files().iter().all(|p| p.to_string_lossy().contains("[L0000001]")));
    assert!(!f.db_path.parent().unwrap().join("backup").exists());
}

/// 途中で止める（2 件目のコピーの最中）→ 済んだ 1 件は繋ぎ直し・残りは元を指して開ける・一時ファイルも孤児も無い →
/// もう一度流すと残りだけ進み、止めなかったときと同じ結果
#[test]
fn cancel_mid_copy_then_rerun() {
    let f = F::new("cancel");
    mixed(&f);
    let shape = f.shape();
    let cancel = Arc::new(AtomicBool::new(false));
    let n = Arc::new(Mutex::new(0usize));
    let (c2, n2) = (cancel.clone(), n.clone());
    let hooks = consolidate::Hooks {
        during_copy: Some(Box::new(move |_k, _s, tmp, _d| {
            let mut n = n2.lock().unwrap();
            *n += 1;
            if *n == 2 {
                assert!(tmp.exists());
                c2.store(true, Ordering::Relaxed);
            }
        })),
        ..Default::default()
    };
    let r = consolidate::run_with(f.lock(), &f.home, &cancel, |_| {}, &hooks).unwrap();
    assert!(r.cancelled);
    assert_eq!(r.consolidated, 1);
    // 全部の添付が開ける（実在する所を指す）・一時ファイルが無い
    for (k, _, p, _) in f.rows() {
        assert!(k == "G0000001" || Path::new(&p).is_file(), "{k}: {p}");
    }
    assert!(f.lib_files().iter().all(|p| !p.file_name().unwrap().to_string_lossy().starts_with('.')), "{:?}", f.lib_files());
    f.assert_no_orphans();
    let r = f.run();
    assert_eq!((r.consolidated, r.reused), (5, 0));
    assert_eq!(f.shape().att.len(), shape.att.len());
    f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
    f.assert_all_inside();
    f.assert_no_orphans();
}

/// 繋ぎ直しの直前で落ちる → DB は全部元のまま（元は開ける）・コピーは控えにある → もう一度流すとコピーし直さずに（reused）繋ぎ直す・孤児なし
#[test]
fn crash_before_relink_then_rerun_reuses_copies() {
    let f = F::new("crash");
    mixed(&f);
    let rows = f.rows();
    let hooks = consolidate::Hooks {
        before_relink: Some(Box::new(|| Err(openref_core::CoreError::Conflict("落とす".into())))),
        ..Default::default()
    };
    let e = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &hooks);
    assert!(e.is_err());
    assert_eq!(f.rows(), rows, "繋ぎ直しの前に落ちたのに DB が変わった");
    assert!(f.ledger().exists());
    let copies = f.lib_files().len();
    assert_eq!(copies, 1 + 6, "{:?}", f.lib_files());
    let r = f.run();
    assert_eq!((r.consolidated, r.reused), (6, 6));
    f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
    f.assert_all_inside();
    f.assert_no_orphans();
}

/// 落ちた後、もう一度流す前に添付の行が消された → その行のコピーは次の回で消す（控えにある = この Mac が作った物）
#[test]
fn orphan_copy_of_deleted_row_is_removed_next_time() {
    let f = F::new("orphan");
    mixed(&f);
    let hooks = consolidate::Hooks {
        before_relink: Some(Box::new(|| Err(openref_core::CoreError::Conflict("落とす".into())))),
        ..Default::default()
    };
    let _ = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &hooks);
    let copy = f.lib_files().into_iter().find(|p| p.to_string_lossy().contains("[X0000001]")).unwrap();
    f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'X0000001'", []).unwrap();
    f.run();
    assert!(!copy.exists(), "消された行のコピーが残った");
    f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
    f.assert_all_inside();
    f.assert_no_orphans();
}

/// 同時の書き込み（別の接続 = 別のプロセスと同じ）: コピーの最中に (a) 対象の添付を 1 つ消す (b) 置き場の外を指す添付を 1 つ足す
/// (c) 対象の添付の item を編集する → 消した行を復活させない（そのコピーも残さない）・足した行は触らない・編集を上書きしない
#[test]
fn concurrent_writes_are_respected() {
    let f = F::new("conc");
    mixed(&f);
    let path = f.db_path.clone();
    let added = f.file(&f.home.join("Documents/new.pdf"), b"%PDF new");
    let added_s = added.to_string_lossy().into_owned();
    let added_c = added_s.clone();
    let replaced = f.file(&f.home.join("Documents/replaced.pdf"), b"%PDF replaced");
    let replaced_s = replaced.to_string_lossy().into_owned();
    let replaced_c = replaced_s.clone();
    let once = Arc::new(AtomicBool::new(false));
    let o2 = once.clone();
    let hooks = consolidate::Hooks {
        during_copy: Some(Box::new(move |_k, _s, _t, _d| {
            if o2.swap(true, Ordering::SeqCst) {
                return;
            }
            let other = Db::open(&path).unwrap();
            other.conn.execute("DELETE FROM attachments WHERE key = 'O0000001'", []).unwrap();
            let it: i64 = other.conn.query_row("SELECT id FROM items WHERE key = 'I0000003'", [], |r| r.get(0)).unwrap();
            other
                .conn
                .execute("INSERT INTO attachments (key, item_id, kind, mode, path) VALUES ('NEWATT01', ?1, 'pdf', 'linked', ?2)", rusqlite::params![it, added_c])
                .unwrap();
            other
                .conn
                .execute(
                    "UPDATE items SET csl = json_set(csl, '$.title', '編集した題名') WHERE key = 'I0000001'",
                    [],
                )
                .unwrap();
            // (d) 対象の添付の PDF を差し替える（path が変わる）
            other.conn.execute("UPDATE attachments SET path = ?1 WHERE key = 'X0000001'", [&replaced_c]).unwrap();
        })),
        ..Default::default()
    };
    let r = f.run_hooks(&hooks);
    let db = f.db.lock().unwrap();
    let gone: i64 = db.conn.query_row("SELECT count(*) FROM attachments WHERE key = 'O0000001'", [], |r| r.get(0)).unwrap();
    assert_eq!(gone, 0, "消した行が復活した");
    let new_path: String = db.conn.query_row("SELECT path FROM attachments WHERE key = 'NEWATT01'", [], |r| r.get(0)).unwrap();
    assert_eq!(new_path, added_s, "足した行が書き換わった");
    let title: String = db.conn.query_row("SELECT json_extract(csl, '$.title') FROM items WHERE key = 'I0000001'", [], |r| r.get(0)).unwrap();
    assert_eq!(title, "編集した題名", "編集を上書きした");
    let x: String = db.conn.query_row("SELECT path FROM attachments WHERE key = 'X0000001'", [], |r| r.get(0)).unwrap();
    assert_eq!(x, replaced_s, "差し替えた添付を上書きした");
    drop(db);
    assert!(r.skipped.iter().any(|s| s.key == "O0000001" && s.reason.contains("消された")), "{:?}", r.skipped);
    assert!(!f.lib_files().iter().any(|p| p.to_string_lossy().contains("[O0000001]")), "消された行のコピーが残った");
    assert!(r.skipped.iter().any(|s| s.key == "X0000001" && s.reason.contains("差し替え")), "{:?}", r.skipped);
    assert!(!f.lib_files().iter().any(|p| p.to_string_lossy().contains("[X0000001]")), "差し替えられた行のコピーが残った");
    // 足した行は次の回の対象（今回は触らない）
    assert!(f.lib_files().iter().all(|p| !p.to_string_lossy().contains("NEWATT01")));
    assert!(!f.ledger().exists());
}

/// md5 が合わない: (a) コピーの途中で元が変わる (b) コピーが壊れる (c) 行の md5 と元が違う → その 1 件は繋ぎ直さず・コピーを消し・
/// 報告に出る。他は進む
#[test]
fn md5_mismatch_is_skipped_and_copy_removed() {
    let f = F::new("md5");
    mixed(&f);
    // (c) 行の md5 を偽る
    f.db.lock().unwrap().conn.execute("UPDATE attachments SET md5 = '00000000000000000000000000000000' WHERE key = 'X0000001'", []).unwrap();
    let hooks = consolidate::Hooks {
        during_copy: Some(Box::new(|k, src, _t, _d| {
            if k == "O0000001" {
                // (a) 元が変わる（Paperpile が差し替えた等）
                let mut b = std::fs::read(src).unwrap();
                b.extend_from_slice(b" changed");
                std::fs::write(src, b).unwrap();
            }
        })),
        after_copy: Some(Box::new(|k, tmp| {
            if k == "M0000001" {
                // (b) コピーが壊れる
                std::fs::write(tmp, b"broken").unwrap();
            }
        })),
        ..Default::default()
    };
    let rows = f.rows();
    let r = f.run_hooks(&hooks);
    let reason = |k: &str| r.skipped.iter().find(|s| s.key == k).map(|s| s.reason.clone()).unwrap_or_default();
    assert!(reason("O0000001").contains("元のファイルが変わりました"), "{:?}", r.skipped);
    assert!(reason("M0000001").contains("壊れて"), "{:?}", r.skipped);
    // (c) 今の中身が正: 登録の md5 と違っても、元とコピーが合えば今の中身でまとめて md5 を更新し、報告に出す
    assert!(reason("X0000001").is_empty(), "{:?}", r.skipped);
    let up: Vec<&str> = r.md5_updated.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(up, ["X0000001"]);
    assert!(r.md5_updated[0].title == "Third");
    let x = f.rows().into_iter().find(|x| x.0 == "X0000001").unwrap();
    assert!(Path::new(&x.2).starts_with(f.lib()) && x.3.as_deref() == Some(md5(Path::new(&x.2)).as_str()) && x.3.as_deref() != Some("00000000000000000000000000000000"));
    for k in ["O0000001", "M0000001"] {
        let before = rows.iter().find(|x| x.0 == k).unwrap();
        assert_eq!(f.rows().into_iter().find(|x| x.0 == k).unwrap(), *before, "{k} を繋ぎ直した");
        assert!(!f.lib_files().iter().any(|p| p.to_string_lossy().contains(&format!("[{k}]"))), "{k} のコピーが残った");
    }
    assert_eq!(r.consolidated, 6 - 2);
    assert!(!f.ledger().exists());
}

/// 置き場の外の別の Mac・別の行が指すファイルには触らない: 置き場に同じ key の名前のファイルがあり、別の添付の行が指している → 消さない
#[test]
fn file_referenced_by_another_row_is_not_touched() {
    let f = F::new("ref");
    let it = f.item("I0000001", "T");
    let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
    f.att(it, "X0000001", "linked", &src, true);
    let squat = f.file(&f.lib().join("All Papers/S/odd [X0000001].pdf"), b"%PDF something else");
    f.att(it, "Y0000001", "linked", &squat, true);
    let r = f.run();
    assert_eq!(r.consolidated, 1);
    assert_eq!(std::fs::read(&squat).unwrap(), b"%PDF something else");
    let x = f.path_of("X0000001");
    assert_ne!(x, squat.to_string_lossy());
    assert!(x.contains("/OpenCarrel/Library/All Papers/") && x.ends_with("[X0000001].pdf") && Path::new(&x).is_file(), "{x}");
    assert_eq!(f.path_of("Y0000001"), squat.to_string_lossy());
}

/// プロセスを kill する（コピーの最中に SIGKILL）→ DB は元のまま・次の回で一時ファイルを消し、残りを進め、孤児を残さない
#[cfg(unix)]
mod kill {
    use super::*;
    use std::process::Command;

    /// 子: 置き場をまとめ、2 件目のコピーの最中に印を書いて眠る（親が kill する）
    #[test]
    fn consolidate_kill_child() {
        let Some(home) = std::env::var_os("OPENREF_CONSOLIDATE_KILL_HOME") else { return };
        let home = PathBuf::from(home);
        let db = Db::open(&home.join("Library/Application Support/OpenRef/openref.sqlite")).unwrap();
        let m = Mutex::new(db);
        let marker = home.join("marker");
        let n = Mutex::new(0usize);
        let hooks = consolidate::Hooks {
            during_copy: Some(Box::new(move |_k, _s, _t, _d| {
                let mut n = n.lock().unwrap();
                *n += 1;
                if *n == 3 {
                    std::fs::write(&marker, b"x").unwrap();
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            })),
            ..Default::default()
        };
        let _ = consolidate::run_with(|| m.lock().map_err(|_| openref_core::CoreError::BadInput("l".into())), &home, &AtomicBool::new(false), |_| {}, &hooks);
    }

    #[test]
    fn kill_mid_copy_then_rerun() {
        let f = F::new("kill");
        mixed(&f);
        let rows = f.rows();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kill::consolidate_kill_child", "--nocapture", "--test-threads=1"])
            .env("OPENREF_CONSOLIDATE_KILL_HOME", &f.home)
            .spawn()
            .unwrap();
        let marker = f.home.join("marker");
        let t0 = std::time::Instant::now();
        while !marker.exists() {
            assert!(t0.elapsed().as_secs() < 30, "子が印を書かない");
            assert!(child.try_wait().unwrap().is_none(), "子が先に終わった");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(f.rows(), rows, "kill の後に DB が変わった");
        for (k, _, p, _) in &rows {
            assert!(k == "G0000001" || Path::new(p).is_file());
        }
        let tmps: Vec<_> = f.lib_files().into_iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(".openref-consolidate-")).collect();
        assert_eq!(tmps.len(), 1, "書きかけの一時ファイルがあるはず: {:?}", f.lib_files());
        assert!(f.ledger().exists());
        let r = f.run();
        assert_eq!(r.consolidated, 6);
        assert_eq!(r.reused, 2, "kill の前に置いた 2 件はコピーし直さない");
        assert!(tmps.iter().all(|t| !t.exists()), "一時ファイルが残った");
        f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
        f.assert_all_inside();
        f.assert_no_orphans();
    }
}

/// 置き場の外・別の中身・途中の変化・控えの壊れに対する守り
mod regressions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn crash_hooks() -> consolidate::Hooks {
        consolidate::Hooks { before_relink: Some(Box::new(|| Err(openref_core::CoreError::Conflict("落とす".into())))), ..Default::default() }
    }

    /// まとめた後に写しへ戻す（行は元を指す）→ 利用者が置き場のコピーを編集 → もう一度まとめる = 編集したコピーは残る・
    /// 新しいコピーは別の名前・結果に「残しました」
    #[test]
    fn edited_copy_after_restore() {
        let f = F::new("edited-copy");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.storage().join("M0000001/a.pdf"), b"%PDF original");
        f.att(it, "M0000001", "managed", &src, true);
        assert_eq!(f.run().consolidated, 1);
        let copy = PathBuf::from(f.path_of("M0000001"));
        f.db.lock().unwrap().conn.execute("UPDATE attachments SET path=?1, mode='managed' WHERE key='M0000001'", [src.to_string_lossy()]).unwrap();
        std::fs::write(&copy, b"%PDF original + user annotations").unwrap();
        let r2 = f.run();
        assert_eq!(std::fs::read(&copy).unwrap(), b"%PDF original + user annotations", "利用者が編集したコピーが消えた / 上書きされた");
        assert_eq!(r2.consolidated, 1);
        let now = f.path_of("M0000001");
        assert_ne!(now, copy.to_string_lossy());
        assert!(now.ends_with("[M0000001] (2).pdf"), "{now}");
        assert_eq!(std::fs::read(&now).unwrap(), b"%PDF original");
        assert_eq!(r2.kept_files.len(), 1);
        assert!(r2.kept_files[0].reason.contains("残しました") && r2.kept_files[0].key == "M0000001");
    }

    /// 控えに置き場の外のパス（壊れた・古い・手で書かれた）→ 消さない（控えから外して知らせる）
    #[test]
    fn ledger_paths_outside_root() {
        let f = F::new("ledger-outside");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let victim_tmp = f.file(&f.home.join("Documents/precious-1.pdf"), b"user file 1");
        let victim_dest = f.file(&f.home.join("Documents/precious-2.pdf"), b"user file 2");
        // 置き場の中でも、名前が控えの key でない物・symlink も消さない
        let other_key = f.file(&f.lib().join("All Papers/S/Someone [YYYYYYYY].pdf"), b"other");
        let link = f.lib().join("All Papers/S/Link [ZZZZZZZZ].pdf");
        std::os::unix::fs::symlink(&victim_dest, &link).unwrap();
        let line = |k: &str, t: &Path, d: &Path| serde_json::json!({"op":"add","key":k,"tmp":t.to_string_lossy(),"dest":d.to_string_lossy()}).to_string();
        let ledger = [line("ZZZZZZZZ", &victim_tmp, &victim_dest), line("ZZZZZZZZ", &victim_tmp, &other_key), line("ZZZZZZZZ", &victim_tmp, &link)].join("\n") + "\n";
        std::fs::write(f.ledger(), ledger).unwrap();
        let r = f.run();
        assert_eq!(r.consolidated, 1);
        assert!(victim_tmp.exists() && victim_dest.exists() && other_key.exists(), "控えを信じて検査を通らないファイルを消した");
        assert!(std::fs::symlink_metadata(&link).is_ok(), "symlink を消した");
        assert!(!f.ledger().exists(), "検査を通らない控えの行は外す");
    }

    /// 控えの途中の行が壊れている → 始めない（黙って空にしない）。末尾の欠けた行（書いている途中で落ちた）は捨てて進む
    #[test]
    fn broken_ledger_refuses_but_truncated_tail_is_ok() {
        let f = F::new("ledger");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        std::fs::write(f.ledger(), "{not json}\n{\"op\":\"drop\",\"dest\":\"/x\"}\n").unwrap();
        let rows = f.rows();
        let e = consolidate::run(f.lock(), &f.home, &AtomicBool::new(false), |_| {}).unwrap_err().to_string();
        assert!(e.contains("壊れている"), "{e}");
        assert!(consolidate::preview(f.lock(), &f.home).is_err());
        assert_eq!(f.rows(), rows);
        std::fs::write(f.ledger(), "{\"op\":\"drop\",\"dest\":\"/x\"}\n{\"op\":\"add\",\"key\":\"X00").unwrap();
        assert_eq!(f.run().consolidated, 1);
    }

    /// 置き場に同じ key の名前で中身の違うファイル（控えに無い・行が指していない）→ 正として採らない・消さない
    #[test]
    fn foreign_same_key_file() {
        let f = F::new("foreign-key-file");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let other = f.file(&f.lib().join("All Papers/S/Other Mac copy [X0000001].pdf"), b"%PDF different content from another mac");
        let r = f.run();
        assert_eq!(r.consolidated, 1);
        assert_eq!(std::fs::read(&other).unwrap(), b"%PDF different content from another mac");
        let p = f.path_of("X0000001");
        assert_ne!(p, other.to_string_lossy());
        assert_eq!(std::fs::read(&p).unwrap(), b"%PDF a");
        assert_eq!(r.kept_files.len(), 1);
    }

    /// この Mac のコピー（控えにある）でも、中身が元と違えば採らない（消して作り直す）
    #[test]
    fn own_copy_with_different_content_is_not_adopted() {
        let f = F::new("own");
        mixed(&f);
        let _ = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &crash_hooks());
        let copy = f.lib_files().into_iter().find(|p| p.to_string_lossy().contains("[X0000001]")).unwrap();
        std::fs::write(&copy, b"%PDF tampered").unwrap();
        let r = f.run();
        assert_eq!(r.reused, 5, "壊れた 1 件は使い回さない");
        let p = f.path_of("X0000001");
        assert_eq!(md5(Path::new(&p)), md5(&f.home.join("Documents/papers/z.pdf")));
        f.db.lock().unwrap().conn.execute("DELETE FROM attachments WHERE key = 'G0000001'", []).unwrap();
        f.assert_all_inside();
        f.assert_no_orphans();
    }

    /// コピーを置く直前に、同じ名前へ別のファイルが置かれた（別の行が指している）→ 上書きしない・飛ばして報告
    #[test]
    fn same_name_appearing_before_rename_is_not_overwritten() {
        let f = F::new("race");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let path = f.db_path.clone();
        let hooks = consolidate::Hooks {
            during_copy: Some(Box::new(move |_k, _s, _t, dest| {
                std::fs::write(dest, b"%PDF someone else").unwrap();
                let other = Db::open(&path).unwrap();
                other.conn.execute("INSERT INTO attachments (key, item_id, mode, path) VALUES ('Y0000001', 1, 'linked', ?1)", [dest.to_string_lossy()]).unwrap();
            })),
            ..Default::default()
        };
        let r = f.run_hooks(&hooks);
        let y = f.path_of("Y0000001");
        assert_eq!(std::fs::read(&y).unwrap(), b"%PDF someone else", "別の行が指すファイルを上書きした");
        assert_eq!(r.consolidated, 0);
        assert!(r.skipped.iter().any(|s| s.key == "X0000001" && s.reason.contains("上書きせず")), "{:?}", r.skipped);
        assert_eq!(f.path_of("X0000001"), src.to_string_lossy());
    }

    /// コピーの後・繋ぎ直しの前に元が変わった → 繋ぎ直さない・コピーは残さない・報告
    #[test]
    fn source_changed_after_copy_is_not_relinked() {
        let f = F::new("source-changed");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let s2 = src.clone();
        let hooks = consolidate::Hooks {
            before_relink: Some(Box::new(move || {
                std::thread::sleep(std::time::Duration::from_millis(10));
                std::fs::write(&s2, b"%PDF a, updated by another app").unwrap();
                Ok(())
            })),
            ..Default::default()
        };
        let r = f.run_hooks(&hooks);
        assert_eq!(r.consolidated, 0);
        assert!(r.skipped.iter().any(|s| s.reason.contains("コピーの後に元のファイルが変わった")), "{:?}", r.skipped);
        assert_eq!(f.path_of("X0000001"), src.to_string_lossy());
        f.assert_no_orphans();
    }

    /// `All Papers` が置き場の外への symlink → そこへ書かない（その 1 件は飛ばして報告）
    #[test]
    fn symlinked_all_papers_is_not_written_through() {
        let f = F::new("symlinked-all-papers");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let elsewhere = f.home.join("Library/CloudStorage/G/Paperpile/All Papers");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::remove_dir(f.lib().join("All Papers")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, f.lib().join("All Papers")).unwrap();
        let r = f.run();
        assert_eq!(r.consolidated, 0);
        assert!(r.skipped.iter().any(|s| s.reason.contains("OpenCarrel フォルダの形")), "{:?}", r.skipped);
        assert!(walk(&elsewhere).is_empty(), "symlink の先に書いた: {:?}", walk(&elsewhere));
    }

    /// 1 件も繋ぎ直さない回は写しを取らない（流し直しを繰り返しても最初の写しが押し出されない）
    #[test]
    fn no_backup_when_nothing_is_relinked() {
        let f = F::new("no-backup");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let hooks = consolidate::Hooks { after_copy: Some(Box::new(|_k, tmp| std::fs::write(tmp, b"broken").unwrap())), ..Default::default() };
        for _ in 0..4 {
            let r = f.run_hooks(&hooks);
            assert_eq!((r.consolidated, r.backup_path.is_none()), (0, true));
        }
        assert!(!f.db_path.parent().unwrap().join("backup").exists());
    }

    /// 前の回のコピーを使い回すとき、元が同じ姿なら元を読まない（読めない元でも、控えの md5 とコピーを比べて使う）
    #[test]
    fn reuse_does_not_read_unchanged_source() {
        let f = F::new("reuse");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        let _ = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &crash_hooks());
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = f.run();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!((r.consolidated, r.reused), (1, 1), "{:?}", r.skipped);
    }

    /// 今の中身が正 + 使い回し: 登録の md5 と違う元を、前の回のコピーを使って繋ぎ直しても md5 を更新して報告する
    #[test]
    fn md5_update_also_on_reuse() {
        let f = F::new("md5re");
        let it = f.item("I0000001", "Some title");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        f.db.lock().unwrap().conn.execute("UPDATE attachments SET md5 = 'ffffffffffffffffffffffffffffffff'", []).unwrap();
        let _ = consolidate::run_with(f.lock(), &f.home, &AtomicBool::new(false), |_| {}, &crash_hooks());
        let r = f.run();
        assert_eq!((r.consolidated, r.reused, r.md5_updated.len()), (1, 1, 1));
        assert_eq!(r.md5_updated[0].title, "Some title");
        f.assert_all_inside();
    }

    /// 写しへ戻しただけ（編集なし）のコピーは、中身が同じなら消さずに使う = 3 回戻して流しても 1 ファイル・「別の中身」と言わない
    #[test]
    fn unedited_copy_after_restore_is_reused() {
        let f = F::new("unedited-copy");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.storage().join("M0000001/a.pdf"), b"%PDF original");
        f.att(it, "M0000001", "managed", &src, true);
        f.run();
        let first = f.path_of("M0000001");
        for _ in 0..3 {
            f.db.lock().unwrap().conn.execute("UPDATE attachments SET path=?1, mode='managed' WHERE key='M0000001'", [src.to_string_lossy()]).unwrap();
            let r = f.run();
            assert_eq!((r.consolidated, r.reused, r.kept_files.len()), (1, 1, 0));
            assert_eq!(f.path_of("M0000001"), first);
        }
        assert_eq!(f.lib_files().len(), 1, "{:?}", f.lib_files());
    }

    /// 今の中身で md5 を更新した行は doi_check（古い中身の照合結果）を消す。md5 が変わらない行は残す
    #[test]
    fn doi_check_cleared_only_when_md5_changes() {
        let f = F::new("doi");
        let i1 = f.item("I0000001", "A");
        let i2 = f.item("I0000002", "B");
        let a = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        let b = f.file(&f.home.join("Documents/b.pdf"), b"%PDF b");
        f.att(i1, "X0000001", "linked", &a, true);
        f.att(i2, "X0000002", "linked", &b, true);
        let db = f.db.lock().unwrap();
        db.conn.execute("UPDATE attachments SET doi_check = 'ok'", []).unwrap();
        db.conn.execute("UPDATE attachments SET md5 = '00000000000000000000000000000000' WHERE key = 'X0000001'", []).unwrap();
        drop(db);
        assert_eq!(f.run().consolidated, 2);
        let db = f.db.lock().unwrap();
        let dc = |k: &str| -> Option<String> { db.conn.query_row("SELECT doi_check FROM attachments WHERE key = ?1", [k], |r| r.get(0)).unwrap() };
        assert_eq!((dc("X0000001"), dc("X0000002")), (None, Some("ok".into())));
    }

    /// 控えが上限（64 MB）を超えたら始めない（読み切らない）
    #[test]
    fn oversized_ledger_refuses() {
        let f = F::new("big");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF a");
        f.att(it, "X0000001", "linked", &src, true);
        std::fs::File::create(f.ledger()).unwrap().set_len((64 << 20) + 1).unwrap();
        let e = consolidate::run(f.lock(), &f.home, &AtomicBool::new(false), |_| {}).unwrap_err().to_string();
        assert!(e.contains("大きすぎ"), "{e}");
        assert_eq!(f.path_of("X0000001"), src.to_string_lossy());
    }

    /// 同じ中身の前のコピーでも、別の行が指していれば採らない・symlink（置き場の外を指す）は採らない
    #[test]
    fn adopt_guards_other_row_and_symlink() {
        let f = F::new("adopt");
        let it = f.item("I0000001", "T");
        let src = f.file(&f.home.join("Documents/a.pdf"), b"%PDF same");
        f.att(it, "X0000001", "linked", &src, true);
        let same = f.file(&f.lib().join("All Papers/S/Other [X0000001].pdf"), b"%PDF same");
        f.att(it, "Y0000001", "linked", &same, true);
        let outer = f.file(&f.home.join("outer.pdf"), b"%PDF same");
        let link = f.lib().join("All Papers/S/Link [X0000001].pdf");
        std::os::unix::fs::symlink(&outer, &link).unwrap();
        let r = f.run();
        assert_eq!(r.consolidated, 1);
        let x = f.path_of("X0000001");
        assert_ne!(x, same.to_string_lossy(), "別の行が指すファイルを採った");
        assert_ne!(x, link.to_string_lossy(), "symlink を採った");
        assert!(Path::new(&x).starts_with(f.lib()) && std::fs::symlink_metadata(&x).unwrap().file_type().is_file());
        assert_eq!(f.path_of("Y0000001"), same.to_string_lossy());
        assert!(std::fs::symlink_metadata(&link).is_ok() && outer.exists());
    }
}
