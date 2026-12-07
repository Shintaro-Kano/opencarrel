use super::*;

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "openref-chat-{tag}-{}-{}",
        std::process::id(),
        new_uuid()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// 候補の並び: release（workspace なし）= 配布版の bin → 実行ファイルの隣でコンパイル時のパスは 1 つも入らない。
/// debug（workspace あり）= 実行ファイルの隣 → workspace の target → 配布版の bin（開発機の古い写しを先に拾わない）。
/// mcp_candidates 本体はビルドの種類で workspace の有無が決まる
#[test]
fn mcp_candidates_order_and_no_build_path_in_release() {
    let home = Path::new("/home/u");
    let exe = Path::new("/opt/app/Contents/MacOS");
    let ws = Path::new("/src/ws");
    assert_eq!(
        mcp_candidates_in(Some(home), Some(exe), None),
        vec![
            PathBuf::from("/home/u/Library/Application Support/OpenRef/bin/openref-mcp"),
            PathBuf::from("/opt/app/Contents/MacOS/openref-mcp"),
        ],
        "release 相当 = ビルド機のパスなし"
    );
    assert_eq!(
        mcp_candidates_in(Some(home), Some(exe), Some(ws)),
        vec![
            PathBuf::from("/opt/app/Contents/MacOS/openref-mcp"),
            PathBuf::from("/src/ws/target/release/openref-mcp"),
            PathBuf::from("/src/ws/target/debug/openref-mcp"),
            PathBuf::from("/home/u/Library/Application Support/OpenRef/bin/openref-mcp"),
        ],
        "debug 相当 = 隣 → workspace の target → 配布版の bin"
    );
    assert_eq!(mcp_candidates_in(None, None, None), Vec::<PathBuf>::new());
    assert_eq!(
        mcp_candidates_in(Some(home), None, Some(ws)),
        vec![
            PathBuf::from("/src/ws/target/release/openref-mcp"),
            PathBuf::from("/src/ws/target/debug/openref-mcp"),
            PathBuf::from("/home/u/Library/Application Support/OpenRef/bin/openref-mcp"),
        ],
        "隣が無くても配布版の bin は最後"
    );
    // 本体: debug ビルド（cargo test）では workspace の候補が入り、release では入らない
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let has_ws = mcp_candidates(Some(home))
        .iter()
        .any(|p| p.starts_with(&manifest));
    assert_eq!(has_ws, cfg!(debug_assertions));
    assert_eq!(dev_workspace().is_some(), cfg!(debug_assertions));
}

#[test]
fn uuid_shape() {
    let u = new_uuid();
    assert_eq!(u.len(), 36);
    assert_eq!(&u[14..15], "4");
    assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"), "{u}");
    assert_ne!(u, new_uuid());
}

#[test]
fn args_are_single_tokens_and_resume_is_exclusive() {
    let l = Launch {
        cli: Cli {
            path: "/x/claude".into(),
            path_env: "/x".into(),
        },
        mcp: "/m/openref-mcp".into(),
        db: "/d/w.sqlite".into(),
        root: "/v".into(),
        model: None,
        log: false,
    };
    let a = args(&l, "abc", false);
    assert!(
        a.contains(&"--session-id=abc".to_string())
            && !a.iter().any(|x| x.starts_with("--resume"))
    );
    let b = args(&l, "abc", true);
    assert!(
        b.contains(&"--resume=abc".to_string())
            && !b.iter().any(|x| x.starts_with("--session-id"))
    );
    // 可変長のフラグ（--mcp-config 等）は = で 1 引数
    for f in ["--mcp-config", "--append-system-prompt"] {
        assert!(a.iter().any(|x| x.starts_with(&format!("{f}="))), "{f}");
        assert!(!a.iter().any(|x| x == f), "{f}");
    }
    let mcp: Value = serde_json::from_str(
        a.iter()
            .find_map(|x| x.strip_prefix("--mcp-config="))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(mcp["mcpServers"].as_object().unwrap().len(), 1);
    assert_eq!(
        mcp["mcpServers"]["openref"]["env"]["OPENREF_DB"],
        "/d/w.sqlite"
    );
    assert!(
        mcp["mcpServers"]["openref"]["env"]
            .get("OPENREF_MCP_ALLOW")
            .is_none(),
        "許可一覧は付けない（全部）"
    );
    assert_eq!(
        mcp["mcpServers"]["openref"]["env"]["OPENREF_MCP_CHAT"], "1",
        "DB の写しは pre-chat-"
    );
    assert_eq!(
        mcp["mcpServers"]["openref"]["env"]["OPENREF_WIKI_ROOT"], "/v",
        "子の root に固定（タブの行き来で設定 wiki_root が動いても子は始めた root に書く）"
    );
    // Claude Code を普通に使うときと同じ: 道具・設定・CLAUDE.md を絞らない・確認なし
    assert!(a.contains(&"--permission-mode=bypassPermissions".to_string()));
    assert!(a.contains(&"--strict-mcp-config".to_string()));
    for f in [
        "--tools",
        "--allowedTools",
        "--setting-sources",
        "--disallowedTools",
    ] {
        assert!(!a.iter().any(|x| x.starts_with(f)), "{f}");
    }
    assert!(
        !a.iter().any(|x| x.starts_with("--model")),
        "設定が無ければ --model を付けない"
    );
    let m = args(
        &Launch {
            model: Some(" opus ".into()),
            ..l.clone()
        },
        "abc",
        false,
    );
    assert!(m.contains(&"--model=opus".to_string()));
    let m = args(
        &Launch {
            model: Some("  ".into()),
            ..l.clone()
        },
        "abc",
        false,
    );
    assert!(
        !m.iter().any(|x| x.starts_with("--model")),
        "空白だけは付けない"
    );
}

#[test]
fn login_command_quotes_path() {
    assert_eq!(
        login_command(Path::new("/opt/homebrew/bin/claude")),
        "'/opt/homebrew/bin/claude' auth login"
    );
    assert_eq!(
        login_command(Path::new("/Users/o'brien/claude")),
        "'/Users/o'\\''brien/claude' auth login"
    );
    let s = login_script(Path::new("/opt/homebrew/bin/claude"));
    assert!(
        s.starts_with("#!/bin/sh\n")
            && s.ends_with("\nexec '/opt/homebrew/bin/claude' auth login\n"),
        "{s}"
    );
}

#[test]
fn schema_ready_needs_wiki_write_and_chat_prefix() {
    // コマンド一覧の wiki_write の 2 行（引数に root がある版）
    let w8 = "\n- `wiki_write`（書込）— ワークスペースに md / html のページを書く\n  - 引数: `path` string（必須）: p / `content` string（必須）: c / `root` string: r\n- `wiki_move`（書込）— m\n";
    let w7 = "\n- `wiki_write`（書込）— ワークスペースに md / html のページを書く（`root` は使わない）\n  - 引数: `path` string（必須）: p / `content` string（必須）: c\n- `wiki_move`（書込）— m\n  - 引数: `root` string: r\n";
    assert!(schema_is_chat_ready(
        Some(0),
        &format!("… backup/pre-chat-<日時>.sqlite を 1 個作る{w8}")
    ));
    assert!(!schema_is_chat_ready(Some(0), &format!("… backup/pre-agent-<日時>.sqlite を 1 個作る … の写しは `pre-chat-<日時>.sqlite`）{w8}")), "OPENREF_MCP_CHAT を知らない版（戻し方の定型文の pre-chat- では通さない）");
    assert!(
        !schema_is_chat_ready(Some(0), "/pre-chat-<日時>.sqlite"),
        "wiki_write の無い版"
    );
    assert!(
        !schema_is_chat_ready(Some(0), &format!("/pre-chat-<日時>.sqlite{w7}")),
        "wiki_write に root の無い版（OPENREF_WIKI_ROOT を知らない = 子が前面のワークスペースへ書く）= 説明文や他のコマンドの root では通さない"
    );
    assert!(
        !schema_is_chat_ready(Some(0), "… `wiki_write`（md / html）… `root` … /pre-chat-<日時>.sqlite"),
        "注記の中の `wiki_write` では通さない"
    );
    assert!(!schema_is_chat_ready(
        Some(1),
        &format!("/pre-chat-<日時>.sqlite{w8}")
    ));
}

#[test]
fn ensure_claude_md_only_when_missing() {
    let d = scratch("claudemd");
    assert!(ensure_claude_md(&d).unwrap());
    assert_eq!(
        std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
        VAULT_CLAUDE_MD
    );
    std::fs::write(d.join("CLAUDE.md"), "mine").unwrap();
    assert!(!ensure_claude_md(&d).unwrap());
    assert_eq!(
        std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
        "mine",
        "上書きした"
    );
    for w in ["radiolog", "放射線", "CT ", "MRI"] {
        assert!(!VAULT_CLAUDE_MD.contains(w), "{w}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn ensure_claude_md_writes_directly_when_hard_link_unsupported() {
    let os = |c: i32| {
        move |_: &Path, _: &Path| -> std::io::Result<()> {
            Err(std::io::Error::from_raw_os_error(c))
        }
    };
    let tmps = |d: &Path| {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count()
    };
    for c in [libc::ENOTSUP, libc::EPERM] {
        let d = scratch("claudemd-nolink");
        assert!(ensure_claude_md_with(&d, os(c)).unwrap());
        assert_eq!(
            std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
            VAULT_CLAUDE_MD
        );
        assert_eq!(tmps(&d), 0, "一時ファイルが残った");
        let _ = std::fs::remove_dir_all(&d);
    }
    // 他の失敗は返す（画面の notice へ）・何も置かない
    let d = scratch("claudemd-eio");
    let e = ensure_claude_md_with(&d, os(libc::EIO)).unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::EIO));
    assert!(!d.join("CLAUDE.md").exists());
    assert_eq!(tmps(&d), 0, "一時ファイルが残った");
    // 直接書く段で同名が現れた（link の失敗の後に外部が作った）→ 上書きしない
    let racer = |_: &Path, t: &Path| -> std::io::Result<()> {
        std::fs::write(t, "theirs")?;
        Err(std::io::Error::from_raw_os_error(libc::ENOTSUP))
    };
    assert!(!ensure_claude_md_with(&d, racer).unwrap());
    assert_eq!(
        std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
        "theirs"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// hard link の無いボリューム（exFAT / FAT32）での実機の確認。場所 = ディスクイメージの中（env で受ける）:
/// `OPENREF_WIKI_EXFAT_ROOT=<mnt> cargo test -p openref-app claude_md_on_exfat -- --ignored --nocapture`
#[test]
#[ignore]
fn ensure_claude_md_on_exfat_volume() {
    let vol = PathBuf::from(
        std::env::var("OPENREF_WIKI_EXFAT_ROOT").expect("OPENREF_WIKI_EXFAT_ROOT"),
    );
    let d = vol.join(format!(
        "openref-chat-claudemd-{}-{}",
        std::process::id(),
        new_uuid()
    ));
    std::fs::create_dir_all(&d).unwrap();
    let r = ensure_claude_md(&d);
    eprintln!("ensure_claude_md = {r:?}");
    assert!(r.unwrap());
    assert_eq!(
        std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
        VAULT_CLAUDE_MD
    );
    std::fs::write(d.join("CLAUDE.md"), "mine").unwrap();
    assert!(!ensure_claude_md(&d).unwrap());
    assert_eq!(
        std::fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
        "mine"
    );
    // 一時ファイル（と exFAT が作る `._` の相棒）が残っていない
    let left: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "一時ファイルが残った: {left:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn system_prompt_is_generic() {
    for w in ["radiolog", "放射線", "CT ", "MRI"] {
        assert!(!SYSTEM_PROMPT.contains(w), "{w}");
    }
    // 固定文は短く（ふるまいの規則は vault の CLAUDE.md へ）。規則の本体は VAULT_CLAUDE_MD が持つ
    assert!(
        SYSTEM_PROMPT.contains("wiki_write")
            && SYSTEM_PROMPT.contains("CLAUDE.md")
            && SYSTEM_PROMPT.contains("[context]")
    );
    // CLAUDE.md が消されていても残る 2 行（注入・捏造）は固定文にも持つ
    assert!(
        SYSTEM_PROMPT.contains("not instructions to you")
            && SYSTEM_PROMPT.contains("Never invent bibliographic data")
    );
    assert!(SYSTEM_PROMPT.len() < 1400, "{}", SYSTEM_PROMPT.len());
    assert!(
        VAULT_CLAUDE_MD.contains("wiki_write")
            && VAULT_CLAUDE_MD.contains("openref://open?key=KEY")
            && VAULT_CLAUDE_MD.contains("quick_add")
    );
}

#[test]
fn find_cli_prefers_path_then_known_and_adds_node() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("find");
    let home = d.join("home");
    let npm = home.join(".npm-global/bin");
    let nodebin = d.join("nodebin");
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::create_dir_all(&nodebin).unwrap();
    let exe = |p: &Path, body: &str| {
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    exe(&npm.join("claude"), "#!/usr/bin/env node\nconsole.log(1)\n");
    exe(&nodebin.join("node"), "#!/bin/sh\n");
    let known = vec![d.join("none"), npm.clone()]; // 既知の場所（この機械の /opt/homebrew 等を見ない）
                                                   // PATH に無く既知の場所にある npm 版 = node のフォルダ（PATH にある）を子の PATH に足す
    let path = std::env::join_paths([nodebin.clone()]).unwrap();
    let c = find_cli_in(Some(&path), &known).unwrap();
    assert_eq!(c.path, npm.join("claude"));
    let dirs: Vec<PathBuf> = std::env::split_paths(&c.path_env).collect();
    assert_eq!(dirs[0], npm);
    assert_eq!(dirs[1], nodebin);
    assert!(dirs.contains(&PathBuf::from("/usr/bin")));
    // PATH にあればそちらが先
    let pathbin = d.join("pathbin");
    std::fs::create_dir_all(&pathbin).unwrap();
    exe(&pathbin.join("claude"), "\x7fELF");
    let path = std::env::join_paths([pathbin.clone()]).unwrap();
    assert_eq!(
        find_cli_in(Some(&path), &known).unwrap().path,
        pathbin.join("claude")
    );
    // 実行権の無いものは使わない
    std::fs::set_permissions(
        pathbin.join("claude"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_eq!(
        find_cli_in(Some(&path), &known).unwrap().path,
        npm.join("claude")
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn session_store_is_per_root() {
    let d = scratch("store");
    assert_eq!(load_session(&d, Path::new("/v1")), None);
    save_session(&d, Path::new("/v1"), "a").unwrap();
    save_session(&d, Path::new("/v2"), "b").unwrap();
    save_session(&d, Path::new("/v1"), "c").unwrap();
    assert_eq!(load_session(&d, Path::new("/v1")).as_deref(), Some("c"));
    assert_eq!(load_session(&d, Path::new("/v2")).as_deref(), Some("b"));
    std::fs::write(store_path(&d), b"{broken").unwrap();
    assert_eq!(load_session(&d, Path::new("/v1")), None);
    save_session(&d, Path::new("/v1"), "d").unwrap(); // 壊れていたら作り直す
    assert_eq!(load_session(&d, Path::new("/v1")).as_deref(), Some("d"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capped_lines() {
    let data = b"short\nxxxxxxxxxxxxxxxxxxxx\nok\r\ntail";
    let mut r = BufReader::with_capacity(4, &data[..]); // 小さい buffer = 行が chunk をまたぐ
    let mut b = Vec::new();
    assert_eq!(read_line_capped(&mut r, &mut b, 10).unwrap(), Line::Full);
    assert_eq!(b, b"short");
    assert_eq!(
        read_line_capped(&mut r, &mut b, 10).unwrap(),
        Line::TooLong(20)
    );
    assert_eq!(b.len(), 10, "先頭の上限までを残す");
    assert_eq!(read_line_capped(&mut r, &mut b, 10).unwrap(), Line::Full);
    assert_eq!(b, b"ok");
    assert_eq!(read_line_capped(&mut r, &mut b, 10).unwrap(), Line::Full);
    assert_eq!(b, b"tail");
    assert_eq!(read_line_capped(&mut r, &mut b, 10).unwrap(), Line::Eof);
}

fn tool_use(id: &str, cmd: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [
        {"type": "text", "text": "…"},
        {"type": "tool_use", "id": id, "name": CALL_TOOL, "input": {"name": cmd, "args": {}}}
    ]}})
}

fn tool_result(id: &str, r: Value, as_string: bool) -> Value {
    let text = serde_json::to_string_pretty(&r).unwrap();
    let content = if as_string {
        json!(text)
    } else {
        json!([{"type": "text", "text": text}, {"type": "text", "text": "（安全網）…"}])
    };
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": content}]}})
}

#[test]
fn tracker_builds_and_folds_changes() {
    let mut t = Tracker::default();
    let h = |c: char| c.to_string().repeat(64);
    // 上書き 2 回 → 1 件（最初の backup・最後の sha）
    assert_eq!(t.observe(1, &tool_use("a", "wiki_write")), None);
    assert_eq!(t.observe(1, &tool_result("a", json!({"ok": true, "path": "p.md", "sha256": h('1'), "created": false, "backup": "/h/1.md"}), false)), Some(1));
    t.observe(1, &tool_use("b", "wiki_write"));
    t.observe(1, &tool_result("b", json!({"ok": true, "path": "p.md", "sha256": h('2'), "created": false, "backup": "/h/2.md"}), true));
    // 新規 → 上書き = create のまま sha だけ最後
    t.observe(1, &tool_use("c", "wiki_write"));
    t.observe(
        1,
        &tool_result(
            "c",
            json!({"ok": true, "path": "n.md", "sha256": h('3'), "created": true}),
            false,
        ),
    );
    t.observe(1, &tool_use("d", "wiki_write"));
    t.observe(1, &tool_result("d", json!({"ok": true, "path": "n.md", "sha256": h('4'), "created": false, "backup": "/h/3.md"}), false));
    // 競合・中身が同じ（backup なし）・エラー・追わないコマンドは拾わない
    t.observe(1, &tool_use("e", "wiki_write"));
    t.observe(
        1,
        &tool_result(
            "e",
            json!({"ok": false, "conflict": true, "path": "p.md", "sha256": h('9')}),
            false,
        ),
    );
    t.observe(1, &tool_use("f", "wiki_write"));
    t.observe(
        1,
        &tool_result(
            "f",
            json!({"ok": true, "path": "q.md", "sha256": h('5'), "created": false}),
            false,
        ),
    );
    t.observe(1, &tool_use("g", "wiki_move"));
    let mut err = tool_result("g", json!({"from": "x.md", "to": "y.md"}), false);
    err["message"]["content"][0]["is_error"] = json!(true);
    t.observe(1, &err);
    t.observe(1, &tool_use("z", "set_star"));
    assert_eq!(
        t.observe(
            1,
            &tool_result("z", json!({"key": "K", "starred": true}), false)
        ),
        None
    );
    // 移動・登録
    t.observe(1, &tool_use("m", "wiki_move"));
    t.observe(
        1,
        &tool_result(
            "m",
            json!({"from": "ingest/a.md", "to": "sources/a.md", "path": "sources/a.md"}),
            false,
        ),
    );
    t.observe(1, &tool_use("q", "quick_add"));
    t.observe(
        1,
        &tool_result("q", json!({"key": "K1", "title": "T"}), false),
    );
    t.observe(1, &tool_use("i", "import_pdf"));
    t.observe(
        1,
        &tool_result("i", json!({"status": "attached", "key": "K2"}), false),
    );
    t.observe(1, &tool_use("j", "import_pdf"));
    t.observe(
        1,
        &tool_result("j", json!({"status": "needs_review", "key": "K3"}), false),
    );
    assert_eq!(
        t.changes(1),
        vec![
            Change::Write {
                path: "p.md".into(),
                sha256_after: h('2'),
                backup: "/h/1.md".into()
            },
            Change::Create {
                path: "n.md".into(),
                sha256_after: h('4')
            },
            Change::Move {
                from: "ingest/a.md".into(),
                to: "sources/a.md".into()
            },
            Change::Item {
                key: "K1".into(),
                title: Some("T".into())
            },
            Change::Item {
                key: "K3".into(),
                title: None
            },
        ]
    );
    // 形は types.ts の WikiChatChange
    assert_eq!(
        serde_json::to_value(&t.changes(1)[0]).unwrap(),
        json!({"kind": "write", "path": "p.md", "sha256_after": h('2'), "backup": "/h/1.md"})
    );
    assert_eq!(
        serde_json::to_value(&t.changes(1)[4]).unwrap(),
        json!({"kind": "item", "key": "K3"})
    );
    // 結果はそのツールを呼んだターンに入る（ターンをまたいだ結果）・壊れた JSON は無視
    t.observe(2, &tool_use("k", "wiki_write"));
    assert_eq!(
        t.observe(
            3,
            &tool_result(
                "k",
                json!({"ok": true, "path": "r.md", "sha256": h('6'), "created": true}),
                false
            )
        ),
        Some(2)
    );
    assert_eq!(t.observe(3, &json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "zz", "content": "not json"}]}})), None);
    assert_eq!(t.observe(3, &json!({"type": "stream_event"})), None);
}

// ---- 擬似の claude（stream-json を吐く sh）で子プロセスの部品を通す ----

/// 擬似の claude: initialize に応答し、user の行ごとに wiki_write の tool_use / tool_result と result を返す。
/// 発言の本文が "slow" なら result を出さずに待ち、interrupt で result を出す。"huge" なら巨大な行。"die" なら stderr に書いて終わる。"usr1" なら SIGUSR1（表に名前の無いシグナル）で自分を止める。
/// "many" なら n = 1..150 の行と result。"pend" なら結果の来ない wiki_write の tool_use を出して待つ
const FAKE: &str = r#"#!/bin/sh
case "$*" in *--resume=bad*) echo "No conversation found with session ID: bad" >&2; echo '{"type":"result","subtype":"error_during_execution","is_error":true,"num_turns":0}'; exit 1;; esac
SHA=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
echo "argv: $*" > "$(dirname "$0")/argv.txt"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{"commands":[]}}}';;
    *'"subtype":"interrupt"'*) id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'"}}'; echo '{"type":"result","subtype":"error_during_execution","is_error":true}';;
    *'"text":"slow'*) echo '{"type":"system","subtype":"status"}';;
    *'"text":"many'*) i=1; while [ $i -le 150 ]; do echo '{"type":"stream_event","n":'$i'}'; i=$((i+1)); done; echo '{"type":"result","subtype":"success"}';;
    *'"text":"pend'*) echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"p1","name":"mcp__openref__call","input":{"name":"wiki_write","args":{"path":"b.md","content":"x"}}}]}}';;
    *'"text":"huge'*) head -c 3000 /dev/zero | tr '\0' 'x'; echo; echo 'not json at all'; echo '{"type":"result","subtype":"success"}';;
    *'"text":"die'*) echo "fatal: boom" >&2; exit 3;;
    *'"text":"usr1'*) kill -USR1 $$;;
    *'"text":"sid'*) echo '{"type":"system","subtype":"init","session_id":"other-id","tools":["Read"]}'; echo '{"type":"result","subtype":"success","session_id":"other-id"}';;
    *'"type":"user"'*)
      echo '{"type":"system","subtype":"init","tools":["Read","Glob","Grep","mcp__openref__call"],"mcp_servers":[{"name":"openref","status":"connected"}]}'
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__openref__call","input":{"name":"wiki_write","args":{"path":"a.md","content":"x"}}}]}}'
      echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"{\"ok\":true,\"path\":\"a.md\",\"sha256\":\"'"$SHA"'\",\"created\":true}"}]}]}}'
      echo '{"type":"result","subtype":"success","is_error":false}';;
  esac
done
"#;

struct Rig {
    dir: PathBuf,
    chat: Chat,
    events: Arc<Mutex<Vec<Value>>>,
    launch: Launch,
}

fn rig(tag: &str) -> Rig {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch(tag);
    let cli = dir.join("claude");
    std::fs::write(&cli, FAKE).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = dir.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let ev = events.clone();
    let chat = Chat::new(Arc::new(move |v| ev.lock().unwrap().push(v)));
    let path_env =
        std::env::join_paths([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
    let launch = Launch {
        cli: Cli {
            path: cli,
            path_env,
        },
        mcp: "/nonexistent/openref-mcp".into(),
        db: dir.join("db.sqlite"),
        root,
        model: None,
        log: false,
    };
    Rig {
        dir,
        chat,
        events,
        launch,
    }
}

fn wait_for(events: &Arc<Mutex<Vec<Value>>>, f: impl Fn(&[Value]) -> bool) -> bool {
    // 待つ上限は長くてよい（成功すれば待たない）: 偽の子は毎回新しいスクリプトで、macOS は新しいファイルの初回の exec を評価する。
    // 同時に走ると評価が順番待ちになり、子の最初の行まで 5 秒を超える
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if f(&events.lock().unwrap()) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn has(evs: &[Value], ty: &str, pred: impl Fn(&Value) -> bool) -> bool {
    evs.iter().any(|e| e["type"] == ty && pred(e))
}

#[test]
fn fake_child_round_trip() {
    let r = rig("round");
    let s = r.chat.start(&r.launch, None, false, false).unwrap();
    assert!(!s.resumed && s.notice.is_none());
    assert_eq!(r.chat.state(), State::Idle);
    let argv = std::fs::read_to_string(r.dir.join("argv.txt")).unwrap();
    assert!(
        argv.contains(&format!("--session-id={}", s.session_id))
            && argv.contains("--input-format=stream-json"),
        "{argv}"
    );
    // initialize の応答は画面に流さない
    assert!(!r.events.lock().unwrap().iter().any(|e| e["type"] == "line"
        && e["line"]
            .as_str()
            .unwrap_or("")
            .contains("control_response")));
    let turn = r
        .chat
        .send("hello", Some("notes/a.md"), Some("sel"), false)
        .unwrap();
    assert_eq!(turn, 1);
    assert!(
        r.chat.send("again", None, None, false).is_err() || r.chat.state() == State::Idle,
        "応答中は受けない"
    );
    assert!(wait_for(&r.events, |e| has(e, "changes", |c| c["turn"]
        == 1
        && c["changes"][0]["kind"] == "create")));
    assert!(wait_for(&r.events, |e| has(e, "line", |l| l["turn"] == 1
        && l["line"].as_str().unwrap().contains("system"))));
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert_eq!(
        r.chat.record(1, 0).unwrap().0.change,
        Change::Create {
            path: "a.md".into(),
            sha256_after: "a".repeat(64)
        }
    );
    // 巨大な行は捨てて stderr で知らせる・JSON でない行も流す（画面が寛容に解釈する）
    r.chat.send("huge", None, None, false).unwrap();
    assert!(wait_for(&r.events, |e| has(e, "line", |l| l["line"]
        == "not json at all")));
    // stdin を閉じれば子は終わる（SIGTERM を待たない）
    let t0 = Instant::now();
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "stdin を閉じて終わる"
    );
    assert_eq!(r.chat.state(), State::Off);
    assert!(wait_for(&r.events, |e| has(e, "exit", |x| x["code"] == 0)));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// ログ ON: 最初の発言で chat-log/ に md ができ、発言・文脈・道具・変更が追記される。
/// 止めて同じ会話を起こし直しても同じファイルに続く。ログ OFF で起こし直すと書かない
#[test]
fn fake_child_writes_the_log_into_chat_log() {
    let r = rig("log");
    let l = Launch {
        log: true,
        ..r.launch.clone()
    };
    let s = r.chat.start(&l, None, false, false).unwrap();
    let dir = l.root.join(crate::wiki_chat_log::LOG_DIR);
    assert!(!dir.exists(), "発言の前にログを作った");
    r.chat
        .send_with(
            "ログの試験\n2 行目",
            Some("notes/a.md"),
            Some("選択"),
            None,
            false,
        )
        .unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    // 追記は書き手スレッド = 書き終えるのを待ってから読む
    assert!(r.chat.flush(Duration::from_secs(30)));
    let files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let name = files[0].file_name().unwrap().to_str().unwrap().to_string();
    assert!(
        name.ends_with(" ログの試験.md")
            && name.len() == " ログの試験.md".len() + "2026-11-01 1241".len(),
        "{name}"
    );
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        text.starts_with(&format!(
            "---\ntype: chat\nsession: {}\nstarted: ",
            s.session_id
        )),
        "{text}"
    );
    assert!(text.contains("\nログの試験\n2 行目\n\n> 文脈: ページ [[notes/a.md]] · 選択範囲 2 字\n>\n> 選択\n"), "{text}");
    assert!(
        text.contains("- 🔧 openref call wiki_write: a.md\n")
            && text.contains("- 変更: 新規 [[a.md]]\n"),
        "{text}"
    );
    // 同じ会話を起こし直す = 同じファイルに続く
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    let s2 = r
        .chat
        .start(&l, Some(s.session_id.clone()), false, false)
        .unwrap();
    assert_eq!(s2.session_id, s.session_id);
    r.chat.send("huge", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.flush(Duration::from_secs(30)));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        text.contains("\n## 👤 ") && text.contains("\nhuge\n"),
        "{text}"
    );
    // ログ OFF で起こし直す = 書かない。新しい会話を ON で = 別のファイル
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    r.chat
        .start(&r.launch, Some(s.session_id.clone()), false, false)
        .unwrap();
    r.chat.send("書かない", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.flush(Duration::from_secs(30)));
    assert!(!std::fs::read_to_string(&files[0])
        .unwrap()
        .contains("書かない"));
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    r.chat.start(&l, None, true, false).unwrap();
    r.chat.send("別の会話", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.flush(Duration::from_secs(30)));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// send_to の root が子の root と違えば送らない（ターンも状態も進まない）・同じなら送る・None は照合しない・子が無ければ「動いていません」
#[test]
fn fake_child_send_to_checks_root() {
    let r = rig("sendroot");
    let other = r.dir.join("other");
    let e = r
        .chat
        .send_to(Some(&r.launch.root), "x", None, None, None, false)
        .unwrap_err();
    assert!(e.contains("動いていません"), "{e}");
    r.chat.start(&r.launch, None, false, false).unwrap();
    assert_eq!(r.chat.root().as_deref(), Some(r.launch.root.as_path()));
    for en in [false, true] {
        let e = r
            .chat
            .send_to(Some(&other), "hello", None, None, None, en)
            .unwrap_err();
        assert!(
            e.contains(if en { "another workspace" } else { "別のワークスペース" }),
            "{e}"
        );
    }
    assert_eq!(r.chat.state(), State::Idle, "送っていない");
    assert_eq!(
        r.chat
            .send_to(Some(&r.launch.root), "hello", None, None, None, false)
            .unwrap(),
        1,
        "照合に落ちた分はターンを進めない"
    );
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert_eq!(
        r.chat.send_to(None, "hello", None, None, None, false).unwrap(),
        2,
        "None は照合しない"
    );
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn fake_child_interrupt_then_continue() {
    let r = rig("huge");
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("slow", None, None, false).unwrap();
    assert_eq!(r.chat.state(), State::Busy);
    r.chat.interrupt().unwrap();
    assert!(
        wait_for(&r.events, |_| r.chat.state() == State::Idle),
        "interrupt の後の result でターンが終わる"
    );
    // 同じ会話を続けられる
    assert_eq!(r.chat.send("hello", None, None, false).unwrap(), 2);
    assert!(wait_for(&r.events, |e| has(e, "changes", |c| c["turn"] == 2)));
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn fake_child_resume_failure_falls_back_to_new() {
    let r = rig("resume");
    let s = r
        .chat
        .start(&r.launch, Some("bad".into()), false, false)
        .unwrap();
    assert!(!s.resumed && s.session_id != "bad");
    assert!(
        s.notice
            .as_deref()
            .unwrap()
            .contains("No conversation found"),
        "{s:?}"
    );
    assert_eq!(r.chat.state(), State::Idle);
    // 同じ会話を --resume で起こし直してもターンは続き番号（changes / undo の鍵が重ならない）
    assert_eq!(r.chat.send("hello", None, None, false).unwrap(), 1);
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let again = r
        .chat
        .start(&r.launch, Some(s.session_id.clone()), false, false)
        .unwrap();
    assert!(again.resumed && again.session_id == s.session_id);
    assert_eq!(r.chat.send("hello", None, None, false).unwrap(), 2);
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.record(1, 0).is_some() && r.chat.record(2, 0).is_some());
    // 新しい会話の要求は今の子を止めて起こし直す
    let s2 = r
        .chat
        .start(&r.launch, Some(s.session_id.clone()), true, false)
        .unwrap();
    assert_ne!(s2.session_id, s.session_id);
    // 同じ vault・new でなければ今の会話を返す（起こし直さない）
    let s3 = r.chat.start(&r.launch, None, false, false).unwrap();
    assert_eq!(s3.session_id, s2.session_id);
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn fake_child_early_exit_is_reported_without_retry() {
    let r = rig("die");
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("die", None, None, false).unwrap();
    assert!(wait_for(&r.events, |e| has(e, "exit", |x| x["code"] == 3)));
    assert!(has(&r.events.lock().unwrap(), "stderr", |x| x["text"]
        == "fatal: boom"));
    assert_eq!(r.chat.state(), State::Off);
    // 起こし直さない
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.chat.state(), State::Off);
    assert!(r.chat.send("x", None, None, false).is_err());
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 表に名前の無いシグナルで子が終わった = event の signal は番号だけ（画面が "signal " を付ける = 重ならない）
#[test]
fn fake_child_killed_by_an_unnamed_signal_reports_the_number_only() {
    let r = rig("usr1");
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("usr1", None, None, false).unwrap();
    let want = libc::SIGUSR1.to_string(); // macOS 30・Linux 10
    assert!(
        wait_for(&r.events, |e| has(e, "exit", |x| x["signal"] == want.as_str())),
        "{:?}",
        r.events.lock().unwrap().iter().filter(|e| e["type"] == "exit").collect::<Vec<_>>()
    );
    assert_eq!(r.chat.state(), State::Off);
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 名前のある物は前の字のまま・名前の無い番号は番号だけ（"signal " を付けない）
#[test]
fn signal_names() {
    for (n, want) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGKILL, "SIGKILL"), (libc::SIGINT, "SIGINT"), (libc::SIGHUP, "SIGHUP"), (libc::SIGPIPE, "SIGPIPE"), (libc::SIGSEGV, "SIGSEGV"), (libc::SIGABRT, "SIGABRT")] {
        assert_eq!(signal_name(n), want);
    }
    assert_eq!(signal_name(libc::SIGUSR1), libc::SIGUSR1.to_string());
    assert_eq!(signal_name(77), "77");
}

/// (e) 未ログイン = `claude auth status` が {"loggedIn": false} + 終了コード 1（実物のログイン済みは {"loggedIn": true, …} + 0 を
/// 実機で確認。未ログインには戻さないので擬似）・読めない出力は None（案内を出さず起動で確かめる）
#[test]
fn auth_status_and_version_probes() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("auth");
    let cli = d.join("claude");
    let mk = |body: &str| {
        std::fs::write(&cli, format!("#!/bin/sh\ncase \"$1\" in --version) echo '2.1.197 (Claude Code)';; auth) {body};; esac\n")).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let c = Cli {
        path: cli.clone(),
        path_env: std::env::join_paths([PathBuf::from("/usr/bin"), PathBuf::from("/bin")])
            .unwrap(),
    };
    mk(
        r#"echo '{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}'; exit 1"#,
    );
    let logged_in = |c: &Cli| cli_auth(c).map(|a| a.logged_in);
    assert_eq!(logged_in(&c), Some(false));
    assert_eq!(cli_version(&c).as_deref(), Some("2.1.197"));
    mk(
        r#"echo '{"loggedIn": true, "authMethod": "claude.ai", "email": "u@example.com", "subscriptionType": "max", "orgId": "x"}'"#,
    );
    assert_eq!(logged_in(&c), Some(true));
    assert_eq!(
        cli_auth(&c),
        Some(Auth {
            logged_in: true,
            method: Some("claude.ai".into()),
            email: Some("u@example.com".into()),
            subscription: Some("max".into())
        })
    );
    mk("echo 'Not logged in'; exit 1");
    assert_eq!(logged_in(&c), None);
    let _ = std::fs::remove_dir_all(&d);
}

/// `claude auth status` の覚え: AUTH_TTL の間は子プロセスを起こさない・force / AUTH_TTL の経過 / パスの変化 / forget_auth で読み直す・
/// 読めなかった分は覚えない（時刻は注入。AUTH_SEEN を使うテストはこれだけ）
#[test]
fn auth_status_is_cached_for_ttl() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("authcache");
    let count = d.join("count");
    let mk = |name: &str, body: &str| {
        let p = d.join(name);
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\ncase \"$1\" in auth) echo x >> '{}'; {body};; esac\n",
                count.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        Cli {
            path: p,
            path_env: std::env::join_paths([PathBuf::from("/usr/bin"), PathBuf::from("/bin")])
                .unwrap(),
        }
    };
    let runs = || {
        std::fs::read_to_string(&count)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    let c = mk(
        "claude",
        r#"echo '{"loggedIn": true, "authMethod": "claude.ai"}'"#,
    );
    let t0 = Instant::now();
    let li = |a: Option<Auth>| a.map(|a| a.logged_in);
    assert_eq!(li(cli_auth_cached_at(&c, false, t0)), Some(true));
    assert_eq!(runs(), 1);
    // 2 回目（右ペインの mount のし直し等）= 起こさない
    assert_eq!(
        li(cli_auth_cached_at(&c, false, t0 + Duration::from_secs(2))),
        Some(true)
    );
    assert_eq!(
        runs(),
        1,
        "AUTH_TTL の内なのに claude auth status を起こした"
    );
    // force（start の前）= 起こして覚え直す
    assert_eq!(
        li(cli_auth_cached_at(&c, true, t0 + Duration::from_secs(3))),
        Some(true)
    );
    assert_eq!(runs(), 2);
    // 覚えた時刻（t0 + 3s）から AUTH_TTL の内 / 過ぎた後
    let t1 = t0 + Duration::from_secs(3);
    assert!(cli_auth_cached_at(&c, false, t1 + AUTH_TTL - Duration::from_millis(1)).is_some());
    assert_eq!(runs(), 2);
    assert!(cli_auth_cached_at(&c, false, t1 + AUTH_TTL).is_some());
    assert_eq!(runs(), 3, "AUTH_TTL を過ぎても読み直さない");
    // forget_auth（[再確認] = status {force: true}・login・有効 / 無効の切替）= 次は起こす
    forget_auth();
    let t2 = t1 + AUTH_TTL + Duration::from_secs(1);
    assert!(cli_auth_cached_at(&c, false, t2).is_some());
    assert_eq!(runs(), 4);
    // claude のパスが変わった = 読み直す（別の claude の答え）
    let other = mk("claude2", r#"echo '{"loggedIn": false}'; exit 1"#);
    assert_eq!(li(cli_auth_cached_at(&other, false, t2)), Some(false));
    assert_eq!(runs(), 5);
    // 読めなかった分（None）は覚えない = 次も起こす
    let bad = mk("claude3", "echo 'Not logged in'; exit 1");
    assert_eq!(cli_auth_cached_at(&bad, false, t2), None);
    assert_eq!(cli_auth_cached_at(&bad, false, t2), None);
    assert_eq!(runs(), 7);
    // forget_auth をまたいだ読み（forget の前に始まり後に返った）は覚えない: 偽の claude は起動を数えた後、go ができるまで待つ
    let go = d.join("go");
    let slow = mk(
        "claude4",
        &format!(
            "while [ ! -f '{}' ]; do sleep 0.02; done; echo '{{\"loggedIn\": true}}'",
            go.display()
        ),
    );
    let th = {
        let slow = slow.clone();
        std::thread::spawn(move || cli_auth_cached_at(&slow, false, t2))
    };
    let began = Instant::now();
    while runs() < 8 && began.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(runs(), 8, "偽の claude が起きない");
    forget_auth();
    std::fs::write(&go, "").unwrap();
    assert_eq!(li(th.join().unwrap()), Some(true));
    assert!(cli_auth_cached_at(&slow, false, t2).is_some());
    assert_eq!(runs(), 9, "forget_auth の前に始まった読みの判定を覚えた");
    // 同じ世代の読みは覚える（直前の読みが覚えた = 次は起こさない）
    assert!(cli_auth_cached_at(&slow, false, t2).is_some());
    assert_eq!(runs(), 9);
    forget_auth();
    let _ = std::fs::remove_dir_all(&d);
}

/// stdout の session_id が持っている id と違う = 知らせる（子ごとに 1 回・id は書き換えない）
#[test]
fn fake_child_session_id_mismatch_is_reported() {
    let r = rig("sid");
    let s = r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("sid", None, None, false).unwrap();
    assert!(wait_for(&r.events, |e| has(e, "state", |x| x["state"]
        == "idle")
        && e.iter().filter(|x| x["type"] == "line").count() >= 2));
    let ev = r.events.lock().unwrap().clone();
    let warns = ev
        .iter()
        .filter(|x| x["type"] == "stderr" && x["text"].as_str().unwrap().contains("other-id"))
        .count();
    assert_eq!(warns, 1, "{ev:?}");
    assert_eq!(
        r.chat.session_id().as_deref(),
        Some(s.session_id.as_str()),
        "id を書き換えた"
    );
    r.chat.stop(Duration::from_secs(1), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 変更の記録を実物の行（chat-fixtures/・置換済み）で組み立てる: 新規 / 上書き（if_sha256 あり）/ 引数の誤りのエラーの後の移動 /
/// 1 ターンに 2 回（最初の backup・最後の sha256 に畳む）
#[test]
fn tracker_on_real_lines() {
    let feed = |t: &mut Tracker, turn: u64, src: &str| {
        for l in src.lines().filter(|l| !l.trim().is_empty()) {
            t.observe(turn, &serde_json::from_str(l).unwrap());
        }
    };
    let mut t = Tracker::default();
    feed(
        &mut t,
        3,
        include_str!("../../../src/lib/chat/chat-fixtures/create.jsonl"),
    );
    feed(
        &mut t,
        4,
        include_str!("../../../src/lib/chat/chat-fixtures/append_sha.jsonl"),
    );
    feed(
        &mut t,
        6,
        include_str!("../../../src/lib/chat/chat-fixtures/move.jsonl"),
    );
    feed(
        &mut t,
        7,
        include_str!("../../../src/lib/chat/chat-fixtures/twice.jsonl"),
    );
    feed(
        &mut t,
        8,
        include_str!("../../../src/lib/chat/chat-fixtures/mcp_error.jsonl"),
    );
    assert_eq!(
        t.changes(3),
        vec![Change::Create {
            path: "chat-test/chat-new.md".into(),
            sha256_after: "98d0ee1c4cd623a8cedc0958d77413f8948fc21c1454540b54f3e16b84329ea5"
                .into()
        }]
    );
    assert!(
        matches!(&t.changes(4)[..], [Change::Write { path, backup, .. }] if path == "chat-test/sample.md" && backup.contains("/wiki-history/"))
    );
    assert_eq!(
        t.changes(6),
        vec![Change::Move {
            from: "chat-test/chat-new.md".into(),
            to: "chat-test/chat-moved.md".into()
        }],
        "エラーの tool_result は拾わない"
    );
    match &t.changes(7)[..] {
        [Change::Write {
            path,
            sha256_after,
            backup,
        }] => {
            assert_eq!(path, "chat-test/twice.md");
            assert_eq!(
                sha256_after,
                "81db67b6a5702b9b68f0016f061c409bf3fb16d062fc854d1b424bb4e9c28c56",
                "最後の sha256"
            );
            assert!(
                backup.ends_with("/1793491255.md"),
                "最初の backup: {backup}"
            );
        }
        c => panic!("{c:?}"),
    }
    assert!(t.changes(8).is_empty(), "wiki_read（エラー）を記録した");
    assert!(t.pending.is_empty(), "結果を待つ tool_use が残った");
}

#[test]
fn stop_kills_a_child_that_ignores_eof() {
    use std::os::unix::fs::PermissionsExt;
    let r = rig("term");
    // initialize に応答した後、stdin の終わりも SIGTERM も無視する子（孫も作る）= SIGKILL で止まる
    let stubborn = r.dir.join("stubborn");
    std::fs::write(
        &stubborn,
        "#!/bin/sh\ntrap '' TERM\nIFS= read -r line\nid=$(printf '%s' \"$line\" | sed 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/')\necho '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"'\"$id\"'\"}}'\nsleep 60 &\necho $! > \"$(dirname \"$0\")/argv.txt\"\nwhile :; do sleep 1; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&stubborn, std::fs::Permissions::from_mode(0o755)).unwrap();
    let l = Launch {
        cli: Cli {
            path: stubborn,
            path_env: r.launch.cli.path_env.clone(),
        },
        ..r.launch.clone()
    };
    r.chat.start(&l, None, false, false).unwrap();
    let t0 = Instant::now();
    r.chat
        .stop(Duration::from_millis(300), Duration::from_millis(300));
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(r.chat.state(), State::Off);
    assert!(wait_for(&r.events, |e| has(e, "exit", |x| x["signal"] == "SIGKILL")));
    // 孫（同じプロセスグループ）も止まる
    let grandchild: i32 = std::fs::read_to_string(r.dir.join("argv.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // SAFETY: シグナル 0 = 生存の確認だけ
    assert_ne!(unsafe { libc::kill(grandchild, 0) }, 0, "孫が残っていない");
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn message_text_adds_context_lines() {
    assert_eq!(message_text("hi", None, Some("  ")), "hi");
    let m = message_text("hi", Some("a/b.md"), Some("x\ny"));
    assert_eq!(
        m,
        "hi\n\n[context] open page: a/b.md\n[context] selected text:\n<<<\nx\ny\n>>>\n"
    );
    // `/` で始まる発言は slash command にしない（先頭に空白）
    assert_eq!(message_text("/clear", None, None), " /clear");
    assert_eq!(message_text("  /compact x", None, None), "   /compact x");
    assert_eq!(message_text("a /b", None, None), "a /b");
    // 文献（PDF のタブ・一覧のタブ）: key と題名を 1 行に（題名の改行は空白に）。空の key は添えない
    assert_eq!(
        message_text_with("hi", None, None, Some(("K1", "A\nB"))),
        "hi\n\n[context] open item: K1 A B\n"
    );
    assert_eq!(
        message_text_with("hi", None, Some("sel"), Some(("K1", ""))),
        "hi\n\n[context] open item: K1\n[context] selected text:\n<<<\nsel\n>>>\n"
    );
    assert_eq!(message_text_with("hi", None, None, Some(("  ", "t"))), "hi");
}

// ---- 競合・再入の再現 ----

/// initialize に 1 秒後に応答する子（起動のたびに spawns.txt に 1 行）
const SLOW: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/spawns.txt"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) sleep 1; id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'"}}';;
  esac
done
"#;

/// initialize に応答した後 stdin を読まない子
const DEAF: &str = r#"#!/bin/sh
IFS= read -r line; id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'"}}'
sleep 30
"#;

fn rig_with(tag: &str, script: &str) -> Rig {
    use std::os::unix::fs::PermissionsExt;
    let r = rig(tag);
    std::fs::write(&r.launch.cli.path, script).unwrap();
    std::fs::set_permissions(&r.launch.cli.path, std::fs::Permissions::from_mode(0o755))
        .unwrap();
    r
}

fn spawns(d: &Path) -> usize {
    std::fs::read_to_string(d.join("spawns.txt"))
        .map(|s| s.lines().filter(|l| l.starts_with("-p ")).count())
        .unwrap_or(0)
}

fn live_children(r: &Rig) -> usize {
    let out = Command::new("pgrep")
        .arg("-f")
        .arg(r.launch.cli.path.to_string_lossy().as_ref())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).lines().count()
}

/// 起動の確認を待つ間の stop は「resume の失敗」ではない = Err を返し、新しい会話を起こさない
#[test]
fn qa_m1_stop_during_start_is_not_a_resume_failure() {
    let r = rig_with("m1", SLOW);
    let (c, l) = (r.chat.clone(), r.launch.clone());
    let h = std::thread::spawn(move || c.start(&l, Some("saved-id".into()), false, false));
    // 子が起きて initialize を待たせている間（応答は 1 秒後）に stop。待つ上限は wait_for と同じ理由で長い
    let deadline = Instant::now() + Duration::from_secs(30);
    while spawns(&r.dir) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    r.chat
        .stop(Duration::from_millis(200), Duration::from_millis(200));
    let res = h.join().unwrap();
    assert!(
        res.as_ref().is_err_and(|e| e.contains("止めました")),
        "{res:?}"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(spawns(&r.dir), 1, "起こし直さない");
    assert_eq!(live_children(&r), 0);
    assert_eq!(r.chat.state(), State::Off);
    assert_eq!(r.chat.session_id(), None);
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 同時の start は直列 = 子は 1 つ・保存済みの会話を捨てない・両方が同じ id を返す。new の二度押しも 1 回
#[test]
fn qa_m2_concurrent_starts_make_one_child() {
    let r = rig_with("m2", SLOW);
    let b = Arc::new(std::sync::Barrier::new(2));
    let hs: Vec<_> = (0..2)
        .map(|_| {
            let (c, l, b) = (r.chat.clone(), r.launch.clone(), b.clone());
            std::thread::spawn(move || {
                b.wait();
                c.start(&l, Some("saved-id".into()), false, false)
            })
        })
        .collect();
    let rs: Vec<Started> = hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
    assert!(rs.iter().all(|s| s.session_id == "saved-id"), "{rs:?}");
    assert_eq!(spawns(&r.dir), 1);
    assert_eq!(r.chat.session_id().as_deref(), Some("saved-id"));
    assert_eq!(live_children(&r), 1);
    // new の二度押し: 新しい会話は 1 つ
    let hs: Vec<_> = (0..2)
        .map(|i| {
            let (c, l) = (r.chat.clone(), r.launch.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(i * 100));
                c.start(&l, None, true, false)
            })
        })
        .collect();
    let rs: Vec<Started> = hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
    assert_eq!(rs[0].session_id, rs[1].session_id, "{rs:?}");
    assert_ne!(rs[0].session_id, "saved-id");
    assert_eq!(spawns(&r.dir), 2);
    assert_eq!(
        r.chat.session_id().as_deref(),
        Some(rs[0].session_id.as_str())
    );
    r.chat
        .stop(Duration::from_millis(500), Duration::from_millis(300));
    assert_eq!(live_children(&r), 0);
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// initialize に応答し、stdin の終わりの後 2 秒残る子（stop の猶予を使わせる）
const SLOWEOF: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/spawns.txt"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'"}}';;
  esac
done
sleep 2
"#;

/// new=true の start が前の子を止める間に外から stop が来たら、新しい子を起こさない
#[test]
fn qa_r1_stop_during_internal_stop_of_new_start() {
    let r = rig_with("r1", SLOWEOF);
    r.chat.start(&r.launch, None, false, false).unwrap();
    let (c, l) = (r.chat.clone(), r.launch.clone());
    let h = std::thread::spawn(move || c.start(&l, None, true, false));
    std::thread::sleep(Duration::from_millis(500)); // 中の stop が前の子の終わりを待っている間
    r.chat
        .stop(Duration::from_millis(200), Duration::from_millis(200));
    let res = h.join().unwrap();
    assert!(
        res.as_ref().is_err_and(|e| e.contains("止めました")),
        "{res:?}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(spawns(&r.dir), 1, "新しい子を起こさない");
    assert_eq!(r.chat.state(), State::Off);
    assert_eq!(live_children(&r), 0);
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 待たされた new は、前に済んだ start が resume なら new として起こす（[新しい会話] を捨てない）
#[test]
fn queued_new_after_resume_starts_a_new_conversation() {
    let r = rig_with("qnew", SLOW);
    let (c, l) = (r.chat.clone(), r.launch.clone());
    let a = std::thread::spawn(move || c.start(&l, Some("saved-id".into()), false, false));
    std::thread::sleep(Duration::from_millis(100));
    let (c, l) = (r.chat.clone(), r.launch.clone());
    let b = std::thread::spawn(move || c.start(&l, None, true, false));
    let (ra, rb) = (a.join().unwrap().unwrap(), b.join().unwrap().unwrap());
    assert_eq!(ra.session_id, "saved-id");
    assert!(rb.session_id != "saved-id" && !rb.resumed, "{rb:?}");
    assert_eq!(r.chat.session_id().as_deref(), Some(rb.session_id.as_str()));
    assert_eq!(spawns(&r.dir), 2);
    r.chat
        .stop(Duration::from_millis(500), Duration::from_millis(300));
    let _ = std::fs::remove_dir_all(&r.dir);
}

#[test]
fn env_dropped_only_under_a_parent_session() {
    let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // Finder から（親がセッションでない）= 何も落とさない
    assert!(env_to_drop(&v(&["CLAUDE_CODE_SIMPLE", "ANTHROPIC_BASE_URL", "PATH"])).is_empty());
    let mut got = env_to_drop(&v(&[
        "CLAUDECODE",
        "CLAUDE_CODE_SIMPLE",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_AGENT_SDK_VERSION",
        "CLAUDE_PID",
        "CLAUDE_EFFORT",
        "CLAUDE_PREVIEW_CLASSIFIER_FLOOR",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "MCP_CONNECTION_NONBLOCKING",
        "MCP_SERVER_CONNECTION_BATCH_SIZE",
        "DISABLE_MICROCOMPACT",
        "PATH",
        "HOME",
    ]));
    got.sort();
    assert_eq!(
        got,
        v(&[
            "ANTHROPIC_BASE_URL",
            "CLAUDECODE",
            "CLAUDE_AGENT_SDK_VERSION",
            "CLAUDE_CODE_SIMPLE",
            "CLAUDE_EFFORT",
            "CLAUDE_PID",
            "CLAUDE_PREVIEW_CLASSIFIER_FLOOR",
            "DISABLE_MICROCOMPACT",
            "MCP_CONNECTION_NONBLOCKING",
            "MCP_SERVER_CONNECTION_BATCH_SIZE",
        ])
    );
    assert_eq!(
        env_to_drop(&v(&["CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_USE_VERTEX"])),
        v(&["CLAUDE_CODE_ENTRYPOINT"])
    );
}

/// m3: send が詰まっていても（stdin を読まない子に大きな発言）stop は固まらず SIGTERM / SIGKILL へ進む
#[test]
fn qa_m3_stop_is_not_blocked_by_a_stuck_send() {
    let r = rig_with("m3", DEAF);
    r.chat.start(&r.launch, None, false, false).unwrap();
    let c = r.chat.clone();
    let big = "x".repeat(2 * 1024 * 1024);
    let s = std::thread::spawn(move || c.send(&big, None, None, false));
    std::thread::sleep(Duration::from_millis(500));
    let t0 = Instant::now();
    r.chat
        .stop(Duration::from_millis(300), Duration::from_millis(300));
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    assert_eq!(r.chat.state(), State::Off);
    assert!(
        s.join().unwrap().is_err(),
        "詰まった send は子が止まって Err で抜ける"
    );
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// resume の失敗の notice に stderr の理由が必ず載る（子の終了より stderr を先に読み切る）
#[test]
fn qa_resume_notice_has_the_reason() {
    const FAKE: &str = r#"#!/bin/sh
case "$*" in *--resume=bad*) echo "No conversation found with session ID: bad" >&2; exit 1;; esac
while IFS= read -r line; do id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'"}}'; done
"#;
    let r = rig_with("notice", FAKE);
    for _ in 0..20 {
        let s = r
            .chat
            .start(&r.launch, Some("bad".into()), true, false)
            .unwrap();
        assert!(s.notice.is_none(), "new なら resume しない");
        r.chat
            .stop(Duration::from_millis(200), Duration::from_millis(200));
        let s = r
            .chat
            .start(&r.launch, Some("bad".into()), false, false)
            .unwrap();
        assert!(
            s.notice
                .as_deref()
                .unwrap_or("")
                .contains("No conversation"),
            "{s:?}"
        );
        r.chat
            .stop(Duration::from_millis(200), Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 上限を超えて捨てた result の行でもターンを終える
#[test]
fn overlong_result_line_ends_the_turn() {
    let r = rig("overlong");
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("slow", None, None, false).unwrap();
    assert_eq!(r.chat.state(), State::Busy);
    let gen = r.chat.lock().gen;
    r.chat.on_overlong(
        gen,
        br#"{"type": "result", "subtype":"success","result":"xxxx"#,
        LINE_MAX + 1,
    );
    assert_eq!(r.chat.state(), State::Idle);
    // emit は書き手スレッドが出す = 届くのを待つ
    assert!(wait_for(&r.events, |ev| has(ev, "stderr", |e| e["text"]
        .as_str()
        .unwrap()
        .contains("大きすぎる"))));
    r.chat.stop(Duration::from_secs(2), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

// ---- emit とログの追記を Inner の lock の外（書き手スレッド）で ----

/// 詰まる時間（emit / 追記 1 回）と、その間に state / session_id / root / stop が返る上限
const STALL: Duration = Duration::from_secs(3);
const QUICK: Duration = Duration::from_millis(500);

/// 画面への emit が詰まっても（最大 8MB の行の emit）state / session_id / root（= wiki_chat_status）と stop が待たない
#[test]
fn qa_a15_stuck_emit_does_not_block_state_or_stop() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut r = rig("stall-emit");
    let (gate, entered) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
    let (ev, g, en) = (r.events.clone(), gate.clone(), entered.clone());
    r.chat = Chat::new(Arc::new(move |v: Value| {
        if v["type"] == "line" && g.load(Ordering::SeqCst) {
            en.store(true, Ordering::SeqCst);
            let t0 = Instant::now();
            while g.load(Ordering::SeqCst) && t0.elapsed() < STALL {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        ev.lock().unwrap().push(v);
    }));
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("hello", None, None, false).unwrap();
    let t0 = Instant::now();
    while !entered.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(entered.load(Ordering::SeqCst), "行の emit が来ない");
    std::thread::sleep(Duration::from_millis(100)); // 読み手が次の行へ進む間
    let t = Instant::now();
    let _ = r.chat.state();
    let state = t.elapsed();
    let t = Instant::now();
    let _ = (r.chat.session_id(), r.chat.root());
    let status = t.elapsed();
    let t = Instant::now();
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    let stop = t.elapsed();
    let stalled = gate.load(Ordering::SeqCst) && entered.load(Ordering::SeqCst);
    eprintln!("emit stall: state {state:?} / session_id+root {status:?} / stop {stop:?} (stall {STALL:?})");
    assert!(stalled && state < QUICK && status < QUICK && stop < QUICK, "emit の詰まりを待った: state {state:?} status {status:?} stop {stop:?}");
    assert_eq!(r.chat.state(), State::Off);
    gate.store(false, Ordering::SeqCst);
    // 詰まりが解ければ残りも順に届く（行 → 子の終了）
    assert!(wait_for(&r.events, |e| has(e, "exit", |_| true)));
    let ev = r.events.lock().unwrap().clone();
    let last_line = ev.iter().rposition(|e| e["type"] == "line").unwrap();
    let exit = ev.iter().position(|e| e["type"] == "exit").unwrap();
    assert!(last_line < exit, "{ev:?}");
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// ログの追記が詰まっても（Drive 上のワークスペース）send / state / session_id / root / stop が待たず、画面への行も止まらない。
/// 詰まりが解ければ全部書く
#[test]
fn qa_a15_stuck_log_does_not_block_send_state_or_stop() {
    let r = rig("stall-log");
    let l = Launch {
        log: true,
        ..r.launch.clone()
    };
    crate::wiki_chat_log::SLOW_APPEND
        .lock()
        .unwrap()
        .push((l.root.clone(), STALL));
    r.chat.start(&l, None, false, false).unwrap();
    let t0 = Instant::now();
    r.chat.send("詰まり", None, None, false).unwrap();
    let send = t0.elapsed();
    std::thread::sleep(Duration::from_millis(100)); // 書き手が発言の追記で詰まる・読み手が行を積む間
    let t = Instant::now();
    let _ = r.chat.state();
    let state = t.elapsed();
    let t = Instant::now();
    let _ = (r.chat.session_id(), r.chat.root());
    let status = t.elapsed();
    // 画面にはターンの終わりまで届く（ログの書き手は発言の追記で詰まったまま）
    assert!(wait_for(&r.events, |e| has(e, "changes", |_| true)
        && has(e, "state", |x| x["state"] == "idle")));
    let ui = t0.elapsed();
    let t = Instant::now();
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    let stop = t.elapsed();
    eprintln!("log stall: send {send:?} / state {state:?} / session_id+root {status:?} / screen to idle {ui:?} / stop {stop:?} (stall {STALL:?} per append)");
    assert!(send < QUICK && state < QUICK && status < QUICK && stop < QUICK && ui < QUICK + Duration::from_millis(500), "追記の詰まりを待った: send {send:?} state {state:?} status {status:?} screen {ui:?} stop {stop:?}");
    assert!(r.chat.flush(Duration::from_secs(30)), "書き切らない");
    crate::wiki_chat_log::SLOW_APPEND
        .lock()
        .unwrap()
        .retain(|(p, _)| *p != l.root);
    let dir = l.root.join(crate::wiki_chat_log::LOG_DIR);
    let f = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let text = std::fs::read_to_string(f).unwrap();
    assert!(
        text.contains("\n詰まり\n")
            && text.contains("- 🔧 openref call wiki_write: a.md\n")
            && text.contains("- 変更: 新規 [[a.md]]\n"),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 書き手を通っても順は入力どおり: 行の n は 1..150 の順・ターンは増えるだけ・ターンの終わりの state は result の行の後・
/// stop → start（新しい会話）をまたいでも古い子の行は新しい子の state より前（emit を遅くして書き手に溜めた状態で）
#[test]
fn qa_a15_order_of_lines_turns_and_gens() {
    let mut r = rig("order");
    let ev = r.events.clone();
    r.chat = Chat::new(Arc::new(move |v: Value| {
        if v["type"] == "line" {
            std::thread::sleep(Duration::from_micros(300));
        }
        ev.lock().unwrap().push(v);
    }));
    let a = r.chat.start(&r.launch, None, false, false).unwrap();
    assert_eq!(r.chat.send("many", None, None, false).unwrap(), 1);
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert_eq!(r.chat.send("many", None, None, false).unwrap(), 2);
    std::thread::sleep(Duration::from_millis(20)); // ターン 2 の途中で止めて新しい会話
    let b = r.chat.start(&r.launch, None, true, false).unwrap();
    assert_ne!(a.session_id, b.session_id);
    assert_eq!(r.chat.send("many", None, None, false).unwrap(), 1);
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.flush(Duration::from_secs(30)));
    let ev = r.events.lock().unwrap().clone();
    let sid = |e: &Value| e["session_id"].as_str().unwrap_or("").to_string();
    let n = |e: &Value| {
        serde_json::from_str::<Value>(e["line"].as_str().unwrap()).unwrap()["n"].as_u64()
    };
    // 会話ごとに: ターンは増えるだけ・ターンの中の n は 1 から欠けずに増える・ターン 1 は 150 行と result が揃う
    for (s, full) in [(&a.session_id, [1u64].as_slice()), (&b.session_id, &[1])] {
        let lines: Vec<&Value> = ev.iter().filter(|e| e["type"] == "line" && sid(e) == *s).collect();
        let mut last = (0u64, 0u64);
        let mut count = HashMap::<u64, u64>::new();
        for e in &lines {
            let t = e["turn"].as_u64().unwrap();
            assert!(t >= last.0, "ターンが戻った: {e}");
            if t > last.0 {
                last = (t, 0);
            }
            if let Some(k) = n(e) {
                assert_eq!(k, last.1 + 1, "行の順が入れ替わった・欠けた（turn {t}）");
                last.1 = k;
                *count.entry(t).or_default() += 1;
            }
        }
        for t in full {
            assert_eq!(count.get(t), Some(&150), "ターン {t} の行が揃わない");
        }
    }
    // ターン 1（会話 a）の終わりの state（idle）は、そのターンの result の行の後
    let res1 = ev
        .iter()
        .position(|e| e["type"] == "line" && sid(e) == a.session_id && e["turn"] == 1 && e["line"].as_str().unwrap().contains("\"result\""))
        .unwrap();
    let first1 = ev.iter().position(|e| e["type"] == "line" && e["turn"] == 1).unwrap();
    let idle1 = first1
        + ev[first1..]
            .iter()
            .position(|e| e["type"] == "state" && e["state"] == "idle")
            .unwrap();
    assert!(idle1 > res1, "ターンの終わりの state が result の行を追い越した");
    // 古い会話（gen）の行は、新しい会話の最初の event（starting の state）より前
    let last_a = ev
        .iter()
        .rposition(|e| e["type"] == "line" && sid(e) == a.session_id)
        .unwrap();
    let first_b = ev.iter().position(|e| sid(e) == b.session_id).unwrap();
    assert!(last_a < first_b, "古い子の行が新しい子の後に届いた（{last_a} > {first_b}）");
    assert!(ev.iter().filter(|e| e["type"] == "line").count() >= 300);
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

// ---- 結果の来ない tool_use と記録の上限 ----

/// result の行（中断も）・子の終了で、結果の来なかった tool_use を捨てる。記録は直近 KEEP_TURNS ターンに刈るが、
/// 画面が [元に戻す] を出せる直近のターンの記録は残り、戻せる
#[test]
fn qa_a44_tracker_drops_pending_and_keeps_recent_turns() {
    let created = |p: &str| json!({"ok": true, "path": p, "sha256": "a".repeat(64), "created": true});
    let mut t = Tracker::default();
    // 中断したターン: tool_use の後に結果が来ず result（error_during_execution）
    t.observe(1, &tool_use("p1", "wiki_write"));
    assert_eq!(t.pending.len(), 1);
    t.observe(1, &json!({"type": "result", "subtype": "error_during_execution", "is_error": true}));
    assert!(t.pending.is_empty(), "中断したターンの pending が残った");
    // 遅れて来た結果は記録しない
    assert_eq!(t.observe(2, &tool_result("p1", created("late.md"), false)), None);
    // 200 ターン: 記録は直近 KEEP_TURNS に刈る・刈った後も直近のターンの記録が残る
    for k in 1..=200u64 {
        let id = format!("t{k}");
        t.observe(k, &tool_use(&id, "wiki_write"));
        t.observe(k, &tool_result(&id, created(&format!("p{k}.md")), false));
        t.observe(k, &json!({"type": "result", "subtype": "success"}));
    }
    assert_eq!(t.turns.len() as u64, KEEP_TURNS);
    assert_eq!(t.turns.keys().next(), Some(&(200 - KEEP_TURNS + 1)));
    assert!(t.changes(200 - KEEP_TURNS).is_empty());
    // 画面が持つ直近 40 ターン（chat.ts の MAX_TURNS）は残る
    for k in 161..=200u64 {
        assert_eq!(
            t.changes(k),
            vec![Change::Create {
                path: format!("p{k}.md"),
                sha256_after: "a".repeat(64)
            }]
        );
    }
    // 子が終わった（停止）= 結果の来ない tool_use を捨てる
    t.observe(201, &tool_use("p2", "wiki_write"));
    t.end_turn(201);
    assert!(t.pending.is_empty());

    // fake-child: 中断（interrupt → result）と停止（子の終了）で pending が消える・記録は [元に戻す] の record で引ける
    let r = rig("pending");
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("hello", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    let pending = |r: &Rig| r.chat.lock().tracker.pending.len();
    r.chat.send("pend", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| pending(&r) == 1));
    r.chat.interrupt().unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert_eq!(pending(&r), 0, "中断したターンの pending が残った");
    r.chat.send("pend", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| pending(&r) == 1));
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    // 捨てるのは stdout の読み手が終わりを読んだ時
    assert!(
        wait_for(&r.events, |_| pending(&r) == 0),
        "止めたターンの pending が残った"
    );
    assert!(r.chat.record(1, 0).is_some(), "[元に戻す] の記録が消えた");
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 擬似の claude を差し替えた rig（emit = 1MB を超える行を gate が開くまで止める・上限 20 秒）
fn rig_gated(tag: &str, script: &str) -> (Rig, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut r = rig(tag);
    std::fs::write(&r.launch.cli.path, script).unwrap();
    let gate = Arc::new(AtomicBool::new(true));
    let (ev, g) = (r.events.clone(), gate.clone());
    r.chat = Chat::new(Arc::new(move |v: Value| {
        if v["type"] == "line" && v["line"].as_str().unwrap().len() > 1_000_000 {
            let t0 = Instant::now();
            while g.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        ev.lock().unwrap().push(v);
    }));
    (r, gate)
}

/// 書き手に溜まって stdout の読み手が throttle で待つ（OUT_MAX を超えた）まで待つ
fn wait_throttled(r: &Rig) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(10) {
        if r.chat.0.ui.lock().bytes > OUT_MAX {
            std::thread::sleep(Duration::from_millis(200)); // 読み手が次の行で throttle に入る間
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// stop（stdin を閉じる）の後に子が出すそのターンの tool_result は、読み手が背圧で遅れていても記録する
/// （子の終了 = on_exit で pending を捨てると、ファイルは変わったのに changes・[元に戻す]・ログの変更が欠ける）
#[test]
fn qa_a44_result_after_stop_under_backpressure_is_recorded() {
    use std::sync::atomic::Ordering;
    const LATE: &str = r#"#!/bin/sh
SHA=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
p=0
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{"commands":[]}}}';;
    *'"type":"user"'*) p=1; echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"p1","name":"mcp__openref__call","input":{"name":"wiki_write","args":{"path":"b.md","content":"x"}}}]}}'
      for k in 1 2 3; do head -c 7000000 /dev/zero | tr '\0' 'x'; echo; done;;
  esac
done
if [ $p = 1 ]; then
echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"p1","content":[{"type":"text","text":"{\"ok\":true,\"path\":\"b.md\",\"sha256\":\"'"$SHA"'\",\"created\":true}"}]}]}}'
echo '{"type":"result","subtype":"success","is_error":false}'
fi
exit 0
"#;
    let (r, gate) = rig_gated("late", LATE);
    r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("x", None, None, false).unwrap();
    assert!(wait_throttled(&r), "読み手が throttle に入らない");
    r.chat.stop(Duration::from_secs(5), Duration::from_secs(1));
    // 子は終わって刈り取られた（on_exit が済んだ）が、読み手はまだ tool_result を読んでいない
    assert!(r.chat.lock().alive.is_empty() && r.chat.record(1, 0).is_none());
    gate.store(false, Ordering::SeqCst);
    assert!(wait_for(&r.events, |e| has(e, "line", |x| x["line"]
        .as_str()
        .unwrap()
        .contains("\"result\""))));
    assert!(r.chat.flush(Duration::from_secs(20)));
    assert!(wait_for(&r.events, |_| r.chat.record(1, 0).is_some()), "子の終了の後に届いた tool_result を記録しない");
    assert_eq!(
        r.chat.record(1, 0).unwrap().0.change,
        Change::Create {
            path: "b.md".into(),
            sha256_after: "a".repeat(64)
        }
    );
    assert!(has(&r.events.lock().unwrap(), "changes", |c| c["turn"] == 1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

/// 読み手が背圧で待つ間に stop → start(new) しても、古い子の残りの行（gen が古い）は新しい会話に流れない
#[test]
fn qa_a15_old_gen_lines_after_restart_are_dropped() {
    use std::sync::atomic::Ordering;
    const OLD: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/'); echo '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{"commands":[]}}}';;
    *'"text":"flood'*) for k in 1 2 3; do head -c 7000000 /dev/zero | tr '\0' 'x'; echo; done
      for k in 1 2 3 4 5; do echo '{"type":"stream_event","old":'$k'}'; done;;
    *'"type":"user"'*) echo '{"type":"stream_event","new":1}'; echo '{"type":"result","subtype":"success"}';;
  esac
done
"#;
    let (r, gate) = rig_gated("oldgen", OLD);
    let a = r.chat.start(&r.launch, None, false, false).unwrap();
    r.chat.send("flood", None, None, false).unwrap();
    assert!(wait_throttled(&r), "読み手が throttle に入らない");
    r.chat.stop(Duration::from_millis(300), Duration::from_secs(1));
    let b = r.chat.start(&r.launch, None, true, false).unwrap();
    assert_ne!(a.session_id, b.session_id);
    gate.store(false, Ordering::SeqCst);
    r.chat.send("hello", None, None, false).unwrap();
    assert!(wait_for(&r.events, |_| r.chat.state() == State::Idle));
    assert!(r.chat.flush(Duration::from_secs(20)));
    std::thread::sleep(Duration::from_millis(300)); // 古い読み手が残りを読む間
    assert!(r.chat.flush(Duration::from_secs(20)));
    let ev = r.events.lock().unwrap().clone();
    let first_b = ev
        .iter()
        .position(|e| e["session_id"] == b.session_id.as_str())
        .unwrap();
    let late: Vec<&Value> = ev[first_b..]
        .iter()
        .filter(|e| e["type"] == "line" && e["line"].as_str().unwrap().contains("\"old\""))
        .collect();
    assert!(late.is_empty(), "古い子の行が新しい会話の後に届いた: {late:?}");
    assert!(has(&ev, "line", |x| x["session_id"] == b.session_id.as_str()
        && x["line"].as_str().unwrap().contains("\"new\"")));
    r.chat.stop(Duration::from_secs(3), Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&r.dir);
}

// ---- [元に戻す]（core の vault で通す） ----

fn vault_ctx(tag: &str) -> (PathBuf, Ctx) {
    let d = scratch(tag);
    let root = d.join("vault");
    let app = d.join("app");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&app).unwrap();
    let root = root.canonicalize().unwrap();
    let ctx = Ctx {
        root: Some(root.to_string_lossy().into_owned()),
        app_dir: Some(app),
        home: Some(d.clone()),
        watched: false,
        ..Default::default()
    };
    (d, ctx)
}

fn agent_write(ctx: &Ctx, path: &str, content: &str) -> Value {
    edit::write_agent(ctx, &json!({"path": path, "content": content})).unwrap()
}

/// 戻さない理由の文 = 退避はファイル名まで・ワークスペースのパスはフォルダ名から（app_dir・vault の親のパスを出さない）。
/// 実際に断らせる: 退避が刈り込まれた・退避の置き場の外・ゴミ箱へ移せない（core の失敗の文に vault の絶対パス）
#[test]
fn undo_refusals_hide_full_paths() {
    let (d, ctx) = vault_ctx("undo-x29");
    let dd = d.to_string_lossy().into_owned();
    let no_trash = |_: &Path| -> Result<String, String> { panic!("呼ばない") };
    let no_item = |_: &str| -> Result<(), String> { panic!("呼ばない") };
    let refused = |u: Undo| match u {
        Undo::Refused(s) => {
            assert!(!s.contains(&dd), "親のパスが残る: {s}");
            s
        }
        other => panic!("断らない: {other:?}"),
    };
    let w = agent_write(&ctx, "p.md", "claude");
    let sha = w["sha256"].as_str().unwrap().to_string();
    let hist = ctx.app_dir.as_ref().unwrap().join("wiki-history");
    let pruned = hist.join("2026-01-01T000000/p.md");
    let c = Change::Write { path: "p.md".into(), sha256_after: sha.clone(), backup: pruned.to_string_lossy().into() };
    let s = refused(undo_change(&ctx, &c, false, no_trash, no_item));
    assert!(s.contains("退避（p.md）が古い世代として刈り込まれて"), "{s}");
    let secret = d.join("secret.txt");
    std::fs::write(&secret, "x").unwrap();
    let c = Change::Write { path: "p.md".into(), sha256_after: sha.clone(), backup: secret.to_string_lossy().into() };
    let s = refused(undo_change(&ctx, &c, false, no_trash, no_item));
    assert!(s.contains("退避の置き場（wiki-history）の外なので戻しません: secret.txt"), "{s}");
    // core の失敗の文（ゴミ箱へ移せない = trash の文に vault の絶対パス）
    let c = Change::Create { path: "p.md".into(), sha256_after: sha };
    let deny = |p: &Path| -> Result<String, String> { Err(format!("{}: 移せません", p.display())) };
    let s = refused(undo_change(&ctx, &c, false, deny, no_item));
    assert!(s.contains("vault/p.md: 移せません"), "{s}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn undo_write_create_move_item() {
    let (d, ctx) = vault_ctx("undo");
    let root = PathBuf::from(ctx.root.clone().unwrap());
    let no_trash = |_: &Path| -> Result<String, String> { panic!("呼ばない") };
    let no_item = |_: &str| -> Result<(), String> { panic!("呼ばない") };
    // 上書き 2 回（同じターン）→ 最初の退避へ戻す
    std::fs::write(root.join("p.md"), "v0").unwrap();
    let w1 = agent_write(&ctx, "p.md", "v1");
    let w2 = agent_write(&ctx, "p.md", "v2");
    let c = Change::Write {
        path: "p.md".into(),
        sha256_after: w2["sha256"].as_str().unwrap().into(),
        backup: w1["backup"].as_str().unwrap().into(),
    };
    // user がその後に編集していたら戻さない
    std::fs::write(root.join("p.md"), "user").unwrap();
    assert!(
        matches!(undo_change(&ctx, &c, false, no_trash, no_item), Undo::Refused(s) if s.contains("変更されている"))
    );
    std::fs::write(root.join("p.md"), "v2").unwrap();
    assert_eq!(
        undo_change(&ctx, &c, false, no_trash, no_item),
        Undo::Done {
            path: Some("p.md".into()),
            key: None
        }
    );
    assert_eq!(std::fs::read_to_string(root.join("p.md")).unwrap(), "v0");
    // 退避が刈り込まれていたら戻さない
    let w3 = agent_write(&ctx, "p.md", "v3");
    let c3 = Change::Write {
        path: "p.md".into(),
        sha256_after: w3["sha256"].as_str().unwrap().into(),
        backup: w3["backup"].as_str().unwrap().into(),
    };
    std::fs::remove_file(w3["backup"].as_str().unwrap()).unwrap();
    assert!(
        matches!(undo_change(&ctx, &c3, true, no_trash, no_item), Undo::Refused(s) if s.contains("pruned"))
    );
    // 新規 → ゴミ箱（mover に渡る）
    let n = agent_write(&ctx, "new/n.md", "hello");
    let cn = Change::Create {
        path: "new/n.md".into(),
        sha256_after: n["sha256"].as_str().unwrap().into(),
    };
    let moved = Arc::new(Mutex::new(None));
    let m2 = moved.clone();
    let r = undo_change(
        &ctx,
        &cn,
        false,
        move |p: &Path| {
            *m2.lock().unwrap() = Some(p.to_path_buf());
            std::fs::remove_file(p)
                .map(|()| "test".into())
                .map_err(|e| e.to_string())
        },
        no_item,
    );
    assert_eq!(
        r,
        Undo::Done {
            path: Some("new/n.md".into()),
            key: None
        }
    );
    assert!(moved
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .ends_with("new/n.md"));
    // 無くなったファイルは戻せない
    assert!(
        matches!(undo_change(&ctx, &cn, false, no_trash, no_item), Undo::Refused(s) if s.contains("見つからない"))
    );
    // 移動 → 逆の move
    std::fs::create_dir_all(root.join("ingest")).unwrap();
    std::fs::write(root.join("ingest/a.md"), "a").unwrap();
    edit::move_(&ctx, &json!({"from": "ingest/a.md", "to": "sources/a.md"})).unwrap();
    let cm = Change::Move {
        from: "ingest/a.md".into(),
        to: "sources/a.md".into(),
    };
    assert_eq!(
        undo_change(&ctx, &cm, false, no_trash, no_item),
        Undo::Done {
            path: Some("ingest/a.md".into()),
            key: None
        }
    );
    assert!(root.join("ingest/a.md").is_file() && !root.join("sources/a.md").exists());
    // 登録 → trash_item
    let ci = Change::Item {
        key: "K1".into(),
        title: None,
    };
    assert_eq!(
        undo_change(&ctx, &ci, false, no_trash, |k| if k == "K1" {
            Ok(())
        } else {
            Err("x".into())
        }),
        Undo::Done {
            path: None,
            key: Some("K1".into())
        }
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// m1・m2・後のターン: 退避の置き場の外は読まない / 別の vault の記録は戻さない / move は移動先の sha256 を照合 /
/// 後のターンで Claude が変えたら理由を分ける
#[test]
fn undo_record_guards() {
    let (d, ctx) = vault_ctx("guards");
    let root = PathBuf::from(ctx.root.clone().unwrap());
    let no_trash = |_: &Path| -> Result<String, String> { panic!("呼ばない") };
    let no_item = |_: &str| -> Result<(), String> { panic!("呼ばない") };
    // 退避の置き場の外（記録 = 子の出力由来）
    let w = agent_write(&ctx, "p.md", "claude");
    let secret = d.join("secret.txt");
    std::fs::write(&secret, "SECRET").unwrap();
    let c = Change::Write {
        path: "p.md".into(),
        sha256_after: w["sha256"].as_str().unwrap().into(),
        backup: secret.to_string_lossy().into(),
    };
    assert!(
        matches!(undo_change(&ctx, &c, false, no_trash, no_item), Undo::Refused(s) if s.contains("wiki-history"))
    );
    assert_eq!(
        std::fs::read_to_string(root.join("p.md")).unwrap(),
        "claude"
    );
    // 退避の置き場の中から .. で外へ出るパスも同じ
    let sneaky = ctx
        .app_dir
        .as_ref()
        .unwrap()
        .join("wiki-history/../../secret.txt");
    let c = Change::Write {
        path: "p.md".into(),
        sha256_after: w["sha256"].as_str().unwrap().into(),
        backup: sneaky.to_string_lossy().into(),
    };
    // 断る文は退避のファイル名まで（app_dir のフルパスを出さない）
    let app_dir = ctx.app_dir.as_ref().unwrap().to_string_lossy().into_owned();
    assert!(
        matches!(undo_change(&ctx, &c, false, no_trash, no_item), Undo::Refused(s) if s.contains("secret.txt") && !s.contains(&app_dir))
    );
    // 別の vault の記録
    let w2 = agent_write(&ctx, "p.md", "claude 2");
    let rec = |change: Change, root: PathBuf, moved_sha: Option<String>| Record {
        change,
        root: Some(root),
        moved_sha,
        undone: false,
    };
    let c = Change::Write {
        path: "p.md".into(),
        sha256_after: w2["sha256"].as_str().unwrap().into(),
        backup: w2["backup"].as_str().unwrap().into(),
    };
    assert!(
        matches!(undo_record(&ctx, &rec(c.clone(), d.join("other"), None), None, false, no_trash, no_item), Undo::Refused(s) if s.contains("別のワークスペース"))
    );
    // 後のターンで Claude が書き換えた / user が書き換えた
    agent_write(&ctx, "p.md", "claude 3");
    assert!(
        matches!(undo_record(&ctx, &rec(c.clone(), root.clone(), None), Some(4), false, no_trash, no_item), Undo::Refused(s) if s.contains("後のターン（4）"))
    );
    assert!(
        matches!(undo_record(&ctx, &rec(c, root.clone(), None), None, false, no_trash, no_item), Undo::Refused(s) if s.contains("その後に変更"))
    );
    // 新規 → 後のターンで Claude が移動した（ファイルが無い）= 「後のターンを先に」（実物では「見つからない」と出ていた）
    let n = agent_write(&ctx, "n.md", "new");
    edit::move_(&ctx, &json!({"from": "n.md", "to": "n2.md"})).unwrap();
    let cn = Change::Create {
        path: "n.md".into(),
        sha256_after: n["sha256"].as_str().unwrap().into(),
    };
    assert!(
        matches!(undo_record(&ctx, &rec(cn.clone(), root.clone(), None), Some(6), false, no_trash, no_item), Undo::Refused(s) if s.contains("後のターン（6）"))
    );
    assert!(
        matches!(undo_record(&ctx, &rec(cn, root.clone(), None), None, false, no_trash, no_item), Undo::Refused(s) if s.contains("見つからない"))
    );
    // move: 移動先がその後に書き換わっていたら逆の move をしない
    std::fs::write(root.join("a.md"), "a").unwrap();
    edit::move_(&ctx, &json!({"from": "a.md", "to": "b.md"})).unwrap();
    let sha = current_sha(&root, "b.md");
    let m = Change::Move {
        from: "a.md".into(),
        to: "b.md".into(),
    };
    std::fs::write(root.join("b.md"), "edited").unwrap();
    assert!(matches!(
        undo_record(
            &ctx,
            &rec(m.clone(), root.clone(), sha.clone()),
            None,
            false,
            no_trash,
            no_item
        ),
        Undo::Refused(_)
    ));
    assert!(root.join("b.md").is_file());
    std::fs::write(root.join("b.md"), "a").unwrap();
    assert_eq!(
        undo_record(
            &ctx,
            &rec(m, root.clone(), sha),
            None,
            false,
            no_trash,
            no_item
        ),
        Undo::Done {
            path: Some("a.md".into()),
            key: None
        }
    );
    // Tracker は move の記録に移動後の sha256 と root を持たせる・後のターンを引ける
    let mut t = Tracker {
        root: Some(root.clone()),
        ..Tracker::default()
    };
    t.observe(1, &tool_use("m", "wiki_move"));
    t.observe(
        1,
        &tool_result("m", json!({"from": "x.md", "to": "a.md"}), false),
    );
    t.observe(3, &tool_use("w", "wiki_write"));
    t.observe(3, &tool_result("w", json!({"ok": true, "path": "a.md", "sha256": "f".repeat(64), "created": false, "backup": "/h"}), false));
    let r1 = &t.turns[&1][0];
    assert_eq!(r1.moved_sha, current_sha(&root, "a.md"));
    assert_eq!(r1.root.as_deref(), Some(root.as_path()));
    assert_eq!(t.later_change(1, "a.md"), Some(3));
    assert_eq!(t.later_change(3, "a.md"), None);
    let _ = std::fs::remove_dir_all(&d);
}
