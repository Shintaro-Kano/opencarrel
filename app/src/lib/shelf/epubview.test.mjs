/* EPUB の読み手の部品の試験（node app/src/lib/shelf/epubview.test.mjs・実部品 ShelfEpub.svelte + jsdom）。
   見るのは部品と epub.ts の口のつなぎ目だけ: ① 読み込み途中の章は、次の章へ移る・タブを閉じるときに止める（EpubResources の dispose =
   それ以上本の項目を読まない）② 固定レイアウトの寸法は fixedPageSize を通す（本が書く寸法・画像の大きさで巨大な iframe を作らない）
   ③ 表示中の章の置き場は次の章が載るまで返さない。
   無害化・描画・ページ送りは epub.test.mjs と WebKit（WKWebView）の駆動で別に見る */
import assert from "node:assert/strict";
import { setupHarness } from "../wiki/test-harness.mjs";

const { dom, handlers, sleep, waitFor } = setupHarness();
handlers.set_ui_pref = () => null;
handlers.get_ui_pref = () => null;
handlers.shelf_book_info = () => null;
// 章の文書の URL は about:blank?n（jsdom は iframe の src を読まない = ② は load を自分で送る）・本の項目は blob:
// （載せる前の検査が blob: 以外の src を断る）
let urls = 0;
/** 作った blob URL → 型・返された URL */
const made = new Map();
const revoked = new Set();
URL.createObjectURL = (blob) => {
  const u = blob.type.startsWith("application/xhtml+xml") ? `about:blank?${urls++}` : `blob:test/${urls++}`;
  made.set(u, blob.type);
  return u;
};
URL.revokeObjectURL = (u) => revoked.add(u);
/** jsdom は iframe の src を読まない（load も来ない・contentDocument は null になる）= 読み手が src を入れたら、doc() の文書を
    contentDocument にして load を送る（試験ごとに doc を差し替える） */
let doc = null;
new MutationObserver((recs) => {
  for (const r of recs) {
    const f = r.target;
    if (!doc || f.tagName !== "IFRAME" || !f.getAttribute("src")) continue;
    const d = doc();
    Object.defineProperty(f, "contentDocument", { get: () => d, configurable: true });
    setTimeout(() => f.dispatchEvent(new Event("load")), 1);
  }
}).observe(document.body, { attributes: true, attributeFilter: ["src"], subtree: true });
Object.defineProperty(dom.window.HTMLElement.prototype, "clientWidth", { get: () => 1000, configurable: true });
Object.defineProperty(dom.window.HTMLElement.prototype, "clientHeight", { get: () => 700, configurable: true });
globalThis.ResizeObserver = class {
  observe() {}
  disconnect() {}
};

const enc = new TextEncoder();
const H = (body, head = "") => `<html xmlns="http://www.w3.org/1999/xhtml"><head>${head}</head><body>${body}</body></html>`;
/** 本: spine の章 → 本文。entry の呼び出しを数える（slow ms ずつ待たせる） */
let book = {};
let reads = [];
let slow = 0;
handlers.shelf_epub_entry = async ({ name }) => {
  reads.push(name);
  if (slow) await sleep(slow);
  if (!(name in book)) throw new Error(`本の中に無い項目です: ${name}`);
  return enc.encode(book[name]).buffer;
};
let info = null;
handlers.shelf_epub_info = async () => info;

const { mount, unmount, flushSync } = await import("svelte");
const { app } = await import("../state.svelte.ts");
const { default: ShelfEpub } = await import("./ShelfEpub.svelte");
const { fixedPageSize } = await import("./epub.ts");
const fixedPageSizeOf = (width, height) => fixedPageSize(document.implementation.createHTMLDocument("x"), { width, height });
let tests = 0;

const imgs = (n) => Array.from({ length: n }, (_, i) => `<img src="i${i}.png" alt=""/>`).join("");
const pngs = (n) => Object.fromEntries(Array.from({ length: n }, (_, i) => [`OEBPS/i${i}.png`, "P"]));
function open(id) {
  document.body.replaceChildren();
  reads = [];
  return mount(ShelfEpub, { target: document.body, props: { book: { root: "/r", id, path: `/r/${id}.epub`, title: id, size: 1, mtime: 1 }, front: true, onClose() {} } });
}
const reflow = (spine) => ({ title: "t", layout: "reflowable", dir: null, spine: spine.map((href) => ({ href, linear: true })), toc: spine.map((href, i) => ({ label: `章${i}`, href, children: [] })), cover: null, types: {} });

// ① 読み込み途中の章: タブを閉じたら、それ以上本の項目を読まない
{
  info = reflow(["OEBPS/a.xhtml"]);
  book = { "OEBPS/a.xhtml": H(imgs(300)), ...pngs(300) };
  slow = 5;
  const v = open("close");
  assert.ok(await waitFor(() => reads.length >= 6, 2000), `章を読み始めない: ${reads.length}`);
  unmount(v);
  const at = reads.length;
  await sleep(200);
  assert.ok(reads.length <= at + 4, `閉じた後も読み込み途中の章が読み続けた（閉じた時 ${at} 回 → ${reads.length} 回）`);
  tests++;
}

// ① の 2: 読み込み途中に別の章へ移ったら、前の章はそれ以上読まない（目次から）
{
  info = reflow(["OEBPS/a.xhtml", "OEBPS/b.xhtml"]);
  book = { "OEBPS/a.xhtml": H(imgs(300)), "OEBPS/b.xhtml": H("<p>二</p>"), ...pngs(300) };
  slow = 5;
  app.detailOpen = true;
  const v = open("move");
  assert.ok(await waitFor(() => reads.length >= 6, 2000), "章を読み始めない");
  flushSync();
  const tab = [...document.querySelectorAll(".sh-e-pane .side-tabs button")].find((b) => b.textContent === "目次");
  assert.ok(tab, "右ペインに目次の切替が無い");
  tab.click();
  flushSync();
  const item = [...document.querySelectorAll(".sh-e-toc-item")].find((b) => b.textContent === "章1");
  assert.ok(item, "目次に章1 が無い");
  item.click();
  await sleep(30);
  const fromA = () => reads.filter((n) => /^OEBPS\/i\d+\.png$/.test(n)).length;
  const at = fromA();
  await sleep(200);
  assert.ok(reads.includes("OEBPS/b.xhtml"), "移った先の章を読まない");
  assert.ok(fromA() <= at + 4, `移った後も前の章が読み続けた（移った時 ${at} 個 → ${fromA()} 個）`);
  unmount(v);
  app.detailOpen = false;
  tests++;
}

// ② 固定レイアウト: viewport の meta が無く、最初の画像が巨大 → iframe は長い辺 10000 に縮める（縦横比はそのまま）
{
  slow = 0;
  info = { ...reflow(["OEBPS/p.xhtml"]), layout: "pre-paginated" };
  book = { "OEBPS/p.xhtml": H(`<img src="big.png" alt=""/>`), "OEBPS/big.png": "P" };
  // 最初の画像を巨大に（jsdom に配置は無い）
  doc = () => {
    const d = document.implementation.createHTMLDocument("p");
    d.body.innerHTML = `<img src="x" alt=""/>`;
    d.querySelector("img").getBoundingClientRect = () => ({ width: 3e7, height: 4e7, left: 0, top: 0, right: 3e7, bottom: 4e7, x: 0, y: 0 });
    return d;
  };
  const v = open("fxl");
  const f = () => document.querySelector("iframe");
  assert.ok(await waitFor(() => f()?.style.width, 3000), "固定レイアウトの寸法を決めない");
  assert.equal(f().style.width, "7500px", `巨大な画像の寸法をそのまま iframe に: ${f().style.width} x ${f().style.height}`);
  assert.equal(f().style.height, "10000px");
  assert.match(f().style.transform, /scale\(0\.07/, f().style.transform);
  // 1x1 の spacer の画像は寸法と見なさない（viewport と同じ下限 16）
  assert.deepEqual(fixedPageSizeOf(1, 1), { w: 1000, h: 1400 });
  unmount(v);
  doc = null;
  tests++;
}

// ③ 表示中の章の置き場は、次の章を読み込んでいる間は返さない（返すと表示中の文書の画像・CSS の blob が切れる）・
//    次の章が載ったら返す
{
  slow = 0;
  info = reflow(["OEBPS/a.xhtml", "OEBPS/b.xhtml"]);
  book = { "OEBPS/a.xhtml": H(`<img src="p.png" alt=""/>`), "OEBPS/p.png": "P", "OEBPS/b.xhtml": H(imgs(100)), ...pngs(100) };
  doc = () => document.implementation.createHTMLDocument("p");
  app.detailOpen = true;
  made.clear(); // 前の試験の blob を数えない
  revoked.clear();
  const v = open("keep");
  const aImg = () => [...made].find(([, t]) => t === "image/png")?.[0];
  assert.ok(await waitFor(() => aImg() && document.querySelector("iframe")?.getAttribute("src"), 2000), "章 a を載せない");
  await sleep(50); // a の load の後の測り直し（フォント待ち）を抜ける
  const pa = aImg();
  slow = 10;
  flushSync();
  [...document.querySelectorAll(".sh-e-pane .side-tabs button")].find((b) => b.textContent === "目次").click();
  flushSync();
  [...document.querySelectorAll(".sh-e-toc-item")].find((b) => b.textContent === "章1").click();
  assert.ok(await waitFor(() => reads.filter((n) => /^OEBPS\/i\d+\.png$/.test(n)).length >= 8, 2000), "章 b を読み始めない");
  assert.ok(!revoked.has(pa), "次の章を読み込んでいる間に、表示中の章の画像の blob を返した");
  assert.ok(await waitFor(() => revoked.has(pa), 5000), "次の章が載った後も前の章の blob を返さない");
  unmount(v);
  app.detailOpen = false;
  doc = null;
  tests++;
}

console.log(`shelf epubview: ok (${tests} tests)`);
