#!/bin/bash
# テスト一式(CI・release・手元で同じものを走らせる唯一の一覧)。テストを足すときはここに 1 行足す。
# 前提: Rust(cargo)・Node.js 22.18+・python3・app/ で npm ci 済み(svelte-check が app/node_modules にある)
# 使い方: bash scripts/test-all.sh   … 全部走らせて最後に失敗の一覧を出す(1 つでも失敗すれば exit 1)
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH" # rustup を --no-modify-path で入れた環境向け

FAILED=()
run() {
  local name="$1"
  shift
  echo "==> $name"
  if "$@"; then
    echo "    ok: $name"
  else
    echo "    FAILED: $name" >&2
    FAILED+=("$name")
  fi
}

# Rust(実 API / 実 PDF / 実 DB のものは #[ignore])
run "cargo test" cargo test --workspace --locked
# フロント: Svelte / TS の型検査(errors で失敗・warnings は数だけ出る)
run "svelte-check" npm --prefix app run --silent check
# PdfViewer の純関数・PDF 埋め込み注釈の無害化(XSS の防壁)・英語辞書の網羅・参照エディタの CSL ⇄ フォーム値
run "viewer util" node app/src/lib/viewer/util.test.mjs
run "viewer embedded" node app/src/lib/viewer/embedded.test.mjs
# PDF ビューアの右バーの開閉(実部品 PdfViewer + jsdom・pdf.js は偽物): ボタン / 既定は開 / 閉じた状態の ⌘F・⌕ で開いて検索欄へ / 隠れたビューアは開かない
run "viewer side" node app/src/lib/viewer/side.test.mjs
# PDF ビューアのヘッダーの段: 読めた後は出さない・読込中と失敗は題名と ×・診断はツールバー・詳細の「この添付を読む」は 2 本目以降だけ
run "viewer head" node app/src/lib/viewer/head.test.mjs
# pdf.js の層の CSS(viewer/pdf-layers.css = pdf_viewer.css の抜粋): 上流に在る規則だけ・同じ順・宣言を抜かない・頭の版 = pdfjs-dist の版・読む変数は宣言か両ビューアの setProperty・pdf_viewer.css の import が無い
run "viewer pdf css" node app/src/lib/viewer/pdfcss.test.mjs
run "i18n" node app/src/lib/i18n.test.mjs
# フォルダ・ラベルの名前順 / 件数順の比較関数(core の COLLATE NOCASE と同じ並び)
run "sort" node app/src/lib/sort.test.mjs
# フォルダ・ラベルの名前の規則(core と同じ = trim・フォルダは `/` 不可で同じ親の下・ラベルは全体で COLLATE NOCASE 一意)
run "folders" node app/src/lib/folders.test.mjs
# 参照エディタの CSL ⇄ フォーム変換(cslForm.ts)
run "editor csl" node app/src/lib/cslForm.test.mjs
# Note の描画: DOMPurify の許可リストと URL 規則・<style> の掃除・asset URL・表の分割(jsdom)・作者の data-wk-* が遷移の印にならない・contain の文字列 / リンク抽出の fixture が core と一致
run "wiki render" node app/src/lib/wiki/render.test.mjs
run "wiki links" node app/src/lib/wiki/links.test.mjs
# 実部品(Svelte 5 + jsdom)の 5 本は土台 app/src/lib/wiki/test-harness.mjs(loader・jsdom の global 化・Tauri の偽物)を共有。MediaView: page の差し替えで確かめていない src の PDF iframe を作らない
run "wiki mediaview" node app/src/lib/wiki/mediaview.test.mjs
# Note の編集(実部品 + 実 CodeMirror + jsdom・invoke は差し替え): 自動保存の debounce・conflict の分岐・外部の書換え・caret への挿入・保存に失敗したまま閉じない・PICK_EXT = core の media_kind
run "wiki edit" node app/src/lib/wiki/edit.test.mjs
# Note のチャット(実部品 + jsdom・invoke と event "wiki-chat" は差し替え): stream-json の reducer・送信と文脈・変更の一覧と元に戻す・診断と異常終了・右端の柱(ChatDock)= 状態を読めない間はボタンなし・Note のフォルダを選ぶ前でも門はチャットの設定だけ・チャット無効は破線の絵で押すと同意の窓・幅とつまみ
run "wiki chat" node app/src/lib/chat/chat.test.mjs
# App の組立て(実部品 App.svelte + jsdom): 一覧の右ペインの開閉(2 列・ヘッダーの ▣ = PaneToggle・⌘⌥I の振り分け)・行の選択で開かない・reveal は行を見せる・チャットの入力欄の Esc・PDF のタブ
run "app shell" node app/src/lib/app.test.mjs
# 窓の中に Tab の焦点を留める（lib/focusTrap.ts = 骨格 Modal と自前の枠の窓が同じ関数）
run "focus trap" node app/src/lib/focustrap.test.mjs
# CSP の違反の toast（lib/unhandled.ts）: 鍵は指定 + scheme だけ（パスを画面に出さない）・同じ鍵は起動の間に 1 回
run "csp toast" node app/src/lib/unhandled.test.mjs
# 本棚: 純関数(検索 NFKC + AND・並び・dir の索引・上限つきの設定・asset の区間)と組立て(実部品 App.svelte + jsdom): 見出しのメニュー・タブの永続と復元・⌘N / ⌘A / Esc / `/` / ドロップの遮断・表紙と温め。
# range = 読み手の読み方(偽の fetch): 1 区間の上限を Rust の MAX_LEN と結ぶ・素の GET を出さない・no-store・同時 16・閉じた後は呼ばない
run "shelf tree" node app/src/lib/shelf/tree.test.mjs
# 本棚の本へのリンク(openref://shelf?shelf=&path=&page=)の解釈(エンコード・+・NFC / NFD・絶対パスと .. の拒否・頁の形)・描画の分類・棚と本の引き当て(自動の棚が先・同じ名前・NFD)
run "shelf link" node app/src/lib/shelf/link.test.mjs
run "shelf" node app/src/lib/shelf/shelf.test.mjs
run "shelf range" node app/src/lib/shelf/range.test.mjs
run "shelf viewer" node app/src/lib/shelf/viewer.test.mjs
# 読み手の文書内検索の純関数(照合 = 空白を除く + NFKC + 小文字・raw の位置・全ページの読み方 = 持っているページは読まない / 中断は待たない / fatal で止まる / 上限 / 文字なしの本)
run "shelf pdftext" node app/src/lib/shelf/pdftext.test.mjs
# EPUB の読み手の土台(jsdom): 相対 href の解決・本文の無害化(script / on* / 外の URL / CSS の url() とエスケープ / CSP の meta)・読書位置の値
run "shelf epub" node app/src/lib/shelf/epub.test.mjs
run "shelf epubview" node app/src/lib/shelf/epubview.test.mjs
# IME ガード(実部品 + jsdom): かなの確定 Enter・取消 Esc(isComposing / keyCode 229)をページ内検索・検索欄・window の Esc・モーダルが拾わない
run "wiki ime" node app/src/lib/wiki/ime.test.mjs
# エラーの契約(実部品 wiki.svelte.ts + jsdom): wiki_run の {"code","message"} を ipc.ts が解き、画面は code(rebuilding / bad_query)で分岐・欄と toast は message
run "wiki ipc" node app/src/lib/wiki/ipc.test.mjs
# ワークスペースの切替(実部品 wiki.svelte.ts + jsdom・invoke は差し替え): 一覧(新しい順・現在は ✓)・切替は先に保存してからタブをホームへ・履歴から外す・仮の状態からの最初の読みは変化と見ない
run "wiki workspaces" node app/src/lib/wiki/workspaces.test.mjs
# 遷移(実部品 wiki.svelte.ts / WikiHeader / WikiPage / ShadowPage / WikiLinkMenu + jsdom): タブの中の戻る / 進む(位置ごと・保存してから・改名とゴミ箱の追随・‹ ›・⌘[ ⌘])・リンクの右クリックのメニュー・中クリック = 新しいタブ
run "wiki nav" node app/src/lib/wiki/nav.test.mjs
# リンクのプレビュー(実部品 preview.svelte.ts / WikiPreview / ShadowPage / WikiResults / WikiInfo / ChatMd + jsdom): 乗せると浮き窓・離れる / Esc / 外側で閉じる・まだ無いページ・中のリンク・#見出し・大きなページの loading=lazy
run "wiki preview" node app/src/lib/wiki/preview.test.mjs
# 画像を大きく見る覆い(実部品 lightbox.svelte.ts / WikiLightbox / ShadowPage + jsdom): 押すと覆い・← →・Esc・リンクで包んだ画像はリンクが勝つ・⌘ / 中クリック = 新しいタブ・幅合わせ / 等倍・ホイール・ドラッグ
run "wiki lightbox" node app/src/lib/wiki/lightbox.test.mjs
# 最近開いたページ(実部品 recent.svelte.ts / WikiSearch / WikiPage + jsdom): ui_wiki_recent の読み書き(壊れた JSON・読めない間は書かない・上限・外したワークスペース)・検索欄の下に重ねる一覧・× ・開く・旗を下ろす・IME・本文とエディタを隠さない・結果一覧から戻ると位置へ
run "wiki recent" node app/src/lib/wiki/recent.test.mjs
# 右ペインの目次の開閉を覚える(実部品 wiki.svelte.ts / WikiInfo + jsdom): 既定は開く・ui_wiki_toc だけを書く・起動し直しても畳んだまま(子のプロセス)・前の版の読み方との往復
run "wiki toc" node app/src/lib/wiki/toc.test.mjs
# 左の列の幅(実部品 App / SidebarGrip / sidebarw.svelte.ts + jsdom): 離したときに 1 回だけ確定・モードごと(ui_sidebar_w)・範囲・ダブルクリック・キー・集中モードでは出さない・本棚にも(shelf の鍵・前の版との読み書き)・壊れた JSON
run "sidebar width" node app/src/lib/sidebarw.test.mjs
# 書く道具(実部品 WikiPage / WikiCite + 実 CodeMirror + jsdom): 文献の引用(リンクの形・貼り付けの判定の順・貼った DOI / PubMed の URL のメニュー・蔵書の検索・窓)・字数・見出しで畳む・表の中の Tab
run "wiki write" node app/src/lib/wiki/write.test.mjs
# 集中モード(実部品 App.svelte + jsdom): ⌘⌥S / ボタン / 札・木と右ペインとヘッダーを隠す・設定に書かない・集中中の ⌘⌥I と / は効かず ⌘⌥C は効く
run "wiki focus" node app/src/lib/wiki/focus.test.mjs
# Word: citeproc 実整形(同梱スタイル・型・誌名スタイル。citeproc と cite-core の読込は word/test-lib.cjs)・OpenRef.dotm の整形とダイアログ・dotm の生成器
run "word cite" node word/test-cite.cjs
run "word styles" node word/test-styles.cjs
run "word dotm-render" node word/test-dotm-render.cjs
run "word dialog-dotm" node word/test-dialog-dotm.cjs
run "word dialog-pages" node word/test-dialog-pages.cjs
# Dialog.app(JXA)の窓の回し方: 3 秒たっても前面でないときだけログを 1 行・閉じた後は送らない(偽の Cocoa と時計で show() を回す)
run "word dialog-host" node word/test-dialog-host.cjs
run "dotm build" python3 word/dotm/test-build.py
# Chrome 拡張(OpenRef Capture)
run "capture extension" node --test extension/tests/capture.test.cjs
# 配布物のシェルの構文(bash -n は最初のファイルしか見ないので 1 本ずつ)・インストーラの Claude Desktop 登録(偽 HOME・偽 ps)・依存のライセンス
for f in site/install.sh site/uninstall.sh scripts/bundle-dist.sh scripts/bundle-word.sh scripts/build-dialog-host.sh word/dotm/e2e/run.sh scripts/test-all.sh scripts/test-install-desktop-mcp.sh scripts/test-install-connectd.sh scripts/test-install-tarball.sh scripts/check-brand-words.sh; do
  run "shell syntax $f" bash -n "$f"
done
run "install desktop-mcp" /bin/bash scripts/test-install-desktop-mcp.sh   # /bin/bash 3.2 = curl | bash の利用者が使う bash
run "install connectd" /bin/bash scripts/test-install-connectd.sh   # 取込サービスの LaunchAgent とログ・localhost 証明書の信頼の解除(偽 HOME・偽 security / launchctl)
run "install tarball" /bin/bash scripts/test-install-tarball.sh   # 展開の前の .sha256 の照合: 合う / 合わない / 無い / 形でない(偽 HOME・手元の http.server)
run "licenses" python3 scripts/check-licenses.py
run "licenses tarball" python3 scripts/check-licenses.py --self-test-tarball   # 配布の tar に LICENSE と THIRD-PARTY-NOTICES.md(bundle-dist.sh が --tarball で見る)
run "brand words" bash scripts/check-brand-words.sh
# TLS の provider は ring だけ = Cargo.lock に aws-lc の crate が戻ったら止める(run は命令をそのまま走らせる = 否定は関数の中で)
no_aws_lc() {
  local g=0
  grep -n '^name = "aws-lc' Cargo.lock || g=$?
  case "$g" in
    0) echo "    Cargo.lock に aws-lc の crate がある(上の行)= rustls の provider を ring だけに戻す" >&2; return 1 ;;
    1) return 0 ;;
    *) echo "    Cargo.lock を読めない(grep の exit ${g})= 検査できていない" >&2; return 1 ;;
  esac
}
run "no aws-lc" no_aws_lc
# pdf.js の補助データ(cmaps / standard_fonts / wasm / iccs)を写せるか = pdfjs-dist の配置が変わったらここで止まる
run "pdf assets" node scripts/copy-pdf-assets.mjs
# 手元だけの追加の検査(任意): scripts/local/ の *.sh を 1 本ずつ回す。フォルダが無ければ飛ばす
for f in scripts/local/*.sh; do
  [ -f "$f" ] && run "local $(basename "$f" .sh)" bash "$f"
done

echo
if [ ${#FAILED[@]} -gt 0 ]; then
  echo "FAILED (${#FAILED[@]}): ${FAILED[*]}" >&2
  exit 1
fi
echo "ALL PASS"
