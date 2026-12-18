/* 読み手の描き方の試験（node app/src/lib/shelf/viewer.test.mjs・実部品 ShelfViewer.svelte + jsdom）。pdf.js と IntersectionObserver は偽物 = 頼まれた render と打ち切りを数える。
   見るのは帯の出入りと後始末: 帯を出たページの描画は打ち切る（worker は頼まれた順に処理する = 打ち切らないと止まったページが通り過ぎた全部の後に回る・実機で測った）・
   bitmap を返す・page.cleanup・倍率の変更・閉じる。字や画像が出るかは実機で見る。
   帯は 2 つ（描画帯 120% = 入ったら待ちへ・保持帯 220% = 出たら打ち切って捨てる）。band() は作った IO の全部に配る（= 両方の帯を一緒に出入りする）・
   drawBand / keepBand は片方だけ。描くのは待ちから見えている所に近い順に同時 2 枚まで・隠れて 30 秒で描いたページを全部捨てる・大判の canvas の上限 */
import assert from "node:assert/strict";
import { setupHarness } from "../wiki/test-harness.mjs";

const { dom, handlers, sleep, waitFor } = setupHarness({
  fakes: {
    "pdfjs-dist":
      "export const GlobalWorkerOptions = {}; export class PDFDataRangeTransport { abort() {} onDataRange() {} } export const getDocument = (o) => globalThis.__pdf(o);" +
      // 文字の層の偽物: item ごとに span を 1 つ（本物の TextLayer と同じ数え方）
      " export class TextLayer { constructor(o) { this.o = o; } async render() { for (const it of this.o.textContentSource.items) { if (!it.str) continue; const s = document.createElement('span'); s.textContent = it.str; this.o.container.append(s); } } }",
    "pdfjs-dist/build/pdf.worker.mjs?url": "export default 'worker.js';",
  },
});
handlers.set_ui_pref = () => null;
/** 取り寄せ（shelf_pull_book / shelf_pull_close）の記録。pullReply = 本の状態（既定 = 手元にある） */
let pulls = [];
let pullReply = { dataless: false, size: 1000, local: 1000 };
/** shelf_pull_book / shelf_pull_close の通し番号（seq）は記録から外して、両方を通して増える一方なことだけ確かめる（後から届いた古い頼みを Rust が捨てる印） */
let lastPullSeq = 0;
const pullSeq = (name, seq) => {
  assert.ok(Number.isSafeInteger(seq) && seq > lastPullSeq, `${name} の seq が増えていない: ${seq}（前 ${lastPullSeq}）`);
  lastPullSeq = seq;
};
handlers.shelf_pull_book = ({ seq, ...a }) => {
  pullSeq("shelf_pull_book", seq);
  pulls.push(["book", a]);
  return pullReply;
};
handlers.shelf_pull_close = ({ seq, ...a }) => (pullSeq("shelf_pull_close", seq), pulls.push(["close", a]), null);
// 選択の守り（selguard.ts）は document.addEventListener に signal を渡す。jsdom は自分の AbortSignal しか受けない（node の物は TypeError）=
// 試験の中だけ jsdom の物に揃える（ブラウザは realm が 1 つ）
globalThis.AbortController = dom.window.AbortController;
dom.window.HTMLCanvasElement.prototype.getContext = () => ({ measureText: (s) => ({ width: s.length * 5 }) });
/** scrollTo の記録（revealHit / scrollToPage が呼ぶ）。scrollTop にも書く（欄の開閉で位置を保つ試験が読む） */
let scrolls = [];
dom.window.Element.prototype.scrollTo = function (o) {
  scrolls.push(o?.top);
  if (typeof o?.top === "number") this.scrollTop = o.top; // jsdom は scrollTop を値として持つ（配置は無い）
};
// jsdom に配置は無い（clientWidth = 0）= 幅合わせの倍率が負になる。倍率を比べる試験のために幅を与える（幅の変化の試験は resize() で変える）
let clientW = 1000;
Object.defineProperty(dom.window.HTMLElement.prototype, "clientWidth", { get: () => clientW, configurable: true });
/** 張られた ResizeObserver（resize() が幅を変えて callback を呼ぶ。外したものは呼ばない） */
const ros = [];
globalThis.ResizeObserver = class {
  constructor(f) {
    this.f = f;
    ros.push(this);
  }
  observe() {}
  disconnect() {
    this.off = true;
  }
};
const resize = (w) => {
  clientW = w;
  for (const r of ros) if (!r.off) r.f([]);
};
/** 張られた IntersectionObserver（開くたびに空にする）。rootMargin で 描画帯（120%）/ 保持帯（220%）を見分ける */
let ios = [];
globalThis.IntersectionObserver = class {
  constructor(f, o) {
    this.f = f;
    this.margin = o?.rootMargin ?? "";
    ios.push(this);
  }
  observe() {}
  unobserve() {}
  disconnect() {
    this.off = true;
  }
};
/** 作った IO の全部に配る（外した物にも = 閉じた後・張り直した後に遅れて来る知らせ） */
globalThis.__io = (entries) => {
  for (const o of [...ios]) o.f(entries);
};
/** 今の描画帯 / 保持帯の IO（外していない最後の物） */
const ioOf = (prefix) => ios.filter((o) => !o.off && o.margin.startsWith(prefix)).at(-1);
globalThis.fetch = async () => new Response(new Uint8Array(1), { status: 206, headers: { "content-range": "bytes 0-0/1000" } });

/** 頼まれた render の記録（来た順）。finish で描き終わる・cancel で打ち切られる */
let renders = [];
/** Promise = getPage の応答を止める */
let gate = null;
const pages = new Map();
/** ページごとの文字（無いページは空 = スキャンだけのページ）。streamTextContent が返す */
let pageText = () => [];
/** ページごとの文字の読みの待ち（Promise を返すとその間 read が返らない）。既定 = 待たない */
let textGate = () => null;
let textReads = [];
/** ページの寸法（pt・既定 600 × 800）・本のページ数（既定 20） */
let pageSize = () => [600, 800];
let bookPages = 20;
const item = (str, y = 700) => ({ str, transform: [10, 0, 0, 10, 50, y], width: str.length * 6, height: 10, fontName: "f1", hasEOL: true });
const page = (n) => {
  if (!pages.has(n))
    pages.set(n, {
      cleaned: 0,
      streamTextContent() {
        textReads.push(n);
        let sent = false;
        return { getReader: () => ({ read: async () => (await textGate(n), sent ? { done: true } : ((sent = true), { done: false, value: { items: pageText(n), styles: { f1: { fontFamily: "serif", ascent: 0.8, descent: -0.2 } }, lang: null } })) }) };
      },
      getViewport: ({ scale }) => {
        const [w, h] = pageSize(n);
        return { width: w * scale, height: h * scale, scale, transform: [scale, 0, 0, -scale, 0, h * scale] };
      },
      cleanup() {
        this.cleaned++;
      },
      render({ viewport }) {
        const task = { n, viewport, cancelled: 0 };
        task.promise = new Promise((ok, no) => {
          task.finish = (x) => ((task.done = true), ok(x));
          task.fail = (e) => ((task.done = true), no(e));
          task.cancel = () => {
            task.cancelled++;
            no(Object.assign(new Error("cancelled"), { name: "RenderingCancelledException" }));
          };
        });
        task.promise.catch(() => {});
        renders.push(task);
        return task;
      },
    });
  return pages.get(n);
};
let destroyed = 0;
/** ページごとの getPage の待ち（Promise を返すとその間止まる）。既定 = 待たない */
let pageGate = () => null;
const never = () => new Promise(() => {});
let outline = [];
let outlineCalls = 0;
const pdfOpts = []; // getDocument に渡った引数（viewer/pdfdoc.ts を通る）
globalThis.__pdf = (o) => (pdfOpts.push(o), {
  promise: Promise.resolve({
    numPages: bookPages,
    getOutline: async () => (outlineCalls++, outline),
    getPage: async (n) => {
      await gate;
      await pageGate(n);
      return page(n);
    },
  }),
  destroy: async () => {
    destroyed++;
  },
});

const { mount, unmount, flushSync } = await import("svelte");
const { app } = await import("../state.svelte.ts");
const { default: ShelfViewer } = await import("./ShelfViewer.svelte");
app.detailOpen = false;

const el = (n) => document.querySelector(`.sh-v-page[data-page="${n}"]`);
const band = (n, on) => globalThis.__io([{ target: el(n), isIntersecting: on }]);
/** 片方の帯だけの知らせ（同じ callback に複数のページ = [n, on] の列） */
const say = (prefix, list) => {
  const o = ioOf(prefix);
  assert.ok(o, `${prefix} の IntersectionObserver が無い`);
  o.f(list.map(([n, on]) => ({ target: el(n), isIntersecting: on })));
};
const drawBand = (n, on) => say("120%", [[n, on]]);
const keepBand = (n, on) => say("220%", [[n, on]]);
/** 描いている途中の render（終わっていない・打ち切られていない） */
const inflight = () => renders.filter((t) => !t.done && !t.cancelled);
const tickle = () => sleep(1);
const zoomIn = () => window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "=", bubbles: true, cancelable: true }));
const book = { root: "/r", id: "b1", path: "/r/本.pdf", title: "本", size: 1000, mtime: 1 };

async function open(props = { front: true }) {
  renders = [];
  textReads = [];
  gate = null;
  pages.clear();
  ios = [];
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: Object.defineProperties({ book, onClose() {} }, Object.getOwnPropertyDescriptors(props)) });
  await waitFor(() => el(bookPages));
  assert.ok(el(bookPages), "枠が出ない");
  return v;
}
/** この間に作られた canvas を集める */
function trackCanvas() {
  const made = [];
  const real = document.createElement.bind(document);
  document.createElement = (t, o) => {
    const e = real(t, o);
    if (t === "canvas") made.push(e);
    return e;
  };
  return { made, stop: () => (document.createElement = real) };
}
let tests = 0;

// 右ペインの開閉（▣）= 読み手の段（最初の段）の右端・一覧 / Note / 本棚と同じ部品（PaneToggle）
{
  const v = await open();
  const bar = document.querySelector(".sh-v-bar");
  assert.ok(bar?.lastElementChild?.classList.contains("pn-toggle"), "読み手の段の右端に ▣ が無い");
  const pressed = bar.lastElementChild.getAttribute("aria-pressed");
  assert.equal(bar.lastElementChild.title, pressed === "true" ? "右のペインを隠す（⌘⌥I）" : "右のペインを表示（⌘⌥I）", "▣ の title と aria-pressed が合わない");
  // 押された側 = app.detailOpen（open を反転させない）・切り替えると追う
  const ST = await import("../state.svelte.ts");
  assert.equal(pressed, String(ST.app.detailOpen), "読み手の ▣ の押された側が右ペインの開閉と合わない");
  ST.app.detailOpen = !ST.app.detailOpen;
  flushSync();
  assert.equal(bar.lastElementChild.getAttribute("aria-pressed"), String(ST.app.detailOpen), "右ペインの開閉を変えても読み手の ▣ が追わない");
  ST.app.detailOpen = !ST.app.detailOpen;
  flushSync();
  assert.equal(document.querySelectorAll(".lb-pane").length, 0, "前の ▣（.lb-pane）が残った");
  unmount(v);
  tests++;
}

// 描いて枠に入る → 帯を出ると bitmap を返して page.cleanup
{
  const v = await open();
  band(1, true);
  await waitFor(() => renders.length);
  renders[0].finish();
  await waitFor(() => el(1).querySelector("canvas"));
  const canvas = el(1).querySelector("canvas");
  assert.ok(canvas.width > 0, "canvas に幅が無い");
  band(1, false);
  await tickle();
  assert.deepEqual([el(1).children.length, canvas.width, page(1).cleaned], [0, 0, 1], "帯を出たページを片付けない");
  assert.equal(renders[0].cancelled, 0, "描き終わった描画を打ち切った");
  unmount(v);
  tests++;
}

// 描いている途中で帯を出る = 打ち切る・canvas の bitmap を返す・入り直せば描き直す（印が残らない）
{
  const v = await open();
  const { made, stop } = trackCanvas();
  band(5, true);
  await waitFor(() => renders.length);
  band(5, false);
  await tickle();
  stop();
  assert.equal(renders[0].cancelled, 1, "帯を出たページの描画を打ち切らない");
  assert.equal(el(5).children.length, 0, "打ち切ったページに canvas が入った");
  assert.deepEqual(made.map((c) => c.width), [0], "打ち切った canvas の bitmap を返さない");
  await waitFor(() => page(5).cleaned);
  assert.equal(page(5).cleaned, 1, "打ち切ったページの cleanup が無い");
  band(5, true);
  await waitFor(() => renders.length === 2);
  assert.equal(renders.length, 2, "入り直したページを描かない");
  renders[1].finish();
  await waitFor(() => el(5).querySelector("canvas"));
  assert.ok(el(5).querySelector("canvas"), "入り直したページが枠に入らない");
  unmount(v);
  tests++;
}

// 飛ぶ: 通り過ぎたページは全部打ち切られ（待ちのページは描かない）、止まったページだけが生きている（同時に描くのは 2 枚まで）
{
  const v = await open();
  for (const n of [2, 3, 4]) band(n, true);
  await waitFor(() => renders.length === 2);
  await sleep(5);
  assert.equal(renders.length, 2, "同時に 3 枚以上描いた");
  for (const n of [2, 3, 4]) band(n, false);
  band(9, true);
  await waitFor(() => renders.length === 3);
  await sleep(5);
  assert.deepEqual(renders.map((t) => [t.n, t.cancelled]), [[2, 1], [3, 1], [9, 0]]);
  unmount(v);
  tests++;
}

// getPage を待つ間に帯を出た = render を頼まない
{
  const v = await open();
  let go;
  gate = new Promise((r) => (go = r));
  band(7, true);
  await tickle();
  band(7, false);
  go();
  gate = null;
  await sleep(5);
  assert.equal(renders.length, 0, "帯を出たページの render を頼んだ");
  unmount(v);
  tests++;
}

// 倍率を変える = 途中の描画を打ち切って新しい倍率で頼む・古い描画の終わりが新しい印を消さない（同じページを 2 度頼まない）
{
  const v = await open();
  band(3, true);
  await waitFor(() => renders.length);
  const w0 = renders[0].viewport.width;
  zoomIn();
  await waitFor(() => renders.length === 2);
  assert.equal(renders[0].cancelled, 1, "倍率の変更で途中の描画を打ち切らない");
  assert.ok(w0 > 0, "幅合わせの倍率が負");
  assert.ok(Math.abs(renders[1]?.viewport.width / w0 - 1.15) < 1e-9, "新しい倍率で頼んでいない");
  await sleep(5);
  band(3, true);
  await sleep(5);
  assert.equal(renders.length, 2, "描いている途中のページをもう 1 度頼んだ");
  unmount(v);
  tests++;
}

// getPage を待つ間に倍率が変わる = 古い方の終わりが新しい印を消さない
{
  const v = await open();
  let go;
  gate = new Promise((r) => (go = r));
  band(3, true);
  await tickle();
  zoomIn();
  await sleep(5);
  go();
  gate = null;
  await waitFor(() => renders.length);
  band(3, true);
  await sleep(5);
  assert.equal(renders.length, 1, "古い方の終わりが新しい印を消した");
  assert.ok(Math.abs(renders[0].viewport.width / 904 - 1.15) < 1e-9, "待っていた描画が古い倍率のまま");
  unmount(v);
  tests++;
}

// 同じ callback に [出た, 入った]（主 thread が重いと IntersectionObserver は積んで届ける）= 描き直す・白いまま残らない
{
  const v = await open();
  band(5, true);
  await waitFor(() => renders.length);
  globalThis.__io([{ target: el(5), isIntersecting: false }, { target: el(5), isIntersecting: true }]);
  await waitFor(() => renders.length === 2);
  assert.deepEqual(renders.map((t) => [t.n, t.cancelled]), [[5, 1], [5, 0]], "同じ callback の往復で描き直さない");
  renders[1].finish();
  await waitFor(() => el(5).querySelector("canvas"));
  assert.ok(el(5).querySelector("canvas"), "往復したページが枠に入らない");
  unmount(v);
  tests++;
}

// getPage を待つ間の往復 = 1 回だけ描く
{
  const v = await open();
  let go;
  gate = new Promise((r) => (go = r));
  band(5, true);
  await tickle();
  globalThis.__io([{ target: el(5), isIntersecting: false }, { target: el(5), isIntersecting: true }]);
  await tickle();
  go();
  gate = null;
  await waitFor(() => renders.length);
  await sleep(5);
  assert.equal(renders.length, 1, "getPage を待つ間の往復で 2 度頼んだ");
  unmount(v);
  tests++;
}

// task.cancel() が throw する = 例外を外へ出さない・描き終えた canvas を帯の外に残さない・印が残らない
{
  const v = await open();
  const warn = console.warn;
  console.warn = () => {};
  const { made, stop } = trackCanvas();
  band(5, true);
  await waitFor(() => renders.length);
  renders[0].cancel = () => {
    throw new Error("cancel failed");
  };
  band(5, false);
  renders[0].finish();
  await sleep(5);
  stop();
  console.warn = warn;
  assert.equal(el(5).children.length, 0, "帯の外のページに canvas が残った");
  assert.deepEqual(made.map((c) => c.width), [0], "cancel が throw した canvas の bitmap を返さない");
  band(5, true);
  await waitFor(() => renders.length === 2);
  assert.equal(renders.length, 2, "cancel が throw した後に入り直しても描かない");
  unmount(v);
  tests++;
}

// cancel が throw した古い描画の終わりが、入り直したページの描画の記録を消さない（次に帯を出たら打ち切れる）
{
  const v = await open();
  const warn = console.warn;
  console.warn = () => {};
  band(5, true);
  await waitFor(() => renders.length);
  renders[0].cancel = () => {
    throw new Error("cancel failed");
  };
  band(5, false);
  band(5, true);
  await waitFor(() => renders.length === 2);
  renders[0].finish();
  await sleep(5);
  console.warn = warn;
  assert.equal(el(5).children.length, 0, "古い描画の canvas が枠に入った");
  band(5, false);
  assert.equal(renders[1].cancelled, 1, "入り直したページの描画を打ち切れない");
  unmount(v);
  tests++;
}

// cancel が throw しても倍率が変わった後の古い描画は枠に入らない
{
  const v = await open();
  const warn = console.warn;
  console.warn = () => {};
  band(3, true);
  await waitFor(() => renders.length);
  renders[0].cancel = () => {
    throw new Error("cancel failed");
  };
  zoomIn();
  await waitFor(() => renders.length === 2);
  renders[0].finish();
  await sleep(5);
  console.warn = warn;
  assert.equal(el(3).children.length, 0, "古い倍率の canvas が枠に入った");
  unmount(v);
  tests++;
}

// 帯を出たページは倍率を変えても描かない
{
  const v = await open();
  band(3, true);
  await waitFor(() => renders.length);
  renders[0].finish();
  await waitFor(() => el(3).querySelector("canvas"));
  band(3, false);
  zoomIn();
  await sleep(5);
  assert.equal(renders.length, 1, "帯の外のページを描いた");
  unmount(v);
  tests++;
}

// 隠れている間は描かない・前面に戻ると帯を描く・失敗したページも頼み直す（front は app の値を読む getter = 親の state と同じ）
{
  app.dropActive = true;
  const v = await open({
    get front() {
      return !app.dropActive;
    },
  });
  band(5, true);
  await sleep(5);
  assert.equal(renders.length, 0, "隠れている間に描いた");
  app.dropActive = false;
  await waitFor(() => renders.length);
  assert.equal(renders.length, 1, "前面に戻っても描かない");
  renders[0].fail(new Error("broken page"));
  await waitFor(() => el(5).classList.contains("sh-v-failed"));
  app.dropActive = true;
  await sleep(5);
  app.dropActive = false;
  await waitFor(() => renders.length === 2);
  assert.equal(renders.length, 2, "失敗したページの印が残って頼み直せない");
  unmount(v);
  tests++;
}

// 幅の変化（窓・右ペイン・チャットの柱の開閉）: 隠れている（前面でない）間は描き直さない = 描いた絵も捨てない（柱の開閉 1 回で開いている本が
// 全部描き直さない）・前面に戻ると 1 回だけ合わせ直す・前面なら今までどおり 150 ms 後に 1 回・待つ間に隠れたら合わせ直さずに印だけ
{
  app.dropActive = false;
  const v = await open({
    get front() {
      return !app.dropActive;
    },
  });
  band(3, true);
  await waitFor(() => renders.length);
  renders[0].finish();
  await waitFor(() => el(3).querySelector("canvas"));
  const w0 = renders[0].viewport.width;
  app.dropActive = true; // 隠れる
  await sleep(5);
  resize(800);
  await sleep(200); // 150 ms の待ちを越える
  resize(700); // 2 度目の変化も印だけ
  await sleep(200);
  assert.equal(renders.length, 1, "隠れている間に幅が変わって描き直した");
  assert.ok(el(3).querySelector("canvas"), "隠れている間に幅が変わって描いた絵を捨てた");
  app.dropActive = false; // 前面に戻る = 1 回だけ合わせ直す
  await waitFor(() => renders.length === 2);
  await sleep(200);
  assert.equal(renders.length, 2, "前面に戻っても合わせ直さない / 2 度以上合わせ直した");
  assert.ok(renders[1].viewport.width < w0, "前面に戻っても新しい幅で合わせ直さない");
  renders[1].finish();
  await waitFor(() => el(3).querySelector("canvas"));
  // 前面なら今までどおり（150 ms 後に 1 回）
  resize(900);
  await sleep(200);
  assert.equal(renders.length, 3, "前面で幅が変わっても合わせ直さない");
  renders[2].finish();
  await waitFor(() => el(3).querySelector("canvas"));
  // 待つ間（150 ms）に隠れた = 合わせ直さずに印だけ・戻ると 1 回
  resize(600);
  await sleep(20);
  app.dropActive = true;
  await sleep(200);
  assert.equal(renders.length, 3, "待つ間に隠れたのに合わせ直した");
  assert.ok(el(3).querySelector("canvas"), "待つ間に隠れたのに描いた絵を捨てた（隠れたまま合わせ直した）");
  app.dropActive = false;
  await waitFor(() => renders.length === 4);
  await sleep(200);
  assert.equal(renders.length, 4, "待つ間に隠れて戻っても 1 回だけ合わせ直さない");
  // 前面に戻っても幅が変わっていなければ合わせ直さない（隠れて戻るだけ）
  renders[3].finish();
  await waitFor(() => el(3).querySelector("canvas"));
  app.dropActive = true;
  await sleep(5);
  app.dropActive = false;
  await sleep(200);
  assert.equal(renders.length, 4, "幅が変わっていないのに前面に戻って合わせ直した");
  clientW = 1000;
  unmount(v);
  tests++;
}

// 打ち切りでない失敗 = 印を付けて頼み直さない（無限に頼まない）・帯を出て入り直せば頼む
{
  const v = await open();
  band(5, true);
  await waitFor(() => renders.length);
  renders[0].fail(new Error("broken page"));
  await waitFor(() => el(5).classList.contains("sh-v-failed"));
  await sleep(5);
  assert.ok(el(5).classList.contains("sh-v-failed"), "失敗の印が無い");
  assert.equal(renders.length, 1, "失敗したページを頼み直した");
  band(5, false);
  band(5, true);
  await waitFor(() => renders.length === 2);
  assert.equal(renders.length, 2, "失敗したページに入り直しても頼まない");
  unmount(v);
  tests++;
}

// getPage を待つ間に閉じる = render を頼まない
{
  const v = await open();
  let go;
  gate = new Promise((r) => (go = r));
  band(5, true);
  await tickle();
  unmount(v);
  go();
  gate = null;
  await sleep(5);
  assert.equal(renders.length, 0, "閉じた後に render を頼んだ（getPage の待ち）");
  tests++;
}

// 閉じた後に IntersectionObserver の通知が来る = 頼まない・例外を出さない
{
  const v = await open();
  const e = el(2);
  unmount(v);
  globalThis.__io([{ target: e, isIntersecting: true }]);
  await sleep(5);
  assert.equal(renders.length, 0, "閉じた後に render を頼んだ");
  tests++;
}

// 閉じる = 途中の描画を打ち切る・文書を閉じる・例外を出さない（落とし穴 = onDestroy の例外で次が開けない）
{
  const v = await open();
  band(1, true);
  await waitFor(() => renders.length);
  const d0 = destroyed;
  unmount(v);
  assert.equal(renders[0].cancelled, 1, "閉じても描画を打ち切らない");
  assert.equal(destroyed, d0 + 1, "文書を閉じない");
  await tickle();
  const v2 = await open();
  band(1, true);
  await waitFor(() => renders.length);
  assert.equal(renders.length, 1, "次の本が描けない");
  unmount(v2);
  tests++;
}

// Esc: 上のモーダルが同じ Esc で閉じても本のタブは閉じない（Settings の移行の窓はどのタブの上にも開く）。
// モーダルの window keydown は App と一緒に先に登録される = ShelfViewer の onKey より先に走って app.modal を null にする
{
  let closed = 0;
  const esc = () => window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  const modalEsc = (e) => {
    if (app.modal && e.key === "Escape") app.modal = null; // MigrationModal の <svelte:window onkeydown> と同じ = 閉じるだけ
  };
  window.addEventListener("keydown", modalEsc);
  const v = await open({ front: true, onClose: () => closed++ });
  app.modal = "migration";
  esc();
  assert.equal(app.modal, null, "前提: モーダルの Esc が先に閉じる");
  assert.equal(closed, 0, "モーダルを閉じた Esc で本のタブまで閉じた");
  esc(); // モーダルの無い Esc = 今どおり閉じる（対照）
  assert.equal(closed, 1, "モーダルの無い Esc で閉じない");
  window.removeEventListener("keydown", modalEsc);
  unmount(v);
  tests++;
}

// pdf.js の開き方 = viewer/pdfdoc.ts の openPdf を通る: この読み手の読み方（range・分割の大きさ・自動取得なし・stream なし）と、
// PdfViewer と共通の補助データ 4 つの URL（cmaps / standard_fonts / wasm / iccs）・useWorkerFetch: false・enableXfa: false・worker。
// 補助データが無いと、埋め込みなしの CID フォントの字や JBIG2 等の画像が例外なしで黙って消える
{
  pdfOpts.length = 0;
  const v = await open();
  const PJ = await import("pdfjs-dist");
  const { CHUNK } = await import("./rangeTransport.ts");
  assert.equal(pdfOpts.length, 1, "getDocument を 1 回だけ呼ばない");
  const { range, ...rest } = pdfOpts[0];
  assert.ok(range instanceof PJ.PDFDataRangeTransport, "range が PDFDataRangeTransport でない");
  assert.deepEqual(rest, { rangeChunkSize: CHUNK, disableAutoFetch: true, disableStream: true, ...{
    enableXfa: false,
    cMapUrl: "http://localhost/pdfjs/cmaps/",
    standardFontDataUrl: "http://localhost/pdfjs/standard_fonts/",
    wasmUrl: "http://localhost/pdfjs/wasm/",
    iccUrl: "http://localhost/pdfjs/iccs/",
    useWorkerFetch: false,
  } }, "本棚の読み手の getDocument の引数が違う");
  assert.equal(PJ.GlobalWorkerOptions.workerSrc, "worker.js", "worker を設定しない");
  unmount(v);
  tests++;
}


// ---- 2 つの帯・待ち・隠れて 30 秒・canvas の上限 ----
/** 描いている途中の render を 1 つ（来た順の最初）描き終える。返り値 = ページ */
async function finishOne() {
  assert.ok(await waitFor(() => inflight().length), "描いている途中の render が無い");
  const t = inflight()[0];
  t.finish();
  await tickle();
  return t.n;
}

// 描画帯を出ても保持帯の中なら捨てない・保持帯を出ると捨てて page.cleanup 1 回（2 つの IO のどちらが先に知らせても同じ）・
// 保持帯の IO が知らせる前のページは外と見なさない・描いている途中で描画帯だけを出たら打ち切らない / 保持帯を出たら打ち切る
{
  const v = await open();
  assert.ok(ioOf("120%") && ioOf("220%"), "描画帯（120%）と保持帯（220%）の IntersectionObserver が無い");
  for (const [n, order] of [[1, ["120%", "220%"]], [2, ["220%", "120%"]]]) {
    for (const p of order) say(p, [[n, true]]);
    assert.ok(await waitFor(() => inflight().some((t) => t.n === n)), `ページ ${n} を描かない（${order}）`);
    inflight().find((t) => t.n === n).finish();
    assert.ok(await waitFor(() => el(n).querySelector("canvas")), `ページ ${n} が枠に入らない（${order}）`);
    const c = el(n).querySelector("canvas");
    drawBand(n, false);
    await tickle();
    assert.deepEqual([el(n).querySelector("canvas") === c, c.width > 0, page(n).cleaned], [true, true, 0], `描画帯を出ただけ（保持帯の中）で捨てた（${order}）`);
    drawBand(n, true);
    await tickle();
    assert.equal(renders.filter((t) => t.n === n).length, 1, `保持帯の中で描画帯に戻ったページを描き直した（${order}）`);
    for (const p of order) say(p, [[n, false]]);
    await waitFor(() => page(n).cleaned);
    assert.deepEqual([el(n).children.length, c.width, page(n).cleaned], [0, 0, 1], `保持帯を出たページを捨てない / cleanup が 1 回でない（${order}）`);
  }
  // 保持帯の IO がまだ知らせていない = 描画帯を出ても外と見なさない（描き終えたら置く）
  drawBand(3, true);
  assert.ok(await waitFor(() => inflight().some((t) => t.n === 3)));
  drawBand(3, false);
  inflight().find((t) => t.n === 3).finish();
  assert.ok(await waitFor(() => el(3).querySelector("canvas")), "保持帯の IO が知らせる前に描き終えたページを置かない");
  assert.equal(renders.find((t) => t.n === 3).cancelled, 0, "保持帯の IO が知らせる前のページの描画を打ち切った");
  // 描いている途中で描画帯だけを出た = 打ち切らない・描き終えたら置く
  keepBand(4, true);
  drawBand(4, true);
  assert.ok(await waitFor(() => inflight().some((t) => t.n === 4)));
  drawBand(4, false);
  await tickle();
  assert.equal(renders.find((t) => t.n === 4).cancelled, 0, "描画帯だけを出た描きかけを打ち切った");
  inflight().find((t) => t.n === 4).finish();
  assert.ok(await waitFor(() => el(4).querySelector("canvas")), "描画帯だけを出た描きかけのページを置かない");
  // 描いている途中で保持帯を出た = 打ち切る
  keepBand(5, true);
  drawBand(5, true);
  assert.ok(await waitFor(() => inflight().some((t) => t.n === 5)));
  drawBand(5, false);
  keepBand(5, false);
  await tickle();
  assert.equal(renders.find((t) => t.n === 5).cancelled, 1, "保持帯を出た描きかけを打ち切らない");
  unmount(v);
  tests++;
}

// 見えている所に近い順に同時 2 枚まで（同じ距離は先に入った方）・ズームの描き直しも同時 2 枚まで
{
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  const descH = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetHeight");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * 812 : 0; } });
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetHeight", { configurable: true, get() { return this.dataset?.page ? 800 : 0; } });
  try {
    const v = await open();
    const sc = document.querySelector(".sh-v-body");
    Object.defineProperty(sc, "clientHeight", { value: 800, configurable: true });
    sc.scrollTop = 4 * 812; // 見えている所の真ん中 = 5 ページ目の真ん中
    // 開いた直後と同じ = 1 つの callback に何枚も。真ん中からの距離 = 9: 3248・7: 1624・3: 1624・6: 812・5: 0・4: 812
    const list = [9, 7, 3, 6, 5, 4];
    say("220%", list.map((n) => [n, true]));
    say("120%", list.map((n) => [n, true]));
    let maxIn = 0;
    const order = [];
    for (let i = 0; i < list.length; i++) {
      assert.ok(await waitFor(() => inflight().length), "描いている途中の render が無い");
      await tickle();
      maxIn = Math.max(maxIn, inflight().length);
      order.push(await finishOne());
    }
    assert.ok(maxIn <= 2, `同時に 3 枚以上描いた: ${maxIn}`);
    assert.deepEqual(renders.map((t) => t.n), [5, 6, 4, 7, 3, 9], "見えている所に近い順に描かない（同じ距離は先に入った方）");
    // ズーム = 帯の 6 枚を描き直す: 同時 2 枚まで・近い順
    const before = renders.length;
    zoomIn();
    maxIn = 0;
    for (let i = 0; i < list.length; i++) {
      assert.ok(await waitFor(() => inflight().length), "ズームの後に描き直さない");
      await tickle();
      maxIn = Math.max(maxIn, inflight().length);
      await finishOne();
    }
    assert.ok(maxIn <= 2, `ズームの描き直しで同時に 3 枚以上描いた: ${maxIn}`);
    assert.deepEqual(renders.slice(before).map((t) => t.n), [5, 6, 4, 7, 3, 9], "ズームの描き直しが近い順でない");
    unmount(v);
  } finally {
    Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
    Object.defineProperty(dom.window.HTMLElement.prototype, "offsetHeight", descH);
  }
  tests++;
}

// 待ちのまま描画帯を出たページは描かない（保持帯の中でも）
{
  const v = await open();
  say("220%", [1, 2, 3, 4].map((n) => [n, true]));
  say("120%", [1, 2, 3, 4].map((n) => [n, true]));
  assert.ok(await waitFor(() => renders.length === 2));
  say("120%", [[3, false], [4, false]]);
  await finishOne();
  await finishOne();
  await sleep(10);
  assert.deepEqual(renders.map((t) => t.n), [1, 2], "待ちのまま描画帯を出たページを描いた");
  unmount(v);
  tests++;
}

// 隠れて 30 秒 = 描いたページを全部捨てる・描きかけを止める・待ちを空に（その前に戻れば捨てない）・戻ると帯を描き直す（同時 2 枚まで）・
// 枠の寸法とスクロール位置は同じ・閉じたらタイマーと 2 つの IO を外す
{
  const realSet = globalThis.setTimeout;
  const realClear = globalThis.clearTimeout;
  const hidden = [];
  globalThis.setTimeout = (f, ms, ...a) => {
    if (ms !== 30000) return realSet(f, ms, ...a);
    const h = { f, cleared: false };
    hidden.push(h);
    return h;
  };
  globalThis.clearTimeout = (id) => {
    if (hidden.includes(id)) id.cleared = true;
    else realClear(id);
  };
  try {
    app.dropActive = false;
    const v = await open({
      get front() {
        return !app.dropActive;
      },
    });
    const sc = document.querySelector(".sh-v-body");
    sc.scrollTop = 1234;
    const five = [1, 2, 3, 4, 5];
    say("220%", five.map((n) => [n, true]));
    say("120%", five.map((n) => [n, true]));
    await finishOne();
    await finishOne();
    assert.ok(await waitFor(() => el(1).querySelector("canvas") && el(2).querySelector("canvas") && inflight().length === 2), "前提: 1・2 を描いて 3・4 を描いている途中にならない");
    const [c1, c2] = [el(1).querySelector("canvas"), el(2).querySelector("canvas")];
    const size = [el(1).style.width, el(1).style.height];
    // 30 秒より前に戻る = 捨てない
    app.dropActive = true;
    await sleep(5);
    assert.equal(hidden.length, 1, "隠れても 30 秒のタイマーを掛けない");
    app.dropActive = false;
    await sleep(5);
    assert.ok(hidden[0].cleared, "前面に戻っても 30 秒のタイマーを外さない");
    assert.ok(el(1).querySelector("canvas") === c1 && c1.width > 0, "30 秒より前に戻ったのに捨てた");
    // 隠れて 30 秒
    app.dropActive = true;
    await sleep(5);
    const busy = inflight();
    assert.deepEqual(busy.map((t) => t.n), [3, 4], "前提: 3・4 を描いている途中でない");
    hidden.at(-1).f();
    await tickle();
    assert.deepEqual([c1.width, c2.width, el(1).children.length, el(2).children.length], [0, 0, 0, 0], "隠れて 30 秒で描いたページを捨てない");
    assert.deepEqual(busy.map((t) => t.cancelled), [1, 1], "隠れて 30 秒で描きかけを止めない");
    await waitFor(() => page(1).cleaned && page(2).cleaned);
    assert.deepEqual([page(1).cleaned, page(2).cleaned], [1, 1], "隠れて 30 秒で捨てたページの cleanup が 1 回でない");
    assert.deepEqual([el(1).style.width, el(1).style.height, sc.scrollTop], [...size, 1234], "隠れて 30 秒で枠の寸法かスクロール位置が変わった");
    const n0 = renders.length;
    await sleep(10);
    assert.equal(renders.length, n0, "隠れている間に描いた");
    // 戻る = 帯を近い順（jsdom = 同じ距離 = 入った順）に描き直す。待ちが空でないと、待っていた 5 が先に出る
    app.dropActive = false;
    assert.ok(await waitFor(() => renders.length === n0 + 2), "前面に戻っても帯を描き直さない");
    await sleep(5);
    assert.deepEqual(renders.slice(n0).map((t) => t.n), [1, 2], "隠れて 30 秒の後に待ちが残った（戻ったら前の待ちから描いた）/ 同時に 3 枚以上");
    for (let i = 0; i < 5; i++) await finishOne();
    assert.ok(await waitFor(() => five.every((n) => el(n).querySelector("canvas"))), "戻った後に帯の全部を描き直さない");
    assert.equal(sc.scrollTop, 1234, "戻った後にスクロール位置が変わった");
    // 閉じたらタイマーを外す
    app.dropActive = true;
    await sleep(5);
    const h = hidden.at(-1);
    unmount(v);
    assert.ok(h.cleared, "閉じても 30 秒のタイマーが残った");
    assert.ok(ios.length >= 2 && ios.every((o) => o.off), "閉じても IntersectionObserver を 2 つとも外さない");
  } finally {
    globalThis.setTimeout = realSet;
    globalThis.clearTimeout = realClear;
    app.dropActive = false;
  }
  tests++;
}

// 400% の大判 = canvas の総ピクセルが 2^25 以下・CSS の寸法（canvas と枠）は今と同じ式の値・A4 は 400%・dpr 2 で今と同じ実寸・
// ctx に変換を掛けない（pdf.js の白い下塗りは ctx の変換のまま canvas の全面を塗る = 恒等なら全面）
{
  const realDpr = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
  Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true, writable: true });
  // A4 / A3 / A0 / 縦長の大判（4 = 「描く viewport ÷ 下げた倍率」で CSS を出すと浮動小数で 1 px ずれる寸法 = 今の式のままか見る）
  const sizes = { 1: [595.276, 841.89], 2: [841.89, 1190.551], 3: [2383.937, 3370.394], 4: [913.5, 3401.326] };
  pageSize = (n) => sizes[n] ?? [600, 800];
  try {
    const v = await open();
    for (let i = 0; i < 12; i++) {
      zoomIn(); // 1.15 倍ずつ・上限 400%
      await tickle();
    }
    await sleep(5);
    for (const n of [1, 2, 3, 4]) {
      band(n, true);
      assert.ok(await waitFor(() => inflight().some((t) => t.n === n)), `ページ ${n} を描かない`);
      const t = inflight().find((t) => t.n === n);
      t.finish();
      assert.ok(await waitFor(() => el(n).querySelector("canvas")), `ページ ${n} が枠に入らない`);
      assert.equal(el(n).classList.contains("sh-v-failed"), false, `ページ ${n} の描画が失敗した`);
      const c = el(n).querySelector("canvas");
      const [w, h] = sizes[n];
      const css = [`${Math.floor((w * 8) / 2)}px`, `${Math.floor((h * 8) / 2)}px`]; // 今の式 = floor(寸法 × 400% × dpr 2 ÷ dpr 2)
      assert.deepEqual([c.style.width, c.style.height], css, `ページ ${n} の canvas の CSS の寸法が変わった`);
      assert.deepEqual([el(n).style.width, el(n).style.height], css, `ページ ${n} の枠の CSS の寸法が変わった`);
      assert.ok(c.width * c.height <= 2 ** 25, `ページ ${n} の canvas が 2^25 を超えた: ${c.width}×${c.height}`);
      assert.deepEqual([c.width, c.height], [Math.floor(t.viewport.width), Math.floor(t.viewport.height)], `ページ ${n} の canvas の実寸と描く viewport が合わない`);
      if (n === 1) assert.deepEqual([c.width, c.height, t.viewport.scale], [Math.floor(w * 8), Math.floor(h * 8), 8], "A4 の 400%・dpr 2 の canvas が今と同じ実寸でない");
      else assert.ok(t.viewport.scale < 8, `大判のページ ${n} の倍率が下がらない`);
      band(n, false);
    }
    unmount(v);
  } finally {
    if (realDpr) Object.defineProperty(window, "devicePixelRatio", realDpr);
    else delete window.devicePixelRatio;
    pageSize = () => [600, 800];
  }
  tests++;
}

// 300 ページの本を端まで速く送る（1 段ごとに描画帯 4 枚・保持帯 8 枚が 3 ページずつ下へ・描きかけは 1 段に 1 枚だけ描き終わる）:
// 同時の描画は 2 枚まで・生きている canvas は保持帯の枚数 + 2 まで
{
  bookPages = 300;
  try {
    const v = await open();
    const { made, stop } = trackCanvas();
    const N = bookPages;
    const win = (a, len) => new Set(Array.from({ length: len }, (_, i) => a + i).filter((n) => n >= 1 && n <= N));
    let d0 = new Set();
    let k0 = new Set();
    const stats = { started: 0, cancelled: 0, maxInflight: 0, maxLive: 0, outsideSlotTicks: 0 };
    const live = () => made.filter((c) => c.width > 0 && c.style.width).length;
    const sample = (d) => {
      const f = inflight();
      stats.maxInflight = Math.max(stats.maxInflight, f.length);
      stats.maxLive = Math.max(stats.maxLive, live());
      stats.outsideSlotTicks += f.filter((t) => !d.has(t.n)).length; // 描画帯の外のページで埋まっている描画の枠
    };
    for (let k = 1; k <= N - 3; k += 3) {
      const d1 = win(k, 4);
      const k1 = win(k - 2, 8);
      const kin = [...k1].filter((n) => !k0.has(n)).map((n) => [n, true]);
      const kout = [...k0].filter((n) => !k1.has(n)).map((n) => [n, false]);
      const din = [...d1].filter((n) => !d0.has(n)).map((n) => [n, true]);
      const dout = [...d0].filter((n) => !d1.has(n)).map((n) => [n, false]);
      if (ioOf("220%") && kin.length) say("220%", kin);
      if (din.length || dout.length) say("120%", [...dout, ...din]);
      if (ioOf("220%") && kout.length) say("220%", kout);
      d0 = d1;
      k0 = k1;
      await sleep(0);
      sample(d1);
      const t = inflight()[0];
      if (t) t.finish();
      await sleep(0);
      sample(d1);
    }
    for (let i = 0; i < 20 && inflight().length; i++) {
      inflight()[0].finish();
      await sleep(1);
      sample(d0);
    }
    stats.started = renders.length;
    stats.cancelled = renders.filter((t) => t.cancelled).length;
    stop();
    globalThis.__shelfStats = stats;
    assert.ok(stats.maxInflight <= 2, `端まで速く送ったら同時に 3 枚以上描いた: ${stats.maxInflight}`);
    assert.ok(stats.maxLive <= 10, `端まで速く送ったら生きている canvas が保持帯の枚数 + 2 を超えた: ${stats.maxLive}`);
    unmount(v);
  } finally {
    bookPages = 20;
  }
  tests++;
}

// ---- 文字・目次・検索 ----
const btn = (label) => [...document.querySelectorAll(".sh-v-bar button")].find((b) => b.textContent.trim() === label);
/** ページ n を描き終える（帯に入れる → render を終える → canvas が枠に入る） */
async function draw(n) {
  band(n, true);
  await waitFor(() => renders.some((t) => t.n === n && !t.done));
  const task = renders.filter((t) => t.n === n).at(-1);
  task.done = true;
  task.finish();
  await waitFor(() => el(n).querySelector("canvas"));
}

// 文字の層: 開いた時点では読まない・描いたページだけ・スクロールが止まってから（150ms）・文字の無いページは作らない・ページを捨てると一緒に消える
{
  pageText = (n) => (n === 2 ? [] : [item(`ページ${n}の本文`), item("二行目", 680)]);
  const v = await open();
  await tickle();
  assert.deepEqual(textReads, [], "開いた時点でページの文字を読んだ");
  await draw(1);
  await draw(2);
  await waitFor(() => el(1).querySelector(".textLayer"), 1000);
  await sleep(250);
  assert.equal(el(1).querySelectorAll(".textLayer span").length, 2, "文字の層の span が item と合わない");
  assert.ok(el(1).querySelector(".textLayer .endOfContent"), "選択の守り（.endOfContent）が無い");
  assert.equal(el(1).firstElementChild.className, "textLayer", "文字の層が canvas の前に無い（ページの外へのドラッグが逆向きに伸びる）");
  assert.equal(el(2).querySelector(".textLayer"), null, "文字の無いページに層を作った");
  assert.deepEqual([...new Set(textReads)].sort(), [1, 2], "描いていないページの文字を読んだ");
  // スクロールが続く間は作らない
  const sc = document.querySelector(".sh-v-body");
  band(3, true);
  await waitFor(() => renders.some((t) => t.n === 3));
  sc.dispatchEvent(new Event("scroll")); // 描き終わる前からスクロールしている
  renders.filter((t) => t.n === 3).at(-1).finish();
  await waitFor(() => el(3).querySelector("canvas"));
  for (let i = 0; i < 4; i++) {
    sc.dispatchEvent(new Event("scroll"));
    await sleep(60);
  }
  assert.equal(el(3).querySelector(".textLayer"), null, "スクロールの途中で文字の層を作った");
  await waitFor(() => el(3).querySelector(".textLayer"), 1000);
  // 捨てる
  band(1, false);
  await tickle();
  assert.equal(el(1).querySelector(".textLayer"), null, "捨てたページに文字の層が残った");
  // 描いた直後に捨てた = 順番待ちから外す（後から層を付けない・文字を読まない）
  textReads = [];
  band(4, true);
  await waitFor(() => renders.some((t) => t.n === 4));
  sc.dispatchEvent(new Event("scroll")); // スクロールの途中で描けて、止まる前に帯を出た
  renders.filter((t) => t.n === 4).at(-1).finish();
  await waitFor(() => el(4).querySelector("canvas"));
  band(4, false);
  await sleep(300);
  assert.deepEqual([el(4).children.length, textReads.includes(4)], [0, false], "捨てたページの文字の層を後から作った / 文字を読んだ");
  unmount(v);
  pageText = () => [];
  tests++;
}

// 目次: 1 ページ目を描くまで getOutline を呼ばない・空の本は入口を出さない・ある本は出す → 押すと右ペインの目次へ
{
  outline = [];
  outlineCalls = 0;
  let v = await open();
  await tickle();
  assert.equal(outlineCalls, 0, "1 ページ目を描く前に目次を読んだ（開く速さに入る）");
  await draw(1);
  await waitFor(() => outlineCalls);
  await tickle();
  flushSync();
  assert.equal(btn("目次"), undefined, "目次の無い本に入口を出した");
  unmount(v);
  outline = [{ title: "第 1 章", dest: [{ num: 1, gen: 0 }], items: [] }];
  v = await open();
  await draw(1);
  await waitFor(() => btn("目次"));
  btn("目次").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-v-pane .ol-title"));
  assert.equal(document.querySelector(".sh-v-pane .ol-title").textContent.trim(), "第 1 章", "目次の欄に項目が出ない");
  assert.equal(btn("目次").getAttribute("aria-pressed"), "true");
  unmount(v);
  outline = [];
  tests++;
}

// ⌘F: 検索の欄を開いて入力欄に焦点（WKWebView はクリックで焦点が移らない = 明示）・欄の中の Esc はタブを閉じない
{
  let closed = 0;
  document.body.replaceChildren();
  renders = [];
  const v = mount(ShelfViewer, { target: document.body, props: { book, front: true, onClose: () => closed++ } });
  await waitFor(() => el(20));
  const base = pdfOpts.length;
  window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "f", bubbles: true, cancelable: true }));
  flushSync();
  await waitFor(() => document.activeElement?.classList.contains("sr-input"));
  assert.ok(document.activeElement?.classList.contains("sr-input"), "⌘F で検索欄に焦点が来ない");
  const input = document.activeElement;
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  assert.equal(closed, 0, "検索欄の Esc でタブを閉じた");
  // 打っただけでは読まない
  input.value = "肺";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  await sleep(50);
  assert.equal(pdfOpts.length, base, "打っただけで検索の文書を開いた（Enter で初めて読む）");
  // 語のある Esc = 語を消す・焦点は入力欄に残る（読み手の Esc まで届けない = 欄から追い出さない）
  input.focus();
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  flushSync();
  assert.deepEqual([closed, input.value, document.activeElement === input], [0, "", true], "語のある Esc で語を消さない / 焦点を外した / タブを閉じた");
  unmount(v);
  tests++;
}

// 検索: Enter で別の文書（searchdoc）を開いて全ページを読む・ヒットの一覧・閉じたら検索の文書を捨てる・2 回目は読み直さない
{
  pageText = (n) => (n === 3 || n === 7 ? [item(`肺 癌の所見 ${n}`)] : [item("なにもない")]);
  const v = await open();
  const before = pdfOpts.length;
  const d0 = destroyed;
  btn("検索").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s .sr-input"));
  const input = document.querySelector(".sh-s .sr-input");
  input.value = "肺癌";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  textReads = [];
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  await waitFor(() => document.querySelector(".sh-s .sr-count")?.textContent.includes("2 件"), 3000);
  assert.equal(pdfOpts.length, before + 1, "検索が別の文書を開かない");
  assert.ok(pdfOpts.at(-1).range, "検索の文書が range で開かない（全量を読む）");
  assert.deepEqual([...document.querySelectorAll(".sh-s .sr-page")].map((e) => e.textContent.trim()), ["ページ 3", "ページ 7"]);
  assert.equal(new Set(textReads).size, 20, "全ページを読まない");
  await waitFor(() => destroyed > d0);
  assert.ok(destroyed > d0, "読み終えた検索の文書を捨てない");
  // 2 回目（別の語）は持っている文字で = 文書を開かない・読まない
  textReads = [];
  input.value = "所見";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  await waitFor(() => document.querySelector(".sh-s .sr-count")?.textContent.includes("2 件"), 3000);
  assert.deepEqual([pdfOpts.length, textReads.length], [before + 1, 0], "2 回目の検索で読み直した");
  unmount(v);
  pageText = () => [];
  tests++;
}

// 文字の無い本: 読み終えたら「この本には文字情報がありません」（黙って 0 件にしない）
{
  pageText = () => [];
  const v = await open();
  btn("検索").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s .sr-input"));
  const input = document.querySelector(".sh-s .sr-input");
  input.value = "a";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  await waitFor(() => document.querySelector(".sh-s-none"), 3000);
  assert.equal(document.querySelector(".sh-s-none")?.textContent.trim(), "この本には文字情報がありません");
  unmount(v);
  tests++;
}

// 中断: 読んでいる途中で「中断」= 止まる・検索の文書を捨てる。右ペインを閉じる・切り替えるのでは止めない（LIBRARY と同じ）
{
  pageText = () => [item("x")];
  const v = await open();
  btn("検索").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s .sr-input"));
  const input = document.querySelector(".sh-s .sr-input");
  input.value = "x";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  gate = new Promise(() => {}); // getPage が返らない = Drive の本が止まった
  const d0 = destroyed;
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  await waitFor(() => document.querySelector(".sh-s-stop"));
  document.querySelector(".sh-s-stop").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s-prog")?.textContent.includes("中断しました"), 1000);
  assert.ok(document.querySelector(".sh-s-prog")?.textContent.includes("中断しました"), "中断が効かない（返らない読込を待った）");
  assert.ok(destroyed > d0, "中断した検索の文書を捨てない");
  // 続き（Enter）→ 右ペインを閉じる（▣ = app.detailOpen）/ 目次・情報へ切り替える = 止めない（LIBRARY の右バーと同じ）・開き直せば進みが見える
  const d1 = destroyed;
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  await waitFor(() => document.querySelector(".sh-s-stop"));
  document.querySelector(".sh-v-pane .side-tabs button").click(); // 情報へ
  flushSync();
  assert.ok(document.querySelector(".sh-v-pane .sh-info"), "情報の切替が出ない");
  document.querySelector(".sh-v-bar .pn-toggle").click(); // 右ペインを閉じる
  flushSync();
  await sleep(30);
  assert.deepEqual([document.querySelector(".sh-v-pane"), destroyed - d1, v.debugState().reader], [null, 0, true], "右ペインを閉じたら検索を止めた（LIBRARY は続ける）");
  btn("検索").click(); // 閉じていれば開いて検索へ
  flushSync();
  await waitFor(() => document.querySelector(".sh-s-prog"));
  assert.ok(document.querySelector(".sh-s-prog")?.textContent.includes("読んでいます"), "開き直した右ペインに読んでいる進みが出ない");
  document.querySelector(".sh-s-stop").click();
  flushSync();
  gate = null;
  unmount(v);
  pageText = () => [];
  tests++;
}

// 右ペイン 1 つの中で 情報 / 目次 / 検索 を切り替える（左に欄を出さない）。見た目は LIBRARY の右バーの .side-tabs・
// 既定は情報・目次は目次のある本だけ・段の「目次」「検索」と ⌘F は右ペインを開いてその切替へ（見せている間にもう一度 = 情報へ）・右ペインの開閉は ▣（app.detailOpen）のまま
{
  const ST = await import("../state.svelte.ts");
  const tabs = () => [...document.querySelectorAll(".sh-v-pane .side-tabs button")].map((b) => b.textContent.trim() + (b.classList.contains("active") ? "*" : ""));
  ST.app.detailOpen = true;
  outline = [];
  let v = await open();
  await draw(1);
  await tickle();
  flushSync();
  assert.deepEqual([document.querySelectorAll(".sh-v-main > *").length, !!document.querySelector(".sh-v-main.sh-v-noinfo")], [2, false], "右ペインの外に列がある（左の欄が残った）");
  assert.deepEqual(tabs(), ["情報*", "検索"], "目次の無い本の切替 / 既定が情報でない");
  assert.ok(document.querySelector(".sh-v-pane .sh-info-title"), "既定の情報に本の情報が出ない");
  unmount(v);
  outline = [{ title: "第 1 章", dest: [{ num: 1, gen: 0 }], items: [] }];
  v = await open();
  await draw(1);
  await waitFor(() => btn("目次"));
  flushSync();
  assert.deepEqual(tabs(), ["情報*", "目次", "検索"], "目次のある本の切替");
  btn("目次").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-v-pane .ol-title"));
  assert.deepEqual([tabs(), btn("目次").getAttribute("aria-pressed"), document.querySelectorAll(".sh-v-pane").length], [["情報", "目次*", "検索"], "true", 1], "段の目次で右ペインの目次へ切り替わらない / 2 つ並んだ");
  btn("目次").click(); // 見せている間にもう一度 = 情報へ（右ペインは開いたまま）
  flushSync();
  assert.deepEqual([tabs()[0], ST.app.detailOpen], ["情報*", true], "目次をもう一度押して情報へ戻らない / 右ペインを閉じた");
  // 検索の欄に焦点 → 情報へ切り替える = 焦点は本文へ（body へ落とさない）
  btn("検索").click();
  flushSync();
  await waitFor(() => document.activeElement?.classList.contains("sr-input"));
  document.querySelector(".sh-v-pane .side-tabs button").click();
  flushSync();
  assert.ok(document.activeElement?.classList.contains("sh-v-body"), `検索から情報へ移ったとき焦点が本文へ移らない: ${document.activeElement?.className}`);
  // 右ペインを閉じる（▣ = app.detailOpen）とき焦点が中なら本文へ
  btn("検索").click();
  flushSync();
  await waitFor(() => document.activeElement?.classList.contains("sr-input"));
  document.querySelector(".sh-v-bar .pn-toggle").click();
  flushSync();
  await sleep(5);
  assert.deepEqual([document.querySelector(".sh-v-pane"), !!document.activeElement?.classList.contains("sh-v-body")], [null, true], "右ペインを閉じたとき焦点が body へ落ちた");
  // 閉じた状態の ⌘F = 右ペインを開いて検索欄へ（ui_detail に書く = 右ペインの開閉は一覧・本棚と共通）
  window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "f", bubbles: true, cancelable: true }));
  flushSync();
  await waitFor(() => document.activeElement?.classList.contains("sr-input"));
  assert.deepEqual([ST.app.detailOpen, tabs().at(-1), !!document.activeElement?.classList.contains("sr-input")], [true, "検索*", true], "閉じた状態の ⌘F で右ペインの検索欄へ行かない");
  // 検索を見せたまま右ペインを閉じる → 段の「検索」= 開くだけ（情報へ戻さない = 閉じていたら「見せている」ではない）・段のボタンは押されていない絵
  document.querySelector(".sh-v-bar .pn-toggle").click();
  flushSync();
  assert.equal(btn("検索").getAttribute("aria-pressed"), "false", "右ペインを閉じても段の検索が押された絵のまま");
  btn("検索").click();
  flushSync();
  assert.deepEqual([ST.app.detailOpen, tabs().at(-1)], [true, "検索*"], "閉じた右ペインで検索を見せていた後の段の検索で検索へ開かない（情報へ戻った）");
  unmount(v);
  // 隠れている読み手は右ペインを作らない
  v = await open({ front: false });
  assert.equal(document.querySelector(".sh-v-pane"), null, "隠れている読み手が右ペインを作った");
  unmount(v);
  outline = [];
  ST.app.detailOpen = false;
  tests++;
}

// ---- 寿命・強調・コピー・欄の開閉 ----
async function openSearch(q) {
  btn("検索").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s .sr-input"));
  const input = document.querySelector(".sh-s .sr-input");
  input.focus();
  input.value = q;
  input.dispatchEvent(new Event("input", { bubbles: true }));
  return input;
}
const enter = (input) => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));

// 読んでいる途中に本を閉じる = 検索の文書も捨てる（読み手の文書と合わせて 2 つ）
{
  pageText = () => [item("x")];
  pageGate = (n) => (n === 5 ? never() : null);
  const v = await open();
  const input = await openSearch("x");
  enter(input);
  await waitFor(() => v.debugState().reader && v.debugState().texts >= 4);
  const d0 = destroyed;
  unmount(v);
  await sleep(20);
  assert.equal(destroyed - d0, 2, "読んでいる途中に閉じた検索の文書を捨てない（読み手の文書だけ）");
  pageGate = () => null;
  pageText = () => [];
  tests++;
}

// タブが隠れたら検索を止める（裏で全部を読み続けない）
{
  pageText = () => [item("x")];
  pageGate = (n) => (n === 5 ? never() : null);
  app.dropActive = false;
  const v = await open({
    get front() {
      return !app.dropActive;
    },
  });
  const input = await openSearch("x");
  enter(input);
  await waitFor(() => v.debugState().reader && v.debugState().texts >= 4);
  const d0 = destroyed;
  app.dropActive = true;
  flushSync();
  await sleep(20);
  assert.deepEqual([v.debugState().reader, v.debugState().phase, destroyed - d0], [false, "stopped", 1], "隠れたタブで検索を止めない");
  app.dropActive = false;
  unmount(v);
  pageGate = () => null;
  pageText = () => [];
  tests++;
}

// ページを捨てたら選択の守りからも外す（守る層の数 = 今ある層の数）
{
  pageText = () => [item("本文"), item("二行目", 680)];
  const v = await open();
  await draw(1);
  await draw(2);
  await waitFor(() => el(1).querySelector(".textLayer") && el(2).querySelector(".textLayer"), 1500);
  assert.equal(v.debugState().guardLayers, 2);
  band(1, false);
  await tickle();
  assert.equal(v.debugState().guardLayers, 1, "捨てたページの層を選択の守りが持ち続けた");
  resize(900); // 幅合わせ = 全部を描き直す（rerenderAll）
  await sleep(220);
  assert.equal(v.debugState().guardLayers, 0, "描き直しで捨てた層を選択の守りが持ち続けた");
  resize(1000);
  await sleep(220);
  unmount(v);
  pageText = () => [];
  tests++;
}

// ヒットの帯 = 描いたページの文字の層の上に .sh-v-hit・今のヒットは .sh-v-cur・見える所へ（revealHit）・次へで移る
{
  pageText = (n) => (n === 3 ? [item("肺癌の所見"), item("ここにも肺癌", 680)] : [item("なし")]);
  const v = await open();
  await draw(3);
  await waitFor(() => el(3).querySelector(".textLayer"), 1500);
  const input = await openSearch("肺癌");
  scrolls = [];
  enter(input);
  await waitFor(() => el(3).querySelector(".sh-v-hit"), 3000);
  assert.equal(el(3).querySelectorAll(".sh-v-hit").length, 2, "ヒットの帯の数が違う");
  const cur = () => [...el(3).querySelectorAll(".sh-v-hit")].findIndex((d) => d.classList.contains("sh-v-cur"));
  assert.equal(cur(), 0, "最初のヒットが今のヒットでない");
  assert.ok(scrolls.length >= 1, "今のヒットを見える所へ動かさない（revealHit を通らない）");
  await waitFor(() => document.querySelector(".sh-s .sr-count")?.textContent.includes("2 件"), 3000);
  enter(input); // 同じ語 = 次へ
  flushSync();
  assert.equal(cur(), 1, "次へで今のヒットが移らない");
  // 語を消すと帯も消える
  input.value = "";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  assert.equal(el(3).querySelectorAll(".sh-v-hit").length, 0, "語を消しても帯が残った");
  unmount(v);
  pageText = () => [];
  tests++;
}

// 層の中の選択のコピー = text/plain だけを置いて既定を止める（透明の文字色の HTML を貼らない）・層の外の選択は既定のまま
{
  pageText = () => [item("コピーする文"), item("二行目", 680)];
  const v = await open();
  await draw(1);
  await waitFor(() => el(1).querySelector(".textLayer"), 1500);
  const copy = () => {
    const data = {};
    const ev = new Event("copy", { bubbles: true, cancelable: true });
    ev.clipboardData = { setData: (k, x) => (data[k] = x) };
    document.dispatchEvent(ev);
    return [ev.defaultPrevented, data];
  };
  const span = el(1).querySelector(".textLayer span");
  const r = document.createRange();
  r.selectNodeContents(span);
  getSelection().removeAllRanges();
  getSelection().addRange(r);
  assert.deepEqual(copy(), [true, { "text/plain": "コピーする文" }], "層の中の選択のコピーを text/plain にしない / 既定を止めない");
  r.selectNodeContents(document.querySelector(".sh-v-title"));
  getSelection().removeAllRanges();
  getSelection().addRange(r);
  assert.deepEqual(copy(), [false, {}], "層の外の選択のコピーを奪った");
  // ⌘A = 今のページの文字だけ（段の題名まで選ばない）
  window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "a", bubbles: true, cancelable: true }));
  assert.equal(getSelection().toString(), "コピーする文二行目", "⌘A が今のページの文字だけを選ばない");
  getSelection().removeAllRanges();
  unmount(v);
  pageText = () => [];
  tests++;
}

// 欄の開閉（幅合わせ）で読んでいた所を保つ（ページの中の割合）・選択も描き直した層に戻す
{
  pageText = () => [item("選んだ語"), item("二行目", 680)];
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  const descH = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetHeight");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * 812 : 0; } });
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetHeight", { configurable: true, get() { return this.dataset?.page ? 800 : 0; } });
  const v = await open();
  const sc = document.querySelector(".sh-v-body");
  sc.scrollTop = 4 * 812 + 400; // 5 ページ目の中ほど
  sc.dispatchEvent(new Event("scroll"));
  await draw(5);
  await waitFor(() => el(5).querySelector(".textLayer"), 1500);
  const r = document.createRange();
  r.selectNodeContents(el(5).querySelector(".textLayer span"));
  getSelection().removeAllRanges();
  getSelection().addRange(r);
  const before = renders.length;
  resize(700); // 欄を開いたのと同じ = 本文の幅が変わる
  await waitFor(() => renders.length > before, 1000);
  assert.equal(sc.scrollTop, 4 * 812 + 400, "幅合わせで読んでいた所がページの先頭へ飛んだ");
  renders.filter((t) => t.n === 5).at(-1).finish();
  await waitFor(() => el(5).querySelector(".textLayer"), 1500);
  await sleep(20);
  assert.equal(getSelection().toString(), "選んだ語", "描き直しの後に選択を戻さない");
  getSelection().removeAllRanges();
  unmount(v);
  resize(1000);
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetHeight", descH);
  pageText = () => [];
  tests++;
}

// 中断の時点の最後の進みとヒットを捨てない（100ms の間引きの内側で見つけた分）
{
  pageText = (n) => (n === 2 ? [item("肺癌")] : [item("なし")]);
  pageGate = (n) => (n === 3 ? never() : null);
  const v = await open();
  const input = await openSearch("肺癌");
  enter(input);
  await waitFor(() => v.debugState().texts >= 2);
  await sleep(10);
  document.querySelector(".sh-s-stop").click();
  flushSync();
  await waitFor(() => document.querySelector(".sh-s .sr-count")?.textContent.includes("1 件"), 1000);
  assert.ok(document.querySelector(".sh-s .sr-count")?.textContent.includes("1 件"), "中断の直前に見つけたヒットが出ない");
  assert.ok(document.querySelector(".sh-s-prog")?.textContent.includes("2 / 20"), "中断の時点の進みが出ない");
  unmount(v);
  pageGate = () => null;
  pageText = () => [];
  tests++;
}

// 続きで古い「描けたら見せる」を持ち越さない（Enter → 層の無いページへ巡る → 中断 → 続き → そのページを描いても動かさない）
{
  pageText = (n) => (n === 7 ? [item("肺癌")] : [item("なし")]);
  let p10 = 0;
  // 8 = 150ms 待つ（最初の進み = 7 のヒットへ巡る）・10 = 1 回目は返らない（ここで中断）・2 回目は 150ms（続きの進みでヒットが戻る）・11 = 返らない
  pageGate = (n) => (n === 8 ? sleep(150) : n === 10 ? (p10++ ? sleep(150) : never()) : n === 11 ? never() : null);
  const v = await open();
  const input = await openSearch("肺癌");
  enter(input);
  await waitFor(() => document.querySelector(".sh-s .sr-count")?.textContent.includes("1 件"), 2000);
  await waitFor(() => p10 === 1, 2000); // 1 回目の読みが 10 で止まってから中断する（先に中断すると続きが 1 回目の「返らない」を引く = 試験が揺れた）
  assert.equal(p10, 1, "前提: 1 回目の読みが 10 ページへ来ない");
  document.querySelector(".sh-s-stop").click();
  flushSync();
  enter(input); // 続き
  await waitFor(() => p10 === 2 && document.querySelector(".sh-s .sr-count")?.textContent.includes("1 件"), 2000);
  await sleep(250);
  assert.ok(document.querySelector(".sh-s .sr-count")?.textContent.includes("（1 / 1）"), `前提: 続きでヒットの位置が戻らない: ${document.querySelector(".sh-s .sr-count")?.textContent.trim()} / ${document.querySelector(".sh-s-prog")?.textContent.trim()} / p10=${p10}`);
  scrolls = [];
  await draw(7);
  await waitFor(() => el(7).querySelector(".sh-v-hit"), 1500);
  assert.ok(el(7).querySelector(".sh-v-hit.sh-v-cur"), "前提: 描いたページに今のヒットの帯が無い");
  assert.deepEqual(scrolls, [], "続きの後、ヒットのページを描いたら勝手に動いた（古い revealPending）");
  unmount(v);
  pageGate = () => null;
  pageText = () => [];
  tests++;
}

// 語が空の Esc = 焦点を本文へ（body へ落とさない = 次の Esc でタブを閉じない）
{
  let closed = 0;
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, front: true, onClose: () => closed++ } });
  await waitFor(() => el(20));
  const input = await openSearch("");
  input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  assert.ok(document.activeElement?.classList.contains("sh-v-body"), `語が空の Esc で焦点が本文へ移らない: ${document.activeElement?.tagName}`);
  assert.equal(closed, 0);
  unmount(v);
  tests++;
}

// 日本語の表示の読み手（段・ページ番号・倍率・右ペイン・読み込みの失敗）に、許した名前の外の英単語が出ない（app.test の同じ検査と同じ形。
// App の中の読み手は偽物なので、ここで実部品を見る）。許す = 固有の名前 Finder / PDF・容量の単位。データの値そのもの（本のパス・更新日時 =
// toLocaleString は OS のロケールの書式で、試験の環境では「AM」が出る）は字の全体が一致する物だけ外す
{
  const ALLOW = new Set(["Finder", "PDF", "KB", "MB", "GB"]);
  const DATA_VALUES = new Set(["r/本.pdf", new Date(book.mtime * 1000).toLocaleString()]); // 本の場所 = 本棚のフォルダ名 + 中のパス（bookPlace）
  const words = () => {
    const out = [];
    const w = document.createTreeWalker(document.body, 4);
    for (let n; (n = w.nextNode()); ) if (n.data.trim() && !DATA_VALUES.has(n.data.trim())) out.push(n.data.trim());
    for (const el of document.querySelectorAll("[placeholder],[title],[aria-label]"))
      for (const a of ["placeholder", "title", "aria-label"]) if (el.getAttribute(a) && !DATA_VALUES.has(el.getAttribute(a))) out.push(el.getAttribute(a));
    return out.join("\n");
  };
  const extra = () => [...new Set(words().match(/[A-Za-z][A-Za-z-]+/g) ?? [])].filter((x) => !ALLOW.has(x));
  const ST = await import("../state.svelte.ts");
  const keepDetail = ST.app.detailOpen;
  ST.app.detailOpen = true; // 右ペイン（本の情報）も出す
  const v = await open();
  await tickle();
  flushSync();
  assert.ok(document.querySelector(".sh-v-pager input") && document.querySelector(".sh-v-pane .sh-info"), "前提: ページ番号と右ペイン（本の情報）が出ていない");
  assert.deepEqual(extra(), [], "日本語の表示の読み手に許した名前の外の英単語");
  unmount(v);
  // 読み込みの失敗の画面（見出し・外部で開く）。詳細は例外の文そのまま = ここでは日本語の架空の文
  const real = globalThis.__pdf;
  globalThis.__pdf = () => ({ promise: Promise.reject(new Error("架空の失敗")), destroy: async () => {} });
  document.body.replaceChildren();
  const v2 = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-err"));
  assert.ok(document.querySelector(".sh-v-err"), "前提: 失敗の画面が出ない");
  assert.deepEqual(extra(), [], "日本語の表示の読み手（失敗）に許した名前の外の英単語");
  unmount(v2);
  globalThis.__pdf = real;
  // クラウドから取り寄せ中・取り寄せが進まない の画面（Google Drive は固有の名前）
  ALLOW.add("Google").add("Drive");
  const { RETRY } = await import("./rangeTransport.ts");
  const keep = { ...RETRY };
  Object.assign(RETRY, { waitMs: [20], stallMs: 60 });
  const realFetch = globalThis.fetch;
  globalThis.fetch = async () => new Response("", { status: 503 });
  document.body.replaceChildren();
  const v3 = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-note"));
  assert.ok(document.querySelector(".sh-v-note"), "前提: 取り寄せ中の画面が出ない");
  assert.deepEqual(extra(), [], "取り寄せ中の画面に許した名前の外の英単語");
  await waitFor(() => document.querySelector(".sh-v-err"), 2000);
  assert.ok(document.querySelector(".sh-v-err"), "前提: 進まない画面が出ない");
  assert.deepEqual(extra(), [], "取り寄せが進まない画面に許した名前の外の英単語");
  unmount(v3);
  globalThis.fetch = realFetch;
  Object.assign(RETRY, keep);
  ST.app.detailOpen = keepDetail;
  tests++;
}

// クラウド（Google Drive 等の dataless なファイル）からの取り寄せ = asset_reply の 503: 開いている間の文が替わり、届けば開く
{
  const { RETRY } = await import("./rangeTransport.ts");
  const keep = { ...RETRY };
  Object.assign(RETRY, { waitMs: [30], stallMs: 10_000 });
  const realFetch = globalThis.fetch;
  let busy = 2;
  globalThis.fetch = async (u, init) => (busy-- > 0 ? new Response("", { status: 503 }) : realFetch(u, init));
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-note"));
  assert.equal(document.querySelector(".sh-v-center p")?.textContent, "クラウドから取り寄せています…", "取り寄せ中の文に替わらない");
  await waitFor(() => el(20));
  assert.ok(el(20) && !document.querySelector(".sh-v-err"), "届いたのに開かない");
  unmount(v);
  globalThis.fetch = realFetch;
  Object.assign(RETRY, keep);
  tests++;
}

// 取り寄せが進まない = 専用の文と「再試行」。再試行で開き直す（届けば開く）
{
  const { RETRY } = await import("./rangeTransport.ts");
  const keep = { ...RETRY };
  Object.assign(RETRY, { waitMs: [5], stallMs: 30 });
  const realFetch = globalThis.fetch;
  globalThis.fetch = async () => new Response("", { status: 503 });
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-err"), 2000);
  assert.match(document.querySelector(".sh-v-center")?.textContent ?? "", /クラウドからの取り寄せが進みません/, "進まないときの文でない");
  globalThis.fetch = realFetch;
  const again = [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行");
  assert.ok(again, "再試行が無い");
  again.click();
  await waitFor(() => el(20));
  assert.ok(el(20) && !document.querySelector(".sh-v-err"), "再試行で開かない");
  unmount(v);
  Object.assign(RETRY, keep);
  tests++;
}

// 再試行の前の試みが遅れて失敗しても、新しい試みの画面を壊さない。前の試み = range の失敗（transport の onError）で失敗の画面 →
// pdf.js の promise は待ったまま（transport には失敗を伝える口が無い）→ 再試行で前の task を閉じる = その promise が遅れて reject する
{
  const real = globalThis.__pdf;
  let destroyedOld = 0;
  globalThis.__pdf = (o) => {
    let no;
    const promise = new Promise((_, n) => (no = n));
    o.range.requestDataRange(0, 100); // 既定の fetch は 1 byte しか返さない = 長さが足りない → onError
    o.range.requestDataRange(100, 200); // 遅れて届く失敗（下の fetch が 60 ms 待たせる）= 新しい試みが開いた後に前の transport の onError
    // 閉じた後に遅れて reject（新しい試みが開いた後）= 試みの番号で捨てないと、開いた画面が失敗の画面に替わる
    return { promise, destroy: async () => (destroyedOld++, setTimeout(() => no(new Error("Worker was destroyed")), 40)) };
  };
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (u, init) => {
    if (new Headers(init?.headers).get("range") === "bytes=100-199") await sleep(60);
    return realFetch(u, init);
  };
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-err"));
  assert.ok(document.querySelector(".sh-v-err"), "前提: range の失敗で失敗の画面が出ない");
  globalThis.__pdf = real;
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  await waitFor(() => el(20));
  await sleep(80);
  assert.equal(destroyedOld, 1, "前の試みの task を閉じない");
  assert.ok(el(20) && !document.querySelector(".sh-v-err"), "前の試みの遅れた失敗が新しい試みを壊した");
  unmount(v);
  globalThis.fetch = realFetch;
  tests++;
}

// 開いた後に range が読めない → 失敗の画面。枠が消えて scrollTop が縮む scroll（WebKit が出す）で読書位置を最後のページに書かない・
// 再試行は読んでいたページへ戻る・今の文書に結んだ物（検索の文書・文字・守っている層）を持ち越さない
{
  const SH = await import("./shelf.svelte.ts");
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * 812 : 0; } });
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng = o.range), real(o));
  const bk = { ...book, id: "bpos" };
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book: bk, onClose() {}, front: true } });
  await waitFor(() => el(20));
  const sc = document.querySelector(".sh-v-body");
  sc.scrollTop = 6 * 812 + 100; // 7 ページ目
  sc.dispatchEvent(new Event("scroll"));
  await sleep(450);
  assert.equal(SH.bookPos("bpos"), 7, "前提: 読書位置が 7 でない");
  // 前の文書に結んだ物を作る: 文字のあるページを描く（文字の層 = 守る層・ページの文字）
  pageText = () => [item("前の文書の字")];
  renders = [];
  await draw(7);
  await waitFor(() => el(7).querySelector(".textLayer"), 1500);
  const before = v.debugState();
  assert.ok(before.guardLayers > 0 && before.texts > 0, `前提: 層と文字が無い: ${JSON.stringify(before)}`);
  pageText = () => [];
  rng.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"));
  sc.scrollTop = 0;
  sc.dispatchEvent(new Event("scroll")); // 枠が消えた後の scroll
  await sleep(450);
  assert.equal(SH.bookPos("bpos"), 7, "失敗の画面の scroll で読書位置を書き換えた");
  scrolls = [];
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  await waitFor(() => el(20));
  await sleep(10);
  assert.equal(SH.bookPos("bpos"), 7, "再試行で読書位置が変わった");
  assert.ok(scrolls.includes(6 * 812 - 12), `再試行で読んでいたページへ戻らない: ${scrolls}`);
  const st = v.debugState();
  assert.deepEqual([st.reader, st.guardLayers, st.texts, st.phase], [false, 0, 0, "idle"], "前の文書の物を持ち越した");
  unmount(v);
  globalThis.__pdf = real;
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
  tests++;
}

// 読書位置の書き込みの待ち（scroll から 400ms）の間に失敗 → すぐ再試行: 再試行は待ちを消すので、その前に今の位置を書く
// （書かないと最後に読んだ位置が失われ、開き直すと前に書いた位置へ戻る）
{
  const SH = await import("./shelf.svelte.ts");
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * 812 : 0; } });
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng = o.range), real(o));
  const bk = { ...book, id: "bpos-debounce" };
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book: bk, onClose() {}, front: true } });
  await waitFor(() => el(20));
  const sc = document.querySelector(".sh-v-body");
  sc.scrollTop = 2 * 812 + 100; // 3 ページ目 = 書かれる
  sc.dispatchEvent(new Event("scroll"));
  await sleep(450);
  assert.equal(SH.bookPos("bpos-debounce"), 3, "前提: 読書位置が 3 でない");
  sc.scrollTop = 8 * 812 + 100; // 9 ページ目 = 待ちの間（まだ書かれていない）
  sc.dispatchEvent(new Event("scroll"));
  assert.equal(SH.bookPos("bpos-debounce"), 3, "前提: 待ちの前に書かれた");
  rng.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"), 300);
  assert.ok(document.querySelector(".sh-v-err"), "前提: 失敗の画面が出ない");
  assert.equal(SH.bookPos("bpos-debounce"), 3, "前提: 再試行の前に待ちが切れた（試験が遅すぎる）");
  scrolls = [];
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  assert.equal(SH.bookPos("bpos-debounce"), 9, "再試行が待ちの間の読書位置を書かずに捨てた");
  await waitFor(() => el(20));
  await sleep(10);
  assert.ok(scrolls.includes(8 * 812 - 12), `再試行で最後に読んでいたページへ戻らない: ${scrolls}`);
  unmount(v);
  globalThis.__pdf = real;
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
  tests++;
}

// 文字の層の読みが返らないまま失敗 → 再試行: 新しい文書の文字の層を止めない（前の文書の「読んでいる最中」を持ち越さない）
{
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng = o.range), real(o));
  pageText = () => [item("字")];
  let hang = true;
  textGate = () => (hang ? never() : null); // 前の文書の読み = 返らない
  const v = await open();
  await draw(7);
  await waitFor(() => textReads.includes(7), 1500);
  assert.ok(textReads.includes(7) && !el(7).querySelector(".textLayer"), "前提: 7 ページ目の文字を読みに行かない / 層が出来た");
  rng.requestDataRange(0, 100); // 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"));
  hang = false;
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  await waitFor(() => el(20));
  renders = [];
  textReads = [];
  await draw(7);
  await waitFor(() => el(7).querySelector(".textLayer"), 1500);
  assert.ok(el(7).querySelector(".textLayer"), `再試行の後に文字の層が出来ない（読み: ${textReads}）`);
  unmount(v);
  globalThis.__pdf = real;
  textGate = () => null;
  pageText = () => [];
  tests++;
}

// 描きかけ 2 枚が getPage で待ったまま（畳んだ文書の getPage は返らないことがある）失敗 → 再試行: 前の 2 つの IO を外す・新しい文書で同時 2 枚を描く・
// 前の文書の IO の知らせ（外していなければ届く）が新しい文書の描画を動かさない・前の文書の getPage が後から返っても同時は 2 枚まで・新しい文書の描画は止まらない
{
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng = o.range), real(o));
  let wake;
  const late = new Promise((ok) => (wake = ok));
  pageGate = (n) => (n === 3 || n === 4 ? late : null);
  const v = await open();
  const both = (n, on) => (keepBand(n, on), drawBand(n, on));
  both(3, true);
  both(4, true);
  await tickle();
  assert.equal(renders.length, 0, "前提: getPage を待っているのに render を頼んだ");
  rng.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"));
  const old = [...ios];
  pageGate = () => null;
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  assert.ok(old.length >= 2 && old.every((o) => o.off), "再試行で前の IntersectionObserver を 2 つとも外さない");
  const fresh = () => ["120%", "220%"].every((p) => ioOf(p) && !old.includes(ioOf(p)));
  await waitFor(() => el(20) && fresh());
  assert.ok(fresh(), "前提: 再試行の後に新しい IntersectionObserver が無い");
  both(5, true);
  both(6, true);
  await waitFor(() => inflight().length === 2);
  assert.deepEqual(inflight().map((t) => t.n).sort(), [5, 6], "再試行の後に新しい文書で同時 2 枚を描かない（前の文書の getPage の待ちを数に残した）");
  // 本物の IO は外せば知らせない = 外していない前の IO だけに配る
  for (const o of old) if (!o.off) o.f([5, 6].map((n) => ({ target: el(n), isIntersecting: false })));
  for (const o of old) if (!o.off) o.f([9].map((n) => ({ target: el(n), isIntersecting: true })));
  await tickle();
  assert.deepEqual(
    [renders.filter((t) => t.cancelled).map((t) => t.n), renders.some((t) => t.n === 9)],
    [[], false],
    "前の文書の IO の知らせが新しい文書の描画を動かした",
  );
  both(7, true);
  both(8, true);
  await tickle();
  wake(); // 前の文書の getPage が遅れて返る
  await tickle();
  await tickle();
  assert.deepEqual(inflight().map((t) => t.n).sort(), [5, 6], "前の文書の getPage が遅れて返ったら同時が 2 枚を超えた");
  assert.ok(!renders.some((t) => t.n === 3 || t.n === 4), "前の文書の描きかけが render を頼んだ");
  for (const n of [5, 6]) inflight().find((t) => t.n === n).finish();
  await waitFor(() => inflight().length === 2);
  assert.deepEqual(inflight().map((t) => t.n).sort(), [7, 8], "前の文書の getPage が返った後に新しい文書の描画が止まった");
  for (const t of inflight()) t.finish();
  await waitFor(() => [5, 6, 7, 8].every((n) => el(n).querySelector("canvas")));
  assert.ok([5, 6, 7, 8].every((n) => el(n).querySelector("canvas")), "新しい文書のページが枠に入らない");
  unmount(v);
  globalThis.__pdf = real;
  tests++;
}

// getPage を待つ描きかけ（まだ描き始めていない）は待ちと同じ = 保持帯を出た・描画帯を出たら同時の枠を返す（返さないと、読めない所で止まった
// 2 枚が読めている所の描画を塞ぐ）。後から getPage が返っても描かない・同時は 2 枚まで・次へ進む・待つ間に入り直したページは 1 回だけ描く
{
  let wake;
  const late = new Promise((ok) => (wake = ok));
  const stuck = new Set([3, 4, 5, 6]);
  pageGate = (n) => (stuck.has(n) ? late : null);
  const v = await open();
  const both = (n, on) => (keepBand(n, on), drawBand(n, on));
  const busy = () => inflight().map((t) => t.n).sort((a, b) => a - b);
  both(3, true);
  both(4, true);
  await tickle();
  assert.equal(renders.length, 0, "前提: getPage を待っているのに render を頼んだ");
  keepBand(3, false); // 保持帯の知らせが先（描画帯の「出た」はまだ = 保持帯の「出た」だけで枠を返す）
  keepBand(4, false);
  both(10, true);
  both(11, true);
  await waitFor(() => inflight().length === 2);
  assert.deepEqual(busy(), [10, 11], "保持帯を出た getPage 待ちが同時の枠を返さない（帯の外で止まった 2 枚が描画を塞ぐ）");
  drawBand(3, false);
  drawBand(4, false);
  for (const t of inflight()) t.finish();
  await waitFor(() => el(10).querySelector("canvas") && el(11).querySelector("canvas"));
  both(5, true);
  both(6, true);
  await tickle();
  assert.equal(inflight().length, 0, "前提: getPage を待っているのに render を頼んだ（5・6）");
  drawBand(5, false); // 保持帯の中のまま
  drawBand(6, false);
  both(12, true);
  both(13, true);
  await waitFor(() => inflight().length === 2);
  assert.deepEqual(busy(), [12, 13], "描画帯を出た getPage 待ちが同時の枠を返さない");
  both(14, true);
  both(15, true);
  await tickle();
  wake(); // 枠を返した 3〜6 の getPage が遅れて返る
  await tickle();
  await tickle();
  assert.deepEqual(busy(), [12, 13], "枠を返した getPage 待ちが後から返ったら同時が 2 枚を超えた");
  assert.ok(!renders.some((t) => stuck.has(t.n)), "枠を返した getPage 待ちが後から返って render を頼んだ");
  for (const t of inflight()) t.finish();
  await waitFor(() => inflight().length === 2);
  assert.deepEqual(busy(), [14, 15], "枠を返した getPage 待ちが後から返った後に次のページへ進まない（数が狂った）");
  for (const t of inflight()) t.finish();
  await waitFor(() => el(14).querySelector("canvas") && el(15).querySelector("canvas"));
  // 待つ間に描画帯を出て入り直す = 返ったら 1 回だけ描く
  let wake7;
  const late7 = new Promise((ok) => (wake7 = ok));
  pageGate = (n) => (n === 7 ? late7 : null);
  both(7, true);
  await tickle();
  drawBand(7, false);
  drawBand(7, true);
  await tickle();
  wake7();
  await waitFor(() => inflight().some((t) => t.n === 7));
  await tickle();
  assert.equal(renders.filter((t) => t.n === 7).length, 1, "getPage を待つ間に描画帯を出て入り直したページを 2 度頼んだ");
  inflight().find((t) => t.n === 7).finish();
  assert.ok(await waitFor(() => el(7).querySelector("canvas")), "getPage を待つ間に入り直したページが枠に入らない");
  pageGate = () => null;
  unmount(v);
  tests++;
}

// getPage を待つ描きかけが返らないまま、ズーム（描き直し）・隠れて 30 秒 → 戻る: その後に読めるページを同時 2 枚で描く（止まった呼び出しに枠を残さない）
{
  const realSet = globalThis.setTimeout;
  const realClear = globalThis.clearTimeout;
  const hidden = [];
  globalThis.setTimeout = (f, ms, ...a) => {
    if (ms !== 30000) return realSet(f, ms, ...a);
    const h = { f, cleared: false };
    hidden.push(h);
    return h;
  };
  globalThis.clearTimeout = (id) => {
    if (hidden.includes(id)) id.cleared = true;
    else realClear(id);
  };
  try {
    const once = new Set([3, 4]); // 最初の getPage だけ返らない（2 度目からは読める）
    pageGate = (n) => (once.delete(n) ? never() : null);
    app.dropActive = false;
    const v = await open({
      get front() {
        return !app.dropActive;
      },
    });
    const both = (n, on) => (keepBand(n, on), drawBand(n, on));
    both(3, true);
    both(4, true);
    await tickle();
    assert.equal(renders.length, 0, "前提: getPage を待っているのに render を頼んだ");
    zoomIn();
    await waitFor(() => inflight().length === 2);
    assert.deepEqual(inflight().map((t) => t.n).sort(), [3, 4], "ズームの後に読めるページを描かない（返らない getPage 待ちが枠を持ったまま）");
    for (const t of inflight()) t.finish();
    await waitFor(() => el(3).querySelector("canvas") && el(4).querySelector("canvas"));
    once.add(5).add(6);
    both(5, true);
    both(6, true);
    await tickle();
    assert.equal(inflight().length, 0, "前提: getPage を待っているのに render を頼んだ（5・6）");
    app.dropActive = true;
    await sleep(5);
    hidden.at(-1).f();
    await tickle();
    app.dropActive = false;
    await waitFor(() => inflight().length === 2);
    assert.equal(inflight().length, 2, "隠れて 30 秒の後に戻っても読めるページを同時 2 枚で描かない（返らない getPage 待ちが枠を持ったまま）");
    for (let i = 0; i < 4; i++) await finishOne();
    assert.ok(await waitFor(() => [3, 4, 5, 6].every((n) => el(n).querySelector("canvas"))), "隠れて 30 秒の後に戻って帯の全部を描かない");
    unmount(v);
  } finally {
    globalThis.setTimeout = realSet;
    globalThis.clearTimeout = realClear;
    app.dropActive = false;
    pageGate = () => null;
  }
  tests++;
}

// 開く途中で range が読めない（失敗の画面）→ 同じ試みの pdf.js が後から開けても、失敗の画面のまま（勝手に本へ戻ると、読めなかった区間の
// ページは頼み直されず ✕ も付かない白のまま残る）。開き直すのは「再試行」だけ
{
  const real = globalThis.__pdf;
  globalThis.__pdf = (o) => {
    const r = real(o);
    o.range.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
    return { ...r, promise: new Promise((ok) => setTimeout(() => ok(r.promise), 40)) };
  };
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-err"));
  await sleep(80);
  assert.ok(document.querySelector(".sh-v-err") && !el(20), "失敗の画面が勝手に本へ戻った");
  unmount(v);
  globalThis.__pdf = real;
  tests++;
}

// 検索を読んでいる途中・目次あり → 開いた後に range が失敗: 失敗の画面では検索を止めて右ペインを情報へ戻し、目次の入口を隠す（失敗した文書を
// 読み続けない）。再試行の後は前の文書の検索・目次を持ち越さず、新しい文書に目次を問い直す
{
  outline = [{ title: "第 1 章", dest: [{ num: 1, gen: 0 }], items: [] }];
  outlineCalls = 0;
  pageText = () => [item("x")];
  pageGate = (n) => (n === 5 ? never() : null); // 検索は 5 ページ目で止まったまま = 読んでいる途中
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng ??= o.range), real(o));
  const v = await open();
  await draw(1);
  await waitFor(() => btn("目次"));
  const input = await openSearch("x");
  enter(input);
  await waitFor(() => v.debugState().reader && v.debugState().texts >= 4);
  assert.equal(v.debugState().phase, "running", "前提: 検索が読んでいる途中でない");
  assert.ok(document.querySelector(".sh-v-pane .sh-s"), "前提: 右ペインに検索の欄が無い");
  rng.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"));
  flushSync();
  const paneTabs = () => [...document.querySelectorAll(".sh-v-pane .side-tabs button")].map((b) => b.textContent.trim() + (b.classList.contains("active") ? "*" : ""));
  assert.deepEqual(
    [paneTabs(), !!document.querySelector(".sh-v-pane .sh-s"), !!document.querySelector(".sh-v-pane .ol-title"), !!btn("目次"), !!btn("検索")],
    [["情報*"], false, false, false, false],
    "失敗の画面に検索の欄・目次の入口が残った（右ペインは情報だけに戻す）",
  );
  assert.equal(v.debugState().reader, false, "失敗した文書の検索を読み続けた");
  const asked = outlineCalls;
  pageGate = () => null;
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  await waitFor(() => el(20));
  renders = [];
  await draw(1);
  await waitFor(() => btn("目次"));
  assert.ok(outlineCalls > asked, "再試行の後に新しい文書へ目次を問い直さない");
  const st = v.debugState();
  assert.deepEqual([st.reader, st.phase], [false, "idle"], "前の文書の検索を持ち越した");
  unmount(v);
  globalThis.__pdf = real;
  outline = [];
  pageText = () => [];
  tests++;
}

// 再試行の直後は「開いています…」（前の試みの「クラウドから取り寄せています…」を持ち越さない）
{
  const { RETRY } = await import("./rangeTransport.ts");
  const keep = { ...RETRY };
  Object.assign(RETRY, { waitMs: [5], stallMs: 30 });
  const realFetch = globalThis.fetch;
  globalThis.fetch = async () => new Response("", { status: 503 });
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-err"), 2000);
  globalThis.fetch = () => new Promise(() => {}); // 再試行は待ったまま（503 も来ない）
  [...document.querySelectorAll(".sh-v-center button")].find((x) => x.textContent === "再試行").click();
  await sleep(20);
  assert.equal(document.querySelector(".sh-v-center p")?.textContent, "開いています…", "再試行の直後に取り寄せ中の文を持ち越した");
  unmount(v);
  globalThis.fetch = realFetch;
  Object.assign(RETRY, keep);
  tests++;
}

// 取り寄せ: 開いた瞬間に本の状態だけ問う（取り寄せは最初のページの後）。未ダウンロードの本は 503 を待たずに「クラウドから取り寄せています…」+ 届いた割合。
// 最初のページを描いたら取り寄せを頼む・読めた後は段に「取り寄せ中 n%」・揃えば消える。閉じると止める（shelf_pull_close）
{
  const { onPull, sh } = await import("./shelf.svelte.ts");
  pulls = [];
  pullReply = { dataless: true, size: 1000, local: 0 };
  const realFetch = globalThis.fetch;
  let release;
  const held = new Promise((r) => (release = r));
  globalThis.fetch = async (...a) => (await held, realFetch(...a)); // 長さの問い合わせを止める（OS の中で待たされている間）
  renders = [];
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await waitFor(() => document.querySelector(".sh-v-center p")?.textContent.startsWith("クラウドから取り寄せています…"));
  assert.deepEqual(pulls, [["book", { root: "/r", id: "b1", start: false, front: true }]], "開いた瞬間に取り寄せを始めた（最初のページの区間が温めの後ろに並ぶ）");
  onPull({ kind: "book", root: "/r", id: "b1", state: "pulling", local: 250, size: 1000 });
  flushSync();
  assert.equal(document.querySelector(".sh-v-center p").textContent, "クラウドから取り寄せています… 25%");
  release();
  await waitFor(() => el(20));
  band(1, true);
  await waitFor(() => renders.length > 0);
  renders[0].finish();
  await waitFor(() => pulls.length === 2);
  assert.deepEqual(pulls[1], ["book", { root: "/r", id: "b1", start: true, front: true }], "最初のページの後に取り寄せない");
  assert.equal(document.querySelector(".sh-v-pull")?.textContent, "取り寄せ中 25%", "読めた後の段に進み具合が無い");
  band(2, true);
  await waitFor(() => renders.length > 1);
  renders[1].finish();
  await sleep(10);
  assert.equal(pulls.length, 2, "ページごとに頼み直した");
  onPull({ kind: "book", root: "/r", id: "b1", state: "done", local: 1000, size: 1000 });
  flushSync();
  assert.equal(document.querySelector(".sh-v-pull"), null, "揃った後も取り寄せ中");
  assert.ok(sh.pulled.b1 > 0, "揃った本の印を消す記録（揃った時刻）が無い");
  unmount(v);
  assert.deepEqual(pulls.at(-1), ["close", { root: "/r", id: "b1" }], "閉じても取り寄せを止めない");
  globalThis.fetch = realFetch;
  pullReply = { dataless: false, size: 1000, local: 1000 };
  tests++;
}

// 手元にある本は「開いています…」のまま（取り寄せの文を出さない）
{
  pulls = [];
  const realFetch = globalThis.fetch;
  let release;
  const held = new Promise((r) => (release = r));
  globalThis.fetch = async (...a) => (await held, realFetch(...a));
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book, onClose() {}, front: true } });
  await sleep(20);
  assert.equal(document.querySelector(".sh-v-center p")?.textContent, "開いています…", "手元の本に取り寄せの文");
  release();
  await waitFor(() => el(20));
  unmount(v);
  globalThis.fetch = realFetch;
  tests++;
}

// 隠れている本（後ろのタブ）は取り寄せない・前面で描いたら頼む・後ろへ回ってまた前面に戻ったら頼み直す（別の本を開いて切り替わっていた）
{
  pulls = [];
  app.dropActive = true;
  const v = await open({
    get front() {
      return !app.dropActive;
    },
  });
  assert.deepEqual(pulls, [["book", { root: "/r", id: "b1", start: false, front: false }]], "後ろのタブの本: 取り寄せを始めた・棚の取り寄せを待たせる（front: false で問わない）");
  app.dropActive = false;
  flushSync();
  band(1, true);
  await waitFor(() => renders.length > 0);
  renders.at(-1).finish();
  await waitFor(() => pulls.length === 2);
  assert.deepEqual(pulls[1], ["book", { root: "/r", id: "b1", start: true, front: true }], "前面で描いた後に頼まない");
  // 後ろへ回って（別の本が前面 = Rust は別の本へ切り替えた）また前面へ = 頼み直す
  app.dropActive = true;
  flushSync();
  await sleep(10);
  await waitFor(() => pulls.length === 3);
  assert.deepEqual(pulls[2], ["book", { root: "/r", id: "b1", start: false, front: false }], "後ろへ回ったのに棚を待たせる印を外さない（取り寄せは頼まない）");
  app.dropActive = false;
  flushSync();
  await waitFor(() => pulls.length === 4);
  assert.deepEqual(pulls[3], ["book", { root: "/r", id: "b1", start: true, front: true }], "前面に戻っても頼み直さない");
  unmount(v);
  tests++;
}

// リンクで頼まれた頁（sh.goto）: 開くときは覚えている読書位置より先・着いた頁が新しい読書位置・使った頼みは消える・
// 開いているタブへのリンクは前面に来てから移る（後ろの間は移らない）・同じ頁をもう一度でも移る・範囲の外は移らずに知らせる（開くときは読書位置から）・
// 別の本への頼みでは動かない
{
  const SH = await import("./shelf.svelte.ts");
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * 812 : 0; } });
  const top = (n) => (n - 1) * 812 - 12;
  const bk = { ...book, id: "bgoto" };
  const props = { book: bk, onClose() {}, get front() { return !app.dropActive; } };
  const poke = async () => {
    flushSync();
    await sleep(5);
    flushSync();
  };
  SH.saveBookPos("bgoto", 7);
  SH.sh.goto = { bgoto: 12 };
  app.dropActive = false;
  scrolls = [];
  document.body.replaceChildren();
  let v = mount(ShelfViewer, { target: document.body, props });
  await waitFor(() => el(20));
  await sleep(10);
  assert.ok(scrolls.includes(top(12)), `開くときに頼んだ頁へ移らない: ${scrolls}`);
  assert.ok(!scrolls.includes(top(7)), `頼んだ頁より読書位置を使った: ${scrolls}`);
  assert.equal(SH.bookPos("bgoto"), 12, "着いた頁が読書位置にならない");
  assert.equal(SH.sh.goto.bgoto, undefined, "使った頼みが残った");
  assert.equal(document.querySelector('.sh-v-bar input[aria-label="ページ番号"]').value, "12", "頁の欄が着いた頁でない");
  // 開いているタブ（後ろ）へのリンク: 後ろの間は移らない・前面に来たら移る
  app.dropActive = true;
  await poke();
  scrolls = [];
  SH.sh.goto = { bgoto: 3 };
  await poke();
  assert.deepEqual(scrolls, [], "後ろのタブが移った");
  assert.equal(SH.sh.goto.bgoto, 3, "後ろの間に頼みを使った");
  app.dropActive = false;
  await poke();
  assert.ok(scrolls.includes(top(3)), `前面に来ても頼んだ頁へ移らない: ${scrolls}`);
  assert.equal(SH.bookPos("bgoto"), 3);
  assert.equal(SH.sh.goto.bgoto, undefined);
  // 前面のまま同じ頁をもう一度
  scrolls = [];
  SH.sh.goto = { bgoto: 3 };
  await poke();
  assert.ok(scrolls.includes(top(3)), "同じ頁のリンクをもう一度踏んで移らない");
  // 範囲の外: 移らない・知らせる・読書位置はそのまま
  scrolls = [];
  app.toast = "";
  SH.sh.goto = { bgoto: 21 };
  await poke();
  assert.deepEqual(scrolls, [], "範囲の外の頁へ移った");
  assert.match(app.toast, /この本は 20 頁までです/, "範囲の外を知らせない");
  assert.equal(SH.bookPos("bgoto"), 3, "範囲の外の頁を読書位置にした");
  // 別の本への頼みでは動かない（その本の頼みは残る）
  scrolls = [];
  SH.sh.goto = { other: 5 };
  await poke();
  assert.deepEqual(scrolls, [], "別の本への頼みで移った");
  assert.equal(SH.sh.goto.other, 5);
  unmount(v);
  // 開くときに範囲の外: 知らせて読書位置から
  SH.sh.goto = { bgoto: 99 };
  app.toast = "";
  scrolls = [];
  document.body.replaceChildren();
  v = mount(ShelfViewer, { target: document.body, props });
  await waitFor(() => el(20));
  await sleep(10);
  assert.match(app.toast, /この本は 20 頁までです/, "開くときの範囲の外を知らせない");
  assert.ok(scrolls.includes(top(3)), `範囲の外のとき読書位置から開かない: ${scrolls}`);
  assert.equal(SH.sh.goto.bgoto, undefined, "範囲の外の頼みが残った");
  unmount(v);
  SH.sh.goto = {};
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
  tests++;
}

// リンクの頁へ移るのは最初の位置（枠の寸法 = 幅合わせの倍率）が決まった後だけ: 読み込みの途中（status が ready になった直後・倍率を合わせる前）に
// 開いているタブの側の道で移らない（offsetTop は枠の高さから = 倍率を合わせる前の位置へ移ると、ずれた所へ着く）
{
  const SH = await import("./shelf.svelte.ts");
  const desc = Object.getOwnPropertyDescriptor(dom.window.HTMLElement.prototype, "offsetTop");
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", { configurable: true, get() { const p = Number(this.dataset?.page); return p ? (p - 1) * parseFloat(this.style.height) : 0; } });
  SH.sh.goto = { bplaced: 6 };
  app.dropActive = false;
  scrolls = [];
  document.body.replaceChildren();
  const v = mount(ShelfViewer, { target: document.body, props: { book: { ...book, id: "bplaced" }, onClose() {}, front: true } });
  await waitFor(() => el(20));
  await sleep(10);
  const want = 5 * parseFloat(el(6).style.height) - 12;
  assert.ok(parseFloat(el(6).style.height) !== 800, "前提: 倍率を合わせても枠の高さが変わらない");
  assert.ok(scrolls.length > 0 && scrolls.every((y) => y === want), `倍率を合わせる前の位置へ移った: ${scrolls}（正 ${want}）`);
  unmount(v);
  SH.sh.goto = {};
  Object.defineProperty(dom.window.HTMLElement.prototype, "offsetTop", desc);
  tests++;
}

// 読み手が片付く（読み込みの失敗・閉じる）とき、その本のリンクの頁の頼みを消す（後で手で開いたときにその頁へ飛ばない・読書位置を上書きしない）
{
  const SH = await import("./shelf.svelte.ts");
  const real = globalThis.__pdf;
  let rng = null;
  globalThis.__pdf = (o) => ((rng = o.range), real(o));
  // 頼みを使う前（1 ページ目を待っている間）に読み込みが失敗
  SH.sh.goto = { bfail: 9, other: 2 };
  gate = never();
  document.body.replaceChildren();
  let v = mount(ShelfViewer, { target: document.body, props: { book: { ...book, id: "bfail" }, onClose() {}, front: true } });
  await waitFor(() => rng);
  rng.requestDataRange(0, 100); // 既定の fetch は 1 byte = 長さが足りない → 失敗の画面
  await waitFor(() => document.querySelector(".sh-v-err"));
  assert.equal(SH.sh.goto.bfail, undefined, "読み込みが失敗しても頼みが残った");
  assert.equal(SH.sh.goto.other, 2, "別の本の頼みまで消した");
  unmount(v);
  // 頼みを使う前に閉じた
  rng = null;
  SH.sh.goto = { bclose: 4 };
  document.body.replaceChildren();
  v = mount(ShelfViewer, { target: document.body, props: { book: { ...book, id: "bclose" }, onClose() {}, front: true } });
  await waitFor(() => rng);
  assert.equal(SH.sh.goto.bclose, 4, "前提: 開いている間に頼みが消えた");
  unmount(v);
  assert.equal(SH.sh.goto.bclose, undefined, "閉じても頼みが残った");
  gate = null;
  SH.sh.goto = {};
  globalThis.__pdf = real;
  tests++;
}

console.log(`shelf viewer: ok (${tests} tests)`, globalThis.__shelfStats ?? "");
process.exit(0);
