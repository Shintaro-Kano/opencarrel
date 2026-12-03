//! 蔵書の同期: 添付のパス（Library の中だけが相手の表に出る・symlink で外を指すパスを取り込まない・空のパスで既にある行を書き換えない）

mod dbsync_common;
use dbsync_common::*;
use openref_core::dbsync;

/// Library の外の添付は受けた側に行ができず（注釈も）、Library に入ると行ができる
#[test]
fn outside_library_attachment_appears_after_consolidate() {
    let b0 = base("att");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("paper");
    let outside = b0.join("elsewhere/p.pdf");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, b"%PDF").unwrap();
    insert_attachment(&a, &k, "ATTQ2345", &outside);
    let na = openref_core::annotate::NewAnnotation { kind: "highlight".into(), color: None, comment: Some("c".into()), page: Some(1), quote: None, prefix: None, suffix: None, author: "user".into() };
    openref_core::annotate::add_annotation(&a.db, &k, &na).unwrap();
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM attachments"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM annotations"), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_field WHERE kind = 'attachment' AND field = 'path' AND value = '\"\"'"), 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM sync_obj WHERE kind = 'annotation'"), 1);
    // まとめる: A が Library へ移す（クラウドが B にも PDF を運ぶ）
    for m in [&a, &b] {
        std::fs::create_dir_all(m.lib().join("All Papers")).unwrap();
        std::fs::write(m.lib().join("All Papers/p [ATTQ2345].pdf"), b"%PDF").unwrap();
    }
    a.db.conn
        .execute("UPDATE attachments SET path = ?1 WHERE key = 'ATTQ2345'", [a.lib().join("All Papers/p [ATTQ2345].pdf").to_string_lossy()])
        .unwrap();
    settle_all(&[&a, &b]);
    let p: String = b.db.conn.query_row("SELECT path FROM attachments WHERE key = 'ATTQ2345'", [], |r| r.get(0)).unwrap();
    assert_eq!(p, b.lib().join("All Papers/p [ATTQ2345].pdf").to_string_lossy());
    assert_eq!(b.count("SELECT COUNT(*) FROM annotations"), 1, "待っていた注釈も表に出る");
    assert_eq!(dbsync::status(&b.db).unwrap().missing_pdfs, 0);
    assert_same(&[&a, &b]);
    // 空のパスが届いても既にある行は書き換えない（A が Library の外へ繋ぎ直した）
    a.db.conn.execute("UPDATE attachments SET path = ?1 WHERE key = 'ATTQ2345'", [outside.to_string_lossy()]).unwrap();
    settle_all(&[&a, &b]);
    let p2: String = b.db.conn.query_row("SELECT path FROM attachments WHERE key = 'ATTQ2345'", [], |r| r.get(0)).unwrap();
    assert_eq!(p2, p);
    let _ = std::fs::remove_dir_all(&b0);
}

/// symlink で Library の外を指すパスは取り込まない（記録する）。実体がまだ届いていないパスは行を作り、届いていない PDF に数える
#[test]
fn symlink_escape_is_rejected() {
    let b0 = base("symlink");
    let mut a = Mac::new(&b0, "A");
    let b = Mac::new(&b0, "B");
    a.enable();
    b.enable();
    let k = a.new_item("paper");
    std::fs::create_dir_all(a.lib().join("All Papers")).unwrap();
    std::fs::write(a.lib().join("All Papers/evil.pdf"), b"%PDF").unwrap();
    insert_attachment(&a, &k, "ATTE2345", &a.lib().join("All Papers/evil.pdf"));
    insert_attachment(&a, &k, "ATTL2345", &a.lib().join("All Papers/late.pdf"));
    // B の側では同じ名前が Library の外への symlink
    let secret = b0.join("secret.pdf");
    std::fs::write(&secret, b"%PDF").unwrap();
    std::fs::create_dir_all(b.lib().join("All Papers")).unwrap();
    std::os::unix::fs::symlink(&secret, b.lib().join("All Papers/evil.pdf")).unwrap();
    settle_all(&[&a, &b]);
    assert_eq!(b.count("SELECT COUNT(*) FROM attachments WHERE key = 'ATTE2345'"), 0);
    assert!(b.count("SELECT COUNT(*) FROM sync_skipped WHERE file = 'attachment:ATTE2345'") >= 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM attachments WHERE key = 'ATTL2345'"), 1);
    assert_eq!(dbsync::status(&b.db).unwrap().missing_pdfs, 1);
    assert!(!dbsync::inside_library(&b.lib(), &b.lib().join("All Papers/evil.pdf")));
    assert!(dbsync::inside_library(&b.lib(), &b.lib().join("All Papers/late.pdf")));
    assert!(!dbsync::inside_library(&b.lib(), &b.lib().join("All Papers/../../x.pdf")));
    let _ = std::fs::remove_dir_all(&b0);
}
