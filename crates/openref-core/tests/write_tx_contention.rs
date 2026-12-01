//! 蔵書の DB に書くトランザクションは `BEGIN IMMEDIATE`（別の書き手のロックを busy_timeout の中で待つ）。
//!
//! 同じ DB のファイルを別の接続（別のスレッド）が書込のトランザクションで握っている間に各入口を呼び、
//! `SQLITE_BUSY` で即失敗せずに busy_timeout（5 秒）の中で待ってから成功することを確かめる。
//! deferred（読んでから書きに上げる）だと、WAL では先に読んだ時点で読みの snapshot を持つので、書きへ上げるときに
//! busy handler が呼ばれず即 BUSY になる（相手が commit した後なら BUSY_SNAPSHOT）。
//! 書きから始まる deferred は SQLite が busy handler で待つので deferred でも通る（IMMEDIATE に揃えるのは、後から先頭に読みを足しても壊れないため）。
//!
//! 後半は lint 代わり: 書込のトランザクションが deferred に戻らないよう、ソースの字面を検査する。

use openref_core::{commands, edit, ingest, resolver::Resolved, tags, CoreError, Db};
use rusqlite::Connection;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 相手が書きのロックを握る時間。busy_timeout（5 秒）より十分短く、待ったことが測れる長さ
const HOLD: Duration = Duration::from_millis(400);

fn tmp_db(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("openref-wtx-busy-{tag}-{}-{}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("openref.sqlite");
    (dir, path)
}

/// 別のスレッドの接続が `BEGIN IMMEDIATE` で書きのロックを取り、HOLD の間握ってから 1 行書いて commit する
/// （commit で WAL が進む = 読んでいた側の snapshot が古くなる BUSY_SNAPSHOT の形も混ぜる）。
/// ロックを取ったのを確かめてから戻る。戻り値の join で相手の終わりを待つ
fn hold_write_lock(path: &Path) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    let h = std::thread::spawn(move || {
        let c = Connection::open(&path).unwrap();
        c.busy_timeout(Duration::from_secs(5)).unwrap();
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(HOLD);
        c.execute_batch("CREATE TABLE IF NOT EXISTS write_blocker (n INTEGER); INSERT INTO write_blocker VALUES (1)").unwrap();
        c.execute_batch("COMMIT").unwrap();
    });
    rx.recv().unwrap();
    h
}

/// 相手がロックを握っている間に f を呼ぶ。f は待ってから成功し、待った時間は HOLD の大半以上
fn contend<T: std::fmt::Debug>(name: &str, db: &mut Db, f: impl FnOnce(&mut Db) -> openref_core::Result<T>) -> T {
    let path = db.path.clone().unwrap();
    let h = hold_write_lock(&path);
    let t0 = Instant::now();
    let r = f(db);
    let waited = t0.elapsed();
    h.join().unwrap();
    let v = match r {
        Ok(v) => v,
        Err(e) => panic!("{name} は相手の書込を待ってから成功するはず（BUSY で即失敗した）: {e:?}（{waited:?} で戻った）"),
    };
    assert!(waited >= HOLD / 2, "{name} は相手のロックを待たずに戻った（{waited:?}）= 競合の形になっていない");
    v
}

fn item_id(db: &Db, key: &str) -> i64 {
    db.conn.query_row("SELECT id FROM items WHERE key = ?1", [key], |r| r.get(0)).unwrap()
}

fn setup(tag: &str) -> (PathBuf, Db, String) {
    let (dir, path) = tmp_db(tag);
    let mut db = Db::open(&path).unwrap();
    let key = edit::create_manual(&mut db, &json!({"type": "article-journal", "title": "Contention paper"})).unwrap();
    (dir, db, key)
}

// ---- 読んでから書く入口（deferred だと即 BUSY）----

#[test]
fn reindex_keys_waits_for_another_writer() {
    let (dir, mut db, key) = setup("reindex");
    let n = contend("ingest::reindex_keys", &mut db, |db| ingest::reindex_keys(db, &[key.clone()]));
    assert_eq!(n, 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn merge_enrichment_retraction_only_waits_for_another_writer() {
    let (dir, mut db, key) = setup("retract");
    let id = item_id(&db, &key);
    let flagged = Resolved {
        csl: json!({"type": "article-journal", "title": "Contention paper"}),
        retracted: Some("Retraction in: Test 2026".into()),
        source: "pubmed",
        warnings: Vec::new(),
    };
    // CSL は変わらず撤回だけ = トランザクションの先頭が retraction_flags の読み
    let changed = contend("ingest::merge_enrichment（撤回だけ）", &mut db, |db| ingest::merge_enrichment(db, id, &flagged));
    assert!(changed);
    let status: String =
        db.conn.query_row("SELECT status FROM retraction_flags WHERE item_id = ?1", [id], |r| r.get(0)).unwrap();
    assert_eq!(status, "retracted");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- 書きから始まる入口（deferred でも待てる = IMMEDIATE でも待てることの確認）----

#[test]
fn write_first_entries_wait_for_another_writer() {
    let (dir, mut db, key) = setup("entries");
    let id = item_id(&db, &key);
    let enriched = Resolved {
        csl: json!({"type": "article-journal", "title": "Contention paper", "volume": "12"}),
        retracted: None,
        source: "pubmed",
        warnings: Vec::new(),
    };
    assert!(contend("ingest::merge_enrichment（CSL の差し替え）", &mut db, |db| ingest::merge_enrichment(db, id, &enriched)));
    let k2 = contend("edit::create_manual", &mut db, |db| {
        edit::create_manual(db, &json!({"type": "article-journal", "title": "Second"}))
    });
    contend("edit::update_csl", &mut db, |db| {
        edit::update_csl(db, &k2, &json!({"type": "article-journal", "title": "Second (edited)"}))
    });
    edit::trash(&db, &k2).unwrap();
    let p = contend("edit::purge", &mut db, |db| edit::purge(db, &k2));
    assert_eq!(p.key, k2);
    assert_eq!(db.conn.query_row("SELECT count(*) FROM items WHERE key = ?1", [&k2], |r| r.get::<_, i64>(0)).unwrap(), 0);

    let a = tags::create_tag(&db, "liver", None).unwrap();
    let b = tags::create_tag(&db, "hepatic", None).unwrap();
    tags::attach_tag(&db, &key, b).unwrap();
    contend("tags::update_tag", &mut db, |db| tags::update_tag(db, a, Some("Liver"), Some("green")));
    let out = contend("tags::find_replace_tags", &mut db, |db| tags::find_replace_tags(db, "Liver", "Hepar", false));
    assert_eq!(out[0].new, "Hepar");
    let n = contend("tags::merge_tags", &mut db, |db| tags::merge_tags(db, &[b], a));
    assert_eq!(n, 1);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// migrate: 2 つのプロセスが古い DB を同時に開いても、後の方は先の方の移行を待ち、移行し直さない
#[test]
fn migrate_waits_for_another_writer() {
    let (dir, path) = tmp_db("migrate");
    {
        // user_version 0 の WAL の DB（中身は空）
        let c = Connection::open(&path).unwrap();
        let _: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).unwrap();
    }
    let h = hold_write_lock(&path);
    let t0 = Instant::now();
    let r = Db::open(&path);
    let waited = t0.elapsed();
    h.join().unwrap();
    let db = match r {
        Ok(db) => db,
        Err(e) => panic!("Db::open（migrate）は相手の書込を待ってから成功するはず: {e:?}（{waited:?}）"),
    };
    assert!(waited >= HOLD / 2, "migrate は相手のロックを待たずに戻った（{waited:?}）");
    let v: i64 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, openref_core::db::SCHEMA_VERSION);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- 書かずに決まる結果（不正な入力・変わらない）は、別の書き手のロックを待たずに返る ----

/// 相手がロックを握っている間に f を呼ぶ。f は ok の結果を、相手を待たずに（HOLD の半分より早く）返す
fn without_waiting<T: std::fmt::Debug>(
    name: &str,
    db: &mut Db,
    ok: impl Fn(&openref_core::Result<T>) -> bool,
    f: impl FnOnce(&mut Db) -> openref_core::Result<T>,
) {
    let path = db.path.clone().unwrap();
    let h = hold_write_lock(&path);
    let t0 = Instant::now();
    let r = f(db);
    let waited = t0.elapsed();
    h.join().unwrap();
    assert!(ok(&r), "{name}: 結果が違う: {r:?}");
    assert!(waited < HOLD / 2, "{name}: 書かずに決まる結果なのに相手の書きのロックを待った（{waited:?}・結果 = {r:?}）");
}

fn bad_input<T>(r: &openref_core::Result<T>) -> bool {
    matches!(r, Err(CoreError::BadInput(_)))
}

fn reject_case(tag: &str, f: impl FnOnce(&mut Db, &str)) {
    let (dir, mut db, key) = setup(tag);
    f(&mut db, &key);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

fn resolved(title: &str) -> Resolved {
    Resolved { csl: json!({"type": "article-journal", "title": title}), retracted: None, source: "pubmed", warnings: Vec::new() }
}

#[test]
fn update_tag_blank_name_is_rejected_without_waiting() {
    reject_case("rj-tagname", |db, _| {
        let t = tags::create_tag(db, "liver", None).unwrap();
        without_waiting("tags::update_tag（空の名前）", db, bad_input, |db| tags::update_tag(db, t, Some("  "), None));
    });
}

#[test]
fn update_tag_bad_color_is_rejected_without_waiting() {
    reject_case("rj-tagcolor", |db, _| {
        let t = tags::create_tag(db, "liver", None).unwrap();
        without_waiting("tags::update_tag（不正な色）", db, bad_input, |db| tags::update_tag(db, t, None, Some("bogus")));
    });
}

#[test]
fn mcp_create_collection_empty_path_is_rejected_without_waiting() {
    reject_case("rj-mcpcol", |db, _| {
        without_waiting("MCP create_collection（段の無いパス）", db, bad_input, |db| {
            commands::call(db, "create_collection", &json!({"name": " / "}))
        });
    });
}

#[test]
fn ensure_collection_path_empty_path_is_rejected_without_waiting() {
    reject_case("rj-ensure", |db, _| {
        without_waiting("edit::ensure_collection_path（段の無いパス）", db, bad_input, |db| {
            edit::ensure_collection_path(db, " / ")
        });
    });
}

#[test]
fn merge_enrichment_title_mismatch_is_rejected_without_waiting() {
    reject_case("rj-enrich", |db, key| {
        let id = item_id(db, key);
        let other = resolved("A completely different paper");
        without_waiting("ingest::merge_enrichment（title の照合で拒む）", db, bad_input, |db| {
            ingest::merge_enrichment(db, id, &other)
        });
    });
}

#[test]
fn merge_enrichment_unchanged_returns_without_waiting() {
    reject_case("rj-unchanged", |db, key| {
        let id = item_id(db, key);
        let same = resolved("Contention paper");
        without_waiting("ingest::merge_enrichment（変わらない）", db, |r| matches!(r, Ok(false)), |db| {
            ingest::merge_enrichment(db, id, &same)
        });
    });
}

// ---- lint 代わり: 書込のトランザクションを deferred に戻さない ----
//
// 見る物（1 行ずつ・コメントを除いた字面）:
// - `.transaction()`・`unchecked_transaction(`・`savepoint()`・`savepoint_with_name(`・`TransactionBehavior::Deferred`
// - `transaction_with_behavior(` と `Transaction::new_unchecked(` は、同じ行に `TransactionBehavior::Immediate` /
//   `::Exclusive` が無ければ（振る舞いを変数で渡す形を含む）
// - execute / execute_batch / prepare の呼び出しの SQL の文字列の中の、文の頭の `BEGIN`（IMMEDIATE / EXCLUSIVE 以外）と
//   `SAVEPOINT`。呼び出しの行か、rustfmt が折り返した直前の行が `execute(` などで終わる行
// 見ない物（字面の検査では塞げない・塞ぐと誤検出が増える）:
// - format! や定数・変数で組んだ SQL（`execute_batch(&sql)`）・マクロの中
// - 3 行以上に折り返した呼び出し・複数行の文字列リテラルの 2 行目以降の BEGIN
// - 振る舞いを別の行の変数に入れてから `transaction_with_behavior(b)` に渡す形のうち、変数が Immediate の物（誤検出になる =
//   「読むだけのトランザクション」の印か、行に Immediate を書いて避ける）
// - r#"…"# の中に `"` を含む文字列（コメントの切り出しは単純な `"` の対だけを見る）

/// 字面の検査の材料
struct Lint {
    banned: Vec<String>,
    needs_behavior: Vec<String>,
    stmt_begin: regex::Regex,
}

fn lint() -> Lint {
    // このファイル自身に引っかからないよう分けて組む
    Lint {
        banned: vec![
            [".transac", "tion()"].concat(),
            ["unchecked_transac", "tion("].concat(),
            [".save", "point()"].concat(),
            [".save", "point_with_name("].concat(),
            ["TransactionBehavior::", "Deferred"].concat(),
        ],
        needs_behavior: vec![["transaction_with_", "behavior("].concat(), ["Transaction::", "new_unchecked("].concat()],
        // 文の頭（文字列の始まり `"` か `;` の後）の BEGIN / SAVEPOINT と、続く語
        stmt_begin: regex::Regex::new(r#"(?:"|;)\s*(BEGIN|SAVEPOINT)\b\s*([A-Z]*)"#).unwrap(),
    }
}

/// 許可の印（同じ行か直前の行に書く）。読むだけ = snapshot を揃えるだけ・書かない。
/// 入れ子でも使う SAVEPOINT = 外の tx の中でも呼ばれる（IMMEDIATE は入れ子にできない）・最初の文が書きであること
const READ_ONLY_MARK: &str = "読むだけのトランザクション";
const NESTED_MARK: &str = "入れ子でも使う SAVEPOINT";

/// 行からコメント（文字列の外の `//`）を除く
fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let (mut in_str, mut esc) = (false, false);
    for i in 0..b.len() {
        let c = b[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
    }
    line
}

/// SQL を流す呼び出しの行か（prev = 直前の行・rustfmt の折り返し）
fn is_sql_call(code: &str, prev: &str) -> bool {
    let calls = ["execute(", "execute_batch(", "prepare(", "prepare_cached("];
    calls.iter().any(|c| code.contains(c)) || calls.iter().any(|c| prev.trim_end().ends_with(c))
}

impl Lint {
    fn hit(&self, code: &str, prev: &str) -> bool {
        if self.banned.iter().any(|b| code.contains(b.as_str())) {
            return true;
        }
        let has_behavior = code.contains("TransactionBehavior::Immediate") || code.contains("TransactionBehavior::Exclusive");
        if self.needs_behavior.iter().any(|b| code.contains(b.as_str())) && !has_behavior {
            return true;
        }
        if is_sql_call(code, prev) {
            let up = code.to_ascii_uppercase();
            for c in self.stmt_begin.captures_iter(&up) {
                if &c[1] == "SAVEPOINT" || !matches!(&c[2], "IMMEDIATE" | "EXCLUSIVE") {
                    return true;
                }
            }
        }
        false
    }
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn no_deferred_write_transactions_in_source() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for d in ["crates/openref-core/src", "crates/openref-mcp/src", "crates/openref-cli/src", "crates/openref-connectd/src", "app/src-tauri/src"] {
        rs_files(&root.join(d), &mut files);
    }
    assert!(files.len() > 20, "ソースが見つからない（{}）", root.display());
    let lint = lint();
    let mut bad = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let prev = if i > 0 { strip_comment(lines[i - 1]) } else { "" };
            if !lint.hit(strip_comment(line), prev) {
                continue;
            }
            let has_mark = |l: &str| l.contains(READ_ONLY_MARK) || l.contains(NESTED_MARK);
            let marked = has_mark(line) || (i > 0 && has_mark(lines[i - 1]));
            if !marked {
                bad.push(format!("{}:{}: {}", f.strip_prefix(&root).unwrap_or(f).display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "書込のトランザクションは `Db::write_tx` / `openref_core::db::write_tx`（BEGIN IMMEDIATE）で開く。\
         書かない snapshot だけなら同じ行か直前の行に「{READ_ONLY_MARK}」、外の tx の中でも呼ぶ書きから始まる SAVEPOINT なら\
         「{NESTED_MARK}」と書く:\n{}",
        bad.join("\n")
    );
}

/// 検査そのものの試験（引っかかるべき形・通すべき形）
#[test]
fn lint_detector() {
    let l = lint();
    let hit = |code: &str| l.hit(strip_comment(code), "");
    let tx = ["db.conn.transac", "tion()?"].concat();
    let sp = ["conn.save", "point()?"].concat();
    let spn = ["conn.save", "point_with_name(\"x\")?"].concat();
    let unchecked_var = ["Transaction::", "new_unchecked(&conn, behavior)?"].concat();
    let with_var = ["conn.transaction_with_", "behavior(b)?"].concat();
    let with_imm = ["conn.transaction_with_", "behavior(TransactionBehavior::Immediate)?"].concat();
    let unchecked_imm = ["Transaction::", "new_unchecked(c, TransactionBehavior::Immediate)"].concat();
    // 引っかかる
    assert!(hit(&tx));
    assert!(hit(&format!(r#"let s = "http://x"; {tx}"#)), "文字列の中の // で切らない");
    assert!(hit(&sp) && hit(&spn));
    assert!(hit(&unchecked_var) && hit(&with_var), "振る舞いを変数で渡す形");
    assert!(hit(r#"conn.execute_batch("BEGIN; UPDATE x SET y = 1; COMMIT")"#));
    assert!(hit(r#"c.execute("begin deferred", [])"#));
    assert!(hit(r#"c.execute_batch("PRAGMA foreign_keys = ON; BEGIN; DELETE FROM x")"#), "文の途中の BEGIN");
    assert!(hit(r#"c.execute_batch("SAVEPOINT s")"#));
    assert!(l.hit(r#""BEGIN")?;"#, "    conn.execute_batch("), "rustfmt が折り返した呼び出し");
    // 通す
    assert!(!hit(&with_imm) && !hit(&unchecked_imm));
    assert!(!hit(r#"c.execute_batch("BEGIN IMMEDIATE")"#));
    assert!(!hit(r#"lock.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")"#));
    assert!(!hit(r#""BEGIN","#), "拒否の一覧の文字列（呼び出しではない）");
    assert!(!hit(r#"conn.execute_batch("CREATE TRIGGER t AFTER INSERT ON x BEGIN INSERT INTO y VALUES (1); END;")"#), "トリガーの BEGIN");
    assert!(!hit(&format!("// {tx}")), "コメント");
}
