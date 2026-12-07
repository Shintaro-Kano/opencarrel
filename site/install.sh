#!/bin/bash
# OpenCarrel インストーラ — https://openref.unitedradiology.jp
# (OpenCarrel = 旧名 OpenRef。変わったのはアプリの名前だけ = データの置き場・常駐サービス・CLI / MCP・Capture・Word の名前は openref / OpenRef のまま)
#
# このスクリプトがやること(全リスト):
#   0. 旧名(Refract)の版が入っていれば片付ける: 常駐サービスを止めて登録を外し、Refract.app・拡張フォルダ・
#      Word manifest を削除。ライブラリ(~/Library/Application Support/Refract)は消さずに …/OpenRef へ引き継ぐ
#   ・macOS 14 より前では何も変えずに止まる(アプリが開かないため)
#   ・配布物(tar.gz)は展開の前に、配布元の .sha256 と照合する(転送の途中で壊れていないかを見る)。合わなければ何も変えずに止まる
#   1. OpenCarrel.app を /Applications へ設置(書込不可なら ~/Applications)。設置できた後で、旧名の OpenRef.app が
#      /Applications と ~/Applications にあれば片付ける(ライブラリはそのまま)
#   2. 取込サービス openref-connectd・CLI(openref)・MCP(openref-mcp) を ~/Library/Application Support/OpenRef/bin へ設置。
#      ライセンス(LICENSE・THIRD-PARTY-NOTICES.md)は ~/Library/Application Support/OpenRef/licenses へ
#   3. LaunchAgent (dev.openref.connectd) を登録し常駐開始(127.0.0.1 のみで待機)。ログは ~/Library/Logs/OpenRef/connectd.log
#      (旧版のログ /tmp/openref-connectd.log は消す)
#   4. Chrome 拡張フォルダを ~/Applications/OpenRef Capture へ設置
#   5. Word がある場合: Word の Startup フォルダに OpenRef.dotm(リボンの OpenRef タブ)、引用の検索画面 OpenRef Dialog.app を
#      ~/Library/Application Support/OpenRef/word へ設置し、ローカル証明書を信頼登録
#      (このとき Mac のパスワード確認が 1 回出ることがあります)。旧方式の Office アドイン manifest は外す
#   6. Claude Desktop が入っていれば、チャットから使う MCP(openref)を ~/Library/Application Support/Claude/claude_desktop_config.json
#      の mcpServers に登録(他の登録は保持)。Claude Desktop が起動中のときは書かずに案内だけ出す(終了してから再実行すると登録される)
#
# 更新: 同じコマンドをもう一度実行するだけ
# 削除: curl -fsSL https://openref.unitedradiology.jp/uninstall.sh | bash
set -euo pipefail

msg()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m注意:\033[0m %s\n' "$*"; }

# ---- Claude Desktop(チャット)の MCP 登録(ここから「ここまで」の行までは install.sh と uninstall.sh で同一。試験 = scripts/test-install-desktop-mcp.sh)----
# Claude Desktop は起動時に claude_desktop_config.json をメモリへ読み、終了時にメモリの内容でファイルを丸ごと書き戻す。
# 起動中に書き足した項目は終了時に消えるので、起動中は書かない。JSON の編集は osascript(JavaScript)= 全 Mac に標準で、追加の導入が要らない。
claude_desktop_running() {
  # ps の出力を変数に取ってから見る(pipefail の下で grep -q が先に終わると ps が SIGPIPE で落ちて判定を誤る)。
  # ps が失敗した・何も返さないときは「起動中かもしれない」= 書かない側に倒す。見るのは自分のプロセスだけ(別ユーザーの Desktop は無関係)
  PROCS="$(ps -U "$(id -u)" -xo comm= 2>/dev/null)" || return 0
  [ -n "$PROCS" ] || return 0
  case "$PROCS" in
    *"/Claude.app/Contents/MacOS/Claude"|*"/Claude.app/Contents/MacOS/Claude"$'\n'*) return 0 ;;
  esac
  return 1
}
# $1 = add | remove、$2 = openref-mcp の絶対パス(add のとき)、$3 = いまの設定ファイルの中身(無ければ空)。
# 標準出力 = 新しい JSON。終了コード 3 = 変更なし。それ以外の失敗 = JSON が壊れている・UTF-8 でない等(呼び手はファイルに触らない)。
# add は既存の openref 項目の他のキー(env 等)を保って command だけを向け直す(args は無ければ [])
claude_desktop_config_edit() {
  OPENREF_CFG_TEXT="$3" osascript -l JavaScript -e '
    ObjC.import("stdlib");
    function run(argv) {
      const mode = argv[0], bin = argv[1];
      const raw = $.getenv("OPENREF_CFG_TEXT");
      // 環境変数は常に渡している。undefined = 中身が UTF-8 として読めない → 空とみなして作り直すと他の登録が消えるので失敗にする
      if (raw === undefined || raw === null) throw new Error("config is not UTF-8");
      const text = String(raw);
      let d = {};
      if (text.trim() !== "") d = JSON.parse(text);
      if (typeof d !== "object" || d === null || Array.isArray(d)) throw new Error("JSON object expected");
      const isObj = function (v) { return typeof v === "object" && v !== null && !Array.isArray(v); };
      let servers = isObj(d.mcpServers) ? d.mcpServers : {};
      const before = JSON.stringify(servers.openref === undefined ? null : servers.openref);
      if (mode === "add") {
        const next = Object.assign({}, isObj(servers.openref) ? servers.openref : {}, { command: bin });
        if (!Array.isArray(next.args)) next.args = [];
        servers.openref = next;
      } else {
        delete servers.openref;
      }
      const after = JSON.stringify(servers.openref === undefined ? null : servers.openref);
      if (before === after && text.trim() !== "") $.exit(3);
      d.mcpServers = servers;
      return JSON.stringify(d, null, 2);
    }' -- "$1" "$2" 2>/dev/null
}
# $1 = add | remove、$2 = openref-mcp の絶対パス(add のとき)。設定ファイルを読んで、必要なら書き戻す。
# 戻り値 0 = 書いた、3 = 変更なし、1 = 失敗(理由を CLAUDE_CFG_ERR に入れる。呼び手が案内し、処理は止めない)
claude_desktop_config_apply() {
  CDC_CFG="$HOME/Library/Application Support/Claude/claude_desktop_config.json"
  CLAUDE_CFG_ERR=""
  if [ -L "$CDC_CFG" ]; then CLAUDE_CFG_ERR="設定ファイルがシンボリックリンクなので触りません"; return 1; fi
  CDC_CUR=""
  if [ -e "$CDC_CFG" ]; then
    if ! CDC_CUR="$(cat "$CDC_CFG" 2>/dev/null)"; then CLAUDE_CFG_ERR="設定ファイルを読めません"; return 1; fi
    # NUL を含むファイルはシェルの読み出しで NUL が落ちて別の内容になる(正しい JSON ではないはず)→ 1 つでも含めば触らない
    if ! LC_ALL=C tr -d '\000' < "$CDC_CFG" 2>/dev/null | cmp -s - "$CDC_CFG"; then
      CLAUDE_CFG_ERR="設定ファイルを文字列として読めません(NUL を含む)"; return 1
    fi
  fi
  CDC_NEW=""
  if CDC_NEW="$(claude_desktop_config_edit "$1" "$2" "$CDC_CUR")"; then :; else
    CDC_RC=$?
    if [ "$CDC_RC" = "3" ]; then return 3; fi
    CLAUDE_CFG_ERR="設定ファイルが正しい JSON(UTF-8)として読めません(大きすぎる場合も)"; return 1
  fi
  # いまの内容を同じフォルダへ退避(= 今回の書き込みを戻すためのもの。実際に書き換えるときだけ、そのたびに作り直す)。退避できなければ書かない
  if [ -e "$CDC_CFG" ]; then
    rm -f "$CDC_CFG.bak-openref" 2>/dev/null || true
    if ! cp -p "$CDC_CFG" "$CDC_CFG.bak-openref" 2>/dev/null; then CLAUDE_CFG_ERR="設定ファイルを退避できません"; return 1; fi
  fi
  # 所有者だけが読める新しいファイル(mktemp = 0600 で新規作成。残り物やシンボリックリンクを再利用しない)に隣で書いてから差し替える
  # (他の MCP の env に秘密が入っていることがある)
  CDC_TMP="$(mktemp "$CDC_CFG.tmp-openref.XXXXXX" 2>/dev/null)" || { CLAUDE_CFG_ERR="設定ファイルに書き込めません"; return 1; }
  if printf '%s\n' "$CDC_NEW" > "$CDC_TMP" 2>/dev/null && mv -f "$CDC_TMP" "$CDC_CFG" 2>/dev/null; then return 0; fi
  rm -f "$CDC_TMP" 2>/dev/null || true
  CLAUDE_CFG_ERR="設定ファイルに書き込めません"
  return 1
}
# ---- Claude Desktop(チャット)の MCP 登録: ここまで ----
register_claude_desktop() {  # $1 = openref-mcp の絶対パス
  if [ ! -d "$HOME/Library/Application Support/Claude" ]; then
    msg "Claude Desktop が見つからない(未導入か、まだ一度も起動していない)ため、チャット用の MCP 登録はスキップしました(導入して一度起動した後にインストーラを再実行すると登録されます)"
    return 0
  fi
  if claude_desktop_running; then
    warn "Claude Desktop が起動中(または起動の確認ができない)ため、チャット用の MCP 登録を見送りました(起動中に書いても終了時に消えます)。Claude Desktop を終了(⌘Q)してからもう一度インストーラを実行すると登録されます"
    return 0
  fi
  if claude_desktop_config_apply add "$1"; then
    msg "Claude Desktop のチャットに MCP(openref)を登録しました(次に Claude Desktop を開いたときから使えます)"
  elif [ "$?" = "3" ]; then
    msg "Claude Desktop のチャットには MCP(openref)が登録済みです"
  else
    warn "Claude Desktop の設定(~/Library/Application Support/Claude/claude_desktop_config.json)には手を付けませんでした: ${CLAUDE_CFG_ERR}。チャットで使うには README の手順で手動登録してください"
  fi
  return 0
}
# 旧名の OpenRef.app を片付ける。$@ = 探すフォルダ。新しい OpenCarrel.app の設置が済んでから呼ぶ(設置に失敗したら旧版が残る順)。
# 1 つでも片付けたら RETIRED_OLD_APP=1。消せないときは案内して続ける(処理は止めない)。プロセスは止めない = 呼び手が先に終了させる
retire_old_app() {
  RETIRED_OLD_APP=""
  for old_dir in "$@"; do
    old_app="$old_dir/OpenRef.app"
    if [ -e "$old_app" ] || [ -L "$old_app" ]; then
      if rm -rf "$old_app" 2>/dev/null && [ ! -e "$old_app" ] && [ ! -L "$old_app" ]; then
        RETIRED_OLD_APP=1
      else
        warn "旧名の $old_app を消せませんでした。Finder でゴミ箱へ入れてください(OpenCarrel.app が新しい版です)"
      fi
    fi
  done
  return 0
}

# 取込サービスの LaunchAgent を書く。$1 = plist のパス、$2 = label、$3 = openref-connectd の絶対パス、$4 = ログのパス。
# ログのフォルダもここで作る(launchd はフォルダを作らない = 無いとログが書かれない)
write_agent_plist() {
  mkdir -p "$(dirname "$1")" "$(dirname "$4")"
  cat > "$1" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$2</string>
  <key>ProgramArguments</key>
  <array><string>$3</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardErrorPath</key><string>$4</string>
</dict>
</plist>
PLIST
}
# 旧版のログ($1 = /tmp/openref-connectd.log)を消す。/tmp は同じ Mac の他の利用者も読めるのでログを残さない。
# 自分が持ち主の普通のファイルだけ(リンクや他人のファイルには触らない)。消せなくても止めない
remove_old_log() {
  if [ -f "$1" ] && [ ! -L "$1" ] && [ -O "$1" ]; then
    rm -f "$1" 2>/dev/null || warn "旧いログ $1 を消せませんでした(中身は取込サービスの記録です。手で消してください)"
  fi
  return 0
}
# macOS の版の下限(14)。OpenCarrel.app は 14 未満では開かない(Info.plist の LSMinimumSystemVersion)= 何も変えずに止まる
# (入れ替えると、今入っている版まで開けなくなる)。$1 = sw_vers -productVersion
check_macos_version() {
  local major="${1%%.*}"
  case "$major" in '' | *[!0-9]*) warn "macOS の版を読めませんでした($1)。続けます"; return 0 ;; esac
  if [ "$major" -lt 14 ]; then
    warn "この Mac は macOS $1 です。OpenCarrel は macOS 14 以降が必要で、14 より前の macOS ではアプリが開きません"
    warn "何も変えずに止めます(入っている版はそのままです)。macOS を 14 以降に更新してから、もう一度実行してください"
    return 1
  fi
  return 0
}

# 落とした配布物の sha256 を、配布元の同じ置き場にある .sha256 と比べる。$1 = 落とした tar・$2 = .sha256 の URL。
# 目的は転送の途中で壊れていないかを見ること(ハッシュは tar と同じ置き場にある = 置き場そのものの書き換えは見分けられない)。
# 0 = 合う、またはハッシュを取れない(警告して続ける: 取れないことは壊れた印ではなく、自前の tar を OPENREF_TARBALL_URL で
#     指したときなど .sha256 の無い置き場もある)。1 = 合わない、または取れた中身がハッシュの形でない(止まる)
verify_tarball() {
  local tar="$1" url="$2" body want got
  if ! body="$(curl -fsSL "$url" 2>/dev/null)"; then
    warn "配布物のハッシュ(sha256)を取れませんでした($url)。転送の確かめをせずに続けます"
    return 0
  fi
  want="$(printf '%s\n' "$body" | head -n 1 | awk '{print $1}' | tr 'A-F' 'a-f')"
  if ! [[ "$want" =~ ^[0-9a-f]{64}$ ]]; then
    warn "配布物のハッシュ(sha256)のファイルを読めませんでした($url)。何も変えずに止めます"
    warn "少し待ってから、もう一度インストーラを実行してください(続くときは配布元へお知らせください)"
    return 1
  fi
  got="$(shasum -a 256 "$tar" | awk '{print $1}')"
  if [ "$got" != "$want" ]; then
    warn "ダウンロードした配布物のハッシュ(sha256)が配布元の値と合いません。転送の途中で壊れたか、配布物の入れ替えの最中の可能性があります"
    warn "何も変えずに止めます。少し待ってから、もう一度インストーラを実行してください(続くときは配布元へお知らせください)"
    return 1
  fi
  msg "配布物のハッシュ(sha256)を確かめました"
  return 0
}

# 取込サービスを止め、launchd の登録が消えるまで待つ(未登録なら何もしない)。$1 = label。
# bootout は終わりの合図を送るとすぐ戻り、プロセスが終わるまで登録が残る(残っている間の bootstrap は失敗する)。
# 取込サービスは処理中の要求を終えてから終わるので、消えるまで最長 20 秒待つ。過ぎたら注意を出して先へ進む(登録が残っていれば、続く bootstrap が失敗して止まる)
stop_agent() {
  launchctl bootout "gui/$(id -u)/$1" 2>/dev/null || true
  for _ in $(seq 1 40); do
    launchctl print "gui/$(id -u)/$1" >/dev/null 2>&1 || return 0
    sleep 0.5
  done
  warn "取込サービスが 20 秒で止まりませんでした。この後の登録に失敗して止まったときは、少し待ってから、もう一度インストーラを実行してください"
  return 0
}

# 取込サービスを登録して常駐させる。$1 = label、$2 = plist、$3 = openref-connectd、$4 = ログ、$5 = 旧版のログ。
# 旧いプロセスは呼び手が先に止めておく(stop_agent)
install_agent() {
  write_agent_plist "$2" "$1" "$3" "$4"
  remove_old_log "$5"
  launchctl bootstrap "gui/$(id -u)" "$2"
}

main() {
  HOME="${HOME%/}"  # 末尾の / を落とす(DB に入っている絶対パスと前方一致で比べるため)
  BASE_URL="${OPENREF_BASE_URL:-https://openref.unitedradiology.jp}"
  SUPPORT="$HOME/Library/Application Support/OpenRef"
  APP_DIR="/Applications"
  AGENT_LABEL="dev.openref.connectd"
  AGENT_PLIST="$HOME/Library/LaunchAgents/$AGENT_LABEL.plist"
  CONNECTD_LOG="$HOME/Library/Logs/OpenRef/connectd.log"
  CAPTURE_DIR="$HOME/Applications/OpenRef Capture"
  WORD_CONTAINER="$HOME/Library/Containers/com.microsoft.Word"
  WEF="$WORD_CONTAINER/Data/Documents/wef"
  OFFICE_GC="$HOME/Library/Group Containers/UBF8T346G9.Office"
  # 改名前(Refract)の名前 — 旧版からの更新で片付ける
  OLD_SUPPORT="$HOME/Library/Application Support/Refract"
  OLD_LABEL="dev.refract.connectd"
  OLD_PLIST="$HOME/Library/LaunchAgents/$OLD_LABEL.plist"

  # ---- 環境チェック ----
  if [ "$(uname)" != "Darwin" ]; then
    echo "このインストーラは Mac 専用です。"; exit 1
  fi
  if [ "$(uname -m)" != "arm64" ]; then
    echo "この Mac(Intel 版)には現在未対応です。配布元にお知らせください。"; exit 1
  fi
  check_macos_version "$(sw_vers -productVersion)" || exit 1

  # ---- ダウンロード ----
  # OPENREF_BASE_URL が GitHub Releases (.../releases/latest/download または .../releases/download/vX.Y.Z) の場合は直下の tar.gz、
  # 通常のサイトルート (https://openref.unitedradiology.jp) の場合は /dl/openref-macos-arm64.tar.gz を引く
  BASE_URL="${BASE_URL%/}"
  case "$BASE_URL" in
    */releases/latest/download|*/releases/download/*)
      TARBALL_URL="${OPENREF_TARBALL_URL:-$BASE_URL/openref-macos-arm64.tar.gz}" ;;
    *)
      TARBALL_URL="${OPENREF_TARBALL_URL:-$BASE_URL/dl/openref-macos-arm64.tar.gz}" ;;
  esac
  msg "OpenCarrel をダウンロードしています…"
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  # 展開の前に、落とした tar を配布元の .sha256 と照合する(合わなければ何も変えずに止まる)
  mkdir "$TMP/dl"
  curl -fsSL -o "$TMP/dl/openref-macos-arm64.tar.gz" "$TARBALL_URL"
  verify_tarball "$TMP/dl/openref-macos-arm64.tar.gz" "$TARBALL_URL.sha256" || exit 1
  tar -xzf "$TMP/dl/openref-macos-arm64.tar.gz" -C "$TMP"
  rm -rf "$TMP/dl"
  # 配布物の中身を、何かを止めたり消したりする前に確かめる(古い版の tar は OpenRef.app を持つ = この install.sh とは組にならない)
  if [ ! -d "$TMP/OpenCarrel.app" ]; then
    warn "配布物に OpenCarrel.app がありません(古い版の配布物の可能性があります)。少し待ってからやり直してください"; exit 1
  fi
  if [ -f "$TMP/VERSION" ]; then
    msg "OpenCarrel v$(cat "$TMP/VERSION") を展開しました"
  fi

  # ---- 旧名(Refract)の版からの更新 ----
  FROM_REFRACT=""
  if [ -e "$OLD_PLIST" ] || [ -d "$OLD_SUPPORT" ] || [ -d "/Applications/Refract.app" ] || [ -d "$HOME/Applications/Refract.app" ] \
     || [ -d "$HOME/Applications/Refract Capture" ] || [ -e "$WEF/refract-manifest.xml" ]; then
    FROM_REFRACT=1
    msg "旧版(Refract)を止めています…(ライブラリは引き継ぎます)"
    launchctl bootout "gui/$(id -u)/$OLD_LABEL" 2>/dev/null || true
    pkill -x refract-app 2>/dev/null || true
    # 旧ライブラリを開いたままのプロセスがあると引き継ぎが止まるので、終わるのを待つ
    for _ in $(seq 1 20); do
      pgrep -x refract-connectd >/dev/null 2>&1 || pgrep -x refract-app >/dev/null 2>&1 || break
      sleep 0.5
    done
  fi
  # ライブラリの引き継ぎ(…/Refract → …/OpenRef)。Rust 側に自動移行は無く、ここで行う。
  # 旧版は上で止めてある。① ディレクトリごと rename(コピーしない)→ ② 旧 DB の写しを backup/ に取り、managed 添付の絶対パスを
  # 書き換え、-wal / -shm・cert → 最後に DB 本体を改名(旧名の DB 本体が残っている = 未完の印。新版はこの印があると空の蔵書を
  # 作らずに止まる)。② は旧名の DB 本体が残っていれば何度でも走る(途中で止まっても再実行で続きから。UPDATE と改名は冪等)。
  # 取込サービスの置き場(…/OpenRef/bin)を作ると移行先が空でなくなるので、その前に済ませる
  if [ -d "$OLD_SUPPORT" ] && [ ! -e "$SUPPORT" ]; then
    msg "ライブラリを引き継いでいます(Refract → OpenCarrel)…"
    if pgrep -x refract-connectd >/dev/null 2>&1 || pgrep -x refract-app >/dev/null 2>&1; then
      # まだ何も動かしていない: 旧版の常駐サービスを戻してから止める(どちらの版も無い状態にしない)
      if [ -e "$OLD_PLIST" ]; then launchctl bootstrap "gui/$(id -u)" "$OLD_PLIST" 2>/dev/null || true; fi
      warn "旧版(Refract)がまだ動いています。終了してから、もう一度インストーラを実行してください"; exit 1
    fi
    mv "$OLD_SUPPORT" "$SUPPORT"
  fi
  if [ -e "$SUPPORT/refract.sqlite" ] && [ ! -e "$SUPPORT/openref.sqlite" ]; then
    msg "ライブラリの名前を変えています(refract → openref)…"
    mkdir -p "$SUPPORT/backup"
    sqlite3 "$SUPPORT/refract.sqlite" ".backup '$SUPPORT/backup/pre-rename-$(date -u +%Y%m%dT%H%M%SZ).sqlite'"
    # SQL の文字列は ' を '' に。前方一致は substr の完全一致(LIKE の _ % と大小無視を避ける)
    OLD_SQL="$(printf '%s' "$OLD_SUPPORT" | sed "s/'/''/g")"; NEW_SQL="$(printf '%s' "$SUPPORT" | sed "s/'/''/g")"
    sqlite3 "$SUPPORT/refract.sqlite" "UPDATE attachments SET path = '$NEW_SQL/' || substr(path, length('$OLD_SQL/') + 1) WHERE substr(path, 1, length('$OLD_SQL/')) = '$OLD_SQL/'"
    left="$(sqlite3 "$SUPPORT/refract.sqlite" "SELECT count(*) FROM attachments WHERE mode = 'managed' AND substr(path, 1, length('$NEW_SQL/')) <> '$NEW_SQL/'")"
    if [ "$left" != "0" ]; then
      warn "取り込み済み PDF $left 件のパスが新しい場所を指していません(起動後に PDF が開けなければ配布元にお知らせください)"
    fi
    rename_if_present() { if [ -e "$SUPPORT/$1" ]; then mv "$SUPPORT/$1" "$SUPPORT/$2"; fi; }
    rename_if_present refract.sqlite-wal openref.sqlite-wal
    rename_if_present refract.sqlite-shm openref.sqlite-shm
    rename_if_present certs/refract-localhost.pem certs/openref-localhost.pem
    rename_if_present certs/refract-localhost.key.pem certs/openref-localhost.key.pem
    mv "$SUPPORT/refract.sqlite" "$SUPPORT/openref.sqlite"
  fi
  # 旧版の片付けは引き継ぎが済んでから(旧 connectd の本体は引き継ぎで …/OpenRef/bin へ移っていることがある)
  if [ -n "$FROM_REFRACT" ]; then
    msg "旧版(Refract)を片付けています…"
    rm -f "$OLD_PLIST"
    rm -rf "/Applications/Refract.app" "$HOME/Applications/Refract.app"
    rm -rf "$HOME/Applications/Refract Capture"
    rm -f "$WEF/refract-manifest.xml"
    rm -f "$SUPPORT/bin/refract" "$SUPPORT/bin/refract-mcp" "$SUPPORT/bin/refract-connectd" \
          "$OLD_SUPPORT/bin/refract" "$OLD_SUPPORT/bin/refract-mcp" "$OLD_SUPPORT/bin/refract-connectd"
  fi

  # ---- アプリ設置 ----
  msg "OpenCarrel.app を設置しています…"
  if [ ! -w "$APP_DIR" ]; then
    APP_DIR="$HOME/Applications"
    mkdir -p "$APP_DIR"
  fi
  # 動いているアプリを終了させる(本体の名前は旧名の OpenRef.app も OpenCarrel.app も openref-app)。終わるのを少し待つ
  # (bundle id が同じなので、旧版が残っていると最後の open が旧版の窓を前に出すだけになる)
  pkill -x openref-app 2>/dev/null || true
  for _ in $(seq 1 20); do
    pgrep -x openref-app >/dev/null 2>&1 || break
    sleep 0.25
  done
  rm -rf "$APP_DIR/OpenCarrel.app"
  cp -R "$TMP/OpenCarrel.app" "$APP_DIR/OpenCarrel.app"
  # 旧名の OpenRef.app の片付けは、新しい .app を置けた後(上の cp が失敗すれば set -e でここへ来ない = 旧版が残る)
  retire_old_app "/Applications" "$HOME/Applications"
  if [ -n "$RETIRED_OLD_APP" ]; then
    msg "OpenRef は OpenCarrel に名前が変わりました(旧 OpenRef.app は片付けました。ライブラリはそのまま使えます)"
  fi

  # ---- 取込サービス(connectd)・CLI・MCP ----
  msg "取込サービス・CLI・MCP を設置しています…"
  # 旧プロセスを先に停止し、終わるのを待つ(未登録なら何もしない)
  stop_agent "$AGENT_LABEL"
  mkdir -p "$SUPPORT/bin"
  for bin in openref openref-mcp openref-connectd; do
    if [ -f "$TMP/bin/$bin" ]; then
      rm -f "$SUPPORT/bin/$bin"
      cp "$TMP/bin/$bin" "$SUPPORT/bin/$bin"
      chmod +x "$SUPPORT/bin/$bin"
    fi
  done
  # ライセンスの表記(古い版の配布物には無い = あれば置く)
  for f in LICENSE THIRD-PARTY-NOTICES.md; do
    if [ -f "$TMP/$f" ]; then
      mkdir -p "$SUPPORT/licenses"
      cp "$TMP/$f" "$SUPPORT/licenses/$f"
    fi
  done

  install_agent "$AGENT_LABEL" "$AGENT_PLIST" "$SUPPORT/bin/openref-connectd" "$CONNECTD_LOG" "/tmp/openref-connectd.log"

  # 起動確認(:23119 の /capture/status = Capture 拡張と同じ接続確認。/connector/* は 3.0.0 で外した = 404)
  ok=""
  for _ in $(seq 1 30); do
    if curl -fsS -m 1 "http://127.0.0.1:23119/capture/status" >/dev/null 2>&1; then
      ok=1; break
    fi
    sleep 0.5
  done
  if [ -z "$ok" ]; then
    warn "取込サービスの起動が確認できませんでした。Zotero を起動中なら終了して再実行してください(ログ: $CONNECTD_LOG)"
  fi

  # ---- Chrome 拡張 ----
  msg "Chrome 拡張(OpenRef Capture)を設置しています…"
  mkdir -p "$HOME/Applications"
  rm -rf "$CAPTURE_DIR"
  cp -R "$TMP/extension" "$CAPTURE_DIR"

  # ---- Word(リボンの OpenRef タブ)----
  # Word の Startup フォルダのテンプレート OpenRef.dotm = Word を終了・再起動してもタブが消えない(Office アドイン方式だと
  # Word 16.114 以降、再起動のたびに「ホーム > アドイン」から選び直しが要る)。引用の検索画面は OpenRef Dialog.app
  if [ -d "$WORD_CONTAINER" ] || [ -d "/Applications/Microsoft Word.app" ]; then
    msg "Word 連携(リボンの OpenRef タブ)を設置しています…"
    if [ -d "$OFFICE_GC/User Content.localized" ] || [ ! -d "$OFFICE_GC/User Content" ]; then
      STARTUP="$OFFICE_GC/User Content.localized/Startup.localized/Word"
    else
      STARTUP="$OFFICE_GC/User Content/Startup/Word"
    fi
    mkdir -p "$STARTUP" "$SUPPORT/word"
    cp "$TMP/word/OpenRef.dotm" "$STARTUP/.OpenRef.dotm.new"
    mv -f "$STARTUP/.OpenRef.dotm.new" "$STARTUP/OpenRef.dotm"
    rm -rf "$SUPPORT/word/OpenRef Dialog.app"
    cp -R "$TMP/word/OpenRef Dialog.app" "$SUPPORT/word/OpenRef Dialog.app"
    # 旧方式の Office アドイン manifest(残すと「ホーム > アドイン」から選んだときにタブが二重になる)
    rm -f "$WEF/openref-manifest.xml"
    CERT="$SUPPORT/certs/openref-localhost.pem"
    for _ in $(seq 1 20); do
      [ -f "$CERT" ] && break
      sleep 0.5
    done
    if [ -f "$CERT" ]; then
      msg "引用機能用のローカル証明書を信頼登録します(Mac のパスワード確認が出たら入力してください)"
      if ! security add-trusted-cert -r trustRoot \
           -k "$HOME/Library/Keychains/login.keychain-db" "$CERT"; then
        warn "証明書の信頼登録をスキップしました。Word 引用機能を使うときにもう一度インストーラを実行してください。"
      fi
    else
      warn "証明書が未生成のため Word の信頼登録をスキップしました。もう一度インストーラを実行すると完了します。"
    fi
    # ps の出力を変数に取ってから見る(pipefail の下で grep -q が先に終わると ps が SIGPIPE で落ちて判定を誤る)
    PROCS="$(ps -axo comm= 2>/dev/null || true)"
    case "$PROCS" in
      *"/Microsoft Word"*) warn "Word が起動中です。Word を一度終了(⌘Q)して開き直すと OpenRef タブが出ます" ;;
    esac
  else
    msg "Word が見つからないため、Word 連携はスキップしました(Word 導入後に再実行すれば入ります)"
  fi

  # ---- Claude Desktop(チャット)への MCP 登録 ----
  register_claude_desktop "$SUPPORT/bin/openref-mcp"

  # ---- 完了 ----
  msg "OpenCarrel を起動します"
  open "$APP_DIR/OpenCarrel.app"
  cat <<'DONE'

✅ インストール完了!

つぎのステップ:
  • Chrome 拡張の有効化(3 ステップ):
      https://openref.unitedradiology.jp/#capture
  • Word で使う: Word を開き直す(起動中なら ⌘Q で終了してから)→
      リボンの「参照設定」の右に OpenRef タブ(以後は毎回自動で出ます)
  • Claude Desktop のチャットで使う: 上の登録が済んでいれば Claude Desktop を開き直すだけ
  • Claude Code で使う(任意):
      claude mcp add -s user openref "$HOME/Library/Application Support/OpenRef/bin/openref-mcp"

更新するときは、同じコマンドをもう一度実行するだけです。
DONE
  if [ -n "$RETIRED_OLD_APP" ]; then
    echo "名前が OpenRef から OpenCarrel に変わりました: Dock に置いていた旧 OpenRef のアイコンは外して、OpenCarrel を置き直してください"
  fi
  if [ -n "$FROM_REFRACT" ]; then
    cat <<'RENAMED'
旧版(Refract)から更新しました:
  • Chrome の拡張機能ページ(chrome://extensions)で旧「Refract Capture」を削除し、
    「OpenRef Capture」フォルダを読み込み直してください
  • Word は開き直すとリボンに OpenRef タブが出ます(文書の引用はそのまま使えます)
RENAMED
  fi
}

main "$@"
