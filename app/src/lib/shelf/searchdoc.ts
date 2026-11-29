// 検索だけが使う pdf.js の文書（読み手の文書とは別 = 別の worker）。
// なぜ別か（実測 2026-11-28・WKWebView）: pdf.js の getTextContent はページの XObject を解決するとき、画像の stream も
// ChunkedStream.makeSubStream → ensureRange で丸ごと読む（字を取るだけでもスキャンの画像を全部読む）。読んだ chunk は worker が
// 文書を閉じるまで持つ = 1,000 ページ 1.5 GB のスキャンの本で 1 回の検索が読み手の WebContent を 0.7 → 4.0 GB にした。
//   - 別の文書にして、読んだ量が RECYCLE を越えたら閉じて開き直す（worker ごと捨てる = 溜まった chunk を返す）。検索が終わったら閉じる
//   - 読み手の worker の順番待ちに割り込まない（スクロールの描画と別の thread）
//   - range の読込の失敗（Drive の本が途中で読めなくなった）は検索の失敗にする = 読み手は閉じない（読み手の文書の失敗は読み手を閉じる = 今のまま）
import type * as pdfjs from "pdfjs-dist";
import { openPdf } from "../viewer/pdfdoc";
import { readTextContent } from "../viewer/textlayer";
import { AssetRangeTransport, CHUNK } from "./rangeTransport";

/** 1 つの文書でページの中身に読む量の目安（越えたら次のページの前に開き直す）。開くだけで読む量（pdf.js は /Pages の Kids を全部読む =
   1,000 ページで約 66 MB）は数えない = 開き直しの度に読み直す分。小さいと開き直しばかりになる（96 MB で開く分も数えたら 1.5 GB の本で
   41 回開いて 4.1 GB 読んだ） */
export const RECYCLE = 160 * 1024 * 1024;

/** 読めなくなった（range の失敗）。searchBook はこれで止まる（ページを飛ばして続けない） */
export class ReaderLost extends Error {
  fatal = true;
}

class CountingTransport extends AssetRangeTransport {
  requested = 0;
  /** 開き終えた時点の requested（ページの中身に読んだ量 = requested - opened） */
  opened = -1;
  override requestDataRange(begin: number, end: number) {
    this.requested += end - begin;
    super.requestDataRange(begin, end);
  }
}

export class SearchReader {
  #url: string;
  #length: number;
  #task: ReturnType<typeof openPdf> | null = null;
  #doc: Promise<pdfjs.PDFDocumentProxy> | null = null;
  #range: CountingTransport | null = null;
  /** 今の文書の range が失敗した（読んでいる途中の read をこれで落とす） */
  #lost: Promise<never> | null = null;
  #closed = false;
  /** 開いた回数・読んだ量の合計（計測の印） */
  opens = 0;
  bytes = 0;

  constructor(url: string, length: number) {
    this.#url = url;
    this.#length = length;
  }

  #open() {
    let fail!: (e: unknown) => void;
    this.#lost = new Promise<never>((_, no) => (fail = no));
    this.#lost.catch(() => {});
    const range = (this.#range = new CountingTransport(this.#url, this.#length, (e) => fail(new ReaderLost(e instanceof Error ? e.message : String(e)))));
    this.#task = openPdf({ range, rangeChunkSize: CHUNK, disableAutoFetch: true, disableStream: true });
    this.#doc = this.#task.promise;
    this.#doc.then(
      () => (range.opened = range.requested),
      () => {},
    );
    this.opens++;
  }

  #drop() {
    if (this.#range) this.bytes += this.#range.requested;
    const task = this.#task;
    this.#task = null;
    this.#doc = null;
    this.#range = null;
    this.#lost = null;
    void task?.destroy().catch(() => {});
  }

  /** ページ n の textContent（読み順へ並べ替え済み）。range の失敗は ReaderLost */
  async read(n: number): Promise<any> {
    if (this.#closed) throw new ReaderLost("closed");
    const cur = this.#range;
    if (cur && cur.opened >= 0 && cur.requested - cur.opened > RECYCLE) this.#drop();
    if (!this.#doc) this.#open();
    const lost = this.#lost!;
    const work = (async () => {
      const doc = await this.#doc!.catch((e) => {
        throw new ReaderLost(e instanceof Error ? e.message : String(e)); // 開けない = 読めない（ページごとの失敗にしない）
      });
      const page = await doc.getPage(n);
      const content = await readTextContent(page);
      page.cleanup();
      return content;
    })();
    work.catch(() => {});
    return Promise.race([work, lost]);
  }

  close() {
    this.#closed = true;
    this.#drop();
  }
}
