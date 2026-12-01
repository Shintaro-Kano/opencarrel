//! 本棚の登録表の command（読み = status / list・書き = set_opts）。GUI の包みも同じ関数を呼ぶ。
//! 開く / 切替 / 履歴から外すは GUI だけ（鍵を足せない = agent は履歴にある root しか走査できない）。
//! 読みは Ctx（Db を要しない）。走査はロックの外

use super::{with_workspaces, Ctx, Opts, Scanned};
use crate::wiki::{strip_root, workspaces};
use crate::{CoreError, Db, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

fn bad(msg: impl Into<String>) -> CoreError {
    CoreError::BadInput(msg.into())
}

/// 履歴の 1 行
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ShelfRoot {
    pub root: String,
    pub name: String,
    pub last_used: i64,
    pub exists: bool,
    pub collapse_single: bool,
    pub issue_titles: bool,
    pub aliases: HashMap<String, String>,
    /// この Mac に全部置く
    pub keep_local: bool,
    /// `OpenCarrel/Shelf/` の直下のフォルダ（開いた事が無くても出る・履歴から外す物ではない）
    pub auto: bool,
}

/// 引数 `root`（文字列）
pub fn root_arg(a: &Value) -> Result<String> {
    match a.get("root") {
        Some(Value::String(s)) => Ok(s.clone()),
        None | Some(Value::Null) => Err(bad("引数 root は必須です（shelf_status の root をそのまま渡す）")),
        Some(_) => Err(bad("root は文字列で渡してください（shelf_status の root）")),
    }
}

/// 履歴（新しい順）+ `OpenCarrel/Shelf/` の直下のフォルダで履歴に無い物（名前順・last_used = 0）。exists = フォルダが今もある（無いフォルダは GUI で灰色）
pub fn status(ctx: &Ctx, _a: &Value) -> Result<Value> {
    let auto = ctx.auto_roots();
    let mut rows: Vec<(String, i64)> = workspaces::order(&ctx.workspaces);
    rows.extend(auto.iter().filter(|r| !ctx.workspaces.contains_key(*r)).map(|r| (r.clone(), 0)));
    let shelves: Vec<ShelfRoot> = rows
        .into_iter()
        .map(|(root, last_used)| {
            let o = ctx.opts(&root);
            let p = Path::new(&root);
            ShelfRoot {
                name: o.display_name(p),
                exists: p.is_dir(),
                collapse_single: o.collapse_single,
                issue_titles: o.issue_titles,
                aliases: o.aliases,
                keep_local: o.keep_local,
                auto: auto.contains(&root),
                root,
                last_used,
            }
        })
        .collect();
    Ok(json!({"shelves": shelves}))
}

/// 走査結果の JSON（dir = root 相対のフォルダ・無ければ全体）。shelf_list と GUI の shelf_tree の共通の形
pub fn tree_json(root: &str, s: &Scanned, dir: Option<&str>) -> Result<Value> {
    let dir = dir.map(|d| d.trim().trim_matches('/')).filter(|d| !d.is_empty());
    let tree = match dir {
        None => &s.tree,
        Some(d) => {
            let want: String = d.nfc().collect();
            find_dir(&s.tree, &s.root, &want).ok_or_else(|| bad(format!("本棚に無いフォルダです: {d}（root 相対・畳まれたフォルダは本になっている）")))?
        }
    };
    Ok(json!({"root": root, "dir": dir, "tree": tree, "unreadable": s.unreadable, "used_find": s.used_find}))
}

/// root 相対（NFC）が want のフォルダ（木の中だけを見る = 隠したフォルダ・`..` は当たらない）
fn find_dir<'a>(f: &'a super::scan::ShelfFolder, root: &Path, want: &str) -> Option<&'a super::scan::ShelfFolder> {
    if strip_root(root, Path::new(&f.path)).as_deref() == Some(want) {
        return Some(f);
    }
    f.children.iter().find_map(|c| find_dir(c, root, want))
}

/// 本の木（毎回走査）。root は履歴にある物だけ
pub fn list(ctx: &Ctx, a: &Value) -> Result<Value> {
    let root = root_arg(a)?;
    let dir = match a.get("dir") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(bad("dir は文字列で渡してください（root 相対のフォルダ）")),
    };
    let s = Scanned::of(ctx, &root)?;
    tree_json(&root, &s, dir)
}

/// 引数の値を項目へ（無い・null = 変えない）。name の空白・aliases の空 = 項目を消す（既定に戻す）
fn apply_opts(o: &mut serde_json::Map<String, Value>, a: &Value) -> Result<()> {
    for k in ["collapse_single", "issue_titles"] {
        match a.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::Bool(b)) => {
                o.insert(k.to_string(), json!(b));
            }
            Some(_) => return Err(bad(format!("{k} は true / false で渡してください"))),
        }
    }
    match a.get("aliases") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            if m.iter().any(|(k, v)| k.trim().is_empty() || !v.as_str().is_some_and(|s| !s.trim().is_empty())) {
                return Err(bad("aliases は {\"フォルダ名\": \"表示名\"}（どちらも空でない文字列）で渡してください"));
            }
            if m.is_empty() {
                o.remove("aliases");
            } else {
                o.insert("aliases".into(), Value::Object(m.clone()));
            }
        }
        Some(_) => return Err(bad("aliases は {\"フォルダ名\": \"表示名\"} の object で渡してください")),
    }
    match a.get("name") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.trim().is_empty() => {
            o.remove("name");
        }
        Some(Value::String(s)) => {
            o.insert("name".into(), json!(s.trim()));
        }
        Some(_) => return Err(bad("name は文字列で渡してください（空 = フォルダ名に戻す）")),
    }
    Ok(())
}

/// 表示の設定を書く。root は履歴にある物か `OpenCarrel/Shelf/` の直下の棚（履歴の鍵を足さない・last_used を変えない。
/// 自動の一覧の棚で項目が無ければ作る = last_used 0）。戻り値 = 書いた後の設定
pub fn set_opts(db: &Db, a: &Value) -> Result<Value> {
    let root = root_arg(a)?;
    let auto = Ctx::from_db(db).is_ok_and(|c| !c.workspaces.contains_key(&root) && c.is_auto(&root));
    let o: Opts = with_workspaces(db, |m| {
        if auto && !m.contains_key(&root) {
            m.insert(root.clone(), json!({"last_used": 0, "collapse_single": false}));
        }
        let e = m.get_mut(&root).and_then(Value::as_object_mut).ok_or_else(|| super::unknown(&root))?;
        apply_opts(e, a)?;
        Ok(Opts::of(m.get(&root)))
    })?;
    Ok(json!({
        "root": root,
        "name": o.display_name(Path::new(&root)),
        "collapse_single": o.collapse_single,
        "issue_titles": o.issue_titles,
        "aliases": o.aliases,
    }))
}

/// 「この Mac に全部置く」を書く（GUI 専用 = 登録表には出さない・この Mac の設定）。root は履歴にある物か自動の一覧の物（ctx.known）。
/// 自動の一覧の棚で履歴の項目が無ければ作る（last_used = 0 = 開いた事は無い）。切 = 項目を消す（既定）
pub fn set_keep_local(db: &Db, ctx: &Ctx, root: &str, on: bool) -> Result<()> {
    ctx.known(root)?;
    with_workspaces(db, |m| {
        if !m.contains_key(root) {
            if !on {
                return Ok(());
            }
            m.insert(root.to_string(), json!({"last_used": 0, "collapse_single": false}));
        }
        let e = m.get_mut(root).and_then(Value::as_object_mut).ok_or_else(|| super::unknown(root))?;
        if on {
            e.insert("keep_local".into(), json!(true));
        } else {
            e.remove("keep_local");
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::fix;
    use super::super::{touch, KEY};
    use super::*;

    /// status: 新しい順・exists は今のディスク・表示名は name かフォルダ名・設定も返す
    #[test]
    fn status_lists_history() {
        let f = fix("status");
        let mut ctx = f.ctx.clone();
        let gone = f.base.join("home/gone").to_string_lossy().into_owned();
        touch(&mut ctx.workspaces, &gone, 500);
        ctx.workspaces.get_mut(&f.root).unwrap()["name"] = json!("教科書棚");
        ctx.workspaces.get_mut(&f.root).unwrap()["aliases"] = json!({"a": "A"});
        let v = status(&ctx, &json!({})).unwrap();
        let rows = v["shelves"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], json!({"root": gone, "name": "gone", "last_used": 500, "exists": false, "collapse_single": false, "issue_titles": false, "aliases": {}, "keep_local": false, "auto": false}));
        assert_eq!(rows[1]["name"], "教科書棚");
        assert_eq!(rows[1]["exists"], true);
        assert_eq!(rows[1]["aliases"], json!({"a": "A"}));
        assert_eq!(status(&Ctx::default(), &json!({})).unwrap(), json!({"shelves": []}));
    }

    /// list: Folder / Book の形（camelCase の totalBooks）・dir で絞る・履歴に無い root は BadInput・無い dir も BadInput
    #[test]
    fn list_walks_the_tree() {
        let f = fix("list");
        let v = list(&f.ctx, &json!({"root": f.root})).unwrap();
        assert_eq!(v["root"], f.root);
        assert_eq!(v["dir"], Value::Null);
        assert_eq!(v["unreadable"], 0);
        assert_eq!(v["used_find"], false);
        let t = &v["tree"];
        assert_eq!(t["name"], "教科書");
        assert_eq!(t["totalBooks"], 2);
        assert_eq!(t["books"][0]["title"], "b");
        let b = t["books"][0].as_object().unwrap();
        let mut keys: Vec<&str> = b.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["dataless", "folder", "id", "mtime", "path", "size", "title"]);
        assert_eq!(t["books"][0]["dataless"], false, "手元のファイルは未ダウンロードではない");
        assert_eq!(t["children"][0]["name"], "解剖学");

        for d in ["解剖学", "/解剖学/", " 解剖学"] {
            let v = list(&f.ctx, &json!({"root": f.root, "dir": d})).unwrap();
            assert_eq!(v["dir"], "解剖学", "{d:?}");
            assert_eq!(v["tree"]["name"], "解剖学");
            assert_eq!(v["tree"]["totalBooks"], 1);
        }
        assert_eq!(list(&f.ctx, &json!({"root": f.root, "dir": ""})).unwrap()["tree"]["totalBooks"], 2);
        for d in ["nope", "..", "解剖学/..", "../教科書"] {
            let e = list(&f.ctx, &json!({"root": f.root, "dir": d})).unwrap_err();
            assert!(matches!(e, CoreError::BadInput(_)) && e.to_string().contains("本棚に無いフォルダ"), "{d}: {e}");
        }
        let e = list(&f.ctx, &json!({"root": f.base.to_string_lossy()})).unwrap_err();
        // MCP / CLI の文は手がかりまで（前と同じ字）・GUI の文（without_hint）は BadInput の手がかりの無い文
        assert_eq!(e.to_string(), format!("入力を解釈できません: 履歴に無い本棚です: {}（{}）", f.base.to_string_lossy(), super::super::ROOT_HINT));
        let e = e.without_hint();
        assert!(matches!(e, CoreError::BadInput(_)) && e.to_string().contains("履歴に無い本棚") && !e.to_string().contains("shelf_status"), "{e}");
        assert!(list(&f.ctx, &json!({})).unwrap_err().to_string().contains("root は必須"));
        assert!(list(&f.ctx, &json!({"root": 1})).unwrap_err().to_string().contains("root は文字列"));
        assert!(list(&f.ctx, &json!({"root": f.root, "dir": 1})).unwrap_err().to_string().contains("dir は文字列"));
    }

    fn db_with(root: &str) -> Db {
        let db = Db::open_in_memory().unwrap();
        with_workspaces(&db, |m| {
            touch(m, root, 7);
            m.get_mut(root).unwrap()["future"] = json!(1);
            Ok(())
        })
        .unwrap();
        db
    }

    fn raw(db: &Db, root: &str) -> Value {
        let m: Value = serde_json::from_str(&db.setting(KEY).unwrap().unwrap()).unwrap();
        m[root].clone()
    }

    /// set_opts: 渡した項目だけ変える・未知の項目と last_used は保つ・name の空白 / aliases の空で既定へ・履歴に無い root は書かない
    #[test]
    fn set_opts_merges_and_keeps_rest() {
        let db = db_with("/s/教科書");
        let v = set_opts(&db, &json!({"root": "/s/教科書", "collapse_single": true, "aliases": {"journal-a": "雑誌 A"}, "name": " 雑誌 ", "issue_titles": true})).unwrap();
        assert_eq!(v, json!({"root": "/s/教科書", "name": "雑誌", "collapse_single": true, "issue_titles": true, "aliases": {"journal-a": "雑誌 A"}}));
        assert_eq!(raw(&db, "/s/教科書"), json!({"last_used": 7, "collapse_single": true, "future": 1, "aliases": {"journal-a": "雑誌 A"}, "name": "雑誌", "issue_titles": true}));
        // 省略・null は変えない
        set_opts(&db, &json!({"root": "/s/教科書", "collapse_single": false, "name": null})).unwrap();
        let r = raw(&db, "/s/教科書");
        assert_eq!((r["collapse_single"].clone(), r["name"].clone()), (json!(false), json!("雑誌")));
        // 既定へ戻す
        let v = set_opts(&db, &json!({"root": "/s/教科書", "name": "  ", "aliases": {}})).unwrap();
        assert_eq!(v["name"], "教科書");
        assert_eq!(v["aliases"], json!({}));
        let r = raw(&db, "/s/教科書");
        assert!(r.get("name").is_none() && r.get("aliases").is_none(), "{r}");

        let before = db.setting(KEY).unwrap();
        for (a, want) in [
            (json!({"root": "/other", "collapse_single": true}), "履歴に無い本棚"),
            (json!({"root": "/s/教科書/", "collapse_single": true}), "履歴に無い本棚"),
            (json!({"root": "/s/教科書", "collapse_single": "yes"}), "true / false"),
            (json!({"root": "/s/教科書", "aliases": ["a"]}), "object"),
            (json!({"root": "/s/教科書", "aliases": {"a": 1}}), "空でない文字列"),
            (json!({"root": "/s/教科書", "aliases": {"a": " "}}), "空でない文字列"),
            (json!({"root": "/s/教科書", "aliases": {" ": "x"}}), "空でない文字列"),
            (json!({"root": "/s/教科書", "name": 3}), "name は文字列"),
            (json!({"collapse_single": true}), "root は必須"),
        ] {
            let e = set_opts(&db, &a).unwrap_err();
            assert!(e.to_string().contains(want), "{a}: {e}");
            assert!(matches!(e.without_hint(), CoreError::BadInput(_)), "{a}");
        }
        assert_eq!(db.setting(KEY).unwrap(), before, "拒否は何も書かない");
    }

    /// 設定 → 走査: collapse_single / aliases / name が shelf_list に効く（set_opts と list の合流）
    #[test]
    fn set_opts_reaches_the_scan() {
        let f = fix("reach");
        let root = Path::new(&f.root);
        std::fs::create_dir_all(root.join("journal-a/art")).unwrap();
        std::fs::write(root.join("journal-a/art/original.pdf"), "%PDF-1.4").unwrap();
        let db = Db::open_in_memory().unwrap();
        db.set_setting(KEY, &workspaces::serialize(&f.ctx.workspaces)).unwrap();
        set_opts(&db, &json!({"root": f.root, "collapse_single": true, "aliases": {"journal-a": "雑誌 A"}, "name": "本棚 A"})).unwrap();
        let ctx = Ctx { workspaces: workspaces::parse_for(KEY, db.setting(KEY).unwrap().as_deref()).unwrap(), ..f.ctx.clone() };
        let t = list(&ctx, &json!({"root": f.root})).unwrap()["tree"].clone();
        assert_eq!(t["name"], "本棚 A");
        assert_eq!(t["totalBooks"], 3, "畳んでも冊数は変わらない");
        let names: Vec<&str> = t["children"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["雑誌 A"], "alias・解剖学/a.pdf は畳まれた");
        assert_eq!(t["children"][0]["books"][0]["title"], "art", "original → 記事フォルダ名");
    }

    /// 偽の OpenCarrel/Shelf/ を作る（下に 2 つの棚・隠し・_ 始まり・symlink・ファイル）。戻り値 = (Ctx, Shelf/ の canonical)
    fn with_shelf_dir(f: &super::super::tests::Fix) -> (Ctx, std::path::PathBuf) {
        let oc = f.base.join("home/OpenCarrel");
        let sd = oc.join("Shelf");
        for d in ["教科書", "雑誌", ".hidden", "_tmp"] {
            std::fs::create_dir_all(sd.join(d)).unwrap();
            std::fs::write(sd.join(d).join("x.pdf"), "%PDF-1.4").unwrap();
        }
        std::fs::write(sd.join("note.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&f.root, sd.join("link")).unwrap();
        let ctx = Ctx { opencarrel: Some(oc), ..f.ctx.clone() };
        (ctx, std::fs::canonicalize(sd).unwrap())
    }

    /// Shelf/ の自動の一覧: 直下のフォルダだけ（隠し・_ 始まり・symlink・ファイルは出ない）・履歴と重複しない・known が通る・未設定 / 見えないなら今と同じ
    #[test]
    fn status_lists_shelf_dir_folders() {
        let f = fix("auto");
        let (mut ctx, sd) = with_shelf_dir(&f);
        let a = sd.join("教科書").to_string_lossy().into_owned();
        let b = sd.join("雑誌").to_string_lossy().into_owned();
        assert_eq!(ctx.auto_roots(), vec![a.clone(), b.clone()]);
        let roots = |ctx: &Ctx| -> Vec<(String, bool)> {
            status(ctx, &json!({})).unwrap()["shelves"].as_array().unwrap().iter().map(|r| (r["root"].as_str().unwrap().to_string(), r["auto"].as_bool().unwrap())).collect()
        };
        assert_eq!(roots(&ctx), vec![(f.root.clone(), false), (a.clone(), true), (b.clone(), true)]);
        assert!(ctx.known(&a).is_ok() && ctx.known(&b).is_ok());
        for bad in [sd.join(".hidden"), sd.join("_tmp"), sd.join("link"), sd.join("note.txt"), sd.join("教科書/sub"), sd.clone()] {
            assert!(ctx.known(&bad.to_string_lossy()).is_err(), "{bad:?}");
        }
        // 走査もできる（履歴に無くても）
        assert_eq!(list(&ctx, &json!({"root": a})).unwrap()["tree"]["totalBooks"], 1);
        // 開いた（履歴に入った）棚は 1 行だけ・auto のまま
        touch(&mut ctx.workspaces, &a, 900);
        assert_eq!(roots(&ctx), vec![(a.clone(), true), (f.root.clone(), false), (b.clone(), true)]);
        // フォルダを消すと消える（開いた事の無い棚）
        std::fs::remove_dir_all(sd.join("雑誌")).unwrap();
        assert_eq!(roots(&ctx), vec![(a.clone(), true), (f.root.clone(), false)]);
        assert!(ctx.known(&b).is_err());
        // 未設定・見えない = 今と同じ
        for oc in [None, Some(f.base.join("nope")), Some(std::path::PathBuf::from("rel/OpenCarrel"))] {
            let c = Ctx { opencarrel: oc, ..ctx.clone() };
            assert_eq!(roots(&c), vec![(a.clone(), false), (f.root.clone(), false)]);
        }
    }

    /// 自動の棚の判定は auto_roots の綴りと完全一致だけ: 末尾 `/`（lstat が symlink を辿る）・`/./`・`//`・NFD・symlink の別の綴りは
    /// known を通らず、set_opts も履歴に別の鍵を書かない
    #[test]
    fn auto_shelf_needs_the_exact_spelling() {
        use unicode_normalization::UnicodeNormalization;
        let f = fix("autospell");
        let (ctx, sd) = with_shelf_dir(&f);
        let s = sd.to_string_lossy().into_owned();
        let db = Db::open_in_memory().unwrap();
        db.set_setting(super::super::OPENCARREL_ROOT, &ctx.opencarrel.as_ref().unwrap().to_string_lossy()).unwrap();
        std::fs::create_dir_all(sd.join("ガイド")).unwrap();
        std::fs::write(sd.join("ガイド/x.pdf"), "%PDF-1.4").unwrap();
        let nfd: String = format!("{s}/ガイド").nfd().collect();
        assert_ne!(nfd, format!("{s}/ガイド"));
        assert!(ctx.known(&format!("{s}/ガイド")).is_ok());
        for bad in [format!("{s}/link/"), format!("{s}/link"), format!("{s}/教科書/"), format!("{s}/./教科書"), format!("{s}//教科書"), nfd] {
            assert!(ctx.known(&bad).is_err(), "{bad:?} が通った");
            assert!(set_opts(&db, &json!({"root": bad, "collapse_single": true})).is_err(), "{bad:?} を set_opts が書いた");
            assert!(set_keep_local(&db, &ctx, &bad, true).is_err(), "{bad:?} を keep_local で書いた");
        }
        assert!(db.setting(KEY).unwrap().is_none(), "履歴に別の鍵が書かれた: {:?}", db.setting(KEY).unwrap());
        assert!(ctx.known(&format!("{s}/教科書")).is_ok());
    }

    /// 自動の一覧の棚は履歴の上限 10 に数えない・押し出さない・押し出されない
    #[test]
    fn auto_shelves_do_not_push_out_history() {
        let f = fix("autocap");
        let (ctx, sd) = with_shelf_dir(&f);
        let auto = ctx.auto_roots();
        let mut m = super::super::Map::new();
        for i in 0..super::super::MAX {
            super::super::touch_with(&mut m, &format!("/h{i}"), 10 + i as i64, &auto);
        }
        let a = sd.join("教科書").to_string_lossy().into_owned();
        assert!(super::super::touch_with(&mut m, &a, 100, &auto).is_empty(), "開いても押し出さない");
        assert_eq!(m.len(), super::super::MAX + 1);
        assert_eq!(m[&a]["last_used"], 100);
        let ev = super::super::touch_with(&mut m, "/new", 200, &auto);
        assert_eq!(ev, vec!["/h0".to_string()], "押し出すのは履歴だけ");
        assert!(m.contains_key(&a), "自動の棚は押し出されない");
    }

    /// set_opts: 自動の一覧の棚（履歴に無い）にも書ける = 項目を作る（last_used 0）
    #[test]
    fn set_opts_on_auto_shelf() {
        let f = fix("autoopts");
        let (ctx, sd) = with_shelf_dir(&f);
        let db = Db::open_in_memory().unwrap();
        db.set_setting(super::super::OPENCARREL_ROOT, &ctx.opencarrel.as_ref().unwrap().to_string_lossy()).unwrap();
        let a = sd.join("雑誌").to_string_lossy().into_owned();
        set_opts(&db, &json!({"root": a, "collapse_single": true})).unwrap();
        assert_eq!(raw(&db, &a), json!({"last_used": 0, "collapse_single": true}));
        assert!(set_opts(&db, &json!({"root": sd.join(".hidden").to_string_lossy(), "collapse_single": true})).is_err());
    }

    /// keep_local: 書く / 消す・自動の一覧の棚は項目を作る・知らない root は書かない・status に出る
    #[test]
    fn set_keep_local_writes_the_flag() {
        let f = fix("keep");
        let (ctx, sd) = with_shelf_dir(&f);
        let db = Db::open_in_memory().unwrap();
        db.set_setting(KEY, &workspaces::serialize(&ctx.workspaces)).unwrap();
        set_keep_local(&db, &ctx, &f.root, true).unwrap();
        assert_eq!(raw(&db, &f.root)["keep_local"], true);
        set_keep_local(&db, &ctx, &f.root, false).unwrap();
        assert!(raw(&db, &f.root).get("keep_local").is_none());
        let a = sd.join("教科書").to_string_lossy().into_owned();
        set_keep_local(&db, &ctx, &a, false).unwrap();
        assert!(raw(&db, &a).is_null(), "切は項目を作らない");
        set_keep_local(&db, &ctx, &a, true).unwrap();
        assert_eq!(raw(&db, &a), json!({"last_used": 0, "collapse_single": false, "keep_local": true}));
        let before = db.setting(KEY).unwrap();
        assert!(set_keep_local(&db, &ctx, "/nope", true).is_err());
        assert_eq!(db.setting(KEY).unwrap(), before);
        let c = Ctx { workspaces: workspaces::parse_for(KEY, before.as_deref()).unwrap(), ..ctx.clone() };
        let rows = status(&c, &json!({})).unwrap();
        let row = rows["shelves"].as_array().unwrap().iter().find(|r| r["root"] == a).unwrap().clone();
        assert_eq!((row["keep_local"].clone(), row["auto"].clone()), (json!(true), json!(true)));
        assert_eq!(rows["shelves"].as_array().unwrap().iter().filter(|r| r["root"] == a).count(), 1);
    }
}
