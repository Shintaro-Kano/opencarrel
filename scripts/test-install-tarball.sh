#!/bin/bash
# install.sh の「展開の前に配布物を .sha256 と照合する」を、偽の HOME・手元の http.server で回す試験。
# 合う / 合わない / ハッシュが無い / ハッシュの形でない の 4 通りと、macOS の版の下限(偽の sw_vers で 13 / 14 / 15)。本物の HOME・/Applications・LaunchAgent には触れない(関数だけを読み込む)。
# 前提: macOS(shasum)・python3。使い方: bash scripts/test-install-tarball.sh(scripts/test-all.sh からも呼ばれる)
set -u
cd "$(dirname "$0")/.."
REPO="$PWD"
T="$(mktemp -d)"
if [ -z "$T" ] || [ ! -d "$T" ]; then echo "ABORT: 一時フォルダを作れない(mktemp)" >&2; exit 99; fi
SRV=""
cleanup() { if [ -n "$SRV" ]; then kill "$SRV" 2>/dev/null; wait "$SRV" 2>/dev/null; fi; rm -rf "$T"; }
trap cleanup EXIT
RESULTS="$T/results"; : > "$RESULTS"
ok()  { echo ok   >> "$RESULTS"; echo "  ok   $1"; }
bad() { echo FAIL >> "$RESULTS"; echo "  FAIL $1"; }
has() { case "$3" in *"$2"*) ok "$1" ;; *) bad "$1 (出力: $3)" ;; esac; }

# 関数だけを読み込む(末尾の main "$@" を落とす)。最終行が main "$@" でなければ止める(main は本物の /Applications・launchctl に触る)
[ "$(tail -n 1 "$REPO/site/install.sh")" = 'main "$@"' ] || { echo "ABORT: install.sh の最終行が main \"\$@\" ではない" >&2; exit 99; }
sed '$d' "$REPO/site/install.sh" > "$T/inst.sh"

HOME="$T/home"; export HOME; mkdir -p "$HOME"
# 本物の HOME に触る事故を止める(HOME を $(…) の中で変えると親に残らない → ここで必ず止まる)
guard() { case "$HOME" in "$T"/*) ;; *) echo "ABORT: HOME is not under the test dir: $HOME" >&2; kill -TERM $$; exit 99 ;; esac; }
guard

# 配布物の偽物と、それを配る http.server(127.0.0.1・空いているポート)
W="$T/www"; mkdir -p "$W/dl" "$T/src/OpenCarrel.app"
echo "9.9.9" > "$T/src/VERSION"
tar -czf "$W/dl/openref-macos-arm64.tar.gz" -C "$T/src" VERSION OpenCarrel.app
(cd "$W/dl" && shasum -a 256 openref-macos-arm64.tar.gz > openref-macos-arm64.tar.gz.sha256)
python3 -I -u -m http.server 0 --bind 127.0.0.1 --directory "$W" > "$T/srv.log" 2>&1 &
SRV=$!
PORT=""
for _ in $(seq 1 50); do
  PORT="$(sed -n 's/.*port \([0-9][0-9]*\).*/\1/p' "$T/srv.log" | head -n 1)"
  [ -n "$PORT" ] && break
  sleep 0.1
done
[ -n "$PORT" ] || { echo "ABORT: http.server が起動しない: $(cat "$T/srv.log")" >&2; exit 99; }
URL="http://127.0.0.1:$PORT/dl/openref-macos-arm64.tar.gz"
curl -fsS -o "$T/got.tar.gz" "$URL" || { echo "ABORT: http.server から tar を取れない" >&2; exit 99; }

# 1 ケース = サブシェル(source した install.sh の set -e が効いた状態)。関数は $(…) の外で呼び、出力はファイルへ逃がす
# $1 = 落とした tar・$2 = .sha256 の URL → $T/rc と $T/out
verify() {
  (
    guard
    # shellcheck disable=SC1091
    . "$T/inst.sh"
    set +e
    verify_tarball "$1" "$2" > "$T/out" 2>&1
    echo $? > "$T/rc"
  )
}

echo "==> 合う"
verify "$T/got.tar.gz" "$URL.sha256"
has "合う: 0 を返す" "rc=0" "rc=$(cat "$T/rc")"
has "合う: 確かめたと出す" "ハッシュ(sha256)を確かめました" "$(cat "$T/out")"

echo "==> 合わない(転送の途中で壊れた tar)"
cp "$T/got.tar.gz" "$T/broken.tar.gz"; printf 'x' >> "$T/broken.tar.gz"
verify "$T/broken.tar.gz" "$URL.sha256"
has "合わない: 1 を返す(止まる)" "rc=1" "rc=$(cat "$T/rc")"
has "合わない: 原因を出す" "配布元の値と合いません" "$(cat "$T/out")"
has "合わない: 再実行を案内する" "もう一度インストーラを実行してください" "$(cat "$T/out")"
case "$(cat "$T/out")" in *安全* | *改竄* | *改ざん*) bad "合わない: 文言に「安全」「改竄」を書かない" ;; *) ok "合わない: 文言に「安全」「改竄」を書かない" ;; esac

echo "==> ハッシュが無い(404)"
verify "$T/got.tar.gz" "http://127.0.0.1:$PORT/dl/none.tar.gz.sha256"
has "無い: 0 を返す(警告して続ける)" "rc=0" "rc=$(cat "$T/rc")"
has "無い: 確かめられなかったと出す" "ハッシュ(sha256)を取れませんでした" "$(cat "$T/out")"

echo "==> ハッシュの形でない(取れたが中身が違う)"
echo "<html>not a hash</html>" > "$W/dl/odd.sha256"
verify "$T/got.tar.gz" "http://127.0.0.1:$PORT/dl/odd.sha256"
has "形でない: 1 を返す(止まる)" "rc=1" "rc=$(cat "$T/rc")"
has "形でない: 読めないと出す" "ファイルを読めませんでした" "$(cat "$T/out")"

echo "==> 大文字のハッシュも同じに読む"
tr 'a-f' 'A-F' < "$W/dl/openref-macos-arm64.tar.gz.sha256" > "$W/dl/upper.sha256"
verify "$T/got.tar.gz" "http://127.0.0.1:$PORT/dl/upper.sha256"
has "大文字: 0 を返す" "rc=0" "rc=$(cat "$T/rc")"

echo "==> main の順(落とす → 照合 → 展開)"
L_DL="$(grep -n 'curl -fsSL -o "$TMP/dl/openref-macos-arm64.tar.gz"' "$REPO/site/install.sh" | head -n 1 | cut -d: -f1)"
L_VF="$(grep -n 'verify_tarball "$TMP/dl/openref-macos-arm64.tar.gz" "$TARBALL_URL.sha256" || exit 1' "$REPO/site/install.sh" | head -n 1 | cut -d: -f1)"
L_TX="$(grep -n 'tar -xzf "$TMP/dl/openref-macos-arm64.tar.gz"' "$REPO/site/install.sh" | head -n 1 | cut -d: -f1)"
if [ -n "$L_DL" ] && [ -n "$L_VF" ] && [ -n "$L_TX" ] && [ "$L_DL" -lt "$L_VF" ] && [ "$L_VF" -lt "$L_TX" ]; then
  ok "main は落とした後・展開の前に照合し、合わなければ exit 1"
else
  bad "main の順が 落とす → 照合 → 展開 でない(行: ${L_DL:-なし} / ${L_VF:-なし} / ${L_TX:-なし})"
fi
if grep -q 'curl -fsSL "$TARBALL_URL" | tar' "$REPO/site/install.sh"; then bad "照合しないで展開する経路(curl | tar)が残っている"; else ok "照合しないで展開する経路(curl | tar)が無い"; fi

echo "==> macOS の版の下限(偽の sw_vers で 13 / 14 / 15)"
mkdir -p "$T/bin"
for v in 13.6.1 14.0 15.2; do
  printf '#!/bin/bash\n[ "$1" = -productVersion ] && echo %s\n' "$v" > "$T/bin/sw_vers"; chmod +x "$T/bin/sw_vers"
  (
    guard
    PATH="$T/bin:$PATH"
    . "$T/inst.sh"
    set +e
    check_macos_version "$(sw_vers -productVersion)" > "$T/out" 2>&1
    echo $? > "$T/rc"
  )
  case "$v" in
    13.*)
      has "macOS $v: 1 を返す(止まる)" "rc=1" "rc=$(cat "$T/rc")"
      has "macOS $v: アプリが開かないと出す" "14 より前の macOS ではアプリが開きません" "$(cat "$T/out")"
      has "macOS $v: 何も変えないと出す" "何も変えずに止めます" "$(cat "$T/out")" ;;
    *)
      has "macOS $v: 0 を返す" "rc=0" "rc=$(cat "$T/rc")"
      has "macOS $v: 何も出さない" "out=" "out=$(cat "$T/out")" ;;
  esac
done
L_OS="$(grep -n 'check_macos_version "$(sw_vers -productVersion)" || exit 1' "$REPO/site/install.sh" | head -n 1 | cut -d: -f1)"
if [ -n "$L_OS" ] && [ -n "$L_DL" ] && [ "$L_OS" -lt "$L_DL" ]; then ok "main は落とす前に版を見て、14 未満なら exit 1"; else bad "main の版の検査が無いか、落とした後にある(行: ${L_OS:-なし} / ${L_DL:-なし})"; fi

guard
N_OK="$(grep -c '^ok$' "$RESULTS")"; N_BAD="$(grep -c '^FAIL$' "$RESULTS")"
echo "install tarball: ok $N_OK / FAIL $N_BAD"
[ "$N_BAD" = 0 ] && [ "$N_OK" -gt 0 ]
