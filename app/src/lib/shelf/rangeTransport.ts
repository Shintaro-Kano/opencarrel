// 読み手の PDF の読み方 = asset:// + pdf.js の PDFDataRangeTransport。下敷きは実測。
// asset_reply の制約: 1 回の 206 は終わりの無い区間（bytes=a-）で 1,024,000 byte・終わりを書いた区間（bytes=a-b）で 64 MiB まで /
// Range の無い GET と HEAD は全量を読む（= 素の GET を出さない）。ここは終わりを書いた 1,024,000 byte 以下の区間だけを出す。
// pdf.js の制約: 連続する chunk を 1 つの requestDataRange にまとめる・onDataRange は 1 回で reader が閉じる = 分けて fetch して繋いでから 1 回で渡す
import * as pdfjs from "pdfjs-dist";
import { ASSET_MAX, rangeParts } from "./tree";

/** pdf.js の rangeChunkSize。pdf.js は最上位の /Pages の Kids を全部読む = 開くだけで「ページ数 × chunk」を読む（1,000 ページで 64 KiB → 66 MB・512 KiB → 524 MB） */
export const CHUNK = 64 * 1024;
/** 文書単位の同時 fetch の上限（1,000 ページの平らな木では開くだけで 1,000 本の range が一度に来る） */
const MAX_IN_FLIGHT = 16;
/** 1 つの requestDataRange の中で同時に出す fetch の数 */
const PARTS_AT_ONCE = 4;

/** 待って頼み直す応答 = asset_reply の 503（File Provider の ETIMEDOUT = Google Drive for Desktop 等の dataless なファイルの取り寄せが時間切れ）。
    大きい本を冷えた状態で開くと、pdf.js が開くときに一度に頼む全ページの区間（ファイルのほぼ全体に散る）の一部で起きる（実測）。
    実測（425 MB / 1.5 GB の本）: 同時に出ていた 16 本が一斉に ETIMEDOUT（Drive がファイル全体の取り寄せに切り替えた）→ 頼み直しの read は全体が届くまで
    （7 秒 / 44 秒）OS の中で待ち、届いた瞬間に全部読めた（503 を繰り返さない = stallMs は 503 が続くときの止め）。
    waitMs = 待つ間隔（最後の値で繰り返す = 取り寄せが終わってから読めるまでの遅れは最大 2 秒）・stallMs = 1 つの区間が 503 のままでいたら諦める時間
    （その区間の最初の 503 から数える = 読んでいない間の長さは数えない）。全体の取り寄せの間は何も読めない（進みが見えない）ので
    1.5 GB の本が遅めの回線でも届く長さ（5 分）。試験が書き換える */
export const RETRY = { waitMs: [500, 1000, 2000], stallMs: 300_000 };

/** 1 つの区間が stallMs のあいだ 503 のまま = クラウドからの取り寄せが進まない（読み手が専用の文を出す） */
export class StallError extends Error {}

/** ms 待つ（signal で止まる = 閉じた読み手の待ちを残さない） */
function wait(ms: number, signal: AbortSignal) {
  return new Promise<void>((res, rej) => {
    const t = setTimeout(() => {
      signal.removeEventListener("abort", stop);
      res();
    }, ms);
    const stop = () => {
      clearTimeout(t);
      rej(signal.reason);
    };
    signal.addEventListener("abort", stop, { once: true });
  });
}

/** 1 区間の fetch（503 は待って頼み直す・他の status はそのまま返す）。onWait = 503 で待ち始めた（クラウドから取り寄せ中）。
    no-store = WebKit の memory cache に response を残さない（1.5 GB の本を飛ぶと全部残る） */
async function fetchRange(url: string, range: string, signal: AbortSignal, onWait: () => void): Promise<Response> {
  let since = -1; // この区間の最初の 503 の時刻
  for (let i = 0; ; i++) {
    signal.throwIfAborted();
    const r = await fetch(url, { headers: { Range: `bytes=${range}` }, signal, cache: "no-store" });
    if (r.status !== 503) return r;
    await r.arrayBuffer();
    const now = performance.now();
    if (since < 0) since = now;
    else if (now - since > RETRY.stallMs) throw new StallError(`range ${range}: status 503 for ${Math.round((now - since) / 1000)} s`);
    onWait();
    await wait(RETRY.waitMs[Math.min(i, RETRY.waitMs.length - 1)], signal);
  }
}

/** 長さ = `bytes=0-0` の content-range の分母。onWait = 503 で待ち始めた（クラウドから取り寄せ中） */
export async function probeLength(url: string, signal: AbortSignal, onWait: () => void = () => {}): Promise<number> {
  const r = await fetchRange(url, "0-0", signal, onWait);
  if (r.status !== 206) throw new Error(`status ${r.status}`);
  const m = /\/(\d+)$/.exec(r.headers.get("content-range") ?? "");
  if (!m) throw new Error(`content-range: ${r.headers.get("content-range")}`);
  await r.arrayBuffer();
  return Number(m[1]);
}

class Gate {
  #free = MAX_IN_FLIGHT;
  #wait: (() => void)[] = [];
  async take() {
    if (this.#free > 0) {
      this.#free--;
      return;
    }
    await new Promise<void>((r) => this.#wait.push(r));
  }
  give() {
    const w = this.#wait.shift();
    if (w) w();
    else this.#free++;
  }
}

export class AssetRangeTransport extends pdfjs.PDFDataRangeTransport {
  #url: string;
  #ac = new AbortController();
  #onError: (e: unknown) => void;
  #gate = new Gate();
  #onWait: () => void;

  /** onError = range の読込の失敗（最初の 1 回だけ・その後この transport は全部止まる）。pdf.js の transport には失敗を伝える口が無い（待ちが残り続ける）= 呼ぶ側で読み手を閉じる。
      onWait = 503 で待ち始めた（クラウドから取り寄せ中）。待つ間も同時 fetch の枠は持ったまま（取り寄せ中のファイルに頼みを重ねない） */
  constructor(url: string, length: number, onError: (e: unknown) => void, onWait: () => void = () => {}) {
    // progressiveDone = true: 全量の順読みはしない（worker の readData がすぐ終わる）
    super(length, null as unknown as Uint8Array, true);
    this.#url = url;
    this.#onError = onError;
    this.#onWait = onWait;
  }

  async #part(b: number, e: number): Promise<Uint8Array> {
    const signal = this.#ac.signal;
    await this.#gate.take();
    try {
      const r = await fetchRange(this.#url, `${b}-${e - 1}`, signal, this.#onWait);
      if (r.status !== 206) throw new Error(`range ${b}-${e}: status ${r.status}`);
      const buf = new Uint8Array(await r.arrayBuffer());
      if (buf.byteLength !== e - b) throw new Error(`range ${b}-${e}: ${buf.byteLength} byte`);
      return buf;
    } finally {
      this.#gate.give();
    }
  }

  override requestDataRange(begin: number, end: number) {
    void this.#load(begin, end);
  }

  async #load(begin: number, end: number) {
    const signal = this.#ac.signal;
    try {
      const parts = rangeParts(begin, end, ASSET_MAX);
      let out: Uint8Array;
      if (parts.length === 1) {
        out = await this.#part(begin, end);
      } else {
        const dst = new Uint8Array(end - begin);
        let next = 0;
        const pump = async () => {
          while (next < parts.length) {
            const [b, e] = parts[next++];
            dst.set(await this.#part(b, e), b - begin);
          }
        };
        await Promise.all(Array.from({ length: Math.min(PARTS_AT_ONCE, parts.length) }, pump));
        out = dst;
      }
      if (!signal.aborted) this.onDataRange(begin, out);
    } catch (e) {
      if (signal.aborted) return; // 閉じた（abort の AbortError・閉じた後に届いた分）は失敗ではない
      // 1 区間でも読めない = この文書は使えない（読み手は失敗の画面・検索は止まる）→ 残りの区間（待ち行列）も止める =
      // 取り寄せの進まないファイルに頼み続けない・後から届いた分で失敗の画面が勝手に開いた本に戻らない。onError は 1 回
      this.#ac.abort();
      this.#onError(e);
    }
  }

  override abort() {
    this.#ac.abort();
  }
}
