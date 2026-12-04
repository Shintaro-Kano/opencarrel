# OpenCarrel

**A local reference manager for macOS with Claude (AI agent) integration**

Website: [English](https://openref.unitedradiology.jp/en/) / [日本語](https://openref.unitedradiology.jp/) · The full documentation is in Japanese: [README.md](README.md)

OpenCarrel was called OpenRef until 4.0.0. Only the app name and the on-screen labels changed; the data folder (`~/Library/Application Support/OpenRef`), the CLI `openref`, the MCP server name `openref` and the bundled tools (OpenRef Capture, OpenRef for Word) keep the old name.

- **License**: [MIT](LICENSE) (third-party notices: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md))
- **Requirements**: macOS 14 or later on Apple Silicon (`arm64`); the app does not open on earlier macOS versions
- **Security and privacy details**: [SECURITY.md](SECURITY.md) (Japanese)

## What it does

- Keeps your library on your Mac: bibliographic records (CSL-JSON), PDFs, highlights and notes, and a full-text index (with Japanese support) live in `~/Library/Application Support/OpenRef/`. No account, no telemetry. If you choose a storage location (an OpenCarrel folder) or turn on library sync, PDFs and change records are also written to that folder; OpenCarrel itself sends nothing to a cloud service.
- Fills in bibliographic data from PubMed and Crossref (PMID, DOI, PDF drop, or one click in the Chrome extension) and flags retracted papers.
- Reads and annotates PDFs in tabs (highlight, underline, comments).
- Inserts citations and bibliographies in Microsoft Word from an **OpenRef** ribbon tab (bundled styles such as Vancouver, AMA and Radiology; other CSL styles can be added).
- Lets Claude Code or Claude Desktop search and edit your library through the local MCP server `openref-mcp` (a backup is taken before the first write).
- Note (a pages space with an optional Claude chat, off by default) and Shelf (a bookshelf for PDF and EPUB books).
- Hidden folders in Note (off by default; Settings › Note › Show Hidden Folders): folders whose names start with `.` inside the workspace appear in the sidebar, read-only. They stay out of search, backlinks and the MCP tools; files whose names start with `.` and symbolic links are not shown.
- Library sync (off by default; Settings › Library › Sync…): Macs that use the same OpenCarrel folder keep papers, folders, labels, annotations, notes and saved searches in step. Each Mac writes its changes inside the folder's `Library/_sync/`, and only PDFs inside that Library folder reach other Macs. A copy of the library is made before starting.

## Install

Run this in Terminal. It installs `OpenCarrel.app`, the background capture service (`openref-connectd`), the CLI (`openref`), the MCP server (`openref-mcp`), the Chrome extension folder and the Word template. Run the same command again to update.

```bash
curl -fsSL https://openref.unitedradiology.jp/install.sh | bash
```

The script is plain shell and can be read before running it (`curl -fsSL https://openref.unitedradiology.jp/install.sh | less`). It does not use `sudo`. It checks the downloaded archive against the published SHA-256 before unpacking it, to catch a broken download.

Uninstall (your library data is kept):

```bash
curl -fsSL https://openref.unitedradiology.jp/uninstall.sh | bash
```

To use the MCP server from Claude Code:

```bash
claude mcp add -s user openref "$HOME/Library/Application Support/OpenRef/bin/openref-mcp"
```

## Network access and privacy

OpenCarrel sends no telemetry and stores no LLM API keys. The only background request is the update check: at most once every 24 hours at launch it fetches a one-line version file from `openref.unitedradiology.jp/dl/VERSION` (no identifiers; the User-Agent carries the running version). It can be turned off in Settings. Other requests happen only when you use a feature:

- **Bibliographic lookup**: `eutils.ncbi.nlm.nih.gov`, `api.crossref.org`, `doi.org` (and `webview.isho.jp` for some Japanese DOIs). For pages and PDFs without an identifier, `api.crossref.org` is searched with the page's title, first author's family name and year, or with the PDF's title or the beginning of its text (up to 300 characters)
- **Open-access PDF download**: `pmc-oa-opendata.s3.amazonaws.com`, publisher sites (plain GET, no cookies, private addresses refused), and `api.unpaywall.org` only if you set `OPENREF_EMAIL` (opt-in)
- **Citation styles**: `www.zotero.org` (style index and CSL files) and `raw.githubusercontent.com` (`citation-style-language`, as a fallback and for locale files); cached locally

If you turn on the Note chat, your messages and the material Claude reads are sent to Anthropic by your own Claude Code installation, not by OpenCarrel.

The background service listens only on `127.0.0.1` (ports 23119 and 23120) for the Chrome extension and Word.

## Build from source

Requires Rust (`rustup`) and Node.js 22.18+.

```bash
cd app && npm ci && cd ..
bash scripts/test-all.sh
cargo build --release -p openref-cli -p openref-mcp -p openref-connectd
cd app && npm run tauri build -- --bundles app
```
