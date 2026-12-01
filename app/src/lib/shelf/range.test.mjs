/* 読み手の PDF の読み方の試験（node app/src/lib/shelf/range.test.mjs）。実測で効いた制約を機械で守る:
   1 区間 ≤ asset_reply の 1 応答の上限（Rust の max_len と結ぶ）・素の GET を出さない・no-store・同時 fetch の上限・onDataRange は繋いでから 1 回・閉じた後は何も呼ばない。
   pdf.js は最小の偽物（requestDataRange を呼ぶ側 = 試験。onDataRange の受け口だけ）。fetch は差し替え */
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { installLoader } from "../wiki/test-harness.mjs";

installLoader({
  "pdfjs-dist": "export class PDFDataRangeTransport { constructor(length, initial, done) { this.length = length; this.initial = initial; this.done = done; this.got = []; } onDataRange(begin, chunk) { this.got.push([begin, chunk]); } }",
});
const { AssetRangeTransport, CHUNK, probeLength } = await import("./rangeTransport.ts");
const { ASSET_MAX } = await import("./tree.ts");

const sleep = (ms = 0) => new Promise((r) => setTimeout(r, ms));
let tests = 0;

// 1 区間 ≤ asset_reply が 1 回の 206 で返す量（超えると短い 206 が返り、pdf.js の chunk の境目が合わず Bad end offset になる）。
// asset_reply の上限は区間の形で 2 つ（終わりの無い `bytes=a-` = 小さい方・終わりを書いた `bytes=a-b` = 大きい方）。
// 読み手は終わりを書いた区間だけを出す（下の偽物が素の GET と終わりの無い区間を拒む）が、どちらの形でも切られないように両方以下
{
  const rust = readFileSync(new URL("../../../src-tauri/src/wiki_asset.rs", import.meta.url), "utf8");
  const num = (x) => x.split("*").map((t) => Number(t.trim().replaceAll("_", ""))).reduce((a, c) => a * c, 1);
  const m = /let max_len: u64 = if r\.trim_end\(\)\.ends_with\('-'\) \{\s*([\d_*\s]+?)\s*\} else \{\s*([\d_*\s]+?)\s*\};/.exec(rust);
  assert.ok(m, "wiki_asset.rs の 1 応答の上限（max_len）が読めない");
  const [open, closed] = [num(m[1]), num(m[2])];
  assert.ok(open > 0 && closed > 0, `上限を数にできない: ${m[1]} / ${m[2]}`);
  assert.ok(ASSET_MAX <= open && ASSET_MAX <= closed, `1 区間 ${ASSET_MAX} が asset_reply の上限（${open} / ${closed}）を超える`);
  assert.equal(ASSET_MAX, open, "1 区間は終わりの無い区間の上限と同じ（実測で決めた値・変えるなら実機で確かめ直す）");
  assert.equal(CHUNK, 64 * 1024, "chunk は 64 KiB（開くだけで読む量 = ページ数 × chunk）");
  tests++;
}

/** 偽の asset_reply: Range のとおりの byte を返す。上限を超える区間・Range の無い要求は失敗にする（本物は切る / 全量を読む） */
function fakeAsset(size, { hold = false } = {}) {
  const log = [];
  const waiting = [];
  let live = 0;
  let peak = 0;
  const reply = (b, e) => {
    const body = new Uint8Array(e - b + 1);
    for (let i = 0; i < body.length; i++) body[i] = (b + i) % 251;
    return new Response(body, { status: 206, headers: { "content-range": `bytes ${b}-${e}/${size}` } });
  };
  globalThis.fetch = async (url, init) => {
    const range = new Headers(init?.headers).get("range");
    log.push({ url, range, cache: init?.cache, signal: init?.signal });
    live++;
    peak = Math.max(peak, live);
    try {
      if (hold) await new Promise((r) => waiting.push(r));
      init?.signal?.throwIfAborted();
      const m = /^bytes=(\d+)-(\d+)$/.exec(range ?? "");
      if (!m) throw new Error("素の GET を出した");
      const [b, e] = [Number(m[1]), Number(m[2])];
      assert.ok(e - b + 1 <= ASSET_MAX, `1 区間が上限を超えた: ${e - b + 1}`);
      return reply(b, e);
    } finally {
      live--;
    }
  };
  return { log, waiting, peak: () => peak };
}

// 長さ = bytes=0-0 の分母（素の GET / HEAD は全量を読む）・206 でなければ失敗
{
  const a = fakeAsset(1500000000);
  assert.equal(await probeLength("asset://x", new AbortController().signal), 1500000000);
  assert.deepEqual(a.log.map((c) => [c.range, c.cache]), [["bytes=0-0", "no-store"]]);
  globalThis.fetch = async () => new Response("", { status: 200 });
  await assert.rejects(probeLength("asset://x", new AbortController().signal), /status 200/);
  globalThis.fetch = async () => new Response("", { status: 206, headers: { "content-range": "bytes */*" } });
  await assert.rejects(probeLength("asset://x", new AbortController().signal), /content-range/);
  tests++;
}

// 区間が上限を超える = 分けて fetch し、繋いでから onDataRange を 1 回（pdf.js は 1 回で reader が閉じる）
{
  const size = ASSET_MAX * 3;
  const a = fakeAsset(size);
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", size, (e) => errors.push(e));
  assert.equal(tr.length, size);
  assert.equal(tr.initial, null, "全量の順読みをしない");
  assert.equal(tr.done, true, "progressiveDone でない");
  const begin = 100;
  const end = begin + ASSET_MAX * 2 + 7;
  tr.requestDataRange(begin, end);
  for (let i = 0; i < 50 && !tr.got.length; i++) await sleep();
  assert.deepEqual(errors, []);
  assert.equal(tr.got.length, 1, "onDataRange が 1 回でない");
  const [b, chunk] = tr.got[0];
  assert.equal(b, begin);
  assert.equal(chunk.byteLength, end - begin);
  for (const i of [0, ASSET_MAX - 1, ASSET_MAX, ASSET_MAX * 2, end - begin - 1]) assert.equal(chunk[i], (begin + i) % 251, `繋ぎ目の byte が違う: ${i}`);
  assert.equal(a.log.length, 3, "分けていない");
  assert.ok(a.log.every((c) => c.cache === "no-store"), "no-store でない fetch がある");
  tests++;
}

// 上限以下の区間は fetch 1 本
{
  const a = fakeAsset(1 << 20);
  const tr = new AssetRangeTransport("asset://x", 1 << 20, () => {});
  tr.requestDataRange(0, CHUNK);
  for (let i = 0; i < 50 && !tr.got.length; i++) await sleep();
  assert.deepEqual([a.log.length, a.log[0].range, tr.got[0][1].byteLength], [1, `bytes=0-${CHUNK - 1}`, CHUNK]);
  tests++;
}

// 同時 fetch は文書単位で 16 まで（1,000 ページの平らな木では開くだけで 1,000 本の range が来る）
{
  const a = fakeAsset(1 << 30, { hold: true });
  const tr = new AssetRangeTransport("asset://x", 1 << 30, () => {});
  for (let i = 0; i < 100; i++) tr.requestDataRange(i * CHUNK, (i + 1) * CHUNK);
  await sleep(5);
  assert.equal(a.peak(), 16, "同時 fetch が 16 でない");
  for (let i = 0; i < 400 && tr.got.length < 100; i++) {
    a.waiting.splice(0).forEach((r) => r());
    await sleep();
  }
  assert.equal(tr.got.length, 100, "待たせた要求が流れない");
  assert.equal(a.peak(), 16, "同時 fetch が 16 を超えた");
  tests++;
}

// 閉じた後は onDataRange / onError を呼ばない（読み手はもう居ない）
{
  const a = fakeAsset(1 << 20, { hold: true });
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e));
  tr.requestDataRange(0, CHUNK);
  await sleep(2);
  tr.abort();
  assert.ok(a.log[0].signal.aborted, "fetch を止めない");
  a.waiting.splice(0).forEach((r) => r());
  await sleep(5);
  assert.deepEqual([tr.got.length, errors.length], [0, 0], "閉じた後に呼んだ");
  // 閉じたのが本文を読んでいる最中 = fetch は返っている（閉じる競合）。届いた分を渡さない
  let body;
  const held = new Promise((r) => (body = r));
  globalThis.fetch = async () => ({ status: 206, arrayBuffer: () => held });
  const tr2 = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e));
  tr2.requestDataRange(0, CHUNK);
  await sleep(2);
  tr2.abort();
  body(new ArrayBuffer(CHUNK));
  await sleep(5);
  assert.deepEqual([tr2.got.length, errors.length], [0, 0], "閉じた後に届いた分を渡した");
  tests++;
}

// 読めない = 失敗を読み手へ（pdf.js の transport には失敗を伝える口が無い = 待ちが残り続ける）
{
  for (const [label, res] of [
    ["206 でない", () => new Response(new Uint8Array(CHUNK), { status: 200 })],
    ["500 = 頼み直さない（503 だけが待つ失敗）", () => new Response("", { status: 500 })],
    ["長さが足りない", () => new Response(new Uint8Array(10), { status: 206 })],
  ]) {
    globalThis.fetch = async () => res();
    const errors = [];
    const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e));
    tr.requestDataRange(0, CHUNK);
    for (let i = 0; i < 50 && !errors.length; i++) await sleep();
    assert.equal(errors.length, 1, `${label}: 失敗を伝えない`);
    assert.equal(tr.got.length, 0, `${label}: 壊れた区間を渡した`);
  }
  tests++;
}

// 503（asset_reply の ETIMEDOUT = Drive 等の dataless なファイルの取り寄せが時間切れ）: 待って頼み直す。Drive の本で実測 =
// 開くときに同時に出ていた 16 本が一斉に ETIMEDOUT（Drive がファイル全体の取り寄せに切り替えた）→ 頼み直しは全体が届くまで待って読めた
const { RETRY, StallError } = await import("./rangeTransport.ts");
const keepRetry = { ...RETRY };
RETRY.waitMs = [1, 2, 4];
/** n 回 503 を返してから本物の 206（区間ごとに数える）。always = ずっと 503 */
function busyAsset(size, { n = 2, always = false } = {}) {
  const real = fakeAsset(size);
  const realFetch = globalThis.fetch;
  const seen = new Map();
  const log = [];
  let live = 0;
  let peak = 0;
  globalThis.fetch = async (url, init) => {
    const range = new Headers(init?.headers).get("range");
    log.push(range);
    const k = (seen.get(range) ?? 0) + 1;
    seen.set(range, k);
    if (always || k <= n) {
      live++;
      peak = Math.max(peak, live);
      await sleep();
      live--;
      return new Response("", { status: 503 });
    }
    return realFetch(url, init);
  };
  return { log, real, peak: () => peak };
}

// 503 → 待って頼み直す → 読めた区間を 1 回で渡す・onWait で知らせる・失敗にしない
{
  RETRY.stallMs = 10_000;
  const a = busyAsset(1 << 20, { n: 3 });
  const errors = [];
  let waits = 0;
  const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e), () => waits++);
  tr.requestDataRange(CHUNK, 2 * CHUNK);
  for (let i = 0; i < 200 && !tr.got.length; i++) await sleep(1);
  assert.deepEqual(errors, []);
  assert.equal(tr.got.length, 1, "頼み直した区間を渡さない");
  assert.equal(tr.got[0][1][0], CHUNK % 251, "中身が違う");
  assert.deepEqual(a.log, Array(4).fill(`bytes=${CHUNK}-${2 * CHUNK - 1}`), "503 の 3 回 + 読めた 1 回でない");
  assert.equal(waits, 3, "待ち始めを知らせない");
  tests++;
}

// 待つ間も同時 fetch の枠を持ったまま = 取り寄せ中のファイルに 17 本目を重ねない
{
  RETRY.stallMs = 10_000;
  const a = busyAsset(1 << 30, { n: 2 });
  const tr = new AssetRangeTransport("asset://x", 1 << 30, () => {});
  for (let i = 0; i < 40; i++) tr.requestDataRange(i * CHUNK, (i + 1) * CHUNK);
  for (let i = 0; i < 500 && tr.got.length < 40; i++) await sleep(1);
  assert.equal(tr.got.length, 40, "全部読めない");
  // 503 の応答を待つ間の同時数（16 を超えない）。読めた分の同時数は fakeAsset の側
  assert.ok(a.peak() <= 16 && a.real.peak() <= 16, `同時 fetch が 16 を超えた: ${a.peak()} / ${a.real.peak()}`);
  // 最初の 16 区間（503 を 2 回）が読めるまで 17 区間目は出ない
  const first17 = a.log.findIndex((r) => r === `bytes=${16 * CHUNK}-${17 * CHUNK - 1}`);
  assert.ok(first17 >= 16 * 2, `待つ間に枠を手放した（17 区間目が ${first17} 本目に出た）`);
  tests++;
}

// 1 つの区間が stallMs のあいだ 503 のまま = StallError で読み手へ（クラウドからの取り寄せが進まない）。onError は 1 回だけ・その後は
// 待ち行列の区間も頼まない（取り寄せの進まないファイルに頼み続けない・後から読めた分で失敗の画面が開いた本に戻らない）
{
  RETRY.stallMs = 30;
  const a = busyAsset(1 << 30, { always: true });
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 30, (e) => errors.push(e));
  for (let i = 0; i < 100; i++) tr.requestDataRange(i * CHUNK, (i + 1) * CHUNK);
  for (let i = 0; i < 300 && !errors.length; i++) await sleep(1);
  assert.equal(errors.length, 1, "諦めない / 2 回以上知らせた");
  assert.ok(errors[0] instanceof StallError, `StallError でない: ${errors[0]}`);
  assert.match(errors[0].message, /status 503/);
  const n = a.log.length;
  await sleep(40);
  assert.equal(a.log.length, n, "失敗の後も頼み続けた");
  assert.deepEqual([errors.length, tr.got.length], [1, 0]);
  tests++;
}

// 時計は区間ごと・その区間の最初の 503 から: 別の区間が読めていても、503 のままの区間は stallMs で諦める（その区間のページは永久に出ない）
{
  RETRY.stallMs = 40;
  fakeAsset(1 << 20);
  const ok = globalThis.fetch;
  const stuck = `bytes=0-${CHUNK - 1}`;
  globalThis.fetch = async (url, init) => (new Headers(init?.headers).get("range") === stuck ? (await sleep(), new Response("", { status: 503 })) : ok(url, init));
  const errs = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errs.push(e));
  tr.requestDataRange(0, CHUNK);
  for (let k = 1; k <= 3; k++) tr.requestDataRange(k * CHUNK, (k + 1) * CHUNK);
  for (let i = 0; i < 300 && !errs.length; i++) await sleep(1);
  assert.equal(tr.got.length, 3, "読める区間が読めない");
  assert.equal(errs.length, 1, "503 のままの区間を諦めない");
  assert.ok(errs[0] instanceof StallError);
  tests++;
}

// 読んでいない間（本を開いたまま離れた）の長さは数えない: 前に読めてから stallMs より後の最初の 503 でも待って頼み直す
{
  RETRY.stallMs = 30;
  const a = busyAsset(1 << 20, { n: 2 });
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e));
  // 1 区間目は 503 × 2 の後に読める
  tr.requestDataRange(0, CHUNK);
  for (let i = 0; i < 200 && tr.got.length < 1; i++) await sleep(1);
  assert.equal(tr.got.length, 1);
  await sleep(60); // stallMs の 2 倍、何も頼まない
  tr.requestDataRange(CHUNK, 2 * CHUNK); // 503 × 2 → 読める
  for (let i = 0; i < 200 && tr.got.length < 2; i++) await sleep(1);
  assert.deepEqual(errors, [], "離れていた後の最初の 503 で諦めた");
  assert.equal(tr.got.length, 2);
  tests++;
}

// 待つ間に閉じる = 待ちの timer を外す（閉じた読み手の待ちを残さない）・頼み直さない・onError を呼ばない
{
  RETRY.stallMs = 10_000;
  RETRY.waitMs = [5000];
  const a = busyAsset(1 << 20, { always: true });
  const realSet = globalThis.setTimeout;
  const realClear = globalThis.clearTimeout;
  const waits = new Set();
  const cleared = [];
  globalThis.setTimeout = (f, ms, ...rest) => {
    const id = realSet(f, ms, ...rest);
    if (ms === 5000) waits.add(id);
    return id;
  };
  globalThis.clearTimeout = (id) => (cleared.push(id), realClear(id));
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 20, (e) => errors.push(e));
  tr.requestDataRange(0, CHUNK);
  await sleep(10);
  assert.equal(waits.size, 1, "前提: 503 で待っていない");
  const n = a.log.length;
  tr.abort();
  await sleep(20);
  globalThis.setTimeout = realSet;
  globalThis.clearTimeout = realClear;
  assert.ok(cleared.some((id) => waits.has(id)), "閉じても待ちの timer が残る");
  assert.equal(a.log.length, n, "閉じた後に頼み直した");
  assert.deepEqual([tr.got.length, errors.length], [0, 0], "閉じた後に呼んだ");
  RETRY.waitMs = [1, 2, 4];
  tests++;
}

// 1 区間が 500（503 でない失敗）= すぐ onError 1 回・待ち行列の区間も止める
{
  const real = fakeAsset(1 << 30, { hold: true });
  const ok = globalThis.fetch;
  globalThis.fetch = async (url, init) => (new Headers(init?.headers).get("range") === `bytes=0-${CHUNK - 1}` ? new Response("", { status: 500 }) : ok(url, init));
  const errors = [];
  const tr = new AssetRangeTransport("asset://x", 1 << 30, (e) => errors.push(e));
  for (let i = 0; i < 50; i++) tr.requestDataRange(i * CHUNK, (i + 1) * CHUNK);
  await sleep(5);
  assert.equal(errors.length, 1);
  real.waiting.splice(0).forEach((r) => r());
  await sleep(10);
  assert.ok(real.log.length <= 16, `失敗の後に待ち行列を流した: ${real.log.length}`);
  assert.deepEqual([errors.length, tr.got.length], [1, 0], "失敗の後に読めた分を渡した / 2 回知らせた");
  tests++;
}

// 長さを問う bytes=0-0 も 503 なら待って頼み直す（onWait で知らせる）・500 はすぐ失敗
{
  RETRY.stallMs = 10_000;
  busyAsset(1500000000, { n: 2 });
  let waits = 0;
  assert.equal(await probeLength("asset://x", new AbortController().signal, () => waits++), 1500000000);
  assert.equal(waits, 2);
  let calls = 0;
  globalThis.fetch = async () => (calls++, new Response("", { status: 500 }));
  await assert.rejects(probeLength("asset://x", new AbortController().signal), /status 500/);
  assert.equal(calls, 1, "500 を頼み直した");
  tests++;
}
Object.assign(RETRY, keepRetry);

console.log(`shelf range: ok (${tests} tests)`);
