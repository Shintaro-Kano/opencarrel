//! 共有: 読むだけで繋ぐ（置き場に 1 バイトも書かない・蔵書の編集の口が閉じる）・置き場が書き込みを拒んだら読むだけに落とす・
//! 共有用に履歴を畳む（置き場に消したメモの文字列が残らない）・繋ぎ直す・表示名・添付を開く直前の symlink の検査・
//! 3 台の読み書きの Mac と 1 台の読むだけの Mac が同時に回して揃う。
//! 置き場は同じパスのフォルダを共有する（クラウドの共有フォルダを各 Mac が同じ中身で見る形）

mod dbsync_common;

use dbsync_common::*;
use openref_core::{annotate, carrel_root, commands, dbsync, edit};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// `_sync/` の下の全部（フォルダも）と、ファイルの大きさ・更新時刻
fn tree(sd: &Path) -> BTreeMap<String, (bool, u64, std::time::SystemTime)> {
    fn go(d: &Path, rel: &str, out: &mut BTreeMap<String, (bool, u64, std::time::SystemTime)>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { n } else { format!("{rel}/{n}") };
            let m = std::fs::symlink_metadata(e.path()).unwrap();
            out.insert(r.clone(), (m.is_dir(), m.len(), m.modified().unwrap()));
            if m.is_dir() {
                go(&e.path(), &r, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    go(sd, "", &mut out);
    out
}

/// `_sync/` の全部のファイルの中身（gzip は解いて）を 1 つの字に
fn sync_text(sd: &Path) -> String {
    let mut out = String::new();
    for rel in dbsync::compact::walk(sd) {
        let b = std::fs::read(sd.join(&rel)).unwrap();
        if rel.ends_with(".gz") {
            let mut s = String::new();
            flate2::read::GzDecoder::new(&b[..]).read_to_string(&mut s).unwrap();
            out.push_str(&s);
        } else {
            out.push_str(&String::from_utf8_lossy(&b));
        }
        out.push('\n');
    }
    out
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn run_state(m: &Mac) -> dbsync::RunReport {
    dbsync::run(&m.db).unwrap()
}

fn ro_err(r: openref_core::Result<impl std::fmt::Debug>) {
    match r {
        Err(e) => assert_eq!(e.to_string(), dbsync::READONLY_MSG, "断りの文が違う"),
        Ok(v) => panic!("読むだけの蔵書に書けた: {v:?}"),
    }
}

fn shared(tag: &str) -> (PathBuf, PathBuf) {
    let base = base(tag);
    let root = base.join("cloud").join("OpenCarrel");
    std::fs::create_dir_all(&root).unwrap();
    (base, root)
}

/// 読むだけで繋ぐ: 置き場に 1 バイトも書かない・取り込みは届く・どの書き込み口も同じ文で断る・読む口は使える・やめれば書ける
#[test]
fn readonly_join_writes_nothing_and_closes_every_edit() {
    let (base, root) = shared("ro-join");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let k1 = a.new_item("共有の文献");
    let k2 = a.new_item("もう 1 件");
    a.run();
    let mut b = Mac::with_root(&base, "B", &root);
    let before = tree(&a.sd());
    let rep = dbsync::enable_mode(&b.db, true).unwrap();
    assert!(rep.backup.is_some());
    let r = run_state(&b);
    assert_eq!(r.state, "readonly", "{:?}", r.reason);
    assert!(r.published.is_empty() && r.packs.is_empty());
    assert_eq!(tree(&a.sd()), before, "読むだけの Mac が置き場に書いた");
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 2);
    let st = dbsync::status(&b.db).unwrap();
    assert!(st.readonly && st.readonly_chosen && st.readonly_why.is_none(), "{st:?}");
    assert!(dbsync::readonly(&b.db).unwrap());

    // 書き込み口: 書誌・ゴミ箱・タグ・★・ノート・注釈・PDF・agent の call・上書きされた変更の戻し・まとめる
    ro_err(edit::create_manual(&mut b.db, &json!({"type": "article-journal", "title": "x"})));
    ro_err(edit::update_csl(&mut b.db, &k1, &json!({"type": "article-journal", "title": "変えた"})));
    ro_err(edit::trash(&b.db, &k1));
    ro_err(edit::add_tag(&b.db, &k1, "red"));
    ro_err(edit::set_starred(&b.db, &k1, true));
    ro_err(annotate::add_note(&b.db, &k1, "me", "メモ"));
    ro_err(edit::attach_auto_bytes(&b.db, &k1, "x.pdf", b"%PDF-1.4 x"));
    ro_err(commands::call(&mut b.db, "set_star", &json!({"key": k2, "starred": true})));
    ro_err(openref_core::collections::create_collection(&b.db, "f", None));
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    ro_err(openref_core::consolidate::run(|| Ok::<_, openref_core::CoreError>(&b.db), &home, &cancel, |_| {}));
    // 生の SQL でも（DB のトリガー）
    let e = b.db.conn.execute("UPDATE items SET starred = 1", []).unwrap_err();
    assert!(e.to_string().contains(dbsync::READONLY_MSG), "{e}");
    // 本文の索引が付ける派生の値（md5・page_count）だけの更新は通る
    insert_attachment(&a, &k1, "ATTRO001", &a.lib().join("All Papers/x.pdf"));
    std::fs::write(a.lib().join("All Papers/x.pdf"), b"%PDF").unwrap();
    a.run();
    run_state(&b);
    b.db.conn.execute("UPDATE attachments SET page_count = 3, md5 = 'zz' WHERE key = 'ATTRO001'", []).unwrap();
    b.db.conn.execute("UPDATE attachments SET page_count = NULL, md5 = 'abc' WHERE key = 'ATTRO001'", []).unwrap();
    let e = b.db.conn.execute("UPDATE attachments SET path = '/tmp/x.pdf' WHERE key = 'ATTRO001'", []).unwrap_err();
    assert!(e.to_string().contains(dbsync::READONLY_MSG));
    // 読む口は使える
    assert_eq!(openref_core::search::list(&b.db, 10).unwrap().len(), 2);
    assert!(commands::call(&mut b.db, "get_item", &json!({"key": k1})).is_ok());

    // 取り込みは届く（A の編集・削除）
    a.set_csl(&k1, |c| {
        c.insert("title".into(), json!("A が変えた題"));
    });
    edit::trash(&a.db, &k2).unwrap();
    a.run();
    let before = tree(&a.sd());
    run_state(&b);
    assert_eq!(tree(&a.sd()), before, "読むだけの Mac が置き場に書いた");
    assert_eq!(b.csl(&k1)["title"], json!("A が変えた題"));
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k2}' AND deleted_at IS NOT NULL")), 1);
    assert_same(&[&a, &b]);
    // 置き場のどこにも読むだけの Mac の ID が無い
    let bid = b.sync_id();
    assert!(dbsync::compact::walk(&a.sd()).iter().all(|r| !r.contains(&bid)), "読むだけの Mac の ID のファイルがある");

    // やめると書ける
    dbsync::disable(&b.db).unwrap();
    edit::set_starred(&b.db, &k1, true).unwrap();
}

/// 読むだけで繋ぐには既にある同期の蔵書が要る（無ければ断り・何も作らない）
#[test]
fn readonly_join_needs_an_existing_shared_library() {
    let (base, root) = shared("ro-need");
    let b = Mac::with_root(&base, "B", &root);
    let e = dbsync::enable_mode(&b.db, true).unwrap_err();
    assert!(e.to_string().contains("format.json"), "{e}");
    assert!(!root.join("Library/_sync").exists(), "断ったのに _sync を作った");
    assert!(!dbsync::status(&b.db).unwrap().enabled);
}

/// 読むだけで置き換えて繋ぐ: 手元の蔵書を外し、置き場の蔵書だけになる・置き場に書かない
#[test]
fn readonly_replace_mirrors_the_shared_library() {
    let (base, root) = shared("ro-replace");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("オーナーの文献");
    a.run();
    let mut b = Mac::with_root(&base, "B", &root);
    b.new_item("B だけの文献");
    let before = tree(&a.sd());
    let r = dbsync::enable_replace_mode(&b.db, true).unwrap();
    assert!(r.stopped.is_none(), "{:?}", r.stopped);
    assert_eq!(r.removed.items, 1);
    assert_eq!(run_state(&b).state, "readonly");
    assert_eq!(tree(&a.sd()), before, "読むだけの Mac が置き場に書いた");
    assert_same(&[&a, &b]);
}

/// 読むだけ → 読み書きに切り替えると書ける・出す・相手に届く。読み書き → 読むだけで口が閉じる
#[test]
fn switching_mode_reopens_and_closes_edits() {
    let (base, root) = shared("ro-switch");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let mut b = Mac::with_root(&base, "B", &root);
    dbsync::enable_mode(&b.db, true).unwrap();
    run_state(&b);
    dbsync::set_readonly(&b.db, false).unwrap();
    assert!(!dbsync::readonly(&b.db).unwrap());
    let kb = b.new_item("B が足した");
    b.run();
    a.run();
    assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{kb}'")), 1);
    assert!(b.sd().join("devices").join(format!("{}.json", b.sync_id())).is_file());
    dbsync::set_readonly(&b.db, true).unwrap();
    ro_err(edit::set_starred(&b.db, &kb, true));
    assert_same(&[&a, &b]);
}

/// 読み書きで繋いでいて置き場が書き込みを拒んだ → 読むだけに落とす（理由を残す・回は失敗にならず繰り返さない）→ 書けるように
/// 戻して読み書きを選び直すと、溜まっていた変更が出る
#[test]
fn write_refusal_downgrades_to_readonly_and_recovers() {
    let (base, root) = shared("ro-refuse");
    let a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.run();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    b.run();
    let kb = b.new_item("拒まれる前の編集");
    let sd = a.sd();
    let dirs = ["log", "pack", "devices", "tmp"].map(|d| sd.join(d));
    for d in &dirs {
        std::fs::create_dir_all(d).unwrap();
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                chmod(&e.path(), 0o555);
            }
        }
        chmod(d, 0o555);
    }
    let r = run_state(&b);
    assert_eq!(r.state, "readonly", "{:?}", r.reason);
    assert!(r.reason.as_deref().is_some_and(|w| w.contains("拒")), "{:?}", r.reason);
    let st = dbsync::status(&b.db).unwrap();
    assert!(st.readonly && st.readonly_why.is_some(), "{st:?}");
    ro_err(edit::set_starred(&b.db, &kb, true));
    // 何度回しても失敗にならない（出し残しで回り続けない）
    for _ in 0..3 {
        let r = run_state(&b);
        assert_eq!(r.state, "readonly", "{:?}", r.reason);
    }
    for d in &dirs {
        chmod(d, 0o755);
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                chmod(&e.path(), 0o755);
            }
        }
    }
    dbsync::set_readonly(&b.db, false).unwrap();
    let st = dbsync::status(&b.db).unwrap();
    assert!(!st.readonly && st.readonly_why.is_none() && st.stopped.is_none(), "{st:?}");
    b.run();
    a.run();
    assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{kb}'")), 1, "溜まっていた変更が出ない");
    assert_same(&[&a, &b]);
}

/// 置き場の Library/All Papers だけが PDF の書き込みを拒んだ（connectd だけが置き場に書けない Mac の形）→ その PDF は Mac 内に
/// 保存して理由を返す。蔵書は読むだけにしない（.app・CLI・MCP の編集は閉じない）・同期の回は今までの `_sync/` に書けて ok
#[test]
fn pdf_write_refusal_saves_in_mac_and_keeps_readwrite() {
    let (base, root) = shared("ro-pdf");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let k = a.new_item("Kato 2020 PDF の行き先");
    a.run();
    let papers = a.lib().join("All Papers");
    chmod(&papers, 0o555);
    let att = edit::attach_auto_bytes(&a.db, &k, "x.pdf", b"%PDF-1.4 refused").unwrap();
    chmod(&papers, 0o755);
    match &att.placement {
        edit::Placement::ManagedFallback { path, reason } => {
            assert!(!path.starts_with(&root), "置き場に書いた: {}", path.display());
            assert!(path.is_file());
            assert!(reason.contains("Mac 内"), "{reason}");
        }
        p => panic!("Mac 内に保存していない: {p:?}"),
    }
    assert_eq!(a.count("SELECT COUNT(*) FROM attachments"), 1);
    assert_eq!(a.count("SELECT readonly FROM sync_state"), 0, "PDF の 1 回の拒みで読むだけにした");
    assert_eq!(a.count("SELECT readonly FROM sync_gate"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    let st = dbsync::status(&a.db).unwrap();
    assert!(!st.readonly && st.readonly_why.is_none(), "{st:?}");
    edit::set_starred(&a.db, &k, true).unwrap();
    assert_eq!(run_state(&a).state, "ok");
}

/// 同期の回の「見えない」「Library が無い」の理由: フォルダの名前がふつう（OpenCarrel）なら括弧で同じ語を並べない・違う名前のときだけ添える
#[test]
fn unreachable_reason_names_folder_only_when_unusual() {
    let base = base("label");
    for (dir, label) in [("OpenCarrel", "OpenCarrel フォルダ"), ("研究室の共有", "OpenCarrel フォルダ（研究室の共有）")] {
        let root = base.join("cloud").join(dir);
        let a = Mac::with_root(&base, &format!("M-{dir}"), &root);
        a.enable();
        a.run();
        std::fs::rename(root.join("Library"), base.join(format!("away-{dir}"))).unwrap();
        let r = run_state(&a);
        assert_eq!((r.state.as_str(), r.reason.as_deref()), ("unreachable", Some(&*format!("{label}の中に Library が見つかりません"))));
        std::fs::rename(&root, base.join(format!("gone-{dir}"))).unwrap();
        let r = run_state(&a);
        assert_eq!((r.state.as_str(), r.reason.as_deref()), ("unreachable", Some(&*format!("{label}が見えません"))));
    }
}

/// 置き場の `_sync/` が読みも拒む（TCC で読めない Mac の形）= 回は「見えない」で止まり、読むだけには落とさない
#[test]
fn unreadable_sync_dir_is_unreachable_not_readonly() {
    let (base, root) = shared("ro-tcc");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let k = a.new_item("x");
    a.run();
    let sd = a.sd();
    chmod(&sd, 0o000);
    let r = run_state(&a);
    chmod(&sd, 0o755);
    assert_eq!(r.state, "unreachable", "{:?}", r.reason);
    assert_eq!(a.count("SELECT readonly FROM sync_state"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    edit::set_starred(&a.db, &k, true).unwrap();
    assert_eq!(run_state(&a).state, "ok");
}

/// 受入: 共有用に履歴を畳んだ後の置き場のどのファイル（gzip を解いた中も）にも、消したメモ・上書きされた題・完全に削除した文献・
/// 負けた値の文字列が無い。置き場は format.json と devices 1 つと pack 1 本だけ。もう 1 台は止まり、繋ぎ直すと揃い、
/// 前の物を出し直さない
#[test]
fn compact_leaves_no_trace_of_deleted_or_overwritten_text() {
    let (base, root) = shared("compact");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k1 = a.new_item("OLD_TITLE_XYZ 古い題");
    let k2 = a.new_item("PURGED_TITLE_Q 消す文献");
    let k3 = a.new_item("競う題");
    let k4 = a.new_item("ゴミ箱の文献 TRASHED_TITLE_W");
    std::fs::write(a.lib().join("All Papers/k1.pdf"), b"%PDF").unwrap();
    insert_attachment(&a, &k1, "ATTSEC01", &a.lib().join("All Papers/k1.pdf"));
    let note = annotate::add_note(&a.db, &k1, "me", "秘密の査読メモ_SECRET_TOKEN").unwrap();
    annotate::add_note(&a.db, &k1, "me", "残すメモ KEEP_NOTE").unwrap();
    let na = annotate::NewAnnotation { kind: "highlight".into(), color: None, comment: Some("注釈の秘密_ANN_TOKEN".into()), page: Some(1), quote: None, prefix: None, suffix: None, author: "me".into() };
    let ann = annotate::add_annotation(&a.db, &k1, &na).unwrap();
    edit::add_tag(&a.db, &k3, "外したタグ_TAG_TOKEN").unwrap();
    settle_all(&[&a, &b]);
    // 上書き・削除・競う編集（B の値が負ける = 上書きされた変更に残る）
    b.set_csl(&k3, |c| {
        c.insert("title".into(), json!("B_LOSER_TITLE 負ける題"));
    });
    b.run();
    std::thread::sleep(std::time::Duration::from_millis(5));
    a.set_csl(&k3, |c| {
        c.insert("title".into(), json!("A_WINNER_TITLE 勝つ題"));
    });
    a.set_csl(&k1, |c| {
        c.insert("title".into(), json!("NEW_TITLE_OK 新しい題"));
    });
    annotate::delete_note(&a.db, &note).unwrap();
    annotate::delete_annotation(&a.db, &ann).unwrap();
    edit::remove_tag(&a.db, &k3, "外したタグ_TAG_TOKEN").unwrap();
    let (tid, _) = openref_core::tags::tag_by_name(&a.db.conn, "外したタグ_TAG_TOKEN").unwrap().unwrap();
    openref_core::tags::delete_tag(&a.db, tid).unwrap();
    edit::trash(&a.db, &k2).unwrap();
    edit::purge(&a.db, &k2).unwrap();
    edit::trash(&a.db, &k4).unwrap();
    settle_all(&[&a, &b]);
    let before = sync_text(&a.sd());
    for s in ["SECRET_TOKEN", "OLD_TITLE_XYZ", "PURGED_TITLE_Q", "B_LOSER_TITLE", "ANN_TOKEN", "TAG_TOKEN"] {
        assert!(before.contains(s), "畳む前の置き場に {s} が無い = 試験が試せていない");
    }
    assert!(a.count("SELECT COUNT(*) FROM sync_conflict") + b.count("SELECT COUNT(*) FROM sync_conflict") > 0, "上書きされた変更が無い");

    // ゴミ箱が空でなければ断る（何も変えない）
    let e = dbsync::compact(&a.db, &dbsync::CompactOptions::default()).unwrap_err();
    assert!(e.to_string().contains("ゴミ箱"), "{e}");
    let old_id = a.sync_id();
    let r = dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    assert!(r.leftovers.is_empty(), "前の物が残った: {:?}", r.leftovers);
    assert_eq!(r.purged_items, 1);
    assert!(r.backup.as_ref().is_some_and(|p| p.is_file()));
    assert_ne!(r.sync_id, old_id);
    let files = dbsync::compact::walk(&a.sd());
    assert_eq!(
        files,
        vec!["devices/".to_string() + &r.sync_id + ".json", "format.json".into(), format!("pack/{}/0000000001.jsonl.gz", r.sync_id)],
        "置き場が今の姿だけになっていない"
    );
    let after = sync_text(&a.sd());
    for s in ["SECRET_TOKEN", "OLD_TITLE_XYZ", "PURGED_TITLE_Q", "B_LOSER_TITLE", "ANN_TOKEN", "TAG_TOKEN", "TRASHED_TITLE_W"] {
        assert!(!after.contains(s), "畳んだ後の置き場に {s} が残っている");
    }
    for s in ["NEW_TITLE_OK", "A_WINNER_TITLE", "KEEP_NOTE"] {
        assert!(after.contains(s), "畳んだ後の置き場に今の値 {s} が無い（gzip を解けていない・今の姿を出していない）");
    }
    let fmt: serde_json::Value = serde_json::from_slice(&std::fs::read(a.sd().join("format.json")).unwrap()).unwrap();
    assert_eq!(fmt["write_min"], json!(2));
    assert_eq!(fmt["epoch"], json!(r.epoch));
    for t in ["sync_conflict", "sync_held", "sync_quarantine", "sync_skipped", "sync_out", "sync_outbox"] {
        assert_eq!(a.count(&format!("SELECT COUNT(*) FROM {t}")), 0, "{t} が空でない");
    }
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_obj WHERE tomb_clock IS NOT NULL"), 0);
    a.run();

    // もう 1 台は止まる（読みも書きもしない）
    let before = tree(&a.sd());
    let rb = run_state(&b);
    assert_eq!(rb.state, "stopped");
    assert_eq!(rb.reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    assert_eq!(tree(&a.sd()), before, "止まるはずの Mac が置き場に書いた");
    assert!(dbsync::status(&b.db).unwrap().epoch_moved);
    // 合わせて繋ぎ直す（前の控えのまま）は断る
    dbsync::disable(&b.db).unwrap();
    assert!(dbsync::enable(&b.db).unwrap_err().to_string().contains("畳まれ"));
    assert!(dbsync::preview(&b.db).unwrap().rejoin_needed);
    // 繋ぎ直す: 置き場の蔵書に置き換わる・前の物を出し直さない
    let rj = dbsync::rejoin(&b.db).unwrap();
    assert!(rj.stopped.is_none(), "{:?}", rj.stopped);
    assert!(rj.backup.is_file());
    b.run();
    a.run();
    b.run();
    assert_same(&[&a, &b]);
    let again = sync_text(&a.sd());
    for s in ["SECRET_TOKEN", "OLD_TITLE_XYZ", "PURGED_TITLE_Q", "B_LOSER_TITLE", "ANN_TOKEN", "TAG_TOKEN", "TRASHED_TITLE_W"] {
        assert!(!again.contains(s), "繋ぎ直した後の置き場に {s} が出た");
    }
    // 新しい世代で編集が往復する
    let kb = b.new_item("繋ぎ直した後の文献");
    b.run();
    a.run();
    assert_eq!(a.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{kb}'")), 1);
    assert_same(&[&a, &b]);

    // 畳む前の世代の Mac が後から置いたファイル（世代の無い log）は読まない
    let ghost = "abababababababababababababababab";
    forge_device(&a.sd(), ghost, 1);
    let l = line("item", "GHOST001", Some(&format!("{ghost}:{}", clock_hex(now_ms()))), "$new", serde_json::Value::Null, &clock_hex(now_ms()), ghost);
    forge_log(&a.sd(), ghost, 1, &[l]);
    let r = run_state(&a);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_obj WHERE key = 'GHOST001'"), 0, "世代の違う log を混ぜた");
    assert!(r.reason.as_deref().is_some_and(|w| w.contains("世代")), "{:?}", r.reason);
}

/// 畳む途中（世代を置いた後・前の物を消す前）で落ちても、次の回が畳むのを終える
#[test]
fn compact_resumes_after_a_crash() {
    let (base, root) = shared("compact-resume");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let k = a.new_item("題 RESUME_OLD");
    a.run();
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("題 RESUME_NEW"));
    });
    a.run();
    // 畳むの 3. までをここで再現する（世代を覚えて format.json を置き換えたところで落ちた）
    let epoch = "0123456789abcdef0123456789abcdef";
    a.db.conn.execute("UPDATE sync_state SET epoch_pending = ?1", [epoch]).unwrap();
    std::fs::write(a.sd().join("format.json"), json!({"format": 2, "read_min": 1, "write_min": 2, "epoch": epoch}).to_string()).unwrap();
    let r = run_state(&a);
    assert_eq!(r.state, "ok", "{:?}", r.reason);
    let after = sync_text(&a.sd());
    assert!(!after.contains("RESUME_OLD") && after.contains("RESUME_NEW"));
    let st = dbsync::status(&a.db).unwrap();
    assert!(!st.epoch_moved);
    let id = a.sync_id();
    assert_eq!(dbsync::compact::walk(&a.sd()), vec![format!("devices/{id}.json"), "format.json".into(), format!("pack/{id}/0000000001.jsonl.gz")]);
}

/// 表示名: 既定は `Mac <ID の頭 4 桁>`（ホスト名・ユーザー名を書かない）・付けた名前は devices/ に出る・長すぎる名前は断る
#[test]
fn device_name_is_anonymous_by_default() {
    let (base, root) = shared("devname");
    let a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.run();
    let id = a.sync_id();
    let body = std::fs::read_to_string(a.sd().join("devices").join(format!("{id}.json"))).unwrap();
    let d: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(d["name"], json!(format!("Mac {}", &id[..4])));
    let host = std::process::Command::new("hostname").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let short = host.split('.').next().unwrap_or("").to_string();
    let user = std::env::var("USER").unwrap_or_default();
    for s in [host, short, user] {
        if s.len() >= 3 {
            assert!(!body.contains(&s), "devices/ に {s} が出た");
        }
    }
    assert_eq!(dbsync::set_device_name(&a.db, Some("  研究室の Mac ")).unwrap(), "研究室の Mac");
    a.run();
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(a.sd().join("devices").join(format!("{id}.json"))).unwrap()).unwrap();
    assert_eq!(d["name"], json!("研究室の Mac"));
    assert!(dbsync::set_device_name(&a.db, Some(&"あ".repeat(41))).is_err());
    assert!(dbsync::set_device_name(&a.db, Some("a\u{7}b")).is_err());
    assert_eq!(dbsync::set_device_name(&a.db, None).unwrap(), format!("Mac {}", &id[..4]));
    let st = dbsync::status(&a.db).unwrap();
    assert!(!st.device_name_custom);
}

/// 添付を開く直前の検査: 同期で届いた添付の PDF が、共有フォルダの誰かに外のファイルへの symlink（ファイル・フォルダ）に
/// 置き換えられたら読まない。中の通常のファイルは実体のパスを返す・置き場の外の添付はそのまま
#[test]
fn symlink_swapped_attachment_is_refused_on_open() {
    let (base, root) = shared("symlink");
    let a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut a = a;
    let k = a.new_item("Kato 2020 symlink");
    let pdf = a.lib().join("All Papers/K/Kato 2020 [ATTSYM01].pdf");
    std::fs::create_dir_all(pdf.parent().unwrap()).unwrap();
    insert_attachment(&a, &k, "ATTSYM01", &pdf);
    a.run();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    b.run();
    // B に行は届いた（PDF はまだ無い）
    let path: String = b.db.conn.query_row("SELECT path FROM attachments WHERE key = 'ATTSYM01'", [], |r| r.get(0)).unwrap();
    let p = Path::new(&path);
    assert!(matches!(carrel_root::checked_open(&b.db, p), Err(openref_core::CoreError::NotFound(_))));
    // 外の秘密のファイルへの symlink を置かれた
    let secret = base.join("secret.txt");
    std::fs::write(&secret, b"private").unwrap();
    std::os::unix::fs::symlink(&secret, p).unwrap();
    let e = carrel_root::checked_open(&b.db, p).unwrap_err();
    assert!(e.to_string().contains("外を指す"), "{e}");
    // フォルダの symlink でも
    std::fs::remove_file(p).unwrap();
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("Kato 2020 [ATTSYM01].pdf"), b"%PDF outside").unwrap();
    std::fs::remove_dir(p.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, p.parent().unwrap()).unwrap();
    assert!(carrel_root::checked_open(&b.db, p).is_err(), "フォルダの symlink を辿って外を読んだ");
    // 中の通常のファイルは実体のパス
    std::fs::remove_file(p.parent().unwrap()).unwrap();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"%PDF inside").unwrap();
    let real = carrel_root::checked_open(&b.db, p).unwrap();
    assert_eq!(real, std::fs::canonicalize(p).unwrap());
    // 置き場の外の添付（利用者の置いた所）はそのまま
    let mine = base.join("mine.pdf");
    assert_eq!(carrel_root::checked_open(&b.db, &mine).unwrap(), mine);
    // `..` で外へ出るパス
    let dotdot = a.lib().join("All Papers/../../../secret.txt");
    assert!(carrel_root::checked_open(&b.db, &dotdot).is_err());
}

/// 受入: 3 台の読み書きの Mac が同時に（別々の糸で）書いて回し、1 台の読むだけの Mac が同時に取り込む。最後に全部が同じ姿に揃い、
/// 読むだけの Mac は置き場に 1 つもファイルを置かない
#[test]
fn three_writers_and_one_reader_converge_concurrently() {
    let (base, root) = shared("three");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let shared_key = a.new_item("皆が直す題");
    for i in 0..5 {
        a.new_item(&format!("種 {i}"));
    }
    a.run();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    b.run();
    let mut c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    let mut r = Mac::with_root(&base, "R", &root);
    dbsync::enable_mode(&r.db, true).unwrap();
    assert_eq!(run_state(&r).state, "readonly");
    let rid = r.sync_id();
    let format_before = std::fs::read(a.sd().join("format.json")).unwrap();

    std::thread::scope(|s| {
        for (i, m) in [&mut a, &mut b, &mut c].into_iter().enumerate() {
            let sk = shared_key.clone();
            s.spawn(move || {
                let mut rng = fastrand::Rng::with_seed(7 + i as u64);
                for step in 0..48 {
                    writer_op(&mut rng, m, &sk, step);
                    if step % 3 == 2 {
                        let rep = dbsync::run(&m.db).unwrap();
                        assert!(rep.state == "ok", "{}: {} {:?}", m.name, rep.state, rep.reason);
                    }
                    if step % 16 == 15 {
                        let rep = dbsync::pack(&m.db).unwrap();
                        assert!(rep.state == "ok", "{}: pack {} {:?}", m.name, rep.state, rep.reason);
                    }
                }
            });
        }
        let r = &mut r;
        s.spawn(move || {
            let r = &*r;
            for _ in 0..30 {
                let rep = dbsync::run(&r.db).unwrap();
                assert_eq!(rep.state, "readonly", "{:?}", rep.reason);
                assert!(rep.published.is_empty() && rep.packs.is_empty());
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
        });
    });
    for _ in 0..6 {
        for m in [&a, &b, &c] {
            m.run();
        }
        assert_eq!(run_state(&r).state, "readonly");
    }
    assert_same(&[&a, &b, &c, &r]);
    assert!(a.count("SELECT COUNT(*) FROM items") > 6, "書いた物が少なすぎる");
    assert!(a.count("SELECT COUNT(*) FROM sync_conflict") + b.count("SELECT COUNT(*) FROM sync_conflict") + c.count("SELECT COUNT(*) FROM sync_conflict") > 0, "競う編集が起きていない");
    // 読むだけの Mac は置き場に何も置かない
    let all = dbsync::compact::walk(&a.sd());
    assert!(all.iter().all(|p| !p.contains(&rid)), "読むだけの Mac の ID のファイルがある: {all:?}");
    assert!(!a.sd().join("tmp").join(&rid).exists());
    assert_eq!(std::fs::read(a.sd().join("format.json")).unwrap(), format_before);
    // 片付けが起きた（古い log が消えた）= 読むだけの Mac は pack で越えた
    let logs_a = all.iter().filter(|p| p.starts_with(&format!("log/{}/", a.sync_id()))).count();
    let packs_a = all.iter().filter(|p| p.starts_with(&format!("pack/{}/", a.sync_id()))).count();
    assert!(packs_a >= 1, "pack が無い（logs {logs_a}）");
}

fn keys(m: &Mac, sql: &str) -> Vec<String> {
    m.db.conn.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
}

fn writer_op(rng: &mut fastrand::Rng, m: &mut Mac, shared_key: &str, step: usize) {
    let items = keys(m, "SELECT key FROM items WHERE deleted_at IS NULL");
    let pick = |rng: &mut fastrand::Rng, v: &[String]| (!v.is_empty()).then(|| v[rng.usize(..v.len())].clone());
    match rng.usize(..11) {
        0 => {
            m.new_item(&format!("{} の文献 {step}", m.name));
        }
        1 => {
            let t = format!("{} が直した {step}", m.name);
            m.set_csl(shared_key, |c| {
                c.insert("title".into(), json!(t));
            })
        }
        2 => {
            if let Some(k) = pick(rng, &items) {
                m.set_csl(&k, |c| {
                    c.insert("volume".into(), json!(format!("v{step}")));
                });
            }
        }
        3 => {
            if let Some(k) = pick(rng, &items) {
                let t = ["Red", "green", "共有"][rng.usize(..3)];
                if rng.bool() {
                    edit::add_tag(&m.db, &k, t).unwrap();
                } else {
                    let _ = edit::remove_tag(&m.db, &k, t);
                }
            }
        }
        4 => {
            let _ = openref_core::collections::create_collection(&m.db, &format!("{}-f{step}", m.name), None);
        }
        5 => {
            let cols: Vec<i64> = m.db.conn.prepare("SELECT id FROM collections").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
            if let (Some(k), Some(&cid)) = (pick(rng, &items), cols.get(rng.usize(..cols.len().max(1)))) {
                let _ = edit::add_to_collection(&m.db, &k, cid);
            }
        }
        6 => {
            if let Some(k) = pick(rng, &items) {
                annotate::add_note(&m.db, &k, "me", &format!("{} のメモ {step}", m.name)).unwrap();
            }
        }
        7 => {
            let notes = keys(m, "SELECT key FROM notes");
            if let Some(n) = pick(rng, &notes) {
                if rng.bool() {
                    let _ = annotate::delete_note(&m.db, &n);
                } else {
                    let _ = annotate::update_note(&m.db, &n, &format!("{} が直したメモ {step}", m.name));
                }
            }
        }
        8 => {
            if let Some(k) = pick(rng, &items) {
                let ak = format!("{}{:07}", &m.name, rng.u32(..9_999_999));
                let p = m.lib().join(format!("All Papers/{ak}.pdf"));
                std::fs::write(&p, b"%PDF").unwrap();
                insert_attachment(m, &k, &ak, &p);
                let na = annotate::NewAnnotation { kind: "highlight".into(), color: None, comment: Some(format!("c{step}")), page: Some(1), quote: None, prefix: None, suffix: None, author: "me".into() };
                let _ = annotate::add_annotation(&m.db, &k, &na);
            }
        }
        9 => {
            if let Some(k) = pick(rng, &items).filter(|k| k != shared_key) {
                edit::trash(&m.db, &k).unwrap();
            }
        }
        _ => {
            if let Some(k) = pick(rng, &items) {
                edit::set_starred(&m.db, &k, rng.bool()).unwrap();
            }
        }
    }
}

/// 一時的に読めない pack・log は飛ばした行に残さず待つ。読めないままの他の Mac の記録は状態の「待っているファイル」に出る
#[test]
fn unreadable_files_wait_instead_of_skipping() {
    let (base, root) = shared("unreadable");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    let aid = a.sync_id();
    // A の log 1 本を読めなくする（権限 = 開けない）
    let log1 = a.sd().join("log").join(&aid).join("0000000001.jsonl");
    let dev = a.sd().join("devices").join(format!("{aid}.json"));
    let packs: Vec<PathBuf> = std::fs::read_dir(a.sd().join("pack").join(&aid)).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    for p in packs.iter().chain([&log1, &dev]) {
        if p.exists() {
            chmod(p, 0o000);
        }
    }
    let r = run_state(&b);
    assert_eq!(r.state, "ok", "{:?}", r.reason);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_skipped"), 0, "一時的に読めないファイルを飛ばした行に残した");
    let st = dbsync::status(&b.db).unwrap();
    assert!(st.waiting.iter().any(|(d, f, _)| d == &aid && f == &format!("devices/{aid}.json")), "読めない記録が状態に出ない: {:?}", st.waiting);
    for p in packs.iter().chain([&log1, &dev]) {
        if p.exists() {
            chmod(p, 0o644);
        }
    }
    b.run();
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1);
    let st = dbsync::status(&b.db).unwrap();
    assert!(st.waiting.is_empty(), "{:?}", st.waiting);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_skipped"), 0);
}

/// 別の Mac が畳んで止まった Mac は、繋ぎ直すまで蔵書の編集の口を閉じる（入口は理由の分かる文・生の SQL は DB のトリガー）。
/// 読み書きを選び直しても開かない。繋ぎ直す前の下見が、置き場に入らなくなる変更の数と写しの場所を出す。繋ぎ直すと口が開く
#[test]
fn epoch_moved_closes_edits_until_rejoin() {
    let (base, root) = shared("epoch-lock");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k = a.new_item("共有の文献");
    settle_all(&[&a, &b]);
    // B の出していない変更（2 件の物: 新しい文献・既にある文献の題）
    let kb = b.new_item("B の出していない文献");
    b.set_csl(&k, |c| {
        c.insert("title".into(), json!("B が直した題"));
    });
    dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    let before = tree(&a.sd());
    let r = run_state(&b);
    assert_eq!(r.reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    assert_eq!(tree(&a.sd()), before);
    assert_eq!(dbsync::edit_block(&b.db).unwrap(), Some(dbsync::EditBlock::Epoch));
    // 入口（PDF・登録表）は理由の分かる文・生の書き込みは DB のトリガー
    let e = edit::attach_auto_bytes(&b.db, &k, "x.pdf", b"%PDF-1.4 x").unwrap_err();
    assert_eq!(e.to_string(), dbsync::EPOCH_LOCK_MSG);
    let e = commands::call(&mut b.db, "set_star", &json!({"key": k, "starred": true})).unwrap_err();
    assert_eq!(e.to_string(), dbsync::EPOCH_LOCK_MSG);
    ro_err(edit::create_manual(&mut b.db, &json!({"type": "article-journal", "title": "止まっている間"})));
    // 読み書きを選び直しても開かない
    dbsync::set_readonly(&b.db, false).unwrap();
    assert_eq!(dbsync::edit_block(&b.db).unwrap(), Some(dbsync::EditBlock::Epoch));
    let st = dbsync::status(&b.db).unwrap();
    assert!(st.epoch_moved && st.readonly, "{st:?}");
    // 畳むも世代の文で断る（読むだけとは言わない）
    let e = dbsync::compact(&b.db, &dbsync::CompactOptions { empty_trash: true }).unwrap_err().to_string();
    assert!(e.contains(dbsync::EPOCH_MOVED), "{e}");
    // 下見: 入らなくなる変更 = 2 件の物・写しの場所（DB にも置き場にも書かない）
    let outbox = b.count("SELECT COUNT(*) FROM sync_outbox");
    let pv = dbsync::rejoin_preview(&b.db).unwrap();
    assert_eq!(pv.unsent, 2, "{pv:?}");
    assert!(pv.backup_dir.as_ref().is_some_and(|d| d.ends_with("backup")), "{pv:?}");
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_outbox"), outbox, "下見が控えを変えた");
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_out"), 0);
    assert_eq!(tree(&a.sd()), before);
    // 繋ぎ直すと口が開き、出していなかった変更は入らない（写しにだけ残る）
    let rj = dbsync::rejoin(&b.db).unwrap();
    assert!(rj.stopped.is_none());
    b.run();
    assert_eq!(dbsync::edit_block(&b.db).unwrap(), None);
    assert_eq!(b.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{kb}'")), 0);
    assert_eq!(b.csl(&k)["title"], a.csl(&k)["title"]);
    edit::set_starred(&b.db, &k, true).unwrap();
    b.run();
    a.run();
    assert_same(&[&a, &b]);
    // 何も出し残していなければ 0
    let mut c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    let _ = c.new_item("置いておく");
    c.run();
    dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    run_state(&c);
    assert_eq!(dbsync::rejoin_preview(&c.db).unwrap().unsent, 0);
}

/// 読むだけの Mac も、別の Mac が畳んだ後は止まり、新しい世代の pack を古い控えへ混ぜない。繋ぎ直すと読むだけのまま新しい姿になる
#[test]
fn readonly_mac_stops_after_compaction_and_does_not_mix_new_epoch() {
    let (base, root) = shared("ro-epoch");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let k = a.new_item("古い題");
    a.run();
    let r = Mac::with_root(&base, "R", &root);
    dbsync::enable_mode(&r.db, true).unwrap();
    assert_eq!(run_state(&r).state, "readonly");
    dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("NEW_EPOCH_TITLE"));
    });
    a.new_item("新しい世代の文献");
    a.run();
    let fields = r.count("SELECT COUNT(*) FROM sync_field");
    let objs = r.count("SELECT COUNT(*) FROM sync_obj");
    let before = tree(&a.sd());
    let rep = run_state(&r);
    assert_eq!(rep.state, "stopped");
    assert_eq!(rep.reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    assert_eq!(r.csl(&k)["title"], json!("古い題"), "新しい世代の pack を古い控えへ混ぜた");
    assert_eq!(r.count("SELECT COUNT(*) FROM items"), 1);
    assert_eq!(r.count("SELECT COUNT(*) FROM sync_field"), fields);
    assert_eq!(r.count("SELECT COUNT(*) FROM sync_obj"), objs);
    assert_eq!(tree(&a.sd()), before, "読むだけの Mac が置き場に書いた");
    assert_eq!(dbsync::edit_block(&r.db).unwrap(), Some(dbsync::EditBlock::Epoch));
    dbsync::rejoin(&r.db).unwrap();
    assert_eq!(run_state(&r).state, "readonly");
    assert_eq!(dbsync::edit_block(&r.db).unwrap(), Some(dbsync::EditBlock::Readonly));
    assert!(dbsync::status(&r.db).unwrap().readonly_chosen);
    assert_eq!(r.csl(&k)["title"], json!("NEW_EPOCH_TITLE"));
    assert_eq!(tree(&a.sd()), before, "読むだけの Mac が繋ぎ直しで置き場に書いた");
    assert_same(&[&a, &r]);
}

/// 2 台が同時に畳んだ（世代を置いた直後に別の Mac の世代へ置き換わった）= 負けた側は何も消さずに EPOCH_MOVED で止まり、
/// 生の I/O の失敗を出さない。勝った側の置き場はそのまま・負けた側は繋ぎ直すと揃う
#[test]
fn concurrent_compaction_loser_stops_with_epoch_moved() {
    let (base, root) = shared("compact-race");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("x");
    settle_all(&[&a, &b]);
    let other = "fedcba9876543210fedcba9876543210";
    let hooks = dbsync::CompactHooks {
        after_format: Some(Box::new(move |sd: &Path| {
            std::fs::write(sd.join("format.json"), json!({"format": 2, "read_min": 1, "write_min": 2, "epoch": other}).to_string()).unwrap();
        })),
        ..Default::default()
    };
    let files_before = dbsync::compact::walk(&a.sd());
    let e = dbsync::compact_with(&a.db, &dbsync::CompactOptions { empty_trash: true }, &hooks).unwrap_err();
    assert!(e.to_string().contains(dbsync::EPOCH_MOVED), "{e}");
    let mut after = dbsync::compact::walk(&a.sd());
    after.retain(|f| f != "format.json");
    let mut want = files_before.clone();
    want.retain(|f| f != "format.json");
    assert_eq!(after, want, "負けた側が置き場を消した");
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), Some(dbsync::EditBlock::Epoch));
    assert_eq!(run_state(&a).reason.as_deref(), Some(dbsync::EPOCH_MOVED));

    // 本当に同時に畳む（別々の糸）: どちらも Ok か、畳めない理由の文（生の I/O の失敗ではない）
    for round in 0..4 {
        let (base, root) = shared(&format!("compact-race-{round}"));
        let mut a = Mac::with_root(&base, "A", &root);
        a.enable();
        let mut b = Mac::with_root(&base, "B", &root);
        b.enable();
        a.new_item("a の文献");
        b.new_item("b の文献");
        settle_all(&[&a, &b]);
        let (ra, rb) = std::thread::scope(|s| {
            let (pa, pb) = (&mut a, &mut b);
            let ha = s.spawn(move || dbsync::compact(&pa.db, &dbsync::CompactOptions { empty_trash: true }).map(|r| r.epoch).map_err(|e| e.to_string()));
            let hb = s.spawn(move || dbsync::compact(&pb.db, &dbsync::CompactOptions { empty_trash: true }).map(|r| r.epoch).map_err(|e| e.to_string()));
            (ha.join().unwrap(), hb.join().unwrap())
        });
        for r in [&ra, &rb] {
            if let Err(e) = r {
                assert!(e.contains("履歴を畳めません"), "生の失敗: {e}");
            }
        }
        // 置き場の世代でない側は止まる → 繋ぎ直す → 揃う
        for m in [&a, &b] {
            let rep = run_state(m);
            if rep.reason.as_deref() == Some(dbsync::EPOCH_MOVED) {
                dbsync::rejoin(&m.db).unwrap();
            }
        }
        settle_all(&[&a, &b]);
        assert_same(&[&a, &b]);
        assert_eq!(a.count("SELECT COUNT(*) FROM items"), 2, "round {round}: {ra:?} {rb:?}");
    }
}

/// 世代の置き換えが失敗を返しても置けていた → 読み直して自分の世代なので畳み終える。本当に置けなかった → 何も畳まず、
/// 覚えた世代を忘れる（自分が止まらない）
#[test]
fn compact_format_write_error_is_checked_by_rereading() {
    let (base, root) = shared("compact-ferr");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let hooks = dbsync::CompactHooks { format_err: true, ..Default::default() };
    let r = dbsync::compact_with(&a.db, &dbsync::CompactOptions { empty_trash: true }, &hooks).unwrap();
    assert!(r.leftovers.is_empty());
    assert_eq!(run_state(&a).state, "ok");
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
    let id = a.sync_id();
    assert_eq!(dbsync::compact::walk(&a.sd()), vec![format!("devices/{id}.json"), "format.json".into(), format!("pack/{id}/0000000001.jsonl.gz")]);
    // 本当に置けない（tmp に自分のフォルダを作れない）
    let tmp = a.sd().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let _ = std::fs::remove_dir_all(tmp.join(&id));
    let fmt_before = std::fs::read(a.sd().join("format.json")).unwrap();
    chmod(&tmp, 0o555);
    let e = dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true });
    chmod(&tmp, 0o755);
    assert!(e.is_err());
    assert_eq!(std::fs::read(a.sd().join("format.json")).unwrap(), fmt_before);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 0);
    let rep = run_state(&a);
    assert_eq!(rep.state, "ok", "{:?}", rep.reason);
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
}

/// 添付を開く直前の検査: NFD の綴りのパスでも検査を外さない・Library そのものが symlink なら実体の中だけを開く
#[test]
fn checked_open_handles_nfd_and_symlinked_library() {
    use unicode_normalization::UnicodeNormalization;
    let base = base("open-nfd");
    let root = base.join("データ").join("OpenCarrel");
    let root: PathBuf = root.to_string_lossy().nfc().collect::<String>().into();
    let papers = root.join("Library/All Papers");
    std::fs::create_dir_all(&papers).unwrap();
    let secret = base.join("secret.txt");
    std::fs::write(&secret, b"private").unwrap();
    let pdf = papers.join("ガイド.pdf");
    std::os::unix::fs::symlink(&secret, &pdf).unwrap();
    let nfd: PathBuf = pdf.to_string_lossy().nfd().collect::<String>().into();
    assert_ne!(nfd.as_os_str(), pdf.as_os_str());
    assert!(carrel_root::checked_open_path(Some(&root), &pdf).is_err());
    assert!(carrel_root::checked_open_path(Some(&root), &nfd).is_err(), "NFD の綴りで検査を外した");
    std::fs::remove_file(&pdf).unwrap();
    std::fs::write(&pdf, b"%PDF").unwrap();
    assert!(carrel_root::checked_open_path(Some(&root), &nfd).unwrap().is_file());
    // Library そのものが別のフォルダへの symlink（置く口は辿って受け入れる）= 実体の中の PDF は開ける・実体の外へ出る物は断る
    let real_lib = base.join("lib-real");
    std::fs::create_dir_all(real_lib.join("All Papers")).unwrap();
    std::fs::write(real_lib.join("All Papers/ガイド.pdf"), b"%PDF real").unwrap();
    std::fs::remove_dir_all(root.join("Library")).unwrap();
    std::os::unix::fs::symlink(&real_lib, root.join("Library")).unwrap();
    let got = carrel_root::checked_open_path(Some(&root), &pdf).unwrap();
    assert_eq!(std::fs::read(&got).unwrap(), b"%PDF real");
    assert!(carrel_root::checked_open_path(Some(&root), &nfd).unwrap().is_file(), "symlink の Library で NFD の綴りを開けない");
    // 実体の中の名前で指しても開ける
    let canon_pdf = std::fs::canonicalize(real_lib.join("All Papers/ガイド.pdf")).unwrap();
    assert!(carrel_root::checked_open_path(Some(&root), &canon_pdf).unwrap().is_file());
    // 実体の中の PDF が外のファイルへの symlink・.. で外へ出る = 断る
    let leak = real_lib.join("All Papers/漏れ.pdf");
    std::os::unix::fs::symlink(&secret, &leak).unwrap();
    let e = carrel_root::checked_open_path(Some(&root), &root.join("Library/All Papers/漏れ.pdf")).unwrap_err();
    assert!(e.to_string().contains("外を指す"), "{e}");
    let e = carrel_root::checked_open_path(Some(&root), &root.join("Library/../../secret.txt")).unwrap_err();
    assert!(e.to_string().contains("外を指す"), "{e}");
}

/// 畳むが世代を置いた直後で落ちた後に畳むを押し直しても、自分を止めない（止まった印を立てず、次の回が畳み終える）。
/// 当たっていない止まった印が残っていても、置き場の世代が自分の物なら回と畳むが消す
#[test]
fn compact_pressed_again_mid_compaction_does_not_lock_self() {
    let (base, root) = shared("compact-again");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k = a.new_item("x");
    settle_all(&[&a, &b]);
    let opts = dbsync::CompactOptions { empty_trash: true };
    let hooks = dbsync::CompactHooks { stop_after_format: true, ..Default::default() };
    let e = dbsync::compact_with(&a.db, &opts, &hooks).unwrap_err();
    assert!(e.to_string().contains("試験"), "{e}");
    let pending: String = a.db.conn.query_row("SELECT epoch_pending FROM sync_state", [], |r| r.get(0)).unwrap();
    // 押し直す = 畳む途中の文で断る（別の Mac に畳まれたとは言わない・印も門も立てない）
    let e = dbsync::compact(&a.db, &opts).unwrap_err().to_string();
    assert!(e.contains("前に始めた畳むの途中"), "{e}");
    assert!(!e.contains(dbsync::EPOCH_MOVED), "{e}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    // pack も止まった印を立てない
    let p = dbsync::pack(&a.db).unwrap();
    assert_ne!(p.reason.as_deref(), Some(dbsync::EPOCH_MOVED), "{p:?}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    // 次の回が畳み終える
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(a.db.conn.query_row("SELECT epoch FROM sync_state", [], |r| r.get::<_, String>(0)).unwrap(), pending);
    assert_eq!(dbsync::compact::walk(&a.sd()).len(), 3, "{:?}", dbsync::compact::walk(&a.sd()));
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
    dbsync::set_readonly(&a.db, false).unwrap();
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    edit::set_starred(&a.db, &k, true).unwrap();
    // 当たっていない印（置き場の世代は自分の物）: 回が消して口を開く
    let mark = format!("UPDATE sync_state SET epoch_moved = 1, stopped = '{}'; UPDATE sync_gate SET readonly = 1;", dbsync::EPOCH_MOVED);
    exec(&a, &mark);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), Some(dbsync::EditBlock::Epoch));
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE stopped IS NOT NULL"), 0);
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
    // 畳むも、印を消して畳める（「読むだけで繋いでいます」で断らない）
    exec(&a, &mark);
    dbsync::compact(&a.db, &opts).unwrap();
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    // 別の Mac は本当に止まり、繋ぎ直すと揃う
    assert_eq!(run_state(&b).reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    dbsync::rejoin(&b.db).unwrap();
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
}

/// 世代の置き換えが失敗を返し、読み直しも読めない: 覚えた世代を残す。置けていた → 次の回が畳み終える・
/// 置けていなかった → 次の回が覚えた世代を忘れる（自分も他の Mac も止まらない・次の畳むはできる）
#[test]
fn compact_format_unreadable_keeps_pending_until_next_run() {
    let opts = dbsync::CompactOptions { empty_trash: true };
    // 置けていた
    let (base, root) = shared("compact-funread");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("x");
    settle_all(&[&a, &b]);
    let hooks = dbsync::CompactHooks {
        after_format: Some(Box::new(|sd: &Path| std::fs::rename(sd.join("format.json"), sd.join("format.hold")).unwrap())),
        format_err: true,
        ..Default::default()
    };
    let e = dbsync::compact_with(&a.db, &opts, &hooks).unwrap_err().to_string();
    assert!(e.contains("確かめられません"), "{e}");
    let pending: Option<String> = a.db.conn.query_row("SELECT epoch_pending FROM sync_state", [], |r| r.get(0)).unwrap();
    assert!(pending.is_some(), "読めないのに覚えた世代を捨てた");
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    std::fs::rename(a.sd().join("format.hold"), a.sd().join("format.json")).unwrap();
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(a.db.conn.query_row("SELECT epoch FROM sync_state", [], |r| r.get::<_, Option<String>>(0)).unwrap(), pending);
    assert_eq!(dbsync::compact::walk(&a.sd()).len(), 3, "{:?}", dbsync::compact::walk(&a.sd()));
    assert_eq!(run_state(&b).reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    dbsync::rejoin(&b.db).unwrap();
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1);

    // 置けていなかった（置き場は前の世代のまま）
    let (base, root) = shared("compact-funread-not");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("x");
    settle_all(&[&a, &b]);
    let old = std::fs::read(a.sd().join("format.json")).unwrap();
    let hooks = dbsync::CompactHooks {
        after_format: Some(Box::new(move |sd: &Path| {
            std::fs::write(sd.join("format.hold"), &old).unwrap();
            std::fs::remove_file(sd.join("format.json")).unwrap();
        })),
        format_err: true,
        ..Default::default()
    };
    let files_before = dbsync::compact::walk(&a.sd());
    dbsync::compact_with(&a.db, &opts, &hooks).unwrap_err();
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 1);
    std::fs::rename(a.sd().join("format.hold"), a.sd().join("format.json")).unwrap();
    assert_eq!(dbsync::compact::walk(&a.sd()), files_before, "何も畳んでいないのに置き場が変わった");
    assert!(!dbsync::status(&a.db).unwrap().epoch_moved);
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    b.new_item("止まらない");
    assert_eq!(run_state(&b).state, "ok");
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    // 次の畳むはできる
    dbsync::compact(&a.db, &opts).unwrap();
    assert_eq!(dbsync::compact::walk(&a.sd()).len(), 3);
}

/// 同時に畳んだ勝った側: 出した pack が負けた側の消すに巻き込まれて消えていたら、消して出し直す（新しく繋いだ Mac が読める）
#[test]
fn compact_winner_republishes_files_wiped_by_loser() {
    let (base, root) = shared("compact-republish");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let first = std::sync::atomic::AtomicBool::new(true);
    let hooks = dbsync::CompactHooks {
        after_publish: Some(Box::new(move |sd: &Path| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                std::fs::remove_dir_all(sd.join("pack")).unwrap();
            }
        })),
        ..Default::default()
    };
    let r = dbsync::compact_with(&a.db, &dbsync::CompactOptions { empty_trash: true }, &hooks).unwrap();
    assert!(r.leftovers.is_empty(), "{r:?}");
    let id = a.sync_id();
    assert_eq!(dbsync::compact::walk(&a.sd()), vec![format!("devices/{id}.json"), "format.json".into(), format!("pack/{id}/0000000001.jsonl.gz")]);
    assert_eq!(run_state(&a).state, "ok");
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM items"), 1);
}

/// 繋ぎ直しの下見は、同期が切だった間の編集（控えに載っていない変更）も数える
#[test]
fn rejoin_preview_counts_edits_made_while_sync_was_off() {
    let (base, root) = shared("rejoin-off");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k = a.new_item("共有の文献");
    settle_all(&[&a, &b]);
    dbsync::disable(&b.db).unwrap();
    b.new_item("切の間の文献");
    b.set_csl(&k, |c| {
        c.insert("title".into(), json!("切の間に直した題"));
    });
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_outbox"), 0, "切の間の編集が控えの出し残しに載った");
    dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    assert_eq!(dbsync::rejoin_preview(&b.db).unwrap().unsent, 2);
}

/// 世代を置いた直後に format.json が一時的に読めない: 別の Mac に畳まれたとは見なさない（止まった印を立てない・
/// 覚えた世代を忘れない・何も消さない）→ 読めるようになった次の回が畳み終える（蔵書は減らない・後から繋いだ Mac が全件を読む）
#[test]
fn compact_format_unreadable_right_after_placing_is_not_epoch_moved() {
    let (base, root) = shared("compact-unread-placed");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("a の文献");
    b.new_item("b の文献");
    settle_all(&[&a, &b]);
    let files_before = dbsync::compact::walk(&a.sd());
    let hooks = dbsync::CompactHooks { after_format: Some(Box::new(|sd: &Path| chmod(&sd.join("format.json"), 0o000))), ..Default::default() };
    let e = dbsync::compact_with(&a.db, &dbsync::CompactOptions { empty_trash: true }, &hooks).unwrap_err().to_string();
    assert!(e.contains("読めない"), "{e}");
    assert!(!e.contains(dbsync::EPOCH_MOVED), "{e}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 1, "読めないのに覚えた世代を忘れた");
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    // 読めない間の回は「届かない」（止まった印を立てない）
    let r = run_state(&a);
    assert_eq!(r.state, "unreachable", "{r:?}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    chmod(&a.sd().join("format.json"), 0o644);
    let mut after = dbsync::compact::walk(&a.sd());
    after.retain(|f| f != "format.json");
    let mut want = files_before;
    want.retain(|f| f != "format.json");
    assert_eq!(after, want, "読めないのに置き場を消した");
    // 読めるようになった回が畳み終える
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(dbsync::compact::walk(&a.sd()).len(), 3, "{:?}", dbsync::compact::walk(&a.sd()));
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 2);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    assert_eq!(run_state(&b).reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    dbsync::rejoin(&b.db).unwrap();
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 2);
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM items"), 2);
}

/// 畳むの後半が失敗した時点で format.json が読めない: 別の世代とは見なさず、次の回に任せる（読めるようになった回で出し終える）
#[test]
fn compact_finish_failure_with_unreadable_format_is_left_to_next_run() {
    let (base, root) = shared("compact-unread-finish");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("a の文献");
    b.new_item("b の文献");
    settle_all(&[&a, &b]);
    // pack 1 を置く直前に、書きかけの入った tmp を消し（置くのが失敗する）、format.json を読めなくする
    let sd = a.sd();
    let pack_dir = sd.join("pack");
    let _g = dbsync::testing::on_stage(&pack_dir, {
        let sd = sd.clone();
        move |_: &Path| {
            let _ = std::fs::remove_dir_all(sd.join("tmp"));
            chmod(&sd.join("format.json"), 0o000);
        }
    });
    let e = dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap_err().to_string();
    drop(_g);
    assert!(e.contains("読めない"), "{e}");
    assert!(!e.contains(dbsync::EPOCH_MOVED), "{e}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    chmod(&sd.join("format.json"), 0o644);
    assert_eq!(run_state(&a).state, "ok");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM items"), 2);
    let id = a.sync_id();
    assert!(dbsync::compact::walk(&sd).contains(&format!("pack/{id}/0000000001.jsonl.gz")), "{:?}", dbsync::compact::walk(&sd));
    assert_eq!(run_state(&b).reason.as_deref(), Some(dbsync::EPOCH_MOVED));
    dbsync::rejoin(&b.db).unwrap();
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM items"), 2);
}

/// 回が畳み終える途中（畳むが世代を置いた直後で落ちた後）に、出すのが失敗して format.json が読めない: 回は「届かない」で終わり、
/// 止まった印を立てない → 読めるようになった回が畳み終える
#[test]
fn run_finishing_compaction_with_unreadable_format_is_unreachable() {
    let (base, root) = shared("run-unread-finish");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let hooks = dbsync::CompactHooks { stop_after_format: true, ..Default::default() };
    dbsync::compact_with(&a.db, &dbsync::CompactOptions { empty_trash: true }, &hooks).unwrap_err();
    let sd = a.sd();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let g = dbsync::testing::on_stage(&sd.join("pack"), {
        let (sd, once) = (sd.clone(), once.clone());
        move |_: &Path| {
            if once.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let _ = std::fs::remove_dir_all(sd.join("tmp"));
                chmod(&sd.join("format.json"), 0o000);
            }
        }
    });
    let r = run_state(&a);
    drop(g);
    assert!(!once.load(std::sync::atomic::Ordering::SeqCst), "出す途中を踏んでいない");
    assert_eq!(r.state, "unreachable", "{r:?}");
    assert!(r.reason.as_deref().is_some_and(|w| w.contains("読めない")), "{r:?}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None);
    chmod(&sd.join("format.json"), 0o644);
    assert_eq!(run_state(&a).state, "ok");
    let id = a.sync_id();
    assert!(dbsync::compact::walk(&sd).contains(&format!("pack/{id}/0000000001.jsonl.gz")), "{:?}", dbsync::compact::walk(&sd));
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM items"), 1);
}

/// 畳んだ後の pack を出す途中で書きかけの入った tmp が消えた（別の Mac の消す）: 出し直す。消え続けたら 3 回で諦め、
/// 意味の分かる文で断る → 次の回が出す
#[test]
fn compact_republishes_when_pack_folder_vanishes_mid_publish() {
    let (base, root) = shared("compact-vanish");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let (sd, pack_dir) = (a.sd(), a.sd().join("pack"));
    let first = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let g = dbsync::testing::on_stage(&pack_dir, {
        let first = first.clone();
        move |_: &Path| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                std::fs::remove_dir_all(sd.join("tmp")).unwrap();
            }
        }
    });
    let r = dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap();
    drop(g);
    assert!(!first.load(std::sync::atomic::Ordering::SeqCst), "出す途中を踏んでいない");
    assert!(r.leftovers.is_empty(), "{r:?}");
    let id = a.sync_id();
    assert_eq!(dbsync::compact::walk(&a.sd()), vec![format!("devices/{id}.json"), "format.json".into(), format!("pack/{id}/0000000001.jsonl.gz")]);

    // 消え続ける → 3 回で諦める（生の I/O の文だけにしない・止まった印を立てない）→ 次の回が出す
    let (base, root) = shared("compact-vanish-always");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    a.new_item("x");
    a.run();
    let (sd, pack_dir) = (a.sd(), a.sd().join("pack"));
    let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let g = dbsync::testing::on_stage(&pack_dir, {
        let n = n.clone();
        move |_: &Path| {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = std::fs::remove_dir_all(sd.join("tmp"));
        }
    });
    let e = dbsync::compact(&a.db, &dbsync::CompactOptions { empty_trash: true }).unwrap_err().to_string();
    drop(g);
    assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 3, "{e}");
    assert!(e.contains("畳んだ後の pack と devices を OpenCarrel フォルダに出し切れませんでした"), "{e}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0);
    assert_eq!(run_state(&a).state, "ok");
    let id = a.sync_id();
    assert!(dbsync::compact::walk(&a.sd()).contains(&format!("pack/{id}/0000000001.jsonl.gz")), "{:?}", dbsync::compact::walk(&a.sd()));
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    c.run();
    assert_eq!(c.count("SELECT COUNT(*) FROM items"), 1);
}

/// 総当たりの畳むの障害の位置
#[derive(Clone, Copy, Debug, PartialEq)]
enum FaultAt {
    /// 世代を置いた直後（`after_format`）
    Format,
    /// 世代の置き換えが置けたのに失敗を返した（`format_err`）
    FormatErr,
    /// 畳んだ後の pack（または `devices/`）を tmp に書いた直後・置く前（`on_stage`）
    Stage,
    /// 畳んだ後の pack と `devices/` を出した直後（`after_publish`）
    Publish,
    /// 畳み終えた後（同時に畳んだ負けた側・出し直しの消すの形）
    Done,
    /// 畳み終えて別の Mac が繋ぎ直した後
    Rejoined,
}

/// 総当たりの起こす事
#[derive(Clone, Copy, Debug, PartialEq)]
enum FaultDo {
    /// その場で失敗して終わる
    Stop,
    /// format.json が読めない
    Unreadable,
    /// 出した物・出す途中の物が 1 回だけ消える
    VanishOnce,
    /// 出した物・出す途中の物が消え続ける
    VanishAlways,
    /// 消える + format.json が読めない
    VanishUnreadable,
    /// `devices/` が消え続ける
    VanishDevices,
}

/// 出したと記録している自分の物（devices・最新の pack・それより後の log）のうち置き場に無い物
fn own_files_missing(m: &Mac) -> Option<String> {
    let (id, pack, published): (String, i64, i64) =
        m.db.conn.query_row("SELECT sync_id, pack_seq, published_seq FROM sync_state", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    let sd = m.sd();
    if !sd.join(format!("devices/{id}.json")).is_file() {
        return Some("devices".into());
    }
    if pack > 0 && !sd.join(format!("pack/{id}/{}.jsonl.gz", n_name(pack))).is_file() {
        return Some(format!("pack {pack}"));
    }
    ((pack + 1)..=published).find(|n| !sd.join(format!("log/{id}/{}.jsonl", n_name(*n))).is_file()).map(|n| format!("log {n}"))
}

fn items_of(m: &Mac) -> Vec<String> {
    let mut st = m.db.conn.prepare("SELECT json_extract(csl, '$.title') FROM items WHERE deleted_at IS NULL ORDER BY 1").unwrap();
    st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
}

/// 1 組: 障害を起こして畳む → 障害を取り除く → 回を数回 → 不変条件（戻り値 = 畳むの結果の文）
fn compaction_fault_case(at: FaultAt, ev: FaultDo) -> String {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    let (base, root) = shared(&format!("matrix-{at:?}-{ev:?}"));
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k = a.new_item("SECRET_OLD_TITLE_M 古い題");
    b.new_item("B の文献");
    let t = a.new_item("SECRET_TRASHED_M ゴミ箱の文献");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("A の文献"));
    });
    edit::trash(&a.db, &t).unwrap();
    settle_all(&[&a, &b]);
    let mut before = items_of(&a);
    assert_eq!(before.len(), 2);
    let sd = a.sd();
    let fmt = sd.join("format.json");
    let opts = dbsync::CompactOptions { empty_trash: true };
    // fired = 障害を実際に起こした回数（組ごとに効いたことを確かめる）
    let fired = Arc::new(AtomicUsize::new(0));
    let once = Arc::new(AtomicBool::new(true));
    let first = {
        let (once, fired) = (once.clone(), fired.clone());
        move || {
            let f = once.swap(false, Ordering::SeqCst);
            if f {
                fired.fetch_add(1, Ordering::SeqCst);
            }
            f
        }
    };
    let every = {
        let fired = fired.clone();
        move || {
            fired.fetch_add(1, Ordering::SeqCst);
        }
    };
    let mut hooks = dbsync::CompactHooks::default();
    let mut guard = None;
    let vanish = |sd: &Path, what: &str| {
        let _ = std::fs::remove_dir_all(sd.join(what));
    };
    match (at, ev) {
        (FaultAt::Format, FaultDo::Stop) => hooks.stop_after_format = true,
        (FaultAt::Format, FaultDo::Unreadable) => {
            hooks.after_format = Some(Box::new(move |sd: &Path| {
                every();
                chmod(&sd.join("format.json"), 0o000)
            }))
        }
        (FaultAt::FormatErr, FaultDo::Stop) => {
            // format_err は世代を置けたときに必ず効く = 置けたことを数える
            hooks.format_err = true;
            hooks.after_format = Some(Box::new(move |_: &Path| every()));
        }
        (FaultAt::FormatErr, FaultDo::Unreadable) => {
            hooks.format_err = true;
            hooks.after_format = Some(Box::new(move |sd: &Path| {
                every();
                chmod(&sd.join("format.json"), 0o000)
            }));
        }
        (FaultAt::Stage, FaultDo::Stop | FaultDo::VanishOnce | FaultDo::VanishAlways | FaultDo::VanishUnreadable | FaultDo::VanishDevices) => {
            // 世代を置いた後（畳むの後半）からだけ効かせる（畳む前に揃える回の書きには効かせない）
            let armed = Arc::new(AtomicBool::new(false));
            let arm = armed.clone();
            hooks.after_format = Some(Box::new(move |_: &Path| arm.store(true, Ordering::SeqCst)));
            let s2 = sd.clone();
            let prefix = if ev == FaultDo::VanishDevices { sd.join("devices") } else { sd.join("pack") };
            guard = Some(dbsync::testing::on_stage(&prefix, move |_: &Path| match ev {
                _ if !armed.load(Ordering::SeqCst) => {}
                FaultDo::Stop => {
                    if first() {
                        chmod(&s2, 0o555);
                    }
                }
                FaultDo::VanishOnce => {
                    if first() {
                        vanish(&s2, "tmp");
                    }
                }
                FaultDo::VanishAlways | FaultDo::VanishDevices => {
                    every();
                    vanish(&s2, "tmp");
                }
                FaultDo::VanishUnreadable => {
                    vanish(&s2, "tmp");
                    if first() {
                        chmod(&s2.join("format.json"), 0o000);
                    }
                }
                FaultDo::Unreadable => unreachable!(),
            }));
        }
        (FaultAt::Publish, FaultDo::Stop) => hooks.stop_after_publish = true,
        (FaultAt::Publish, FaultDo::VanishOnce) => hooks.after_publish = Some(Box::new(move |sd: &Path| if first() { vanish(sd, "pack") })),
        (FaultAt::Publish, FaultDo::VanishAlways) => {
            hooks.after_publish = Some(Box::new(move |sd: &Path| {
                every();
                vanish(sd, "pack")
            }))
        }
        (FaultAt::Publish, FaultDo::VanishUnreadable) => {
            hooks.after_publish = Some(Box::new(move |sd: &Path| {
                vanish(sd, "pack");
                if first() {
                    chmod(&sd.join("format.json"), 0o000);
                }
            }))
        }
        (FaultAt::Publish, FaultDo::VanishDevices) => {
            hooks.after_publish = Some(Box::new(move |sd: &Path| {
                every();
                vanish(sd, "devices")
            }))
        }
        (FaultAt::Done | FaultAt::Rejoined, FaultDo::VanishOnce | FaultDo::VanishDevices) => {}
        _ => return "対象外".into(),
    }
    let r = dbsync::compact_with(&a.db, &opts, &hooks);
    drop(guard);
    let outcome = match &r {
        Ok(_) => "畳めた".to_string(),
        Err(e) => e.to_string(),
    };
    assert!(!outcome.contains(dbsync::EPOCH_MOVED), "{at:?}/{ev:?}: 自分が畳んだのに別の Mac に畳まれたと言った: {outcome}");
    // 障害が実際に効いた（何も起こさない組を表に残さない）
    let n = fired.load(Ordering::SeqCst);
    let effect = match (at, ev) {
        (FaultAt::Format, FaultDo::Stop) => outcome.contains("世代を置いた直後で止めた"),
        (FaultAt::Publish, FaultDo::Stop) => outcome.contains("出した直後で止めた"),
        (FaultAt::Format, FaultDo::Unreadable) | (FaultAt::Stage | FaultAt::Publish, FaultDo::VanishUnreadable) => n == 1 && outcome.contains("読めないため"),
        (FaultAt::FormatErr, FaultDo::Stop) => n == 1 && outcome == "畳めた",
        (FaultAt::FormatErr, FaultDo::Unreadable) => n == 1 && outcome.contains("確かめられません"),
        (FaultAt::Stage, FaultDo::Stop) => {
            n == 1 && outcome.starts_with(dbsync::WRITE_REFUSED_HEAD) && r.as_ref().err().and_then(dbsync::write_refused_reason).is_some_and(|w| w.contains("os error 13"))
        }
        (FaultAt::Stage | FaultAt::Publish, FaultDo::VanishOnce) => n == 1 && outcome == "畳めた",
        (FaultAt::Stage | FaultAt::Publish, FaultDo::VanishAlways | FaultDo::VanishDevices) => n == 3 && outcome.contains("出し切れませんでした"),
        _ => true, // 畳み終えた後・繋ぎ直した後は、下で最初の回が出し直したことを確かめる
    };
    assert!(effect, "{at:?}/{ev:?}: 障害が効いていない（{n} 回・{outcome}）");
    // 障害を取り除く
    chmod(&sd, 0o755);
    if fmt.exists() {
        chmod(&fmt, 0o644);
    }
    let wipe_all = |sd: &Path| {
        for e in std::fs::read_dir(sd).unwrap().flatten() {
            if e.file_name() != "format.json" {
                let p = e.path();
                if p.is_dir() {
                    std::fs::remove_dir_all(&p).unwrap();
                } else {
                    std::fs::remove_file(&p).unwrap();
                }
            }
        }
    };
    if at == FaultAt::Done {
        // 畳み終えた後に置き場の format.json 以外が消える（同時に畳んだ負けた側の消す）・devices だけが消える
        assert!(r.is_ok(), "{at:?}/{ev:?}: {outcome}");
        if ev == FaultDo::VanishOnce {
            wipe_all(&sd);
        } else {
            std::fs::remove_dir_all(sd.join("devices")).unwrap();
        }
    }
    for i in 0..3 {
        let s = run_state(&a);
        assert!(s.state == "ok", "{at:?}/{ev:?}: A の回 {s:?}（畳む: {outcome}）");
        if at == FaultAt::Done && i == 0 {
            assert!(s.republished.is_some(), "{at:?}/{ev:?}: 消した物を出し直していない {s:?}");
        }
    }
    if at == FaultAt::Rejoined {
        // B が繋ぎ直して出した直後に、置き場の format.json 以外が消える（出し直しの消すの形）
        assert_eq!(run_state(&b).reason.as_deref(), Some(dbsync::EPOCH_MOVED));
        dbsync::rejoin(&b.db).unwrap();
        settle_all(&[&a, &b]);
        let mut bt = items_of(&b);
        bt.sort();
        before.sort();
        assert_eq!(bt, before, "{at:?}/{ev:?}");
        // B が新しい世代で出した物（pack）を持つ形にする
        b.new_item("B が繋ぎ直した後の文献");
        before.push("B が繋ぎ直した後の文献".into());
        before.sort();
        assert_eq!(run_state(&b).state, "ok");
        assert!(b.count("SELECT published_seq FROM sync_state") > 0, "{at:?}/{ev:?}: B が出していない形");
        if ev == FaultDo::VanishOnce {
            wipe_all(&sd);
        } else {
            std::fs::remove_dir_all(sd.join("devices")).unwrap();
        }
        for i in 0..2 {
            let (ra, rb) = (run_state(&a), run_state(&b));
            assert_eq!((ra.state.as_str(), rb.state.as_str()), ("ok", "ok"));
            if i == 0 {
                assert!(ra.republished.is_some() && rb.republished.is_some(), "{at:?}/{ev:?}: 消した物を出し直していない {ra:?} {rb:?}");
            }
        }
        // 繋ぎ直した B も、消された自分の物を出し直している
        if let Some(m) = own_files_missing(&b) {
            panic!("{at:?}/{ev:?}: B の {m} が無い");
        }
    }
    // 6. A の回の後、A が出したと記録している物（devices と最新の pack）が置き場に在る
    if let Some(m) = own_files_missing(&a) {
        panic!("{at:?}/{ev:?}: A の {m} が無い");
    }
    // 4. A が閉じ込められていない・畳み終えている
    assert_eq!(dbsync::edit_block(&a.db).unwrap(), None, "{at:?}/{ev:?}");
    assert_eq!(a.count("SELECT epoch_moved FROM sync_state"), 0, "{at:?}/{ev:?}");
    assert_eq!(a.count("SELECT COUNT(*) FROM sync_state WHERE epoch_pending IS NOT NULL"), 0, "{at:?}/{ev:?}");
    let a_epoch: Option<String> = a.db.conn.query_row("SELECT epoch FROM sync_state", [], |r| r.get(0)).unwrap();
    assert!(a_epoch.is_some(), "{at:?}/{ev:?}: 畳み終えていない（{outcome}）");
    // 1. A の文献は畳む前と同じ
    let mut now_a = items_of(&a);
    now_a.sort();
    before.sort();
    assert_eq!(now_a, before, "{at:?}/{ev:?}: A の文献が変わった");
    // 3. B: 止まっていれば繋ぎ直して全件
    for _ in 0..2 {
        if run_state(&b).reason.as_deref() == Some(dbsync::EPOCH_MOVED) {
            dbsync::rejoin(&b.db).unwrap();
        }
    }
    settle_all(&[&a, &b]);
    assert_same(&[&a, &b]);
    let mut bt = items_of(&b);
    bt.sort();
    assert_eq!(bt, before, "{at:?}/{ev:?}: B の文献");
    // 2. 後から繋いだ C が全件を読む
    let c = Mac::with_root(&base, "C", &root);
    c.enable();
    settle_all(&[&a, &b, &c]);
    assert_same(&[&a, &b, &c]);
    let mut ct = items_of(&c);
    ct.sort();
    assert_eq!(ct, before, "{at:?}/{ev:?}: C の文献");
    // 5. 置き場に消したはずの字が残っていない
    let text = sync_text(&sd);
    for s in ["SECRET_OLD_TITLE_M", "SECRET_TRASHED_M"] {
        assert!(!text.contains(s), "{at:?}/{ev:?}: 置き場に {s} が残った");
    }
    outcome
}

/// 畳むの障害の総当たり（位置 × 起こす事）: 組ごとに障害が実際に効いたことを確かめ、障害を取り除いて回を数回回した後、
/// A の文献は畳む前と同じ・後から繋いだ C が全件を読む・B は繋ぎ直して全件・A は閉じ込められていない・置き場に消したはずの
/// 字が無い・出したと記録している物が置き場に在る。置く前・出した直後の「読めない」だけの組は対象外（消す前の世代の確かめの
/// 後は format.json を読まない = 何も起こさない。読めないことが効くのは失敗と重なった組 = 消える + 読めない）
#[test]
fn compaction_fault_matrix_keeps_invariants() {
    let ats = [FaultAt::Format, FaultAt::FormatErr, FaultAt::Stage, FaultAt::Publish, FaultAt::Done, FaultAt::Rejoined];
    let evs = [FaultDo::Stop, FaultDo::Unreadable, FaultDo::VanishOnce, FaultDo::VanishAlways, FaultDo::VanishUnreadable, FaultDo::VanishDevices];
    let mut failures = Vec::new();
    let mut table = Vec::new();
    for at in ats {
        for ev in evs {
            let r = std::panic::catch_unwind(|| compaction_fault_case(at, ev));
            match r {
                Ok(o) => table.push(format!("{at:?}/{ev:?}: ok（{o}）")),
                Err(p) => {
                    let m = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    failures.push(format!("{at:?}/{ev:?}: {m}"));
                }
            }
        }
    }
    eprintln!("{}", table.join("\n"));
    assert!(failures.is_empty(), "落ちた組:\n{}", failures.join("\n"));
}

/// 出したと記録している自分の log（pack より後）が置き場から消えた: 次の回が新しい番号の pack で出し直し、読む側は消えた番号を
/// その pack で越える（待ち続けない）。消えた番号は書き直さない
#[test]
fn vanished_own_log_is_covered_by_a_new_pack() {
    let (base, root) = shared("log-vanish");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let b = Mac::with_root(&base, "B", &root);
    b.enable();
    let k = a.new_item("最初の題");
    settle_all(&[&a, &b]);
    a.set_csl(&k, |c| {
        c.insert("title".into(), json!("消えた log の題"));
    });
    let r = run_state(&a);
    let n = *r.published.last().expect("log を出していない");
    let id = a.sync_id();
    let log = a.sd().join(format!("log/{id}/{}.jsonl", n_name(n)));
    assert!(log.is_file(), "{log:?}");
    std::fs::remove_file(&log).unwrap();
    // B は消えた番号の前で待つ（覆う pack がまだ無い）
    run_state(&b);
    assert_eq!(b.csl(&k)["title"], "最初の題");
    let r = run_state(&a);
    assert!(r.republished.as_deref().is_some_and(|w| w.contains(&format!("log {n}"))), "{r:?}");
    assert!(r.packs.iter().any(|p| *p > n), "{r:?}");
    assert!(!log.exists(), "消えた番号を書き直した");
    assert_eq!(run_state(&a).republished, None, "出し直した後も無いと言い続けた");
    settle_all(&[&a, &b]);
    assert_eq!(b.csl(&k)["title"], "消えた log の題");
    assert_same(&[&a, &b]);
}

fn n_name(n: i64) -> String {
    format!("{n:010}")
}

/// 同じ置き場の Mac どうしで回し続けても、自分の devices は空でなく読め、壊していない物を出し直さない
#[test]
fn shared_place_keeps_devices_readable_without_republishing() {
    let (base, root) = shared("devices-intact");
    let mut a = Mac::with_root(&base, "A", &root);
    a.enable();
    let mut b = Mac::with_root(&base, "B", &root);
    b.enable();
    a.new_item("a の文献");
    b.new_item("b の文献");
    let devices_ok = |m: &Mac| {
        let p = m.sd().join(format!("devices/{}.json", m.sync_id()));
        let bytes = std::fs::read(&p).unwrap();
        assert!(!bytes.is_empty(), "{p:?} が空");
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["id"], json!(m.sync_id()));
    };
    for round in 0..3 {
        if round == 1 {
            a.new_item("途中の文献");
        }
        settle_all(&[&a, &b]);
        devices_ok(&a);
        devices_ok(&b);
        for m in [&a, &b] {
            let r = run_state(m);
            assert_eq!(r.state, "ok", "{r:?}");
            assert_eq!(r.republished, None, "壊していないのに出し直した: {r:?}");
        }
    }
    assert_same(&[&a, &b]);
}
