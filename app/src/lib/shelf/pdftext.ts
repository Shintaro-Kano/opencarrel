// 本棚の読み手の文書内検索（DOM / pdf.js 非依存 = node で試せる: node app/src/lib/shelf/pdftext.test.mjs）。
// - 索引を作らない・DB にもディスクにも書かない。読んだ文字は本を開いている間だけ読み手のメモリに持つ
// - 照合の空間 = 空白を全部除き、字ごとに NFKC + 小文字。PdfViewer の注釈の照合（buildSquash = 空白を除く）と同じ考えで、
//   和文の字間の空白（OCR の「胆 道」）・行またぎ（item の連結に空白が無い "the"+"United"）でも当たる。NFKC は本棚の書名の検索と同じ
//   （全角の ＣＴ・半角の ｶﾅ も当たる。NFKC は字 = 基底の字 + 結合文字ごと = ｶﾞ・分解された が も当たる）。代わりに語の境目は見ない（"in the" は "inthe" にも当たる）
// - 1 ページの持ち物 = 元の文字（raw）・item の始まり（スニペットの語境界）・照合の文字（sq）・sq の各字 → raw の位置（map）。
//   pdf.js の content（item の座標・字形）は持たない（1,000 ページで数百 MB になる）
import { snippetAt } from "../viewer/util";

export interface PageEntry {
  raw: string;
  starts: Int32Array;
  sq: string;
  map: Int32Array;
}

/** 照合の文字から外す字: 空白・ゼロ幅・ソフトハイフン・BOM */
const SKIP = /[\s­​-‍⁠﻿]/;

/** 前の字に付く字（結合文字・半角の濁点 / 半濁点 = NFKC で前の字と 1 字になる: ｶﾞ → ガ・か + ゛(U+3099) → が） */
const MARK = /^[\p{M}\uff9e\uff9f]$/u;

/** s を照合の空間へ（sq と、sq の各 UTF-16 単位 → s の位置）。字（基底の字 + 後ろに付く結合文字）ごとに NFKC → UTF-16 単位ごとに小文字
   （normText と同じく文字列全体の toLowerCase を避ける = 語末シグマのような文脈の変換をしない）。NFKC で増える字（㎝ → cm）・結合文字は基底の字の位置を重ねる */
function fold(s: string): { sq: string; map: number[] } {
  let sq = "";
  const map: number[] = [];
  for (let i = 0; i < s.length; ) {
    let ch = String.fromCodePoint(s.codePointAt(i)!);
    let len = ch.length;
    for (;;) {
      const nx = s.codePointAt(i + len);
      if (nx === undefined) break;
      const m = String.fromCodePoint(nx);
      if (!MARK.test(m)) break;
      ch += m;
      len += m.length;
    }
    if (!SKIP.test(ch)) {
      const n = ch.normalize("NFKC");
      for (let k = 0; k < n.length; k++) {
        const lo = n[k].toLowerCase();
        if (SKIP.test(lo)) continue; // NFKC が空白を生む字（U+3000 は \s だが、ほかに ﹏ 等）
        for (let j = 0; j < lo.length; j++) map.push(i);
        sq += lo;
      }
    }
    i += len;
  }
  return { sq, map };
}

/** raw の i から始まる字（基底の字 + 後ろに付く結合文字）の終わり */
function charEnd(raw: string, i: number): number {
  let j = i + ((raw.codePointAt(i) ?? 0) > 0xffff ? 2 : 1);
  for (;;) {
    const nx = raw.codePointAt(j);
    if (nx === undefined || !MARK.test(String.fromCodePoint(nx))) return j;
    j += nx > 0xffff ? 2 : 1;
  }
}

/** 検索語を照合の空間へ（空白を除く・NFKC・小文字）。空なら "" */
export const foldQuery = (q: string): string => fold(q).sq;

/** 1 ページの文字（pdf.js の textContent.items の str を連結した物 = PdfViewer の PageText.raw と同じ）から持ち物を作る */
export function pageEntry(items: readonly { str?: string }[]): PageEntry {
  let raw = "";
  const starts: number[] = [];
  for (const it of items) {
    const s = it.str ?? "";
    if (!s) continue;
    starts.push(raw.length);
    raw += s;
  }
  const { sq, map } = fold(raw);
  return { raw, starts: Int32Array.from(starts), sq, map: Int32Array.from(map) };
}

/** q（foldQuery 済み）の全出現を raw 上の [start, end) で返す。重ならない（i + q.length で進む）。end = 最後の一致字を生んだ元の字の終わり */
export function findAll(e: PageEntry, q: string): [number, number][] {
  const out: [number, number][] = [];
  if (!q) return out;
  for (let from = 0; ; ) {
    const i = e.sq.indexOf(q, from);
    if (i < 0) break;
    const rs = e.map[i];
    const last = e.map[i + q.length - 1];
    const re = charEnd(e.raw, last);
    // NFKC / 小文字で増えた字の途中で始まる一致は、前の一致と同じ元の字を共有しうる = 前と重なるなら捨てる
    if (!out.length || rs >= out[out.length - 1][1]) out.push([rs, re]);
    from = i + q.length;
  }
  return out;
}

/** 持ち物のおおよそのバイト数（文字列 = 2 byte/字・Int32Array = 4 byte） */
export const entryBytes = (e: PageEntry): number => (e.raw.length + e.sq.length) * 2 + (e.starts.length + e.map.length) * 4;

export interface Hit {
  page: number;
  /** raw 上の一致の区間（ページ上の帯 = fragmentRects に渡す元の位置） */
  rs: number;
  re: number;
  before: string;
  hit: string;
  after: string;
}

/** 一致の数の上限（越えたら一致を積むのをやめる = 読むのは続ける。2 回目からの検索のために文字は揃える） */
export const HIT_CAP = 5000;

/** done = 全ページを読んだ・stopped = 中断・error = 読めなくなった（read が fatal の付いた例外を投げた = error に文） */
export type SearchEnd = { state: "done" | "stopped" | "error"; chars: number; failed: number[]; capped: boolean; error?: string };

/** 全ページを 1 ページずつ順に読んで探す。get = 持っている文字（無ければ undefined）・read = 読んで持つ（失敗は throw = そのページを飛ばして続ける。
   例外に fatal: true が付いていれば止まる = 読めなくなった）。
   progress は 100ms に 1 回と最後に呼ぶ（hits は積んでいる配列そのもの = 呼び手は写して state に置く）。
   signal で止まる: 読んでいる途中の read の終わりを待たない（Drive の dataless な本で読めなくなっても固まらない = 待ちは pdf.js の側に残る） */
export async function searchBook(o: {
  total: number;
  q: string;
  signal: AbortSignal;
  get: (n: number) => PageEntry | undefined;
  read: (n: number) => Promise<PageEntry>;
  progress: (hits: Hit[], done: number) => void;
  now?: () => number;
}): Promise<SearchEnd> {
  const now = o.now ?? (() => performance.now());
  const hits: Hit[] = [];
  const failed: number[] = [];
  let chars = 0;
  let capped = false;
  let last = now();
  const aborted = new Promise<"abort">((r) => {
    if (o.signal.aborted) r("abort");
    else o.signal.addEventListener("abort", () => r("abort"), { once: true });
  });
  const stop = (done: number): SearchEnd => {
    o.progress(hits, done);
    return { state: "stopped", chars, failed, capped };
  };
  for (let n = 1; n <= o.total; n++) {
    if (o.signal.aborted) return stop(n - 1);
    let e = o.get(n);
    if (!e) {
      try {
        const r = await Promise.race([o.read(n), aborted]);
        if (r === "abort") return stop(n - 1);
        e = r;
      } catch (err) {
        if ((err as { fatal?: boolean })?.fatal) {
          o.progress(hits, n - 1);
          return { state: "error", chars, failed, capped, error: err instanceof Error ? err.message : String(err) };
        }
        failed.push(n);
      }
      // 読み手の描画（worker は 1 本）に間を譲る
      await new Promise((r) => setTimeout(r, 0));
    }
    if (e) {
      chars += e.sq.length;
      if (!capped) {
        for (const [rs, re] of findAll(e, o.q)) {
          if (hits.length >= HIT_CAP) {
            capped = true;
            break;
          }
          hits.push({ page: n, rs, re, ...snippetAt(e.raw, e.starts, rs, re) });
        }
      }
    }
    if (now() - last >= 100) {
      last = now();
      o.progress(hits, n);
    }
  }
  o.progress(hits, o.total);
  return { state: "done", chars, failed, capped };
}
