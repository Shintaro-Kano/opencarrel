#!/bin/bash
# 表示名の検査: アプリと Rust のソース(app/・crates/)に、旧い表示名 OpenRef / OpenNote / Bookshelf が戻っていないかを見る。
# 表示名は OpenCarrel(アプリ)・Library / Note / Shelf(3 つの空間)。旧名のままが正しい物(下の ALLOW)は除いて数える:
#   データの置き場・ログのフォルダ(~/Library/Logs/OpenRef)・Google Drive のフォルダ名・付属の道具(OpenRef Capture / OpenRef for Word)・Word の口の識別子・試験の偽フォルダ名。
# 文書・サイト・スクリプトは見ない(旧名を説明する文が正しく残る)。
# 使い方: bash scripts/check-brand-words.sh [repo のルート]   … 既定はこのファイルの親の親。旧名が残っていれば行を出して exit 1
set -uo pipefail
ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
cd "$ROOT" || exit 2

# 旧名のままが正しい型(この型を行から消してから、旧名が残るかを見る)
ALLOW='Application Support/OpenRef|Logs/OpenRef|…/OpenRef|OpenRef Capture|OpenRef for Word|OpenRef for Wiki|OpenRef\.dotm|OpenRef Dialog|OpenRef(Cite|Dotm|Data)|X-OpenRef|drive/OpenRef|OpenRef/All Papers|OpenRef Wiki|"OpenRef"|b\.join\("OpenRef'
# 丸ごと見ないファイル: Word の口(旧名のまま)・データの置き場の名前を決める所・Google Drive のフォルダ名を扱う所
SKIP=':!crates/openref-connectd/src/word_v2.rs :!crates/openref-connectd/src/word.rs :!crates/openref-core/src/datadir.rs :!crates/openref-core/src/mount.rs'

# shellcheck disable=SC2086
left="$(git grep -nE 'OpenRef|OpenNote|Bookshelf' -- app crates $SKIP 2>/dev/null \
  | perl -ne 'BEGIN { $a = shift } my $l = $_; (my $s = $l) =~ s/$a//g; print $l if $s =~ /OpenRef|OpenNote|Bookshelf/' "$ALLOW")"

if [ -n "$left" ]; then
  echo "旧い表示名が残っています(表示名は OpenCarrel・Library / Note / Shelf。旧名のままが正しい物なら scripts/check-brand-words.sh の ALLOW へ):"
  echo "$left"
  exit 1
fi
echo "ok: brand words"
