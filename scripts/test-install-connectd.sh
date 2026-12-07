#!/bin/bash
# install.sh / uninstall.sh の「取込サービスの登録とログ」と「localhost 証明書の信頼の解除」を、偽の HOME・偽の security / launchctl で回す試験。
# 本物の LaunchAgent・キーチェーン・/tmp のログには触れない(security と launchctl は関数と PATH の両方で偽物に差し替え、呼ばれた引数を記録する)。
# 前提: macOS(openssl・plutil)。使い方: bash scripts/test-install-connectd.sh(scripts/test-all.sh からも呼ばれる)
set -u
cd "$(dirname "$0")/.."
REPO="$PWD"
T="$(mktemp -d)"
cleanup() { chmod -R u+rwx "$T" 2>/dev/null || true; rm -rf "$T"; }
trap cleanup EXIT
RESULTS="$T/results"; : > "$RESULTS"   # 各ケースはサブシェルで回すので、結果はファイルに積んで最後に数える
ok()  { echo ok   >> "$RESULTS"; echo "  ok   $1"; }
bad() { echo FAIL >> "$RESULTS"; echo "  FAIL $1"; }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }
has() { case "$3" in *"$2"*) ok "$1" ;; *) bad "$1 (出力: $3)" ;; esac; }

# 関数だけを読み込む(末尾の main "$@" を落とす)。最終行が main "$@" でなければ止める(main は本物の launchctl・/Applications に触る)
for f in site/install.sh site/uninstall.sh; do
  [ "$(tail -n 1 "$REPO/$f")" = 'main "$@"' ] || { echo "ABORT: $f の最終行が main \"\$@\" ではない(main を落とせない)" >&2; exit 99; }
done
sed '$d' "$REPO/site/install.sh"   > "$T/inst.sh"
sed '$d' "$REPO/site/uninstall.sh" > "$T/uninst.sh"

# 偽の security / launchctl(PATH の先頭)。関数の差し替えが外れても本物には届かない = 呼ばれた引数を記録して終わる
mkdir -p "$T/bin"
# launchctl print だけは「登録なし」を返す(偽物の関数が外れても、止まるのを待つ所が上限まで回らない)
for c in security launchctl; do
  printf '#!/bin/bash\necho "PATH-STUB %s $*" >> "%s/calls"\n[ "$1" = print ] && exit 113\nexit 0\n' "$c" "$T" > "$T/bin/$c"
  chmod +x "$T/bin/$c"
done
PATH="$T/bin:$PATH"; export PATH

new_home() { HOME="$T/$1"; export HOME; mkdir -p "$HOME/Library/Keychains"; }
# 本物の HOME に触る事故を止める(new_home を $(…) の中で呼ぶと HOME が親に残らない → ここで必ず止まる)
guard() { case "$HOME" in "$T"/*) ;; *) echo "ABORT: HOME is not under the test dir: $HOME" >&2; kill -TERM $$; exit 99 ;; esac; }
# 各ケースは ( … ) のサブシェルで、source した set -e が効いた状態で回す。終了コードを次の行で見る
ended() { [ "$1" = 0 ] || bad "case aborted: a function returned non-zero under set -e (exit $1)"; }
calls() { cat "$T/calls" 2>/dev/null; }
# 関数を $(…) の外(set -e が効く所)で呼び、出力をファイルに逃がしてから out に入れる。
# $(…) の中では bash が errexit を外すので、関数の中の失敗が見えなくなる(関数が set -e で止まればサブシェルごと終わり、ended が拾う)
run_out() {
  case "$-" in *e*) ;; *) bad "set -e is not in effect for: $*" ;; esac
  "$@" > "$T/out" 2>&1
  out="$(cat "$T/out")"
}

# 偽の security(関数)。状態はファイル: $T/kc = キーチェーンに入っている SHA-1(1 行 1 件)・$T/trust = 信頼されている証明書のパス。
# FAKE_DEL_FAIL=1 / FAKE_RMTRUST_FAIL=1 で削除の失敗を真似る
fake_security() {
  security() {
    echo "security $*" >> "$T/calls"
    case "$1" in
      find-certificate) while read -r h; do [ -n "$h" ] && echo "SHA-1 hash: $h"; done < "$T/kc"; return 0 ;;
      verify-cert) for a in "$@"; do :; done; grep -q -x -F -- "$a" "$T/trust"; return $? ;;
      delete-certificate)
        [ -n "${FAKE_DEL_FAIL:-}" ] && return 1
        grep -v -x -F -- "$3" "$T/kc" > "$T/kc.n" || true; mv "$T/kc.n" "$T/kc"
        [ "$4" = "-t" ] && : > "$T/trust"
        return 0 ;;
      remove-trusted-cert) [ -n "${FAKE_RMTRUST_FAIL:-}" ] && return 1; : > "$T/trust"; return 0 ;;
    esac
    return 1
  }
  # launchctl print: $T/left の回数だけ「まだ登録がある」(0)を返してから「登録なし」(113)。stuck = 消えない。無ければすぐ「登録なし」
  launchctl() {
    echo "launchctl $*" >> "$T/calls"
    if [ "$1" = print ]; then
      local n; n="$(cat "$T/left" 2>/dev/null || echo 0)"
      [ "$n" = stuck ] && return 0
      if [ "$n" -gt 0 ]; then echo $((n - 1)) > "$T/left"; return 0; fi
      return 113
    fi
    return 0
  }
}
# 止まるのを待つ間の sleep は数えるだけ(試験は待たない)
fake_sleep() { sleep() { echo "sleep $*" >> "$T/calls"; }; }
mkcert() {
  openssl req -x509 -newkey rsa:2048 -nodes -subj /CN=localhost -days 2 -keyout "$1.key" -out "$1" >/dev/null 2>&1
  openssl x509 -in "$1" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g'
}

echo "== install: LaunchAgent の plist(ログは ~/Library/Logs/OpenRef/connectd.log)・フォルダを作る・bootstrap の引数"
( new_home i1; source "$T/inst.sh"; fake_security; guard; : > "$T/calls"
  P="$HOME/Library/LaunchAgents/dev.openref.connectd.plist"; L="$HOME/Library/Logs/OpenRef/connectd.log"
  OLD="$T/old-connectd.log"; echo "old" > "$OLD"
  install_agent dev.openref.connectd "$P" "$HOME/Library/Application Support/OpenRef/bin/openref-connectd" "$L" "$OLD"
  check "plist valid" 'plutil -lint -s "$P"'
  check "StandardErrorPath = ~/Library/Logs/OpenRef/connectd.log" '[ "$(plutil -extract StandardErrorPath raw "$P")" = "$L" ]'
  check "program" '[ "$(plutil -extract ProgramArguments.0 raw "$P")" = "$HOME/Library/Application Support/OpenRef/bin/openref-connectd" ]'
  check "label" '[ "$(plutil -extract Label raw "$P")" = dev.openref.connectd ]'
  check "log folder created (launchd はフォルダを作らない)" '[ -d "$HOME/Library/Logs/OpenRef" ]'
  check "no /tmp in plist" '! grep -q "/tmp/" "$P"'
  check "old log removed" '[ ! -e "$OLD" ]'
  check "launchctl bootstrap gui/<uid> <plist>" '[ "$(calls)" = "launchctl bootstrap gui/$(id -u) $P" ]' )
ended $?

echo "== install: 旧いログがリンクなら触らない・無ければ何もしない(他人の持ち物は -O で除く = 試験では作れない)"
( new_home i2; source "$T/inst.sh"; fake_security; guard
  echo keep > "$T/target.log"; ln -s "$T/target.log" "$T/link.log"
  remove_old_log "$T/link.log"; remove_old_log "$T/missing.log"
  check "symlink kept, target kept" '[ -L "$T/link.log" ] && [ "$(cat "$T/target.log")" = keep ]' )
ended $?

echo "== install: 取込サービスを止める・登録がすぐ消える → 待たずに進む"
( new_home s1; source "$T/inst.sh"; fake_security; fake_sleep; guard; : > "$T/calls"; rm -f "$T/left"
  run_out stop_agent dev.openref.connectd
  check "bootout, then print once" '[ "$(calls)" = "$(printf "launchctl bootout gui/%s/dev.openref.connectd\nlaunchctl print gui/%s/dev.openref.connectd" "$(id -u)" "$(id -u)")" ]'
  check "no sleep, no notice" '! grep -q "^sleep" "$T/calls" && [ -z "$out" ]' )
ended $?

echo "== install: 登録が数回残ってから消える → 消えた後に bootstrap"
( new_home s2; source "$T/inst.sh"; fake_security; fake_sleep; guard; : > "$T/calls"; echo 3 > "$T/left"
  P="$HOME/Library/LaunchAgents/dev.openref.connectd.plist"
  run_out stop_agent dev.openref.connectd
  install_agent dev.openref.connectd "$P" "$HOME/bin/openref-connectd" "$HOME/Library/Logs/OpenRef/connectd.log" "$T/none.log"
  check "print 4 times (3 left + gone), sleep 3 times" '[ "$(grep -c "^launchctl print" "$T/calls")" = 4 ] && [ "$(grep -c "^sleep 0.5$" "$T/calls")" = 3 ]'
  check "bootstrap comes after the last print" '[ "$(tail -n 1 "$T/calls")" = "launchctl bootstrap gui/$(id -u) $P" ] && [ "$(grep -n "^launchctl print" "$T/calls" | tail -n 1 | cut -d: -f1)" -lt "$(grep -n "^launchctl bootstrap" "$T/calls" | cut -d: -f1)" ]'
  check "no notice" '[ -z "$out" ]' )
ended $?

echo "== install: 登録が上限まで消えない → 注意を出して先へ進む(set -e でも止まらない)"
( new_home s3; source "$T/inst.sh"; fake_security; fake_sleep; guard; : > "$T/calls"; echo stuck > "$T/left"
  run_out stop_agent dev.openref.connectd
  ok "continues under set -e (reached the next line)"
  check "print 40 times, sleep 40 times (0.5 s each = 20 s)" '[ "$(grep -c "^launchctl print" "$T/calls")" = 40 ] && [ "$(grep -c "^sleep 0.5$" "$T/calls")" = 40 ]'
  check "notice: what happened and what to do (the whole line)" '[ "$out" = "$(printf "\033[1;33m注意:\033[0m %s" "取込サービスが 20 秒で止まりませんでした。この後の登録に失敗して止まったときは、少し待ってから、もう一度インストーラを実行してください")" ]' )
ended $?

echo "== install: main の中身(本文を読むだけ)"
check "main stops the agent with stop_agent before replacing the binaries" '[ "$(grep -n -F "stop_agent \"\$AGENT_LABEL\"" "$REPO/site/install.sh" | head -1 | cut -d: -f1)" -lt "$(grep -n -F "for bin in openref openref-mcp openref-connectd" "$REPO/site/install.sh" | cut -d: -f1)" ]'
check "main has no bare bootout of the agent" '! grep -q -F "launchctl bootout \"gui/\$(id -u)/\$AGENT_LABEL\"" "$REPO/site/install.sh"'
check "main calls install_agent with the new log and the old /tmp log" 'grep -q -F "install_agent \"\$AGENT_LABEL\" \"\$AGENT_PLIST\" \"\$SUPPORT/bin/openref-connectd\" \"\$CONNECTD_LOG\" \"/tmp/openref-connectd.log\"" "$REPO/site/install.sh"'
check "CONNECTD_LOG = ~/Library/Logs/OpenRef/connectd.log" 'grep -q -F "CONNECTD_LOG=\"\$HOME/Library/Logs/OpenRef/connectd.log\"" "$REPO/site/install.sh"'
check "no StandardErrorPath to /tmp" '! grep -q "StandardErrorPath</key><string>/tmp" "$REPO/site/install.sh"'

echo "== uninstall: 証明書がキーチェーンにあり信頼されている → 証明書を信頼設定ごと消す(SHA-1 で指定)"
( new_home u1; source "$T/uninst.sh"; fake_security; guard; : > "$T/calls"
  C="$T/u1.pem"; H="$(mkcert "$C")"; printf '%s\n%s\n' OTHERHASH000 "$H" > "$T/kc"; echo "$C" > "$T/trust"
  run_out untrust_localhost_cert "$C" "$T/missing.pem"
  has "message" "キーチェーンから外しました" "$out"
  check "deleted by SHA-1 with -t in login keychain" 'grep -q -x -F "security delete-certificate -Z $H -t $HOME/Library/Keychains/login.keychain-db" "$T/calls"'
  check "other certificate kept" '[ "$(cat "$T/kc")" = OTHERHASH000 ]'
  check "trust gone" '[ ! -s "$T/trust" ]'
  check "no remove-trusted-cert needed" '! grep -q remove-trusted-cert "$T/calls"'
  check "real security never reached" '! grep -q PATH-STUB "$T/calls"' )
ended $?

echo "== uninstall: 信頼設定だけ残っている(証明書はキーチェーンに無い)→ remove-trusted-cert"
( new_home u2; source "$T/uninst.sh"; fake_security; guard; : > "$T/calls"
  C="$T/u2.pem"; mkcert "$C" >/dev/null; : > "$T/kc"; echo "$C" > "$T/trust"
  run_out untrust_localhost_cert "$C"
  has "message" "外しました" "$out"
  check "remove-trusted-cert <file>" 'grep -q -x -F "security remove-trusted-cert $C" "$T/calls"'
  check "no delete-certificate" '! grep -q delete-certificate "$T/calls"' )
ended $?

echo "== uninstall: 削除に失敗(パスワードの確認を取り消した等)→ 止まらず、残った物を出す"
( new_home u3; source "$T/uninst.sh"; fake_security; guard; : > "$T/calls"
  C="$T/u3.pem"; H="$(mkcert "$C")"; echo "$H" > "$T/kc"; echo "$C" > "$T/trust"
  FAKE_DEL_FAIL=1 FAKE_RMTRUST_FAIL=1 run_out untrust_localhost_cert "$C"
  ok "continues under set -e (reached the next line)"
  has "names what is left (cert + trust)" "ログインキーチェーンの証明書 と 信頼設定 が残っています" "$out"
  has "shows the hash" "$H" "$out" )
ended $?

echo "== uninstall: キーチェーンに無く信頼もされていない → 何もしない・何も出さない / 証明書でないファイル → 注意だけ"
( new_home u4; source "$T/uninst.sh"; fake_security; guard; : > "$T/calls"
  C="$T/u4.pem"; mkcert "$C" >/dev/null; : > "$T/kc"; : > "$T/trust"
  run_out untrust_localhost_cert "$C"
  check "silent" '[ -z "$out" ]'
  check "no delete / remove" '! grep -q -E "delete-certificate|remove-trusted-cert" "$T/calls"'
  echo "not a cert" > "$T/bad.pem"
  run_out untrust_localhost_cert "$T/bad.pem"
  has "unreadable cert: notice" "証明書として読めない" "$out"
  run_out untrust_localhost_cert "$T/none1.pem" "$T/none2.pem"
  check "no files: silent" '[ -z "$out" ]' )
ended $?

echo "== uninstall: ログを消す(フォルダ・自分の /tmp の旧ログ。リンクは辿らない)"
( new_home u5; source "$T/uninst.sh"; fake_security; guard
  mkdir -p "$HOME/Library/Logs/OpenRef"; echo x > "$HOME/Library/Logs/OpenRef/connectd.log"; echo x > "$T/old.log"
  echo keep > "$T/t2.log"; ln -s "$T/t2.log" "$T/old-link.log"
  remove_logs "$HOME/Library/Logs/OpenRef" "$T/old.log"; remove_logs "$HOME/Library/Logs/OpenRef" "$T/old-link.log"
  check "log folder removed" '[ ! -e "$HOME/Library/Logs/OpenRef" ]'
  check "old log removed" '[ ! -e "$T/old.log" ]'
  check "symlink target kept" '[ "$(cat "$T/t2.log")" = keep ]' )
ended $?

echo "== uninstall: main の中身(本文を読むだけ)"
check "untrusts both cert locations" 'grep -q -F "untrust_localhost_cert \"\$SUPPORT/certs/openref-localhost.pem\" \"\$OLD_SUPPORT/certs/refract-localhost.pem\"" "$REPO/site/uninstall.sh"'
check "removes logs after stopping the agent" '[ "$(grep -n -F "remove_logs \"\$HOME/Library/Logs/OpenRef\" \"/tmp/openref-connectd.log\"" "$REPO/site/uninstall.sh" | cut -d: -f1)" -gt "$(grep -n -F "launchctl bootout" "$REPO/site/uninstall.sh" | head -1 | cut -d: -f1)" ]'

echo
pass="$(grep -c '^ok$' "$RESULTS")"; fail="$(grep -c '^FAIL$' "$RESULTS")"
EXPECT=43
echo "install-connectd: $pass ok, $fail failed (expected $EXPECT checks)"
[ "$fail" = 0 ] && [ "$((pass+fail))" = "$EXPECT" ]
