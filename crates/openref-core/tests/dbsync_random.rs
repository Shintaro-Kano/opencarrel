//! 蔵書の同期: 届く順と分け方を乱数で変えても、全部の Mac の控えと蔵書の表が同じになる。
//! seed を出力する。`OPENREF_TEST_SEED=<seed>` でその seed だけを回し直せる

mod dbsync_common;
use dbsync_common::*;
use openref_core::{annotate, collections, dbsync, edit, tags};
use serde_json::json;

const MACS: usize = 3;

thread_local! {
    /// 回の後に、表が控えと食い違う物（印のある物）が残っていた回の数
    static MARKED_RUNS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// 出した行の記録（巻き戻しの検査）: 見たファイル・項目ごとの (時計, 値, Mac)・Mac ごとの控えの時計
#[derive(Default)]
struct Ledger {
    seen: std::collections::BTreeSet<std::path::PathBuf>,
    vals: std::collections::HashMap<(String, String, String), Vec<(String, serde_json::Value, String)>>,
    clocks: std::collections::HashMap<String, std::collections::HashMap<(String, String, String), String>>,
}

thread_local! {
    static LEDGER: std::cell::RefCell<Ledger> = std::cell::RefCell::new(Ledger::default());
}

/// 乱数で作る書誌の値（字と数の組 = 別の編集で同じ値になる事がまず無い）
fn distinctive(f: &str, v: &serde_json::Value) -> bool {
    f.starts_with("csl.") && v.as_str().is_some_and(|s| s.len() >= 4 && s.chars().any(|c| c.is_ascii_digit()))
}

/// Mac の新しい log を読み、相手の値を上書きした行が、その値より古い時計の値に戻していないかを見る（戻した行を返す）
fn scan_logs(m: &Mac) -> Vec<String> {
    let Ok(id) = m.db.conn.query_row("SELECT sync_id FROM sync_state WHERE id = 1", [], |r| r.get::<_, Option<String>>(0)) else { return Vec::new() };
    let Some(id) = id else { return Vec::new() };
    let dir = m.sd().join("log").join(&id);
    let mut names: Vec<_> = std::fs::read_dir(&dir).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    names.sort();
    let mut bad = Vec::new();
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        for p in names {
            if !l.seen.insert(p.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            for line in text.lines() {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
                let (Some(t), Some(k), Some(f), Some(c), Some(d)) = (v["t"].as_str(), v["k"].as_str(), v["f"].as_str(), v["c"].as_str(), v["d"].as_str()) else { continue };
                let key = (t.to_string(), k.to_string(), f.to_string());
                let val = v["v"].clone();
                if let (Some(pc), true) = (v["p"].as_str(), distinctive(f, &val)) {
                    let hist = l.vals.get(&key).cloned().unwrap_or_default();
                    let over = hist.iter().find(|(hc, _, _)| hc == pc);
                    if let Some((_, _, hd)) = over {
                        if hd != d {
                            if let Some((oc, _, od)) = hist.iter().find(|(hc, hv, _)| hc.as_str() < pc && *hv == val) {
                                bad.push(format!("{}: {t}:{k} {f} = {val} を時計 {c} で出した（上書きした相手の値の時計 {pc}・同じ値は {od} の {oc} = より古い）", m.name));
                            }
                        }
                    }
                }
                l.vals.entry(key).or_default().push((c.to_string(), val, d.to_string()));
            }
        }
    });
    bad
}

/// 控えの項目の時計は、回を重ねても戻らない（物ごと消えた墓標の項目を除く）
fn check_clocks(m: &Mac) -> Vec<String> {
    let now: std::collections::HashMap<(String, String, String), String> = m
        .db
        .conn
        .prepare("SELECT kind, key, field, clock FROM sync_field")
        .unwrap()
        .query_map([], |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .collect();
    let mut bad = Vec::new();
    LEDGER.with(|l| {
        let mut l = l.borrow_mut();
        if let Some(before) = l.clocks.get(&m.name) {
            for (k, c) in &now {
                if let Some(b) = before.get(k) {
                    if c < b {
                        bad.push(format!("{}: {:?} の時計が {b} から {c} に戻った", m.name, k));
                    }
                }
            }
        }
        l.clocks.insert(m.name.clone(), now);
    });
    bad
}

/// 回の後の検査（不変条件・勝った値がより古い時計の値で上書きされていない）と、印のある物が残った回を数える
fn after_run(m: &Mac) {
    assert_marked(m);
    let mut bad = check_clocks(m);
    bad.extend(scan_logs(m));
    assert!(bad.is_empty(), "勝った値が古い値で上書きされた\n{}", bad.join("\n"));
    if m.count("SELECT COUNT(*) FROM sync_obj WHERE stuck = 1") > 0 {
        MARKED_RUNS.with(|c| c.set(c.get() + 1));
    }
}

fn keys(m: &Mac, sql: &str) -> Vec<String> {
    m.db.conn.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
}

fn pick<'a>(rng: &mut fastrand::Rng, v: &'a [String]) -> Option<&'a String> {
    (!v.is_empty()).then(|| &v[rng.usize(..v.len())])
}

fn op(rng: &mut fastrand::Rng, macs: &mut [Mac], i: usize, libs: &[std::path::PathBuf]) {
    let m = &mut macs[i];
    let items = keys(m, "SELECT key FROM items");
    let live = keys(m, "SELECT key FROM items WHERE deleted_at IS NULL");
    let trashed = keys(m, "SELECT key FROM items WHERE deleted_at IS NOT NULL");
    let cols = keys(m, "SELECT key FROM collections");
    // 表と控えを食い違わせる操作（書けない値・見えない Library/・外を指すパス・食い違う物の手元の編集）を厚めに
    let n = rng.usize(..42);
    let n = if n >= 30 { [23, 24, 24, 27, 27, 28, 28, 29, 29, 29, 13, 19][n - 30] } else { n };
    match n {
        0 | 1 => {
            m.new_item(&format!("t{}", rng.u32(..)));
        }
        2 | 3 => {
            if let Some(k) = pick(rng, &items) {
                let f = ["title", "DOI", "volume", "page"][rng.usize(..4)];
                let v = format!("{f}-{}", rng.u16(..));
                m.set_csl(k, |c| {
                    c.insert(f.into(), json!(v));
                });
            }
        }
        4 => {
            if let Some(k) = pick(rng, &live) {
                edit::trash(&m.db, k).unwrap();
            }
        }
        5 => {
            if let Some(k) = pick(rng, &trashed) {
                if rng.bool() {
                    edit::restore(&m.db, k).unwrap();
                } else {
                    edit::purge(&m.db, k).unwrap();
                }
            }
        }
        6 => {
            let parent = if rng.bool() { cols.get(rng.usize(..cols.len().max(1))).and_then(|k| coll_id(m, k)) } else { None };
            let _ = collections::create_collection(&m.db, &format!("c{}", rng.u32(..)), parent);
        }
        7 => {
            // フォルダの付け替え（手元で閉路にならない物だけ = 書く口と同じ）
            if let (Some(x), Some(y)) = (pick(rng, &cols), pick(rng, &cols)) {
                let (xi, yi) = (coll_id(m, x).unwrap(), coll_id(m, y).unwrap());
                let anc: Vec<i64> = m
                    .db
                    .conn
                    .prepare("WITH RECURSIVE up(id) AS (SELECT ?1 UNION SELECT c.parent_id FROM collections c JOIN up ON c.id = up.id WHERE c.parent_id IS NOT NULL) SELECT id FROM up")
                    .unwrap()
                    .query_map([yi], |r| r.get(0))
                    .unwrap()
                    .map(|x| x.unwrap())
                    .collect();
                if !anc.contains(&xi) {
                    m.db.conn.execute("UPDATE collections SET parent_id = ?1 WHERE id = ?2", [yi, xi]).unwrap();
                } else {
                    m.db.conn.execute("UPDATE collections SET parent_id = NULL WHERE id = ?1", [xi]).unwrap();
                }
            }
        }
        8 => {
            if let (Some(k), Some(c)) = (pick(rng, &items), pick(rng, &cols)) {
                let cid = coll_id(m, c).unwrap();
                if rng.bool() {
                    edit::add_to_collection(&m.db, k, cid).unwrap();
                } else {
                    let _ = edit::remove_from_collection(&m.db, k, cid);
                }
            }
        }
        9 => {
            if let Some(k) = pick(rng, &items) {
                let t = ["Red", "green", "Blue", "café"][rng.usize(..4)];
                if rng.bool() {
                    edit::add_tag(&m.db, k, t).unwrap();
                } else {
                    let _ = edit::remove_tag(&m.db, k, t);
                }
            }
        }
        10 => {
            let ids: Vec<i64> = m.db.conn.prepare("SELECT id FROM tags").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
            if ids.len() >= 2 && rng.bool() {
                let _ = tags::merge_tags(&m.db, &[ids[0]], ids[1]);
            } else if let Some(&id) = ids.first() {
                let _ = tags::update_tag(&m.db, id, Some(&format!("tag{}", rng.u8(..4))), None);
            }
        }
        11 => {
            if let Some(k) = pick(rng, &items) {
                let ak = format!("A{:07}", rng.u32(..9_999_999));
                for l in libs {
                    std::fs::create_dir_all(l.join("All Papers")).unwrap();
                    std::fs::write(l.join(format!("All Papers/{ak}.pdf")), b"%PDF").unwrap();
                }
                let p = m.lib().join(format!("All Papers/{ak}.pdf"));
                insert_attachment(m, k, &ak, &p);
            }
        }
        12 => {
            let atts = keys(m, "SELECT i.key FROM attachments a JOIN items i ON i.id = a.item_id");
            if let Some(k) = pick(rng, &atts) {
                let na = annotate::NewAnnotation { kind: "highlight".into(), color: Some("#ffff00".into()), comment: Some(format!("c{}", rng.u8(..))), page: Some(1), quote: None, prefix: None, suffix: None, author: "user".into() };
                let _ = annotate::add_annotation(&m.db, k, &na);
            }
        }
        13 => {
            let anns = keys(m, "SELECT key FROM annotations");
            if let Some(k) = pick(rng, &anns) {
                if rng.bool() {
                    annotate::delete_annotation(&m.db, k).unwrap();
                } else {
                    m.db.conn.execute("UPDATE annotations SET comment = ?1 WHERE key = ?2", [format!("e{}", rng.u8(..)), k.clone()]).unwrap();
                }
            }
        }
        14 => {
            if let Some(k) = pick(rng, &items) {
                annotate::add_note(&m.db, k, "me", &format!("n{}", rng.u8(..))).unwrap();
            }
        }
        16 => {
            if let Some(c) = pick(rng, &cols) {
                let id = coll_id(m, c).unwrap();
                if rng.bool() {
                    collections::delete_collection(&m.db, id).unwrap();
                } else {
                    let _ = collections::rename_collection(&m.db, id, &format!("r{}", rng.u16(..)));
                }
            }
        }
        17 => {
            if let Some(k) = pick(rng, &items) {
                edit::set_starred(&m.db, k, rng.bool()).unwrap();
            }
        }
        18 => {
            let names = keys(m, "SELECT name FROM saved_searches");
            match (rng.usize(..3), pick(rng, &names)) {
                (0, Some(n)) => {
                    m.db.conn.execute("DELETE FROM saved_searches WHERE name = ?1", [n]).unwrap();
                }
                (1, Some(n)) => {
                    let _ = m.db.conn.execute("UPDATE saved_searches SET name = ?1, query_json = ?2 WHERE name = ?3", [format!("s{}", rng.u8(..4)), format!("{{\"q\":{}}}", rng.u8(..)), n.clone()]);
                }
                _ => {
                    let _ = m.db.conn.execute("INSERT INTO saved_searches (name, query_json) VALUES (?1, '{}')", [format!("s{}", rng.u8(..4))]);
                }
            }
        }
        19 => {
            let atts = keys(m, "SELECT key FROM attachments");
            if let Some(a) = pick(rng, &atts) {
                if rng.bool() {
                    m.db.conn.execute("DELETE FROM attachments WHERE key = ?1", [a]).unwrap();
                } else {
                    let f = format!("All Papers/moved-{}.pdf", rng.u32(..));
                    for l in libs {
                        std::fs::create_dir_all(l.join("All Papers")).unwrap();
                        std::fs::write(l.join(&f), b"%PDF").unwrap();
                    }
                    let p = m.lib().join(&f);
                    m.db.conn.execute("UPDATE attachments SET path = ?1 WHERE key = ?2", [p.to_string_lossy().into_owned(), a.clone()]).unwrap();
                }
            }
        }
        20 => {
            let ids: Vec<i64> = m.db.conn.prepare("SELECT id FROM tags").unwrap().query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
            if let Some(&id) = ids.get(rng.usize(..ids.len().max(1))) {
                tags::delete_tag(&m.db, id).unwrap();
            }
        }
        21 => {
            if dbsync::status(&m.db).unwrap().enabled {
                let _ = dbsync::pack(&m.db).unwrap();
            }
        }
        23 => {
            // 表に書けない値: この Mac では題を blk で始まる物に書き換えられない（取り込みが失敗して書けなかった印が立つ）
            let on: i64 = m.count("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = 'block_blk'");
            if on == 0 {
                exec(m, "CREATE TRIGGER block_blk BEFORE UPDATE ON items WHEN json_extract(NEW.csl, '$.title') LIKE 'blk%' AND json_extract(OLD.csl, '$.title') IS NOT json_extract(NEW.csl, '$.title') BEGIN SELECT RAISE(ABORT, 'blocked'); END;");
            } else {
                exec(m, "DROP TRIGGER block_blk");
            }
        }
        24 => {
            if let Some(k) = pick(rng, &items) {
                let mut c = m.csl(k);
                c["title"] = json!(format!("blk{}", rng.u16(..)));
                let _ = edit::update_csl(&mut m.db, k, &c); // 手元の表にも書けないときは失敗する（書く口が拒む）
            }
        }
        27 => {
            // 置き場の Library/ が回の途中で見えなくなる（表との間の処理だけが Library/ を見られない）
            if dbsync::status(&m.db).unwrap().enabled {
                let r = dbsync::run_with(&m.db, &dbsync::Options { library_hidden: true, ..Default::default() }).unwrap();
                assert_eq!(r.state, "ok", "{}: {:?}", m.name, r.reason);
                after_run(m);
            }
        }
        28 => {
            // 添付を ext/ へ動かす（M0 では ext/ が Library/ の外を指す = M0 は表に書かない）
            let atts = keys(m, "SELECT key FROM attachments");
            if let (Some(a), true) = (pick(rng, &atts), i != 0) {
                let p = m.lib().join(format!("All Papers/ext/e{}.pdf", rng.u32(..)));
                m.db.conn.execute("UPDATE attachments SET path = ?1 WHERE key = ?2", [p.to_string_lossy().into_owned(), a.clone()]).unwrap();
            }
        }
        29 => {
            // 表が控えと食い違う物（無ければ添付か注釈）を手元で編集する
            let mut stuck = keys(m, "SELECT kind || ':' || key FROM sync_obj WHERE stuck = 1 AND kind IN ('item', 'attachment', 'annotation') ORDER BY kind, key");
            if stuck.is_empty() || rng.bool() {
                stuck = keys(m, "SELECT 'attachment:' || key FROM attachments UNION ALL SELECT 'annotation:' || key FROM annotations ORDER BY 1");
            }
            if let Some(o) = pick(rng, &stuck) {
                let (kind, k) = o.split_once(':').unwrap();
                let v = format!("x{}", rng.u16(..));
                match kind {
                    "item" => {
                        if m.count(&format!("SELECT COUNT(*) FROM items WHERE key = '{k}'")) == 1 {
                            m.set_csl(k, |c| {
                                c.insert("volume".into(), json!(v));
                            });
                        }
                    }
                    "attachment" => {
                        m.db.conn.execute("UPDATE attachments SET page_count = ?1 WHERE key = ?2", rusqlite::params![rng.i64(1..500), k]).unwrap();
                    }
                    _ => {
                        m.db.conn.execute("UPDATE annotations SET comment = ?1 WHERE key = ?2", [v, k.to_string()]).unwrap();
                    }
                }
            }
        }
        22 => {
            // DB の外の印を消す = 次の回で ID を採り直す
            let _ = std::fs::remove_file(m.app.join("dbsync-id-openref.sqlite.json"));
        }
        _ => {
            let notes = keys(m, "SELECT key FROM notes");
            if let Some(k) = pick(rng, &notes) {
                if rng.bool() {
                    annotate::delete_note(&m.db, k).unwrap();
                } else {
                    annotate::update_note(&m.db, k, &format!("u{}", rng.u8(..))).unwrap();
                }
            }
        }
    }
}

fn one(seed: u64) {
    MARKED_RUNS.with(|c| c.set(0));
    LEDGER.with(|l| *l.borrow_mut() = Ledger::default());
    let mut rng = fastrand::Rng::with_seed(seed);
    let b0 = base(&format!("rand{seed}"));
    let mut macs: Vec<Mac> = (0..MACS).map(|i| Mac::new(&b0, &format!("M{i}"))).collect();
    let libs: Vec<_> = macs.iter().map(|m| m.lib()).collect();
    // ext/: M0 では Library/ の外を指す symlink・ほかの Mac では Library/ の中のフォルダ
    let outside = b0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    for (i, l) in libs.iter().enumerate() {
        std::fs::create_dir_all(l.join("All Papers")).unwrap();
        if i == 0 {
            std::os::unix::fs::symlink(&outside, l.join("All Papers/ext")).unwrap();
        } else {
            std::fs::create_dir_all(l.join("All Papers/ext")).unwrap();
        }
    }
    // 最後の Mac は同期より前からある値を持ち、途中で enable する
    for m in &macs[..MACS - 1] {
        m.enable();
    }
    // 添付と注釈を持つ品目を先に配っておく（Library/ が見えない回・外を指すパスの網を厚くする）
    for n in 0..4 {
        let k = macs[0].new_item(&format!("seeded{n}"));
        let ak = format!("S{n:07}");
        for l in &libs {
            std::fs::write(l.join(format!("All Papers/{ak}.pdf")), b"%PDF").unwrap();
        }
        let p = macs[0].lib().join(format!("All Papers/{ak}.pdf"));
        insert_attachment(&macs[0], &k, &ak, &p);
        let na = annotate::NewAnnotation { kind: "highlight".into(), color: None, comment: Some(format!("s{n}")), page: Some(1), quote: None, prefix: None, suffix: None, author: "user".into() };
        annotate::add_annotation(&macs[0].db, &k, &na).unwrap();
    }
    macs[0].run();
    carry(&macs[0], &macs[1]);
    macs[1].run();
    let late = MACS - 1;
    for _ in 0..rng.usize(3..8) {
        op(&mut rng, &mut macs, late, &libs);
    }
    let mut late_on = false;
    for _ in 0..rng.usize(60..120) {
        let i = rng.usize(..MACS);
        if !late_on && rng.usize(..30) == 0 {
            macs[late].enable();
            late_on = true;
        }
        match rng.usize(..10) {
            0..=5 => op(&mut rng, &mut macs, i, &libs),
            6 | 7 => {
                if i != late || late_on {
                    for o in &macs {
                        let _ = scan_logs(o);
                    }
                    macs[i].run();
                    after_run(&macs[i]);
                }
            }
            _ => {
                // 一部のファイルだけを運ぶ（分け方を乱す）
                let j = (i + 1 + rng.usize(..MACS - 1)) % MACS;
                let frac = rng.u8(..100);
                let mut r2 = fastrand::Rng::with_seed(rng.u64(..));
                carry_if(&macs[i], &macs[j], |_| r2.u8(..100) < frac);
            }
        }
    }
    if !late_on {
        macs[late].enable();
    }
    let stuck_seen: i64 = MARKED_RUNS.with(|c| c.replace(0));
    eprintln!("seed {seed}: 印のある物が残った回 {stuck_seen}");
    // 表に書けない原因を消す → 揃うまで回すと、書けなかった物も表に出る
    for m in &macs {
        exec(m, "DROP TRIGGER IF EXISTS block_blk");
    }
    std::fs::remove_file(libs[0].join("All Papers/ext")).unwrap();
    std::fs::create_dir_all(libs[0].join("All Papers/ext")).unwrap();
    let all: Vec<&Mac> = macs.iter().collect();
    settle_all(&all);
    let rewound: Vec<String> = all.iter().flat_map(|m| scan_logs(m)).collect();
    assert!(rewound.is_empty(), "seed {seed}: 揃える回で勝った値が古い値で上書きされた\n{}", rewound.join("\n"));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assert_same(&all)));
    if let Err(e) = res {
        eprintln!("seed = {seed}（OPENREF_TEST_SEED={seed} で回し直せる）・置き場 {}", b0.display());
        std::panic::resume_unwind(e);
    }
    for m in &all {
        assert_eq!(m.count("SELECT COUNT(*) FROM sync_obj WHERE stuck = 1"), 0, "seed {seed}: {} に書けないままの物（印のある物が残った回 {stuck_seen}）", m.name);
    }
    // 閉路は残らない
    for m in &all {
        let cyc: i64 = m.count(
            "WITH RECURSIVE w(start, cur, n) AS (SELECT id, parent_id, 1 FROM collections WHERE parent_id IS NOT NULL
               UNION ALL SELECT w.start, c.parent_id, n + 1 FROM w JOIN collections c ON c.id = w.cur WHERE c.parent_id IS NOT NULL AND n < 1000)
             SELECT COUNT(*) FROM w WHERE cur = start",
        );
        assert_eq!(cyc, 0, "seed {seed}: {} の表に閉路", m.name);
    }
    let _ = std::fs::remove_dir_all(&b0);
}

#[test]
fn random_orders_and_splits_converge() {
    if let Some(s) = std::env::var("OPENREF_TEST_SEED").ok().and_then(|s| s.parse().ok()) {
        one(s);
        return;
    }
    let start = fastrand::u64(..1_000_000);
    for s in start..start + 25 {
        eprintln!("seed {s}");
        one(s);
    }
}

/// 2 台で別々に付け替えてできたフォルダの閉路が、どの Mac でも同じ形に直る
#[test]
fn folder_cycle_heals_identically() {
    let b0 = base("cycle");
    let macs: Vec<Mac> = ["A", "B", "C"].iter().map(|n| Mac::new(&b0, n)).collect();
    for m in &macs {
        m.enable();
    }
    let (a, b, c) = (&macs[0], &macs[1], &macs[2]);
    let x = collections::create_collection(&a.db, "X", None).unwrap();
    let y = collections::create_collection(&a.db, "Y", None).unwrap();
    let (xk, yk) = (coll_key(a, x), coll_key(a, y));
    let all: Vec<&Mac> = macs.iter().collect();
    settle_all(&all);
    a.db.conn.execute("UPDATE collections SET parent_id = ?1 WHERE id = ?2", [y, x]).unwrap();
    let (bx, by) = (coll_id(b, &xk).unwrap(), coll_id(b, &yk).unwrap());
    std::thread::sleep(std::time::Duration::from_millis(5));
    b.db.conn.execute("UPDATE collections SET parent_id = ?1 WHERE id = ?2", [bx, by]).unwrap();
    a.run();
    b.run();
    carry(b, c);
    c.run();
    carry(a, c);
    c.run();
    settle_all(&all);
    assert_same(&all);
    for m in &all {
        let roots = m.count("SELECT COUNT(*) FROM collections WHERE parent_id IS NULL");
        assert_eq!(roots, 1, "{}: 閉路が直っていない", m.name);
    }
    // 古い方（A の付け替え）が親なしに戻る
    assert_eq!(a.count(&format!("SELECT COUNT(*) FROM collections WHERE key = '{xk}' AND parent_id IS NULL")), 1);
    let _ = std::fs::remove_dir_all(&b0);
}
