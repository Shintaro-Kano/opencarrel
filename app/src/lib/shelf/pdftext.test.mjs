/* 本棚の読み手の文書内検索の純関数（node app/src/lib/shelf/pdftext.test.mjs・Node 22.18+ = .ts を直接 import）。
   見る物: 照合の空間（空白を除く = 和文の字間の空白・行またぎ / NFKC = 全角の英数 / 小文字）・raw の位置への戻し・
   全ページの読み方（持っているページは読まない・ページの失敗は飛ばす・fatal は止まる・中断は読んでいる途中でも待たない・上限・文字なしの本） */
import assert from "node:assert/strict";
import { installLoader } from "../wiki/test-harness.mjs";

installLoader(); // 拡張子の無い import（"../viewer/util"）を .ts に解く
const { HIT_CAP, findAll, foldQuery, pageEntry, searchBook } = await import("./pdftext.ts");
const { buildSnippet, makePageText } = await import("../viewer/util.ts");

let tests = 0;
const items = (...strs) => strs.map((str) => ({ str }));
const spans = (e, q) => findAll(e, foldQuery(q)).map(([s, x]) => e.raw.slice(s, x));

// 和文の字間の空白（OCR）・行またぎ（item の連結に空白が無い）・全角の英数（NFKC）・大小
{
  const e = pageEntry(items("急性 胆 道炎の", "CT所見", "", "the", "United States", "ＭＲＩ　では"));
  assert.deepEqual(spans(e, "胆道"), ["胆 道"], "字間の空白で当たらない");
  assert.deepEqual(spans(e, "胆道炎のct"), ["胆 道炎のCT"], "item をまたいで当たらない");
  assert.deepEqual(spans(e, "the united"), ["theUnited"], "行またぎ（空白の無い連結）で当たらない");
  assert.deepEqual(spans(e, "mri"), ["ＭＲＩ"], "全角の英字に半角の語で当たらない");
  assert.deepEqual(spans(e, "ＣＴ"), ["CT"], "半角の英字に全角の語で当たらない");
  assert.deepEqual(spans(e, "  "), [], "空白だけの語で当たった");
  assert.equal(e.raw, "急性 胆 道炎のCT所見theUnited StatesＭＲＩ　では", "raw が item.str の連結（空の str を飛ばす）でない");
  assert.deepEqual([...e.starts], [0, 8, 12, 15, 28], "item の始まりが違う");
  tests++;
}

// raw = PdfViewer の索引（makePageText の raw）と同じ文字列 = ページ上の帯（fragmentRects）に同じ位置を渡せる
{
  const c = { items: [{ str: "Hello " }, { str: "" }, { str: "wörld" }, { str: "𠮷野家" }] };
  assert.equal(pageEntry(c.items).raw, makePageText(c).raw);
  tests++;
}

// サロゲートの字・NFKC で増える字（㎝ → cm）・小文字で増える字（İ）。区間は元の字を割らない・重ならない
{
  const e = pageEntry(items("𠮷野家の㎝とİstanbul"));
  assert.deepEqual(spans(e, "𠮷野"), ["𠮷野"]);
  assert.deepEqual(spans(e, "cm"), ["㎝"], "NFKC で増えた字に当たらない");
  assert.deepEqual(spans(e, "c"), ["㎝"], "増えた字の途中で終わる一致が元の字を割った");
  assert.deepEqual(spans(e, "m"), ["㎝"], "増えた字の後半に当たる一致が元の字全体を指さない");
  assert.deepEqual(findAll(pageEntry(items("㎝")), "c").concat(findAll(pageEntry(items("㎝")), "m")), [[0, 1], [0, 1]]);
  assert.deepEqual(findAll(pageEntry(items("㎝㎝")), "mc"), [[0, 2]], "増えた字をまたぐ一致が 2 字を指さない");
  // 'İ' の小文字は "i̇"（結合の点つき = 2 単位）。LIBRARY の normText と同じく per-unit = "istanbul" では当たらない（受け入れる）・区間は字を割らない
  assert.deepEqual(spans(e, "İstanbul"), ["İstanbul"]);
  assert.deepEqual(spans(e, "stanbul"), ["stanbul"]);
  assert.deepEqual(spans(e, "aa"), []);
  // 結合文字・半角の濁点は前の字と 1 字に（NFKC を字ごとに掛けると合成されない）。区間は基底の字から結合文字の終わりまで
  const k = pageEntry(items("ｶﾞｲﾄﾞと\u304b\u3099んとcafe\u0301"));
  assert.deepEqual(spans(k, "ガイド"), ["ｶﾞｲﾄﾞ"], "半角の濁点つきのカナに当たらない");
  assert.deepEqual(spans(k, "がん"), ["\u304b\u3099ん"], "分解された濁点に当たらない");
  assert.deepEqual(spans(k, "café"), ["cafe\u0301"], "分解されたアクセントに当たらない");
  assert.deepEqual(findAll(pageEntry(items("ｶﾞ")), foldQuery("ガ")), [[0, 2]], "結合した字の区間が結合文字まで届かない");
  // 合字（ﬀ → ff）の途中で始まる一致は前の一致と重ねない・サロゲートで終わる一致の終わり
  assert.deepEqual(findAll(pageEntry(items("ﬀ")), "f"), [[0, 1]], "合字の 2 つ目の f を別の一致にした（区間が重なる）");
  assert.deepEqual(findAll(pageEntry(items("x𠮷y")), foldQuery("x𠮷")), [[0, 3]], "サロゲートで終わる一致の終わりが字を割った");
  const aa = pageEntry(items("aaaa"));
  assert.deepEqual(findAll(aa, "aa"), [[0, 2], [2, 4]], "重ならない出現の列でない");
  tests++;
}

// スニペット = buildSnippet と同じ（raw の位置で受ける本体 snippetAt を通る）
{
  const c = { items: [{ str: "The clinical" }, { str: "information of the patient" }] };
  const e = pageEntry(c.items);
  const [rs, re] = findAll(e, foldQuery("information"))[0];
  const pt = makePageText(c);
  const fi = pt.full.indexOf("information");
  let got = null;
  await searchBook({ total: 1, q: foldQuery("information"), signal: new AbortController().signal, get: () => e, read: async () => e, progress: (h) => (got = h) });
  const want = buildSnippet(pt.raw, pt.posMap, pt.itemStarts, fi, "information".length);
  assert.deepEqual({ before: got[0].before, hit: got[0].hit, after: got[0].after }, want, "スニペットが LIBRARY の検索と違う");
  assert.deepEqual([got[0].rs, got[0].re], [rs, re]);
  tests++;
}

const book = (pages) => pages.map((p) => pageEntry(items(...p)));

// 全ページを順に: 持っているページは読まない・ページの失敗は飛ばして数える・ヒットはページ順・文字の合計
{
  const ents = book([["肺癌"], ["なし"], ["肺 癌と肺癌"], ["x"]]);
  const have = new Map([[2, ents[1]]]);
  const reads = [];
  const res = await searchBook({
    total: 4,
    q: foldQuery("肺癌"),
    signal: new AbortController().signal,
    get: (n) => have.get(n),
    read: async (n) => {
      reads.push(n);
      if (n === 4) throw new Error("壊れたページ");
      have.set(n, ents[n - 1]);
      return ents[n - 1];
    },
    progress() {},
  });
  assert.deepEqual(reads, [1, 3, 4], "持っているページを読み直した / 読まないページがある");
  assert.equal(res.state, "done");
  assert.deepEqual(res.failed, [4], "読めなかったページを数えない");
  assert.equal(res.chars, "肺癌なし肺癌と肺癌".length);
  let last;
  await searchBook({ total: 4, q: foldQuery("肺癌"), signal: new AbortController().signal, get: (n) => have.get(n), read: async (n) => ents[n - 1], progress: (h) => (last = h) });
  assert.deepEqual(last.map((h) => h.page), [1, 3, 3], "ヒットがページ順でない");
  tests++;
}

// 文字の無い本: done で chars = 0（呼び手が「この本には文字情報がありません」を出す・黙って 0 件にしない）
{
  const res = await searchBook({ total: 3, q: "a", signal: new AbortController().signal, get: () => undefined, read: async () => pageEntry([]), progress() {} });
  assert.deepEqual([res.state, res.chars, res.failed.length], ["done", 0, 0]);
  tests++;
}

// 中断: 読んでいる途中（read が返らない = Drive の本が止まった）でも待たずに stopped・その時点までの進みを渡す
{
  const ac = new AbortController();
  let progressed = -1;
  const p = searchBook({
    total: 10,
    q: "a",
    signal: ac.signal,
    get: () => undefined,
    read: (n) => (n < 3 ? Promise.resolve(pageEntry(items("a"))) : new Promise(() => {})),
    progress: (_h, d) => (progressed = d),
  });
  await new Promise((r) => setTimeout(r, 20));
  ac.abort();
  const res = await Promise.race([p, new Promise((r) => setTimeout(() => r("固まった"), 500))]);
  assert.equal(res.state, "stopped", "返らない read を待って固まった");
  assert.equal(progressed, 2, "中断までに読んだページ数を渡さない");
  tests++;
}

// fatal（読めなくなった = searchdoc の ReaderLost）は止まる。ふつうの失敗は飛ばして続ける
{
  const reads = [];
  const res = await searchBook({
    total: 5,
    q: "a",
    signal: new AbortController().signal,
    get: () => undefined,
    read: async (n) => {
      reads.push(n);
      if (n === 3) throw Object.assign(new Error("range 0-1: status 500"), { fatal: true });
      return pageEntry(items("a"));
    },
    progress() {},
  });
  assert.deepEqual([res.state, res.error, reads], ["error", "range 0-1: status 500", [1, 2, 3]], "読めなくなっても読み続けた");
  tests++;
}

// 上限: HIT_CAP で積むのをやめる（capped）が、読むのは最後まで（2 回目の検索のために文字を揃える）
{
  const reads = [];
  const big = pageEntry(items("a".repeat(HIT_CAP + 10)));
  const res = await searchBook({
    total: 3,
    q: "a",
    signal: new AbortController().signal,
    get: () => undefined,
    read: async (n) => (reads.push(n), big),
    progress() {},
  });
  assert.deepEqual([res.state, res.capped, reads.length], ["done", true, 3]);
  tests++;
}

// 進みの知らせは 100ms に 1 回 + 最後（毎ページ state を書かない）
{
  let t = 0;
  const calls = [];
  await searchBook({
    total: 50,
    q: "a",
    signal: new AbortController().signal,
    get: () => pageEntry(items("a")),
    read: async () => null,
    progress: (_h, d) => calls.push(d),
    now: () => (t += 30),
  });
  assert.ok(calls.length < 20 && calls.at(-1) === 50, `進みの知らせが多すぎる / 最後が無い: ${calls.length}`);
  tests++;
}

console.log(`shelf pdftext: ok (${tests} tests)`);
