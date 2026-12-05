//! 共有されたフォルダの置き場: Google Drive の共有されたフォルダのショートカットの実体（`.shortcut-targets-by-id/<項目 ID>/…`）を
//! 選べる（他の隠しフォルダは不可のまま）・表示は項目 ID を出さない・書き込めない共有フォルダでも `Library/` があれば選べる

use openref_core::{carrel_root, wiki, Db};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn home(tag: &str) -> PathBuf {
    let t = std::env::temp_dir().join(format!("openref-share-{tag}-{}-{}", std::process::id(), fastrand::u64(..)));
    std::fs::create_dir_all(&t).unwrap();
    std::fs::canonicalize(&t).unwrap().join("home")
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn drive_shortcut_target_is_allowed_and_other_hidden_folders_are_not() {
    let home = home("shortcut");
    let cs = home.join("Library/CloudStorage/GoogleDrive-someone");
    let id = "1AbCdEfGhIjKlMnOpQrStUvWxYz";
    let target = cs.join(".shortcut-targets-by-id").join(id).join("研究室の共有");
    let root = target.join("OpenCarrel");
    std::fs::create_dir_all(root.join("Library")).unwrap();
    std::fs::create_dir_all(cs.join("My Drive")).unwrap();
    // マイドライブに置かれたショートカット = 実体への symlink
    let link = cs.join("My Drive/研究室の共有");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let check = |p: &Path| wiki::check_root_as(p, &home, None, "OpenCarrel フォルダ");
    assert_eq!(check(&root).unwrap(), root);
    assert_eq!(check(&link.join("OpenCarrel")).unwrap(), root, "symlink は実体で検査して実体を返す");
    assert_eq!(check(&target).unwrap(), target);
    // 項目 ID のフォルダそのもの・ショートカットの入れ物そのものは不可
    assert!(check(&cs.join(".shortcut-targets-by-id").join(id)).is_err());
    assert!(check(&cs.join(".shortcut-targets-by-id")).is_err());
    // 他の隠しフォルダは不可のまま（ショートカットの実体の中でも）
    for hidden in [".git", ".Trash", ".tmp", ".Encrypted", ".obsidian"] {
        let d = root.join(hidden);
        std::fs::create_dir_all(&d).unwrap();
        assert!(check(&d).is_err(), "{hidden} を通した");
        let d = cs.join(hidden).join("x");
        std::fs::create_dir_all(&d).unwrap();
        assert!(check(&d).is_err(), "{hidden} を通した");
    }
    // 項目 ID が `.` で始まる・会社のフォルダが `.` で始まる形は不可
    let d = cs.join(".shortcut-targets-by-id/.hidden/x");
    std::fs::create_dir_all(&d).unwrap();
    assert!(check(&d).is_err());
    let d = home.join("Library/CloudStorage/.GoogleDrive-x/.shortcut-targets-by-id/abc/x");
    std::fs::create_dir_all(&d).unwrap();
    assert!(check(&d).is_err());
    // 名前だけ同じ隠しフォルダが CloudStorage の外にあっても不可
    let d = home.join("Documents/.shortcut-targets-by-id/abc/x/y");
    std::fs::create_dir_all(&d).unwrap();
    assert!(check(&d).is_err());
    // 表示は「会社/共有されたフォルダ/…」（項目 ID・アカウント名を出さない）
    assert_eq!(carrel_root::display_path(&root, &home), "GoogleDrive/研究室の共有/OpenCarrel");
    assert_eq!(carrel_root::display_path(&root.join("Library/All Papers"), &home), "GoogleDrive/研究室の共有/OpenCarrel/Library/All Papers");
    assert_eq!(carrel_root::display_path(&cs.join("My Drive/OpenCarrel"), &home), "GoogleDrive/My Drive/OpenCarrel");
}

#[test]
fn readonly_shared_folder_can_be_chosen_when_library_exists() {
    let home = home("ro-choose");
    let shared = home.join("Library/CloudStorage/GoogleDrive-someone/.shortcut-targets-by-id/abc123/共有");
    let root = shared.join("OpenCarrel");
    std::fs::create_dir_all(root.join("Library/_sync")).unwrap();
    std::fs::write(root.join("Library/_sync/format.json"), r#"{"format":2,"read_min":1,"write_min":1}"#).unwrap();
    // 読むだけの共有 = 中に作れない
    chmod(&root.join("Library"), 0o555);
    chmod(&root, 0o555);
    let db = Db::open(&home.parent().unwrap().join("app/openref.sqlite")).unwrap();
    let r = carrel_root::choose(|| Ok(&db), &root, &home);
    chmod(&root, 0o755);
    chmod(&root.join("Library"), 0o755);
    let c = r.expect("書き込めない共有フォルダを選べない");
    assert_eq!(c.root, root);
    assert!(matches!(c.mark, carrel_root::MarkState::Missing), "{:?}", c.mark);
    assert_eq!(db.setting(carrel_root::KEY_ROOT).unwrap().as_deref(), Some(root.to_str().unwrap()));
    // `Library/` が無い書き込めないフォルダは断る
    let empty = shared.join("空");
    std::fs::create_dir_all(&empty).unwrap();
    chmod(&empty, 0o555);
    let r = carrel_root::choose(|| Ok(&db), &empty, &home);
    chmod(&empty, 0o755);
    assert!(r.is_err(), "Library の無い書き込めないフォルダを選べた");
}
