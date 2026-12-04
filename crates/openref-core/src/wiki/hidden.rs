//! 隠しフォルダ（名前が `.` で始まるフォルダ）の表示: この Mac の設定 `wiki_show_hidden` が入のときだけ、GUI が木に出して読むだけで開く。
//! 索引・検索・バックリンク・タグ・監視・登録表（MCP / CLI）の外 = 索引には何も書かない（設定を切り替えても索引は変わらない）。
//! 中の物の見え方は普通のフォルダと同じ（種類・内蔵で見る / 外部で開く）で、違いは名前が `.` で始まるファイルと symlink を出さない・開かないことだけ。
//! パスの検査は `paths::resolve_hidden`（ワークスペースの外・symlink 越し・`..` は拒否）

use super::codes;
use super::commands::{body_fields, opt_str, put_fields, read_file_capped, Ctx};
use super::index::{self, default_title, sha256_hex, with_index};
use super::links::Resolver;
use super::paths::{resolve_hidden, HiddenReject};
use super::scan::{self, Kind, Rules};
use crate::{CoreError, Result};
use serde_json::{json, Value};
use std::path::Path;
use std::time::UNIX_EPOCH;
use unicode_normalization::UnicodeNormalization;

/// 設定の鍵（"1" = 入・無い / 他 = 切 = 既定）。書くのは GUI のメニューだけ
pub const KEY: &str = "wiki_show_hidden";

/// 1 つのフォルダの直下を一覧に出す上限（超えた分は出さず truncated）
pub const CHILDREN_MAX: usize = 5000;

/// 設定の値 → 入か（"1" だけが入）
pub fn on(v: Option<&str>) -> bool {
    v == Some("1")
}

/// 設定が入である事の印。`gate` だけが作る（中身は外から作れない）= `list` / `read` は入の判定を通らずには呼べない。
/// 呼ぶ口が増えても（登録表には載せない）設定の値を `gate` に渡す所を必ず通る
#[derive(Debug)]
pub struct On(());

/// 設定 `wiki_show_hidden` の値（settings の生の値）→ 入なら印・切なら code `hidden_off` で断る（GUI の command の入口）
pub fn gate(setting: Option<&str>) -> Result<On> {
    if on(setting) {
        Ok(On(()))
    } else {
        Err(CoreError::wiki(codes::HIDDEN_OFF, "隠しフォルダの表示が切です（設定 › Note で入にできます）"))
    }
}

/// ワークスペースの中のいちばん上の隠しフォルダ（ワークスペース相対・NFC・パス順）。走査の規則は索引の走査と同じ
/// （除外フォルダの中へ降りない・symlink を辿らない）で、隠しフォルダの中へは降りない = 中のファイルの数に依らない。読めないフォルダは飛ばす
pub fn top_dirs(root: &Path, rules: &Rules) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let it = walkdir::WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        let Some(rel) = rel_of(root, e.path()) else { return false };
        if e.file_name().to_string_lossy().starts_with('.') {
            if e.file_type().is_dir() {
                out.push(rel);
            }
            return false;
        }
        !(e.file_type().is_dir() && rules.excludes_dir(root, &rel))
    });
    for _ in it {}
    out.sort();
    out
}

fn rel_of(root: &Path, abs: &Path) -> Option<String> {
    let r = abs.strip_prefix(root).ok()?;
    let s: String = r.to_str()?.nfc().collect();
    (!s.is_empty()).then_some(s)
}

/// 隠しフォルダの直下の 1 件
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    /// ワークスペース相対・NFC
    pub rel: String,
    pub dir: bool,
    pub size: i64,
    pub mtime_ns: i64,
}

/// フォルダ abs（ワークスペース相対 rel）の直下: フォルダ（名前を問わない）と、名前が `.` で始まらない通常のファイル。symlink とその他は出さない。
/// 集めるのは max 件まで（それを超える物が 1 つでもあれば止めて 2 つめ = true = 中身の多いフォルダでも全部を集めない）・集めた物を名前順に
pub fn children(abs: &Path, rel: &str, max: usize) -> std::io::Result<(Vec<Child>, bool)> {
    let mut out: Vec<Child> = Vec::new();
    let mut over = false;
    for e in std::fs::read_dir(abs)? {
        let Ok(e) = e else { continue };
        let Ok(ft) = e.file_type() else { continue };
        let name: String = e.file_name().to_string_lossy().nfc().collect();
        if ft.is_symlink() || !(ft.is_dir() || ft.is_file()) || (ft.is_file() && name.starts_with('.')) {
            continue;
        }
        if out.len() == max {
            over = true;
            break;
        }
        let (size, mtime_ns) = match (ft.is_file(), e.metadata()) {
            (true, Ok(m)) => (m.len() as i64, mtime_ns(&m)),
            _ => (0, 0),
        };
        out.push(Child { rel: format!("{rel}/{name}"), dir: ft.is_dir(), size, mtime_ns });
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((out, over))
}

fn mtime_ns(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i64).unwrap_or(0)
}

fn bad(msg: String) -> CoreError {
    CoreError::BadInput(msg)
}

/// 拒否の理由 → 文（given = 渡されたパス）
fn reject(r: HiddenReject, given: &str) -> CoreError {
    match r {
        HiddenReject::Outside => bad(format!("ワークスペースの外のパスは読めません: {given}")),
        HiddenReject::DotDot => bad(format!("パスに `..`・空の区画・root は使えません: {given}")),
        HiddenReject::DotFile => bad(format!("名前が `.` で始まるファイルは開けません: {given}")),
        HiddenReject::NotHidden => bad(format!("隠しフォルダの中ではありません: {given}")),
        HiddenReject::Missing(_) => CoreError::NotFound(format!("ワークスペースのファイル {given}")),
        HiddenReject::NotKind => bad(format!("種類が違います: {given}")),
        HiddenReject::ViaSymlink => bad(format!("シンボリックリンクを通るパスは開けません: {given}")),
    }
}

/// 一覧（GUI 専用 `wiki_hidden_list {dir?, root?}`）。dir が無い / 空 = `{dirs}`（いちばん上の隠しフォルダ）・
/// dir = 隠しフォルダ = `{dir, entries: [{path, dir, kind, media, size, mtime}], truncated}`（直下だけ）。_on = 設定が入の印（`gate`）
pub fn list(ctx: &Ctx, a: &Value, _on: On) -> Result<Value> {
    let at = ctx.ready()?;
    let Some(dir) = opt_str(a, "dir")? else {
        return Ok(json!({"dirs": top_dirs(&at.root, &at.rules)}));
    };
    let (rel, abs) = resolve_hidden(&at.root, &dir, true).map_err(|r| reject(r, &dir))?;
    let (kids, truncated) = children(&abs, &rel, CHILDREN_MAX)?;
    let entries: Vec<Value> = kids
        .iter()
        .map(|c| {
            if c.dir {
                return json!({"path": c.rel, "dir": true});
            }
            let kind = Kind::of(&c.rel);
            let ext = c.rel.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
            json!({
                "path": c.rel, "dir": false, "kind": kind.as_str(), "media": scan::media_kind(ext),
                "title": default_title(&c.rel, kind), "size": c.size, "mtime": c.mtime_ns / 1_000_000_000,
            })
        })
        .collect();
    Ok(json!({"dir": rel, "entries": entries, "truncated": truncated}))
}

/// 1 つ読む（GUI 専用 `wiki_read_hidden {path, max_chars?, root?}`）。形は `commands::read` と同じ + `hidden: true`。索引には書かない:
/// 題名・タグ・frontmatter は本文から・リンクの解決先は索引のページと同じフォルダのファイルから引く（バックリンクは無い）。_on = 設定が入の印（`gate`）
pub fn read(ctx: &Ctx, a: &Value, _on: On) -> Result<Value> {
    let path = opt_str(a, "path")?.ok_or_else(|| bad("wiki_read_hidden: 引数 path は必須です".into()))?;
    let max_chars = match a.get("max_chars") {
        None | Some(Value::Null) => 200_000,
        Some(v) => v.as_u64().ok_or_else(|| bad("max_chars は 0 以上の整数で渡してください".into()))? as usize,
    };
    let at = ctx.ready()?;
    let (rel, abs) = resolve_hidden(&at.root, &path, false).map_err(|r| reject(r, &path))?;
    let (mtime_ns, size) = scan::stat(&abs).ok_or_else(|| CoreError::NotFound(format!("ワークスペースのファイル {path}")))?;
    let kind = Kind::of(&rel);
    let mut out = json!({
        "path": rel,
        "abs_path": abs.to_string_lossy(),
        "kind": kind.as_str(),
        "size": size,
        "mtime": mtime_ns / 1_000_000_000,
        "hidden": true,
    });
    if !kind.has_body() {
        let ext = rel.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        out["media"] = json!(scan::media_kind(ext));
        out["title"] = json!(default_title(&rel, kind));
        return Ok(out);
    }
    let too_big = |n: u64| bad(format!("{rel} は大きすぎて読めません（{n} バイト・上限 {} バイト）", index::BODY_MAX));
    if size > index::BODY_MAX {
        return Err(too_big(size as u64));
    }
    let bytes = read_file_capped(&abs, index::BODY_MAX as u64)?;
    if bytes.len() as i64 > index::BODY_MAX {
        return Err(too_big(bytes.len() as u64));
    }
    let (parsed, body) = body_fields(kind, &bytes, max_chars);
    // リンクの解決先 = 索引のページ（作り直しの最中・読めなければ無し = 未解決。待たない）+ 同じフォルダのファイル（隠しフォルダの中の相対リンク）
    let mut paths: Vec<String> = if index::busy() { Vec::new() } else { with_index(&at, |ix| ix.all_paths()).unwrap_or_default() };
    let parent = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if let Ok((kids, _)) = children(&at.root.join(parent), parent, CHILDREN_MAX) {
        paths.extend(kids.into_iter().filter(|c| !c.dir).map(|c| c.rel));
    }
    let r = Resolver::new(&at.root, paths.iter().map(String::as_str));
    let links: Vec<Value> = parsed
        .links
        .iter()
        .map(|l| {
            let res = r.resolve(&rel, l.kind, &l.target);
            json!({"kind": l.kind.as_str(), "target": l.target, "path": res.path, "ambiguous": res.ambiguous})
        })
        .collect();
    out["title"] = json!(parsed.title.clone().unwrap_or_else(|| default_title(&rel, kind)));
    out["tags"] = json!(parsed.tags);
    out["items"] = json!(parsed.items);
    out["frontmatter"] = parsed.frontmatter.as_ref().map(|f| f.to_json()).unwrap_or(Value::Null);
    out["links"] = Value::Array(links);
    out["sha256"] = json!(sha256_hex(&bytes));
    put_fields(&mut out, body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wiki::commands;
    use std::path::PathBuf;

    struct Env {
        base: PathBuf,
        ctx: Ctx,
        root: PathBuf,
        _serial: std::sync::MutexGuard<'static, ()>,
    }
    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }
    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    /// 偽ホームの下の vault: 普通のページ・隠しフォルダ（中に md・画像・`.` 始まりのファイル・入れ子の隠しフォルダ）・symlink・ワークスペースの外
    fn env(name: &str) -> Env {
        let _serial = crate::wiki::index::test_serial();
        let base = std::env::temp_dir().join(format!("openref-wikihid-{}-{}-{name}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&base).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        let home = base.join("home");
        let root = home.join("Documents/vault");
        let app = home.join("scratch-app");
        std::fs::create_dir_all(&app).unwrap();
        put(&root, "sub/b.md", "# B\n");
        put(&root, "index.md", "# Index\n");
        put(&root, ".github/README.md", "---\ntitle: 読んで\ntags: [ci]\n---\n[[b]] と [c](c.md) と [外](../sub/b.md)\n");
        put(&root, ".github/c.md", "# C\n");
        put(&root, ".github/img.png", "png");
        put(&root, ".github/.env", "SECRET=1");
        put(&root, ".github/workflows/ci.yml", "on: push");
        put(&root, ".github/.inner/x.md", "x");
        put(&root, ".git/HEAD", "ref");
        put(&root, ".git/.inner/y", "y");
        put(&root, "a/.obsidian/app.json", "{}");
        put(&root, "node_modules/.cache/z.md", "z");
        put(&root, ".env", "SECRET=2");
        put(&root, ".hidden.md", "h");
        put(&base, "outside/.s/x.md", "o");
        std::os::unix::fs::symlink(root.join("sub"), root.join(".alias")).unwrap();
        std::os::unix::fs::symlink(root.join("sub/b.md"), root.join(".github/link.md")).unwrap();
        std::os::unix::fs::symlink(base.join("outside/.s"), root.join(".gx")).unwrap();
        std::os::unix::fs::symlink(base.join("outside"), root.join("a/.out")).unwrap();
        let ctx = Ctx { root: Some(root.to_string_lossy().into()), app_dir: Some(app), home: Some(home), watched: false, ..Default::default() };
        Env { base, ctx, root, _serial }
    }

    fn why(r: std::result::Result<(String, PathBuf), HiddenReject>) -> String {
        match r {
            Ok((rel, _)) => format!("Ok({rel})"),
            Err(HiddenReject::Missing(_)) => "Missing".into(),
            Err(e) => format!("{e:?}"),
        }
    }

    /// 開けるのは隠しフォルダの中の、名前が `.` で始まらない通常のファイル（フォルダは名前を問わない）だけ。
    /// `.` 始まりのファイル・普通のページ・`..`・外・symlink（本体・途中・外を指す物）は理由つきで断る
    #[test]
    fn resolve_hidden_reasons() {
        let e = env("resolve");
        let r = &e.root;
        let abs = |p: &str| r.join(p).to_string_lossy().into_owned();
        let outside = e.base.join("outside/.s/x.md").to_string_lossy().into_owned();
        for (given, dir, want) in [
            (".github/README.md".to_string(), false, "Ok(.github/README.md)"),
            (abs(".github/README.md"), false, "Ok(.github/README.md)"),
            (" .github/c.md ".into(), false, "Ok(.github/c.md)"),
            (".github/workflows/ci.yml".into(), false, "Ok(.github/workflows/ci.yml)"),
            (".github/.inner/x.md".into(), false, "Ok(.github/.inner/x.md)"),
            (".github".into(), true, "Ok(.github)"),
            (".github/".into(), true, "Ok(.github)"),
            (".github/workflows".into(), true, "Ok(.github/workflows)"),
            ("a/.obsidian".into(), true, "Ok(a/.obsidian)"),
            (".github/.env".into(), false, "DotFile"),
            (".env".into(), false, "DotFile"),
            (".hidden.md".into(), false, "DotFile"),
            (".github".into(), false, "DotFile"),
            ("sub/b.md".into(), false, "NotHidden"),
            ("index.md".into(), false, "NotHidden"),
            ("sub".into(), true, "NotHidden"),
            ("".into(), false, "DotDot"),
            ("/".into(), true, "Outside"),
            ("../outside/.s/x.md".into(), false, "DotDot"),
            (".github/../sub/b.md".into(), false, "DotDot"),
            (".github/./c.md".into(), false, "DotDot"),
            (".github//c.md".into(), false, "DotDot"),
            (outside, false, "Outside"),
            (".github/nope.md".into(), false, "Missing"),
            (".github/README.md/".into(), false, "DotDot"),
            (abs(".github/README.md/"), false, "DotDot"),
            (".github/README.md".into(), true, "NotKind"),
            (".github/workflows".into(), false, "NotKind"),
            (".alias/b.md".into(), false, "ViaSymlink"),
            (".alias".into(), true, "ViaSymlink"),
            (".github/link.md".into(), false, "ViaSymlink"),
            (".gx/x.md".into(), false, "ViaSymlink"),
            ("a/.out/.s/x.md".into(), false, "ViaSymlink"),
            (".GitHub/README.md".into(), false, "ViaSymlink"),
        ] {
            let got = why(resolve_hidden(r, &given, dir));
            // 大小だけ違う綴り: 大小を区別するボリュームでは無い = Missing。区別しないボリュームでは実体の綴りと違う = ViaSymlink
            if given.starts_with(".GitHub") && got == "Missing" {
                continue;
            }
            assert_eq!(got, want, "{given} dir={dir}");
        }
    }

    /// いちばん上の隠しフォルダだけ（中へ降りない = `.git/.inner` は出ない）。除外フォルダの中・symlink・`.` 始まりのファイルは出さない
    #[test]
    fn top_dirs_stop_at_the_first_hidden_folder() {
        let e = env("top");
        put(&e.root, "excl/.x/q.md", "q");
        assert_eq!(top_dirs(&e.root, &Rules::default()), [".git", ".github", "a/.obsidian", "excl/.x"]);
        assert_eq!(top_dirs(&e.root, &Rules::new([], ["excl".to_string()])), [".git", ".github", "a/.obsidian"]);
    }

    /// 直下 = フォルダ（`.` 始まりも）と `.` で始まらない通常のファイル。symlink と `.` 始まりのファイルは出さない・名前順・上限で打ち切り
    #[test]
    fn children_hide_dot_files_and_links() {
        let e = env("kids");
        let (kids, over) = children(&e.root.join(".github"), ".github", 100).unwrap();
        let got: Vec<(&str, bool)> = kids.iter().map(|c| (c.rel.as_str(), c.dir)).collect();
        assert_eq!(got, [(".github/.inner", true), (".github/README.md", false), (".github/c.md", false), (".github/img.png", false), (".github/workflows", true)]);
        assert!(!over);
        assert_eq!(kids[3].size, 3);
        let (two, over) = children(&e.root.join(".github"), ".github", 2).unwrap();
        assert_eq!(two.len(), 2);
        assert!(over);
    }

    #[test]
    fn gate_and_setting_value() {
        assert!(on(Some("1")));
        assert!(gate(Some("1")).is_ok());
        for v in [None, Some("0"), Some(""), Some("true"), Some(" 1")] {
            assert!(!on(v), "{v:?}");
            match gate(v) {
                Err(CoreError::Wiki { code, .. }) => assert_eq!(code, codes::HIDDEN_OFF, "{v:?}"),
                r => panic!("{v:?}: {r:?}"),
            }
        }
    }

    /// 入の印（設定の値 "1" から gate が作る物）
    fn yes() -> On {
        gate(Some("1")).unwrap()
    }

    /// 一覧と読み: 形は read と同じ + hidden。題名・タグは本文から・リンクは索引のページと同じフォルダのファイルへ解決する
    #[test]
    fn list_and_read_through_ctx() {
        let e = env("read");
        commands::list(&e.ctx, &json!({})).unwrap(); // 索引を作る（sub/b.md・index.md）
        assert_eq!(list(&e.ctx, &json!({}), yes()).unwrap(), json!({"dirs": [".git", ".github", "a/.obsidian"]}));
        let l = list(&e.ctx, &json!({"dir": ".github"}), yes()).unwrap();
        assert_eq!(l["dir"], ".github");
        assert_eq!(l["truncated"], false);
        let paths: Vec<&str> = l["entries"].as_array().unwrap().iter().map(|x| x["path"].as_str().unwrap()).collect();
        assert_eq!(paths, [".github/.inner", ".github/README.md", ".github/c.md", ".github/img.png", ".github/workflows"]);
        assert_eq!(l["entries"][3]["media"], "image");
        assert_eq!(l["entries"][1]["kind"], "md");
        assert_eq!(l["entries"][1]["title"], "README");
        for bad in [".github/.env", "sub", "../x", ".alias"] {
            assert!(list(&e.ctx, &json!({"dir": bad}), yes()).is_err(), "{bad}");
        }
        let p = read(&e.ctx, &json!({"path": ".github/README.md"}), yes()).unwrap();
        assert_eq!(p["hidden"], true);
        assert_eq!(p["kind"], "md");
        assert_eq!(p["title"], "読んで");
        assert_eq!(p["tags"], json!(["ci"]));
        let link = |target: &str| p["links"].as_array().unwrap().iter().find(|l| l["target"] == target).cloned().unwrap();
        assert_eq!(link("b")["path"], "sub/b.md");
        assert_eq!(link("c.md")["path"], ".github/c.md");
        assert_eq!(link("../sub/b.md")["path"], "sub/b.md");
        assert_eq!(p["sha256"], sha256_hex(&std::fs::read(e.root.join(".github/README.md")).unwrap()));
        assert!(p["content"].as_str().unwrap().contains("[[b]]"));
        let img = read(&e.ctx, &json!({"path": ".github/img.png"}), yes()).unwrap();
        assert_eq!((img["kind"].as_str(), img["media"].as_str(), img["hidden"].as_bool()), (Some("media"), Some("image"), Some(true)));
        let yml = read(&e.ctx, &json!({"path": ".github/workflows/ci.yml"}), yes()).unwrap();
        assert_eq!((yml["kind"].as_str(), yml["title"].as_str()), (Some("other"), Some("ci.yml")));
        for bad in [".github/.env", ".env", "sub/b.md", ".alias/b.md", ".github/link.md", ".gx/x.md", "../outside/.s/x.md"] {
            assert!(read(&e.ctx, &json!({"path": bad}), yes()).is_err(), "{bad}");
        }
        // 普通の読み口（登録表 / GUI の wiki_read）は隠しを拒む
        assert!(commands::read(&e.ctx, &json!({"path": ".github/README.md"})).is_err());
    }

    /// 索引の行（pages・links・tags と meta の last_scan 以外）を並べる
    fn dump(e: &Env) -> Vec<String> {
        let at = e.ctx.ready().unwrap();
        with_index(&at, |ix| {
            let c = ix.conn_for_test();
            let mut out = Vec::new();
            for sql in [
                "SELECT path || '|' || kind || '|' || title || '|' || mtime || '|' || size FROM pages ORDER BY path",
                "SELECT src_path || '|' || target_raw || '|' || kind || '|' || ifnull(target_path, '') FROM links ORDER BY src_path, target_raw",
                "SELECT tag || '|' || path FROM tags ORDER BY tag, path",
                "SELECT key || '|' || value FROM meta WHERE key <> 'last_scan' ORDER BY key",
            ] {
                let mut st = c.prepare(sql).unwrap();
                out.extend(st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()));
            }
            Ok(out)
        })
        .unwrap()
    }

    /// 隠しフォルダの一覧・読みは索引に何も書かない（入にしても切にしても索引は同じ）。走査は隠しを拾わない
    #[test]
    fn hidden_reads_leave_the_index_alone() {
        let e = env("index");
        commands::list(&e.ctx, &json!({})).unwrap();
        let before = dump(&e);
        assert!(before.iter().all(|r| !r.contains(".github") && !r.contains(".git/")), "{before:?}");
        list(&e.ctx, &json!({}), yes()).unwrap();
        list(&e.ctx, &json!({"dir": ".github"}), yes()).unwrap();
        read(&e.ctx, &json!({"path": ".github/README.md"}), yes()).unwrap();
        read(&e.ctx, &json!({"path": ".github/img.png"}), yes()).unwrap();
        assert_eq!(dump(&e), before);
        let s = commands::search(&e.ctx, &json!({"query": "読んで"})).unwrap();
        assert_eq!(s["total"], 0, "{s}");
    }

    /// 大きい隠しフォルダ（数千ファイルの .git の形）でも、いちばん上の一覧は中へ降りない = 速さは隠しフォルダの中身に依らない。
    /// 数字を見る: cargo test -p openref-core -- --ignored hidden_speed --nocapture
    #[test]
    #[ignore]
    fn hidden_speed() {
        let e = env("speed");
        for i in 0..7000 {
            put(&e.root, &format!("pages/d{}/p{i}.md", i % 70), "# p\n[[b]]\n");
        }
        for d in 0..256 {
            for f in 0..20 {
                put(&e.root, &format!(".git/objects/{d:02x}/{f:038x}"), "x");
            }
        }
        let t = std::time::Instant::now();
        commands::list(&e.ctx, &json!({})).unwrap();
        let index_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let top = top_dirs(&e.root, &Rules::default());
        let top_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let l = list(&e.ctx, &json!({"dir": ".git/objects"}), yes()).unwrap();
        let kids_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let l2 = list(&e.ctx, &json!({"dir": ".git/objects/00"}), yes()).unwrap();
        let leaf_ms = t.elapsed().as_secs_f64() * 1000.0;
        println!(
            "pages = 7000 (70 folders) · files in .git = 5120 · index build {index_ms:.1} ms · top_dirs {top_ms:.1} ms ({top:?}) · .git/objects {kids_ms:.1} ms ({} entries) · .git/objects/00 {leaf_ms:.1} ms ({} entries)",
            l["entries"].as_array().unwrap().len(),
            l2["entries"].as_array().unwrap().len()
        );
    }
}
