//! 蔵書の同期の照合（手で回す）: `OPENREF_DBSYNC_REAL_A` と `OPENREF_DBSYNC_REAL_B` の 2 つの DB の控えと蔵書の表の射影が一致する。
//! 添付と注釈は、それぞれの置き場の `Library/` の中の物だけを表で比べ、外の物は控えで比べる

mod dbsync_common;
use dbsync_common::*;
use openref_core::{carrel_root, Db};

#[test]
#[ignore]
fn real_projection_matches() {
    let open = |var: &str| {
        let p = std::path::PathBuf::from(std::env::var(var).unwrap());
        // 本番の DB は開かない（開くと版が上がり、前の版のアプリで開けなくなる）
        let prod = std::path::Path::new(&std::env::var("HOME").unwrap()).join("Library/Application Support/OpenRef");
        let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        assert!(!canon.starts_with(&prod) && !p.starts_with(&prod), "本番の場所の DB は開きません: {}", p.display());
        Db::open(&p).unwrap()
    };
    let a = open("OPENREF_DBSYNC_REAL_A");
    let b = open("OPENREF_DBSYNC_REAL_B");
    let lib = |d: &Db| carrel_root::root(d).unwrap().unwrap().join("Library");
    let (sa, sb) = (state_projection(&a), state_projection(&b));
    assert!(sa == sb, "控えが違う\n{}", diff_text(&sa, &sb));
    let (ta, tb) = (table_projection(&a, &lib(&a)), table_projection(&b, &lib(&b)));
    assert!(ta == tb, "表が違う\n{}", diff_text(&ta, &tb));
    for k in ["items", "collections", "tags", "item_tags", "collection_items", "notes", "searches", "attachments", "annotations"] {
        eprintln!("{k}: {}", ta[k].as_array().map(|x| x.len()).unwrap_or(0));
    }
    let n = |d: &Db, sql: &str| d.conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    eprintln!(
        "控え: 物 {} / 項目 {} / Library の外の添付（控えだけ）{}",
        n(&a, "SELECT COUNT(*) FROM sync_obj"),
        n(&a, "SELECT COUNT(*) FROM sync_field"),
        n(&b, "SELECT COUNT(*) FROM sync_field WHERE kind = 'attachment' AND field = 'path' AND value = '\"\"'")
    );
}
