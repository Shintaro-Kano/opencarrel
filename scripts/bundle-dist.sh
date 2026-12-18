#!/bin/bash
# 配布物(openref-macos-arm64.tar.gz)を作る: 版の検査 → release build → 組み立て → sha256。
# .github/workflows/release.yml(GitHub Release)が呼ぶ。手元で同じ物を作るときもこれを使う。
# 使い方:
#   scripts/bundle-dist.sh [--check-only | --no-build] <stage dir> <X.Y.Z>
#     <stage dir> は target/ の下の、名前が -dist で終わるフォルダだけ(例: target/release-dist)。中身は毎回消して作り直す
#     --check-only  版の検査だけして終わる(build も組み立てもしない)
#     --no-build    build を飛ばし、target/release にある物で組み立てる
# 出し物: <stage>/dl/openref-macos-arm64.tar.gz・.tar.gz.sha256・VERSION(tar の VERSION と同じ 1 行 = app の新版確認が読む)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

fail() {
  if [ -n "${GITHUB_ACTIONS:-}" ]; then echo "::error::$*"; fi
  echo "エラー: $*" >&2
  exit 1
}
USAGE="usage: scripts/bundle-dist.sh [--check-only | --no-build] <stage dir> <X.Y.Z>"

MODE=all
case "${1:-}" in
  --check-only) MODE=check; shift ;;
  --no-build) MODE=nobuild; shift ;;
esac
# 引数はちょうど 2 つ(余った引数・後ろに置いた --no-build を黙って無視しない)
if [ $# -ne 2 ]; then fail "引数は <stage dir> <X.Y.Z> の 2 つ($# 個あった)。$USAGE"; fi
STAGE="$1"
VER="$2"
# stage は毎回 rm -rf する = target/<名前>-dist の形だけ許す(target そのもの・target/release・絶対パス・.. などは拒む)
stage_ok() { [[ "$1" =~ ^target/[A-Za-z0-9][A-Za-z0-9_-]*-dist$ ]]; }
if ! stage_ok "$STAGE"; then fail "stage は target/<名前>-dist の形だけ: '$STAGE'"; fi
# symlink の stage と target も初めに止める(build の後で止まると build が無駄になる。消す直前にもう一度見る)
if [ -L "$STAGE" ] || [ -L target ]; then fail "stage と target は symlink にしない: '$STAGE'"; fi

# 1. 版の検査。版の出どころは Cargo.toml の [workspace.package] version 1 つ(tauri.conf.json に version を置かない =
#    Tauri が CARGO_PKG_VERSION を Info.plist と package_info に使う)。app/package.json も同じ値で揃える
# 版は X.Y.Z の 3 つ組だけ(app の新版確認 = core update.rs は pre-release / build metadata を読めず、配布後の全クライアントで確認が失敗する)
if ! [[ "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  fail "版は X.Y.Z の形だけ(dl/VERSION を app が読めない): $VER"
fi
CARGO_VER="$(python3 -c 'import tomllib, pathlib; print(tomllib.loads(pathlib.Path("Cargo.toml").read_text())["workspace"]["package"]["version"])')"
PKG_VER="$(python3 -c 'import json, pathlib; print(json.loads(pathlib.Path("app/package.json").read_text())["version"])')"
echo "版: $VER / Cargo.toml $CARGO_VER / app/package.json $PKG_VER"
if [ "$VER" != "$CARGO_VER" ] || [ "$VER" != "$PKG_VER" ]; then
  fail "版の不一致: $VER / Cargo.toml($CARGO_VER) / app/package.json($PKG_VER)"
fi
if [ "$MODE" = check ]; then exit 0; fi

# 2. build(--locked = Cargo.lock を書き換えない。古ければ止まる)
# 配布物に build した人のホームのパスを入れない: 依存の crate のソースの場所(<CARGO_HOME>/registry/src/…)が panic の場所の
# 文字列としてバイナリに入る = rustc の --remap-path-prefix で置き換える(組み立ての後に 4 つのバイナリを検査する)。
# RUSTFLAGS が変わると全部の crate を作り直す(普段の cargo build --release と行き来するたびに作り直しになる)
if [ "$MODE" = all ]; then
  export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo-home"
  cargo build --release --locked -p openref-cli -p openref-mcp -p openref-connectd
  (cd app && npm run tauri build -- --bundles app)
fi

# 3. 組み立て
# 消す直前にもう一度: repo の target/ の直下の -dist のフォルダであること(symlink は辿らせない)
if ! stage_ok "$STAGE" || [ -L "$STAGE" ] || [ -L target ]; then fail "stage を消さない: '$STAGE'"; fi
rm -rf "$STAGE"
# 組み立ての場所の名前は .noindex で終わらせる = Spotlight のアプリ検索に写しの .app を出さない
mkdir -p "$STAGE/bundle.noindex/bin" "$STAGE/bundle.noindex/word" "$STAGE/dl"
printf '%s\n' "$VER" > "$STAGE/bundle.noindex/VERSION"
# ライセンス(本体の MIT と、同梱する第三者の部品の表記)を配布物にも入れる
cp LICENSE THIRD-PARTY-NOTICES.md "$STAGE/bundle.noindex/"
cp -R target/release/bundle/macos/OpenCarrel.app "$STAGE/bundle.noindex/OpenCarrel.app"
# 安全網: build した .app の版が配る版と同じこと
PLIST_VER="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$STAGE/bundle.noindex/OpenCarrel.app/Contents/Info.plist")"
if [ "$PLIST_VER" != "$VER" ]; then
  fail "Info.plist CFBundleShortVersionString($PLIST_VER) != $VER"
fi
JIT_PLIST=crates/openref-connectd/entitlements.plist
for bin in openref openref-mcp openref-connectd; do
  cp "target/release/$bin" "$STAGE/bundle.noindex/bin/$bin"
  # connectd だけ JIT を許す(Word の整形 = JavaScriptCore の citeproc。Apple Silicon のシステムの JavaScriptCore は
  # allow-jit の entitlement が無いプロセスでは JIT を切る = 整形が数倍遅い)。hardened runtime は付けない
  if [ "$bin" = openref-connectd ]; then
    codesign --force -s - --entitlements "$JIT_PLIST" "$STAGE/bundle.noindex/bin/$bin"
  else
    codesign --force -s - "$STAGE/bundle.noindex/bin/$bin"
  fi
  codesign -v "$STAGE/bundle.noindex/bin/$bin"
done
# 安全網: connectd の署名に allow-jit が載っていること(載らなくても動くが黙って遅くなる)
codesign -d --entitlements - --xml "$STAGE/bundle.noindex/bin/openref-connectd" 2>/dev/null \
  | python3 -c 'import plistlib, sys; sys.exit(0 if plistlib.loads(sys.stdin.buffer.read() or b"<plist><dict/></plist>").get("com.apple.security.cs.allow-jit") is True else 1)' \
  || fail "openref-connectd の署名に com.apple.security.cs.allow-jit が無い($JIT_PLIST)"
# 安全網: 4 つのバイナリに build した人のホームのパスが無いこと(--no-build で普段の build を組み立てたときもここで止まる)
for bin in "$STAGE/bundle.noindex/OpenCarrel.app/Contents/MacOS/openref-app" "$STAGE/bundle.noindex/bin/openref" "$STAGE/bundle.noindex/bin/openref-mcp" "$STAGE/bundle.noindex/bin/openref-connectd"; do
  [ -f "$bin" ] || fail "検査するバイナリが無い: $bin"
  N="$(strings "$bin" | grep -c -F "$HOME/" || true)"
  if [ "$N" != 0 ]; then
    fail "$bin に build した人のホームのパスが $N 個ある(--remap-path-prefix を付けた build で作り直す = --no-build を外す)"
  fi
done
# 拡張の試験(extension/tests)は配布しない = 利用者に要らない(公開 repo には残る = CI が回す)
rsync -a --exclude ".DS_Store" --exclude "/tests" extension/ "$STAGE/bundle.noindex/extension/"
scripts/bundle-word.sh "$STAGE/bundle.noindex/word"  # OpenRef.dotm + OpenRef Dialog.app
# Tauri は bundle 全体を署名しないため ad-hoc で締め直す(無署名配布でも codesign -v を通す)
codesign --force --deep -s - "$STAGE/bundle.noindex/OpenCarrel.app"
codesign -v "$STAGE/bundle.noindex/OpenCarrel.app"
tar -czf "$STAGE/dl/openref-macos-arm64.tar.gz" -C "$STAGE/bundle.noindex" VERSION LICENSE THIRD-PARTY-NOTICES.md OpenCarrel.app bin extension word
# 安全網: tar にライセンスの 2 つが repo と同じ中身で入っていること
python3 scripts/check-licenses.py --tarball "$STAGE/dl/openref-macos-arm64.tar.gz" || fail "配布の tar のライセンスの表記が足りない"

# 4. sha256 と版番号ファイル(app の起動時の新版確認が読む = core update.rs の CHECK_URL = /dl/VERSION)
(cd "$STAGE/dl" && shasum -a 256 openref-macos-arm64.tar.gz > openref-macos-arm64.tar.gz.sha256)
printf '%s\n' "$VER" > "$STAGE/dl/VERSION"
echo "✓ $STAGE/dl/openref-macos-arm64.tar.gz (v$VER)"
