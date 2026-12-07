use openref_core::{dbsync, Db};
use std::{path::PathBuf, process::Command};

/// 読むだけで繋いだ空の蔵書（同期の口を直に閉じる）。子プロセスの HOME も一時フォルダに・OPENREF_EMAIL は外す
struct Scratch {
    base: PathBuf,
    db: PathBuf,
}
impl Scratch {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!("openref-cli-readonly-{}-{}", std::process::id(), openref_core::keys::new_key()));
        std::fs::create_dir_all(base.join("app")).unwrap();
        let db = base.join("app/openref.sqlite");
        Db::open(&db).unwrap().conn.execute_batch("UPDATE sync_gate SET enabled = 1, readonly = 1 WHERE id = 1").unwrap();
        Self { base, db }
    }
    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_openref"))
            .env("HOME", &self.base)
            .env("OPENREF_DB", &self.db)
            .env_remove("OPENREF_EMAIL")
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .output()
            .unwrap()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// 蔵書を変える 4 コマンドは、resolver や PDF の取得に出る前に読むだけの断りで非 0 終了する（stdout には何も出さない・何も書かない）
#[test]
fn readonly_library_refuses_before_network() {
    let s = Scratch::new();
    let pdf = s.base.join("x.pdf");
    std::fs::write(&pdf, "%PDF-1.4").unwrap();
    let pdf = pdf.to_string_lossy().into_owned();
    for args in [
        // 識別子として読めない語 = 断りが無くても resolver に出ない（「解釈できません」で落ちる）
        vec!["add", "liver"],
        vec!["fetch-pdf", "--missing"],
        vec!["refresh", "--all"],
        vec!["import", "pdf", pdf.as_str()],
    ] {
        let out = s.run(&args);
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!out.status.success(), "{args:?} は非 0 で終わる: stdout={stdout} stderr={stderr}");
        assert!(stderr.contains(dbsync::READONLY_MSG), "{args:?} は読むだけの断り: stderr={stderr}");
        assert!(!stderr.contains("resolving"), "{args:?} は resolver に出ない: stderr={stderr}");
        assert!(stdout.is_empty(), "{args:?}: stdout={stdout}");
    }
    let db = Db::open(&s.db).unwrap();
    let n: i64 = db.conn.query_row("SELECT count(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
