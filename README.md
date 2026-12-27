# OpenCarrel

**AI エージェント（Claude）統合型・macOS ローカル文献管理システム**  

サイト: [日本語](https://openref.unitedradiology.jp/) / [English](https://openref.unitedradiology.jp/en/)・English summary: [README.en.md](README.en.md)

OpenRef は 4.0.0 で **OpenCarrel** に名前が変わりました。変わった物は、アプリの名前（`/Applications/OpenCarrel.app`）と画面の表示です（画面の左上は Library〔文献〕/ **Note**〔ページ機能・旧称 OpenNote〕/ Shelf〔本棚〕）。**変わらない物**は、データの置き場（`~/Library/Application Support/OpenRef`）・CLI `openref`・MCP の登録名 `openref`・環境変数 `OPENREF_*`・`openref://` のリンク・配布サイトのドメイン・付属の道具の名前（OpenRef Capture・OpenRef for Word）です。更新は、インストーラをもう一度実行します（旧 `OpenRef.app` は片付きます。Dock に置いていた旧アイコンは、新しい `OpenCarrel.app` から置き直してください）。

- **License**: [MIT License](LICENSE)（第三者ソフトウェア表示: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)）
- **Trust & Privacy**: **Free forever** / **Open source (MIT)** / **No telemetry** / **アカウント登録不要**（詳細: [SECURITY.md](SECURITY.md)）
- **対応環境**: macOS 14 以降（Apple Silicon `arm64`。14 より前の macOS ではアプリが開きません）

---

## 特徴

1. **すべて端末ローカルで完結**: 書誌（CSL-JSON 正準）・PDF・ハイライト注釈・ノート・全文検索索引（和文 CJK 対応 FTS5）を `~/Library/Application Support/OpenRef/` に保持。クラウドアカウント不要・テレメトリ送信なし。PDF の保存先に OpenCarrel フォルダを選んだときや、蔵書の同期（既定は切）を使うときは、利用者が選んだそのフォルダにも PDF と変更の記録を書きます（OpenCarrel 自身はクラウドへ送りません）。
2. **PubMed / Crossref 機械確定**: PMID・DOI・URL や PDF ドロップ、Chrome 拡張からの 1 クリック保存で権威レジストリから正確な書誌を確定。撤回論文（Retraction）も自動検出。
3. **タブ型 PDF ビューア & 注釈**: アプリ内で複数 PDF をタブ表示し、ハイライト・下線・コメント注釈を付与。
4. **Word 引用プラグイン同梱**: Microsoft Word リボンの **OpenRef** タブから引用挿入・文献リスト自動整形（Vancouver / AMA / Radiology 等、CSL 約 1 万誌対応）。
5. **Claude から直接操作（MCP 統合）**: `openref-mcp` により Claude Code / Claude Desktop から蔵書検索・PDF 本文読取・注釈付与・ラベル整理を一気通貫で実行（書込前の自動バックアップ付き）。

---

## インストール（macOS Apple Silicon）

ターミナルで以下の 1 行を実行すると、`OpenCarrel.app`・常駐取込サービス (`openref-connectd`)・CLI (`openref`)・MCP サーバ (`openref-mcp`)・Chrome 拡張・Word アドインが一括で設置され、Claude Desktop が入っていればその設定にも MCP が登録されます（更新も同じコマンドを再実行するだけです）:

```bash
curl -fsSL https://openref.unitedradiology.jp/install.sh | bash
```

アンインストール（登録した論文・PDF データは消さずに残します）:

```bash
curl -fsSL https://openref.unitedradiology.jp/uninstall.sh | bash
```

### 初回セットアップ（拡張機能・Word・AI 連携）

1. **Chrome 拡張（OpenRef Capture）の有効化**
   - Chrome で `chrome://extensions` を開き、右上の「デベロッパーモード」を ON
   - 「パッケージ化されていない拡張機能を読み込む」から `~/Applications/OpenRef Capture` を選択
2. **Microsoft Word で引用を使う**
   - インストーラが Word の Startup フォルダにテンプレート `OpenRef.dotm` を置きます（ローカル証明書の信頼登録で macOS のパスワード確認が 1 回出ることがあります）
   - Word を終了して開き直すと、リボンに **OpenRef** タブが表示されます
3. **Claude Code / Claude Desktop との MCP 連携**
   - **Claude Code**:
     ```bash
     claude mcp add -s user openref "$HOME/Library/Application Support/OpenRef/bin/openref-mcp"
     ```
   - **Claude Desktop**: インストーラが登録します（Claude Desktop を導入して一度は起動していること、そして**実行時に Claude Desktop が起動していない**こと。起動中だった場合は Claude Desktop を ⌘Q してからインストーラをもう一度実行）。手で登録する場合は、Claude Desktop を完全終了（⌘Q）した状態で `~/Library/Application Support/Claude/claude_desktop_config.json` の `mcpServers` に以下を追加して起動:
     ```json
     {
       "mcpServers": {
         "openref": {
           "command": "/Users/<あなたのユーザー名>/Library/Application Support/OpenRef/bin/openref-mcp",
           "args": []
         }
       }
     }
     ```

---

## MCP サーバ (`openref-mcp`)

`openref-mcp` は 3 つのツール（`schema` / `sql` / `call`）ですべての蔵書操作を提供します（使い方の注記とコマンド一覧は `schema` ツールの応答に含まれます）。

| Tool | 役割 |
|---|---|
| `schema` | DB スキーマ（DDL）・利用規約・全コマンド一覧・DB 統計を返す |
| `sql` | 読み取り専用 SQL（`PRAGMA query_only` + SQLite Authorizer により `SELECT` 系のみ許可・10 秒上限） |
| `call` | GUI と同一の書込・読取コマンド群を実行（初回書込前に `backup/pre-agent-*.sqlite` へ自動スナップショットを作成。OpenCarrel / Note のチャットと、許可一覧（`OPENREF_MCP_ALLOW`）で起動したセッションは `backup/pre-chat-*.sqlite`） |

OpenCarrel の Note（ページ機能。NOTE でフォルダを選んだ後）のワークスペース（ページを置くフォルダ）も `call` の `wiki_*` で読み書きできます（`wiki_write` の上書きは上書き前を `wiki-history/` に退避）。読み書きの先は省略すると OpenCarrel の前面のタブのワークスペースで、複数のワークスペースを使うときは `wiki_*` の引数 `root`（`wiki_status` の `workspaces[].root`）で固定できます。OpenCarrel を更新した後は Claude Desktop / Claude Code を開き直してください（起動中の MCP は古い版のまま動き続けます）。環境変数 `OPENREF_MCP_ALLOW`（例 `read,wiki`）で起動すると、使えるコマンドをその一覧に絞れます。

### OpenCarrel / Note のチャット（任意・既定 OFF）

設定 › Note › チャット を有効にすると、タブ列の右端のボタン（または ⌘⌥C）で画面右端にチャットが開き、Claude と対話しながらワークスペースを編集できます。どのタブを開いていても同じ場所・同じ会話で、前面の物が発言に添えられます（Note = 開いているページと選択した範囲・PDF = 開いている文献と選択した本文・一覧 = 選んでいる文献。× で外せます）。

- **利用者が自分でインストールした Claude Code CLI（`claude` コマンド）** を子プロセスとして起動します。ログインはご自身の Claude Code のものを使います（チャットの [ログイン] はターミナルに `claude auth login` を開くだけ。ログアウトはターミナルで `claude auth logout`）。OpenCarrel は認証情報・API キーを保持しません。利用量はご自身の Claude のプランに計上されます（Claude Code に API キーや Bedrock / Vertex を設定している場合はその課金）。モデルはチャットの欄で選べます（`--model`）。
- 発言と、Claude が読んだページ・添付ファイル・蔵書の情報は、Claude Code を通じて **Anthropic に送信されます**。会話記録は Claude Code が `~/.claude/projects/` に保存します（チャットを無効にしても残ります。OpenCarrel が持つのは会話の id だけです）。
- Claude のふるまいは **Claude Code をターミナルで普通に使うときと同じ**です: 組み込みの道具（Read / Edit / Write / Bash / Web…）を確認なしで使え（`--permission-mode bypassPermissions`）、ご自身の Claude Code の設定（`~/.claude/`）と ワークスペースの `CLAUDE.md` を読みます。MCP は `openref-mcp`（蔵書と Note の全コマンド）だけを読み込みます。ふるまいの規則は ワークスペースの **`CLAUDE.md`** に書きます（無ければ初回に既定の文を置きます。自由に編集でき、OpenCarrel は上書きしません）。`wiki_write` / `wiki_move` で書いたページは上書き前の内容が `wiki-history/` に退避され、チャットの [元に戻す] で 1 件ずつ戻せます（Edit / Write / Bash で直接変えたファイルは追跡しません）。
- **会話のログ**（既定 ON・設定 › Note › チャットのログを chat-log/ に残す で OFF）: 発言・応答・使った道具・変えたファイルの一覧を ワークスペースの `chat-log/<日時> <最初の発言>.md` に追記します。ワークスペースの中なので検索と以後のチャットから参照できます（原本は Claude Code の `~/.claude/projects/`）。
- **参照フォルダと URL**: Note のページからワークスペースの外のファイルを指すリンクは、右ペインの home の「参照フォルダ」に親フォルダを追加すると、その下の PDF / html / 画像を内蔵の表示で開けます（読み取り専用。追加した範囲は再起動まで外せません）。http(s) のリンクは OS の既定のブラウザで開きます。

---

## CLI (`openref`) の使い方

インストーラ導入時は `~/Library/Application Support/OpenRef/bin/openref` に配置されます（必要に応じて PATH に追加してください）。

```bash
openref add https://pubmed.ncbi.nlm.nih.gov/36804602/   # PubMed URL
openref add 36804602                                     # PMID
openref add 10.1148/rg.230216                            # DOI
openref list
openref search pancreatic cancer
openref search 胆道                                      # 和文 OK（CJK per-char phrase）
openref show <KEY>                                       # --json で CSL-JSON
openref collections                                      # フォルダツリー
openref fetch-pdf --missing                              # OA 論文の PDF を自動取得（PMC AWS Open Data 等）
openref info
openref wiki status                                      # OpenCarrel の Note のワークスペース（read / search / write / move 等も）

# Paperpile JSON エクスポートからの一括インポート（同じ入力から再実行可能）
openref import paperpile "/path/to/Paperpile-Export.json" [--dry-run]
```

DB の既定パス: `~/Library/Application Support/OpenRef/openref.sqlite`（`--db` または環境変数 `OPENREF_DB` で上書き可）。

## ライブラリ移行（Paperpile / Zotero）

配布版 1.1.0 以降で利用できます。

メニューバーの「設定 › Library › 他の文献管理ソフトから移行…」で Paperpile または Zotero を選び、書誌ファイルと添付フォルダを指定します。
事前確認で新規・既存への追加・保留・PDF 不足・対象外・コピー容量を確認してから開始します。
移行中も画面を閉じてライブラリを閲覧でき、中止後は同じ入力で再確認すると保存済みの文献を再利用します。
過去の結果と JSON 保存、全文索引の再試行も同じ画面から行えます。

- **Paperpile**: ライブラリ全体の JSON を別途書き出し、PDF は「Download files as ZIP」で注釈を含めて取得します。ZIP を Finder で展開し、JSON と展開フォルダを選択します。JSON だけでも書誌を取り込めます。[公式手順](https://paperpile.com/h/bulk-download-PDFs/)
- **Zotero**: 「Export Library…」で Zotero RDF を選び、ノート・ファイル・PDF 注釈を含めます。RDF を選ぶと、その隣の files フォルダも参照します。元の登録・更新日時は引き継げません。[公式手順](https://www.zotero.org/support/kb/exporting)
- PDF は **コピー**が GUI の既定です。コピー先は、PDF の保存先に OpenCarrel フォルダを選んでいればその中の Library フォルダ、選んでいなければ OpenCarrel の Mac ローカル保存領域です（4.x までの Google Drive の保存先設定には追従しません）。リンクを選ぶ場合は、ZIP の展開フォルダを含め元ファイルの場所を保持してください。
- 同形式の移行元が1つなら GUI・CLI とも既定で再利用し、複数なら選択が必要です。同じライブラリの補完では「以前の移行に追加」を選びます。別ライブラリを同じ移行元にしないでください。新しい移行元を明示すると別の由来として扱うため、既存対象との対応を警告で確認してください。旧 Paperpile 取込の ID 照合には、同じライブラリであることの明示が必要です。
- 同じ移行元の別エクスポートに過去の取込との対応候補があれば、まず文献を保留します。IDだけで対応を確定しません。候補から同じ文献を選び、再確認すると書誌の不足分とPDFを追加できます。この場合、過去のノート・タグ・所属との対応は自動確定せず保留します。
- 既存の空でない編集値と、過去に適用後に削除・空にした書誌フィールドは保持し、未適用の不足情報だけを追加します。識別子の矛盾、同じ移行元の由来で確認できる削除済み文献、題名だけの候補、曖昧な添付は保留として報告します。確認候補の既存文献と曖昧なPDFは選択後に「選択内容で再確認」で確定します。入力内だけの重複候補は「新規として登録」（CLI decisions の item_key は `@new`）を選べます。適用時に識別子を再照合し、同一文献なら合流、矛盾なら保留します。未選択、削除済み対象、識別子の矛盾は保留します。
- 複数ノートを個別編集でき、PDF 内のハイライトやコメントは読み取り専用で閲覧できます。元 PDF のバイト列は変更しません。独自注釈への変換、既存 Word 文書の引用変換、双方向同期は含みません。

検証済み: Paperpile の小標本で文献・PDF・名前付きタグの適用と再実行。Zotero は公式公開 RDF とテスト用 graph でコレクション・著者順・ノート・全 PDF を検証。
Paperpile の現行 `folders` / `notes` は形式未確定のため、原情報と警告を保存するだけで階層・ノートへ変換しません。旧 `foldersNamed` と名前付きタグは対応済みです。現行 Zotero アプリの実書出し、両ソフト由来の注釈付き PDF は引き続き検証対象です。
画像・PDF 以外の添付、未対応フィールドは元情報をローカルに保存し、未対応の理由を結果に表示します。注意事項や不足があれば完全移行とは表示しません。

CLI は従来の Paperpile 引数を含め、事前退避・照合・履歴を備える共通処理を使います。Paperpile の既定はリンクです。PDF の場所は `--files` または `--mount` で明示してください。Drive の自動探索は行わず、指定がなければ書誌だけを取り込みます。

```sh
openref import paperpile /path/library.json --files /path/extracted --attachments copy --dry-run
openref import paperpile /path/library.json --files /path/extracted --attachments copy
openref import zotero /path/export.rdf --dry-run
openref import zotero /path/export.rdf
openref import history
openref import report RUN_ID
# 同じ入力から再開。別の書出しを追加する場合は --source-id SOURCE_ID
openref import paperpile /path/library.json --files /path/extracted --resume RUN_ID --report-json
```


既存文献の選択には `candidate_details` の `csl_sha256` も保存します。候補の書誌が変わった場合は選び直してください。`@new` にはこの値は不要です。

CLI の候補確定は `--decisions /path/choices.json` を使います。まず `--dry-run --report-json` の `source_id` / `input_sha256`、文献の `object_id` / `candidate_details`、添付の `id` / `file_options` を確認して、次の形のJSONを用意します。値は実際のプレビューに置き換え、同じ `--source-id` と添付ルートで再確認してから適用してください。

```json
{
  "source_id": "SOURCE_ID",
  "input_sha256": "INPUT_SHA256",
  "items": [{"object_id": "INPUT_OBJECT_ID", "item_key": "EXISTING_KEY", "csl_sha256": "CANDIDATE_CSL_SHA256"}],
  "files": [{"object_id": "INPUT_OBJECT_ID", "attachment_id": "ATTACHMENT_ID", "path": "/exact/candidate.pdf"}]
}
```

指定しない文献・添付は通常の判定を維持します。候補外のパスや別入力の選択は拒否します。既存文献の編集・削除、識別子の競合、PDFの変更は適用前にも検査し、選択で安全確認を解除しません。元ファイルへのリンクも同じ選択処理を使います。

---

## プライバシーと外部通信先

OpenCarrel はテレメトリ・アナリティクスを一切行いません。また、LLM の API キーをアプリ内に保持しません（OpenCarrel / Note のチャットを有効にしたときの送信は、利用者の Claude Code が Anthropic へ行います = 上の「OpenCarrel / Note のチャット」）。バックグラウンドの通信は、アプリ起動時の新版確認（配布サイトの版番号ファイルを 24 時間に 1 回まで取得・識別子なし・Settings で無効化可）だけで、それ以外の外部への HTTP(S) 通信は以下の機能を実行した際に限定されます（詳細は [SECURITY.md](SECURITY.md)）:

- **DOI / PubMed 書誌解決**: `eutils.ncbi.nlm.nih.gov`, `api.crossref.org`, `doi.org`（医書.jp の DOI がまだ doi.org で解決できないときだけ `webview.isho.jp`）。識別子の無いページ・PDF では、ページの題名・筆頭著者の姓・年、または PDF の題名か本文の冒頭（300 字まで）で `api.crossref.org` を検索
- **OA PDF 自動取得**: `pmc-oa-opendata.s3.amazonaws.com`（PMC AWS Open Data）、出版社のサイト（DOI の着地ページ・Crossref が示す PDF の URL・ページが宣言する `citation_pdf_url` へ通常の GET。Cookie なし・プライベート IP は拒否）、および環境変数 `OPENREF_EMAIL` をユーザーが明示設定した場合のみ `api.unpaywall.org`（Unpaywall・opt-in）
- **引用スタイルの選択・追加**: `www.zotero.org`（引用スタイルの窓を開いたときの索引 = 30 日キャッシュ・同梱 4 スタイル以外を初めて使うときの CSL）と、その代わり・言語ファイル用の GitHub `citation-style-language` リポジトリ（`raw.githubusercontent.com`）。取得した物はローカルにキャッシュ
- **新版の確認**: `openref.unitedradiology.jp/dl/VERSION`（起動時・前回から 24 時間以上経っていれば 1 回。版番号 1 行を読むだけで、User-Agent に動いている版が載る以外は何も送りません。新版があれば画面上部にお知らせ。自動では入れ替えません。**設定 › 起動時に新版を確認** のチェックを外すと取りに行きません）

---

## 5.4.3 の変更

- **OpenRef Capture（Chrome 拡張）0.3.9**: 論文の PDF をページの中に埋め込んで見せているサイトでも、保存を押すとその PDF が付くようになりました（ページに埋め込まれた PDF が 1 種類のときだけ。2 種類以上あるページでは、どれが本体か決められないので使いません）。こうしたページでは、DOI がページの URL にしか無いときも読み取ります。別の論文の PDF と分かったときは付けません。
- **アプリ本体・データの形式・Word のテンプレートは変わりません**（版の番号だけが上がります）。拡張の権限も増えていません。
- **更新の後に**: Chrome の `chrome://extensions` で OpenRef Capture を再読み込みし（版が 0.3.9 になります）、開いていた論文のページを読み込み直してから保存してください。Claude Desktop / Claude Code も開き直してください。

## 5.4.2 の変更

- **Library の一覧の直し**: 蔵書が 500 件を超えると、「すべて」やフォルダ・ラベル・検索の一覧が 500 件で切れていました（サイドバーの件数とは食い違い、超えた分は一覧に出ませんでした）。そのビューの全件を出します。一覧は全部の行を描くので、数千件の蔵書では一覧の切替や検索の表示が遅くなります。
- **Note の検索**: 結果の行の右クリックに「開く / 新しいタブで開く」を足しました。結果一覧の表示はタブごとになりました = 新しいタブでページを開いても、元のタブには結果一覧が読んでいた位置のまま残ります（検索の語と結果はワークスペースで 1 つのままです）。結果一覧を出したままサイドバーなどからページを開くと、結果一覧に隠れてページが見えなかったのを直しました。
- **PDF の本文の検索の直し**: 一部の PDF で、字が空白や記号に化けて取り出される頁があり、その頁の本文が検索に入っていませんでした。Poppler（`pdftotext`）が入っている Mac では、こうした PDF を `pdftotext` で読み直します（新しく追加する PDF は自動・既にある PDF は `openref fulltext index`）。
- **データの形式は変わりません**（5.4.0 と同じ）。拡張（0.3.8）と Word のテンプレートも変わりません。
- **更新の後に**: Claude Desktop / Claude Code を開き直してください。

## 5.4.1 の変更

- **PDF の取込の直し**（Capture・窓へのドロップ・CLI の `import pdf`）: 本文の DOI の文末の「.」に次の語が空白なしで繋がって読まれる PDF（PMC の author manuscript など）で、書誌を引けず「要確認」になっていたのを直しました。
- **Shelf の本を頁つきで開くリンク**: Note の本文とチャットの返答に `[書名 p.14](openref://shelf?shelf=<棚のフォルダ名>&path=<棚の中の相対パス>&page=14)` と書くと、その頁から開きます（`shelf` と `path` の値はパーセントエンコードします。アプリの外からは開けません）。
- **データの形式は変わりません**（5.4.0 と同じ）。拡張（0.3.8）と Word のテンプレートも変わりません。
- **更新の後に**: Claude Desktop / Claude Code を開き直してください。

## 5.4.0 の変更

- **OpenRef Capture（Chrome 拡張）0.3.8**: 大きい PDF も付くようになりました（上限 200 MB。超える物は「PDF ✗（大きすぎる）」と「DL して OpenCarrel へドロップ」の案内が出ます）。配信の遅いサイトでは、読み込みが終わらない論文ページも終わるのを待たずに読み、PDF は届いている間は最長 10 分待ちます（30 秒何も届かなければ打ち切ります。取得中は受け取った量が出ます）。Wiley・Thieme・Elsevier（雑誌のサイトで取れなければ ScienceDirect で開き直す）と、署名付きの URL へ転送するサイトの取り方を足しました（開き直しと転送の取り直しは、全サイトへのアクセスを許可している場合）。popup のバッジは「PDF を取りに行く道があるか」を表します: DOI があり全サイトへのアクセスを許可していれば緑の「DOI から PDF 取得」、それ以外で DOI か PMID があれば灰の「OA なら PDF 取得」（緑でも取れるとは限りません）。「この保存を中断」は背景のタブの待ちもすぐ止めます。求める権限は変わりません。
- **OpenRef for Word**: 引用のダイアログの検索が、年（1800〜2099 の 4 桁）・DOI・PMID で引けます（年を足すとその年の文献が先に並び、DOI・PMID は蔵書の中で照合します）。**変わる所**: 5〜9 桁の数字だけを打つと PMID の照合だけになり、題名などの中の数字では引けません。整形（Update Citations and Bibliography）が速くなりました（特に APA などの著者・年のスタイル）。Show Diagnostics... の 1 行目の版が、入っている版を正しく示すようになりました。
- **大判の頁は、大きく拡大すると以前より粗くなります**（PDF の読み手と Shelf）: 1 頁を描く大きさに上限を設けました。A4・Letter は、ふつうの窓の大きさならどの拡大でも変わりません。Retina の画面では、A3 はおよそ 290%、A2 はおよそ 200%、A0 はおよそ 100% から粗くなります。代わりに、これまで真っ白になっていた大判の大きな拡大も表示されます。
- **軽くなった所**: サムネイルと Shelf の頁を見えている所に近い順に描き、離れた頁の描画のメモリを返します（Shelf は隠れて 30 秒たったタブも）。一覧の行のドラッグと、PDF・Note・Shelf のタブへの切り替えが軽くなりました。他のアプリから窓に戻ると、Capture・MCP・CLI で入れた変更がすぐ一覧に出ます。
- **識別子の読み方をそろえました**（一覧の追加欄・CLI・MCP・Note の文献の引用）: 前後の `<>` と文末の句読点を外し、doi.org の URL は `?` から後ろを落として `%2F` などを戻します。前置きと中身が食い違う入力（`doi:36804602`）・PubMed と doi.org 以外の URL・`/` の無い DOI はエラーにします。
- **MCP・CLI**: `call` は、引数の誤りや読むだけの蔵書で断る書込では写し（`backup/pre-agent-*`）を作りません。`set_tags` は途中で失敗すると何も変えません。`sql` の応答は 1 レコードを 1 行にしました。読むだけで繋いでいる蔵書では、CLI の `add`・`fetch-pdf`・`refresh`・`import pdf` が外へ通信する前に断ります。OA の PDF の自動取得で、ページが示す URL の中で `&` の後に `&amp;` が続くと URL が壊れていたのを直しました。
- **取込サービス**は、止めるとき（更新・ログアウト）に処理中の要求に応えてから終わります。
- **データの形式は変わりません**（5.3.0 と同じ）。
- **更新の後に**: Chrome の `chrome://extensions` で OpenRef Capture を再読み込みし（版が 0.3.8 になります）、開いていた論文のページを読み込み直してから保存してください。Word は終了（⌘Q）して起動し直してください（テンプレートを更新しました）。Claude Desktop / Claude Code も開き直してください。

## 5.3.0 の変更

- **設定 › Library を 3 項目にまとめました**（保存先と同期… / 保存先のフォルダを Finder で開く / 他の文献管理ソフトから移行…）: PDF の保存先と蔵書の同期は、1 つの窓「保存先と同期」の 2 つのタブ（保存先 / 同期・共有）で扱います。画面の言葉は、設定の名前を「保存先」、フォルダの名前を「OpenCarrel フォルダ」に揃えました（これまで画面で「置き場」と呼んでいた物です）。

  | これまで | 5.3.0 から |
  |---|---|
  | 設定 › Library › 置き場（OpenCarrel フォルダ）… | 設定 › Library › 保存先と同期… の「保存先」タブ |
  | 設定 › Library › 同期… | 同じ窓の「同期・共有」タブ |
  | 設定 › Library › PDF の保存先 ▸（ローカル (Mac 内) / Google Drive） | 「保存先」タブに今の保存先が 1 行で出ます。4.x までに Google Drive を選んでいた方には「Google Drive（以前の設定）」と「Mac 内に切り替える」が出ます。新しく Google Drive などのクラウドに置くときは、「OpenCarrel フォルダを選ぶ…」でクラウドの同期フォルダの中を選びます |
  | 設定 › Library › ローカル保存済みの PDF を Drive へ移行 | OpenCarrel フォルダを選んでいる方は「保存先」タブの「既にある PDF をまとめる…」（コピーして繋ぎ直します。元のファイルは消しません）。以前の Google Drive の設定のままの方は CLI `openref cutover migrate-managed` |

- **同期している間は、保存先を変えられません**: OpenCarrel フォルダを変える・使うのをやめるのは、先に「同期・共有」タブで同期をやめてからです（同期したまま別のフォルダへ変えると、そのフォルダの蔵書と確かめなしに混ざるためです）。
- **蔵書の共有**（「同期・共有」タブ）: クラウドで共有されたフォルダを OpenCarrel フォルダに選ぶと、数人で同じ蔵書に繋げます（Google Drive の共有ショートカットの先も選べます）。誰が読めるか・書けるかは、クラウドの共有の設定で決まります。OpenCarrel にアカウントや人ごとの権限はありません。
  - **読むだけで繋ぐ**: 繋ぎ方に「読み書き」と「読むだけ」があります。読むだけの Mac は、フォルダに何も書かず、蔵書を変えられません（ヘッダーに「読むだけ」の印が出ます）。同期の記録（フォルダの `Library/_sync/`）への書き込みがクラウドに拒まれたときも、理由を出して読むだけに切り替わります（自動では戻りません）。PDF の書き込みだけが拒まれたときは、読むだけにはせず、その PDF を Mac 内に保存して理由を出します。
  - **共有用に履歴を畳む…**: 共有を始める前に、同期の記録を今の姿だけにします（消したメモや古い値の記録を相手に渡しません）。畳む前に蔵書の写しを取ります。**ゴミ箱に文献やフォルダがあるときは、畳むときに完全に削除します**（確かめの画面に件数が出ます）。フォルダの中の PDF のファイルは変えません（消した文献の PDF がフォルダに残っていれば、相手にも見えます）。**畳むと、そのフォルダを使う他の Mac は同期が止まり**、それぞれで「繋ぎ直す…」を押すまで蔵書を変えられません。繋ぎ直すと、その Mac の蔵書はフォルダの蔵書に置き換わります（置き換える前に写しを取り、その Mac がまだフォルダに出していなかった変更の件数を先に見せます。フォルダに出した後、畳んだ Mac に届く前だった変更は数えられません）。**畳む前に、同じフォルダを使うすべての Mac を 5.3.0 にしてください**: 5.2.0 以前のアプリは畳んだフォルダから読むだけになりますが、その Mac での編集は止まらず、更新して繋ぎ直すと残りません。
  - **この Mac の名前**: 同じフォルダを使う他の Mac に見える名前を変えられます（既定は `Mac` と 4 桁の記号。ホスト名やユーザー名は書きません）。
  - CLI = `openref dbsync enable --readonly` / `mode readonly|readwrite` / `compact [--empty-trash]`（ゴミ箱が空でないときは `--empty-trash` が要ります）/ `rejoin [--yes]` / `name`。
  - 無い物: 蔵書の一部だけの共有・人ごとの権限・同時に編集している相手の表示・自分だけのメモの分離。
- **更新するとデータの形式が新しくなります**: 5.3.0 を一度起動した後は、5.2.0 以前のアプリではその蔵書を開けません。複数の Mac で同期している方は、すべての Mac を 5.3.0 にしてください。
- **Note**: 初めて開くワークスペースの索引づくりが速くなり、進み具合（%）が出ます。参照フォルダのページからの md へのリンクが、クリックでも右クリックのメニューでも同じ開き方になりました。検索の結果一覧を出したままの「戻る」で、元のページの元の位置に戻ります。
- **Shelf**: 未ダウンロードの本のタブを素早く切り替えたとき、後ろに回った本を取り寄せ続けないようにしました。

## 5.2.0 の変更

- **Note の隠しフォルダを見られるようになりました**（既定は切・**設定 › Note › 隠しフォルダを表示**）: 入にすると、ワークスペースの中の名前が `.` で始まるフォルダとその中を、左の木に薄い行で出します。読むだけです（編集・新規・改名・削除はできません）。名前が `.` で始まるファイルとシンボリックリンクは出しません。
- 隠しフォルダの中のページは、検索・バックリンク・タグ・最近開いたページ・チャットに添える文脈に入りません。MCP の `wiki_*` と CLI からも見えないままです。中の変更は自動では映らないので、フォルダやタブを開き直してください。

## 5.1.0 の変更

- **蔵書の同期**（既定は切・**設定 › Library › 同期…**。5.3.0 からは **設定 › Library › 保存先と同期…** の「同期・共有」タブ）: 同じ置き場（OpenCarrel フォルダ）を使う複数の Mac の間で、文献・フォルダ・タグ・注釈・ノート・保存した検索を揃えます。各 Mac は置き場の `Library/_sync/` に自分の変更を書き、他の Mac の変更を取り込みます（取込サービスが定期的に回します）。他の Mac に届く PDF は、置き場の Library フォルダの中にある物だけです。
- 始める前に、この Mac の蔵書の写しをアプリのデータのフォルダに取ります。置き場に既に蔵書があるときは「合わせて繋ぐ」（同じ文献は 2 件並び、自動では統合しません）か「置き換えて繋ぐ」（一度も同期していない Mac だけ。この Mac の蔵書を外して置き場の蔵書にします。PDF のファイルは消しません）を選びます。
- 同じ項目を 2 台で変えたときは新しい方が残り、残らなかった値は同期の窓の「上書きされた変更」から戻せます。同じ DOI / PMID の文献は「重複の候補」に出ます。同期をやめても、置き場のファイルとこの Mac の控えは消しません。CLI = `openref dbsync status` / `run` / `enable [--replace]` / `disable`。

## 4.2.0 の変更

- **Shelf の EPUB が読めるようになりました**: 3.2.0 から、EPUB を開いても本文が表示されない不具合がありました。直しました。
- **対応する macOS が 14 以降になりました**: 13 以前の Mac では OpenCarrel は開きません。インストーラは 14 未満の Mac では何も変えずに止まります（入っている版はそのまま残ります）。
- **取込サービスが、ブラウザの拡張以外のページからの要求を受け付けなくなりました**: 開いている Web ページが、この Mac の OpenCarrel に勝手に文献を登録する、といったことを防ぎます。OpenRef Capture からの保存は今までどおりです。
- **アプリの画面に、読み込みの制限（Content Security Policy）を入れました**: Note のページに紛れ込んだスクリプトは動きません。正当な読み込みが止まった場合は「安全のための制限で読み込みを止めました」と表示されます。見かけたら、何を開いたときかを Issue でお知らせください。
- **インストーラが、ダウンロードした配布物を確かめるようになりました**: 配布元のハッシュ値と合わなければ、何も変えずに止まります（途中で壊れたダウンロードを入れないためです）。
- **取込サービスのログの場所が変わりました**: `/tmp/openref-connectd.log` → `~/Library/Logs/OpenRef/connectd.log`。
- **アンインストーラが片付ける物が増えました**: Word の引用機能のためにキーチェーンに入れた localhost の証明書とその信頼設定、取込サービスのログも外します（ライブラリのデータは今までどおり消しません）。
- **OpenRef Capture（Chrome 拡張）0.3.1**: 画面に出る宛先の名前を OpenCarrel に改めました。更新後は `chrome://extensions` で拡張を再読み込みしてください。
- **Word**: テンプレートを更新しました。更新後は Word を終了して起動し直してください。

## 4.1.0 の変更

- **Note は最初から使えます**: 「設定 › Note › 有効」の切替を無くしました。左バー最上段の NOTE は常に出ます。ページを置くフォルダ（ワークスペース）をまだ選んでいないときは、NOTE に「フォルダを選ぶ…」だけの画面が出ます。フォルダを選ぶまでは、索引づくりもフォルダの監視も始まりません。
- **前の設定で Note を切っていた方へ**: 更新すると NOTE が出るようになります。Note を切ったままチャットを有効にしていた場合は、更新後の最初の起動でチャットを無効に戻します（必要なら 設定 › Note › チャット でもう一度有効にしてください）。
- **設定メニューの並び**: 蔵書に関わる項目を「設定 › Library」にまとめました（PDF の保存先・ローカル保存済みの PDF を Drive へ移行・保存先のフォルダを Finder で開く・他の文献管理ソフトから移行…）。「設定 › Note」はチャットとチャットのログだけです。

## 4.0.0 の変更

名前が OpenRef から OpenCarrel に変わりました（機能の追加はありません）。アプリの名前は `OpenCarrel.app` になり、ヘッダーの左は、いま開いているタブに合わせて Library / Note / Shelf と出ます。データ・CLI・MCP の登録・環境変数は今までどおりです（上の「OpenRef は 4.0.0 で…」）。以下の版ごとの記述は、その版の時点の名前のまま残しています。

## 3.0.0 で外した物と代わりの方法

| 外した物 | 代わりの方法 |
|---|---|
| Zotero Connector からの保存（`:23119` の `/connector/*` 互換 API） | **OpenRef Capture 拡張**を使います（上の「初回セットアップ」）。3.0.0 以降、`/connector/*` への要求にはエラー（404）を返します |
| OpenNote の「リンク（URL）を OpenRef の窓で開く」設定 | http(s) のリンクは常に OS の既定のブラウザで開きます |
| OpenNote の右ペイン・PDF ビューア・一覧の [チャット] タブと、浮かせたチャットのパネル | 画面右端のチャット 1 か所（タブ列の右端のボタン・⌘⌥C）。どのタブでも同じ会話です |
| 「＋ 新規 ▾」の「他の文献管理ソフトから移行…」 | メニューバーの 設定 › Library › 他の文献管理ソフトから移行…（機能は同じです） |

3.0.0 で足した物: PDF ビューアの右バー（検索 / 注釈 / 目次 / ページ）の開閉（ツールバー右端のボタン・⌘⌥I）。

3.0.1 で足した物: OpenNote のタブの中の戻る / 進む（ヘッダーの ‹ › ・⌘[ / ⌘]・離れたときの位置に戻ります）と、ページの中のリンクの右クリックのメニュー（開く / 新しいタブで開く / 外部のアプリで開く / ブラウザで開く / リンクをコピー。リンクの種類ごとに使える物だけ）。リンクの中クリックでも新しいタブで開きます。

3.1.0 で変えた物・足した物:

- **画面の整理**: 左バーの呼び名を LIBRARY / NOTE / SHELF にしました。窓が開いている間は、Tab の移動が窓の中に留まり、PDF のドロップは受けません（窓を閉じてからドロップしてください）。失敗や完了の案内に出るフォルダは、フルパスでなく名前だけになりました。蔵書の 1 件の呼び名を「文献」に揃えました。
- **OpenNote**: 文献の引用（⌘⌥K）・リンクのプレビュー・画像を大きく見る・最近開いたページ・字数・見出しで畳む・集中モードを足しました。ページのツールバーは [編集] [⋯] [集中] の 3 つに整理し、右ペインの目次は畳めます。ワークスペースの名前のメニューから、最近のワークスペース・「フォルダの設定…」・「索引を作り直す」を選べます。`node_modules` などの巨大なフォルダは索引から除きます（木の右クリックで入れる / 除く）。
- **OpenRef Capture 拡張 0.3.0**: ⌘⇧S で開いて Enter で保存できます。保存の途中で popup を閉じても続きます。結果は 1 行（書誌 ✓ ・ PDF ✓ / ✗ と理由）で出ます。識別子の無いページは書誌の情報で照合し、結べなければ「要確認」ラベルを付けて保存します。ログインや確認のページで PDF が付かなかったときは、小窓で開いて済ませてから取り込み直せます（全サイトへのアクセスを許可している場合）。更新後は `chrome://extensions` で拡張を再読み込みしてください。
- **2.0.x から直接更新した場合**: 2.0.x の「参照フォルダ」の旧い設定を引き継ぐ処理を外しました。OpenNote の左上の名前のメニュー ›「フォルダの設定…」で参照フォルダを選び直してください。

3.1.1 で直した物: 本棚（SHELF）の表紙を作っている間、Dock に「qlmanage」の枠が出続ける問題。表紙を OpenRef の中から QuickLook で作るようにしました（表紙の見た目は同じです）。

3.2.0 で足した物・直した物:

- **本棚の EPUB**: 本棚（SHELF）で EPUB も読めます（表紙・目次・ページ送り・読書位置の記憶）。本の中のスクリプトは動かさず、本から外への通信もしません。DRM の付いた本は開けません。
- **本棚の PDF**: 文字のある PDF で、文字の選択とコピー・文書内検索（⌘F。Enter を押したときに初めて全ページを読みます）が使えます。しおり（目次）を持つ PDF では目次も出ます。目次と検索は右ペイン（情報 / 目次 / 検索）の中です。文字情報の無い PDF は今までどおりです。
- **本棚の履歴**: 見つからない本棚（改名・移動したフォルダ）を、名前のメニューの × で履歴から外せます。
- **OpenNote**: ページの中の長い動画が再生できない問題を直しました。

---

## 既知の制約（Known Limitations）

- **Quick Add の URL 入力**: 出版社ページの URL 直貼りは非対応です。PubMed URL / `doi.org` URL / PMID / DOI を入力するか、ブラウザ上で **OpenRef Capture** 拡張を使って保存してください。
- **PDF 本文抽出のフォールバック**: 内蔵の pure-Rust 抽出器で特殊フォントが文字化けする場合、環境に Poppler (`pdftotext`) があれば自動でフォールバックします（任意で `brew install poppler` を導入すると `openref fulltext index` で再抽出されます）。
- **開いている PDF ビューアへの注釈反映**: 開いている PDF タブに対して外部（Claude / MCP）から新規注釈を付けた場合、タブを開き直すとハイライトが重畳表示されます（一覧やノートは 2 秒ポーリングで自動反映されます）。
- **外部からのフォルダ・ラベル削除時のタブ残存**: MCP や CLI からフォルダ・ラベルを削除した場合、そのフォルダ/ラベルを開いていた一覧タブは次回起動時まで残ります（中身は空として表示されます）。
- **終了直前（⌘Q の 300ms 以内）のタブ操作**: アプリ終了直前の 300ms 以内に行ったタブ開閉はデバウンスにより次回起動時のタブ復元に含まれない場合があります。
- **Chrome 拡張・Word アドインの導入方式**: Chrome 拡張は `chrome://extensions` からのパッケージ化されていない拡張機能の読み込み（load unpacked）、Word 連携は Word の Startup フォルダに置くテンプレート（`OpenRef.dotm`）方式です。
- **Unpaywall 経路**: デフォルトでは無効（opt-in）です。利用する場合はユーザー自身のメールアドレスを環境変数 `OPENREF_EMAIL` に設定してください。
- **`openref sync`（Google Drive 等との差分スキャン。蔵書の同期 `openref dbsync` とは別の物）**: macOS の「システム設定 > プライバシーとセキュリティ > ファイルとフォルダ」でターミナルへのアクセス許可が必要です。

---

## ソースからのビルド（開発者向け）

必要環境: Rust (`rustup`)・Node.js (22.18+)

```bash
# テスト一式（cargo・svelte-check・node / python のテスト。先に cd app && npm ci）
bash scripts/test-all.sh

# リリースビルド
cargo build --release -p openref-cli -p openref-mcp -p openref-connectd
# Word の整形を速くする（JavaScriptCore の JIT。付けなくても動きます）
codesign -f -s - --entitlements crates/openref-connectd/entitlements.plist target/release/openref-connectd
cd app && npm ci && npm run tauri build -- --bundles app
```
