/* PDF ビューアの右バー（検索 / 注釈 / 目次 / ページ）の開閉と、描画の後始末の試験（node app/src/lib/viewer/side.test.mjs・実部品 PdfViewer.svelte + jsdom）。
   pdf.js は偽物。①〜⑥ = 右バーの開閉の配線（2 ページ・テキスト層なし・描画しない）・⑦〜⑪ = 描画の後始末（4 ページ・描画を頼まれて数える）。確かめること:
   ① 既定（ui_viewer_side が無い）= 開いている・閉じた状態から mount すると最初の描画から右バーが無い（出て消えない）
   ② ツールバーの右端のボタン = 開閉して覚える（ui_viewer_side "0" / "1"・絵と title / aria-label・aria-pressed）
   ③ 閉じた状態で ⌘F / ツールバーの ⌕ = 右バーが開いて検索欄に focus（右バーの中が目的地）。開いている間の ⌘F / ⌕ は従来どおり（検索 ⇄ 注釈）
   ④ 隠れている（前面でない）ビューアは ⌘F で右バーを開かない
   ⑤ 右バーの中に focus があるまま閉じる = 本文（.pages）へ移す（body へ落とさない）・閉じている間のタブの記憶
   ⑥ 注釈カードを編集中に閉じる = 見えない編集は Esc を吸わない（開いていれば今どおり Esc は編集の取消）・開き直せば編集の続き
   ⑦〜⑩ 描画の後始末（偽の pdf.js が render・cancel・cleanup・TextLayer.cancel を数える。cancel の振る舞いは pdfjs-dist の実物と同じ =
   render の promise を RenderingCancelledException で reject・TextLayer は reject・cleanup は投げない）:
   ⑦ 保持帯を出たページ = canvas の bitmap を返して page.cleanup ⑧ ズームの描き直し = bitmap は返すが cleanup はしない
   ⑨ ページ（サムネイル）のタブを外す = 描きかけを打ち切り・待ちは描かない・描いた canvas の bitmap を返す・「×」も console.error も出ない
   ⑩ テキスト層の 8 秒の上限 = 間に合えばタイマーを外す・切ったら TextLayer を cancel
   ⑪ ビューアを閉じる（unmount）= 描いたページの canvas の bitmap を返す・page.cleanup はしない（文書ごと破棄する）・console.error を出さない
   ⑫ 埋め込み注釈（getAnnotations）は頁ごとに 1 回 = 右バーの一覧の読みと頁の注釈の層（描画・ズームの描き直し）が同じ読みを使う・失敗した頁は次に取り直す・共有の注釈を書き換えない
   ⑬ 大きい頁の canvas = 総ピクセル 2^25 以下・CSS の寸法は上限なしのときと同じ・setTransform の倍率が canvas の実寸と合う・普通の頁は dpr のまま
   ⑭ サムネイルの描画の順と後始末（描画帯 400px・保持帯 1200px の 2 つの IO を試験が 1 つずつ動かす）: 速く送ると通り過ぎたページを描かない・
   見えている所に近い順（同じ距離は先に入った方）・保持帯を出たページは canvas を返して枠だけ（高さは同じ・cleanup も cancel もしない）・戻ると描き直す・
   描きかけで両方の帯を出たページは置かない・保持帯の IO が知らせる前に描き終えたページは置く・失敗（「×」）は canvas を返す・端まで送っても生きている canvas が増えない・
   unmount で IO を 2 つとも外す・本文の頁や言語が変わっても IO は外れない・保持帯の 1 回の callback の [出た, 入った] で描画帯の中のページを落とさない・
   描きかけのページは保持帯の「出た」で触らない（描き終えた時に見る = 二重に描かない）
   ⌘⌥I（App の keydown → togglePane）は app.test の PDF のタブの節。土台は wiki/test-harness.mjs */
import assert from "node:assert/strict";
import { setupHarness } from "../wiki/test-harness.mjs";

const { dom, handlers, sleep, waitFor } = setupHarness({
  fakes: {
    "pdfjs-dist":
      "export const GlobalWorkerOptions = {}; export const getDocument = (o) => globalThis.__pdf(o); export class AnnotationLayer { render(p) { globalThis.__annLayers?.push(p.annotations); return Promise.resolve(); } destroy() {} }" +
      " export class RenderingCancelledException extends Error { constructor(m) { super(m); this.name = 'RenderingCancelledException'; } }" +
      // 文字の層の偽物: 既定はすぐ終わる（span なし）。__tlHang の間は終わらず、cancel で reject（本物の TextLayer.cancel と同じ）
      " export class TextLayer { constructor(o) { this.o = o; this.cancelled = 0; globalThis.__tls?.push(this); }" +
      " render() { return globalThis.__tlHang ? new Promise((_, no) => { this.no = no; }) : Promise.resolve(); }" +
      " cancel() { this.cancelled++; this.no?.(Object.assign(new Error('TextLayer task cancelled.'), { name: 'AbortException' })); } }",
    "pdfjs-dist/build/pdf.worker.mjs?url": "export default 'worker.js';",
    "pdfjs-dist/web/images/annotation-note.svg?url": "export default 'note.svg';",
  },
});
globalThis.__BUILD_ID__ = "test"; // vite の define
globalThis.ResizeObserver = class {
  observe() {}
  disconnect() {}
};
/** 張られた IntersectionObserver（⑦〜⑨ が帯の出入りを流す。rootMargin で 描画帯 / 保持帯 / サムネイル を見分ける） */
const ios = [];
globalThis.IntersectionObserver = class {
  constructor(f, o) {
    this.f = f;
    this.margin = o?.rootMargin ?? "";
    ios.push(this);
  }
  observe(el) {
    (this.targets ??= new Set()).add(el); // ⑭ = 枠を全部見ているか
  }
  unobserve() {}
  disconnect() {
    this.off = true;
  }
};
const prefs = {};
handlers.get_ui_pref = (a) => prefs[a.key] ?? null;
handlers.set_ui_pref = (a) => {
  prefs[a.key] = a.value;
  return null;
};
// 注釈 1 件（⑥ の注釈カードの編集）
handlers.list_annotations = () => [[{ key: "A1", author: "user", kind: "highlight", color: "yellow", comment: "c", page: 1, quote: "引用の文", prefix: null, suffix: null, dateAdded: "2026-01-01" }], []];
handlers.attachment_data = () => new ArrayBuffer(4);
// 2 ページの文書（寸法だけ・テキスト層なし・注釈なし）
const page = {
  rotate: 0,
  getViewport: ({ scale }) => ({ width: 600 * scale, height: 800 * scale, clone() { return this; } }),
  getAnnotations: async () => [],
  streamTextContent: () => new ReadableStream({ start(c) { c.enqueue({ items: [], styles: {} }); c.close(); } }),
  getTextContent: async () => ({ items: [], styles: {} }),
  cleanup() {},
};
const pdfOpts = []; // getDocument に渡った引数（viewer/pdfdoc.ts を通る）
globalThis.__pdf = (o) => (pdfOpts.push(o), { promise: Promise.resolve({ numPages: 2, getPage: async () => page, getOutline: async () => null, destroy: async () => {} }), destroy: async () => {} });

const { mount, unmount, flushSync } = await import("svelte");
const S = await import("../state.svelte.ts");
const { default: PdfViewer } = await import("../PdfViewer.svelte");
const $ = (q) => document.querySelector(q);
const side = () => $(".viewer-overlay .v-side");
const pane = () => $(".viewer-overlay .tb-pane");
const activeSideTab = () => [...document.querySelectorAll(".viewer-overlay .side-tabs button.active")].map((b) => b.textContent.trim().split(/\s+/)[0]); // 件数を除いたタブ名
const cmdF = () => window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "f", bubbles: true, cancelable: true }));
const settle = async () => {
  flushSync();
  await sleep(10);
  flushSync();
};
let tests = 0;

let closed = 0; // onClose（タブを閉じる）の呼ばれた回数
async function open(front = true) {
  document.body.replaceChildren();
  const v = mount(PdfViewer, { target: document.body, props: { viewer: { itemKey: "K1", attachmentId: 1, title: "T" }, front, onClose: () => closed++ } });
  flushSync();
  return v;
}

// ① 既定 = 開いている（今と同じ見た目）・閉じた状態から mount = 最初の描画から右バーが無い
{
  assert.equal(S.app.viewerSideOpen, true, "既定（ui_viewer_side なし）で右バーが閉じている");
  let v = await open();
  assert.ok(side(), "既定で右バーが出ない");
  unmount(v);
  prefs.ui_viewer_side = "0";
  await S.loadViewerSidePref(); // main.ts が mount の前に待つ読み
  v = await open();
  assert.equal(side(), null, "閉じた状態なのに最初の描画で右バーが出た");
  assert.ok(await waitFor(() => pane()), "ツールバーに右バーの開閉ボタンが無い");
  await settle();
  assert.equal(side(), null, "閉じた状態なのに読込の後で右バーが出た");
  assert.deepEqual([pane().getAttribute("aria-pressed"), pane().title, pane().getAttribute("aria-label")], ["false", "右のペインを表示（⌘⌥I）", "右のペインを表示（⌘⌥I）"], "閉じた絵でない");
  unmount(v);
  delete prefs.ui_viewer_side;
  await S.loadViewerSidePref();
  assert.equal(S.app.viewerSideOpen, true);
  tests++;
}

// ② ツールバーの右端のボタン = 開閉して覚える
{
  const v = await open();
  assert.ok(await waitFor(() => pane()), "ツールバーに右バーの開閉ボタンが無い");
  assert.equal($(".v-toolbar > button:last-child"), pane(), "開閉ボタンがツールバーの右端でない");
  assert.deepEqual([pane().getAttribute("aria-pressed"), pane().title, pane().getAttribute("aria-label"), pane().classList.contains("tb-pane-off")], ["true", "右のペインを隠す（⌘⌥I）", "右のペインを隠す（⌘⌥I）", false], "開いた絵でない");
  pane().click();
  await settle();
  assert.deepEqual([side(), S.app.viewerSideOpen, prefs.ui_viewer_side], [null, false, "0"], "ボタンで閉じない / 覚えない");
  assert.deepEqual([pane().getAttribute("aria-pressed"), pane().title, pane().classList.contains("tb-pane-off")], ["false", "右のペインを表示（⌘⌥I）", true], "閉じた絵にならない");
  pane().click();
  await settle();
  assert.deepEqual([!!side(), S.app.viewerSideOpen, prefs.ui_viewer_side], [true, true, "1"], "ボタンで開き直さない / 覚えない");
  assert.deepEqual(activeSideTab(), ["注釈"], "開き直したら右バーのタブが変わった");
  unmount(v);
  tests++;
}

// ③ 閉じた状態で ⌘F / ⌕ = 開いて検索欄に focus・開いている間は従来どおり（検索 ⇄ 注釈）
{
  const v = await open();
  assert.ok(await waitFor(() => pane()));
  pane().click(); // 閉じる
  await settle();
  cmdF();
  await settle();
  assert.ok(side(), "閉じた状態で ⌘F を押しても右バーが開かない");
  assert.deepEqual([S.app.viewerSideOpen, prefs.ui_viewer_side], [true, "1"], "⌘F で開いたことを覚えない");
  assert.ok(activeSideTab()[0]?.includes("検索"), "⌘F で検索のタブにならない");
  assert.equal(document.activeElement, $(".v-side .sr-input"), "⌘F で開いても検索欄に focus が入らない");
  cmdF(); // 開いていて検索のタブ = 従来どおり注釈へ戻す（右バーは開いたまま）
  await settle();
  assert.deepEqual([!!side(), activeSideTab()], [true, ["注釈"]], "開いている間の ⌘F が従来どおり検索 → 注釈に戻さない");
  // 検索のタブのまま閉じる → ⌕ = 開いて検索欄に focus（見えていない検索を「閉じる」にしない）
  cmdF();
  await settle();
  pane().click();
  await settle();
  assert.equal(side(), null);
  $(".tb-search").click();
  await settle();
  assert.ok(side(), "閉じた状態で ⌕ を押しても右バーが開かない");
  assert.ok(activeSideTab()[0]?.includes("検索"), "⌕ で検索のタブにならない");
  assert.equal(document.activeElement, $(".v-side .sr-input"), "⌕ で開いても検索欄に focus が入らない");
  assert.ok($(".tb-search").classList.contains("active"), "検索が見えているのに ⌕ が押された絵でない");
  $(".tb-search").click(); // 開いていて検索のタブ = 従来どおり注釈へ
  await settle();
  assert.deepEqual([!!side(), activeSideTab(), $(".tb-search").classList.contains("active")], [true, ["注釈"], false], "開いている間の ⌕ が従来どおりでない");
  // 閉じている間は検索のタブでも ⌕ を押された絵にしない
  cmdF();
  await settle();
  pane().click();
  await settle();
  assert.equal($(".tb-search").classList.contains("active"), false, "右バーを閉じているのに ⌕ が押された絵");
  pane().click();
  await settle();
  unmount(v);
  tests++;
}

// ④ 隠れている（前面でない）ビューアは ⌘F で右バーを開かない（キーは前面のビューアのもの）
{
  const v = await open(false);
  await sleep(30);
  S.app.viewerSideOpen = false;
  await settle();
  cmdF();
  await settle();
  assert.deepEqual([side(), S.app.viewerSideOpen], [null, false], "隠れているビューアが ⌘F で右バーを開いた");
  S.app.viewerSideOpen = true;
  unmount(v);
  tests++;
}

// ⑤ 右バーの中に focus があるまま閉じる（ボタン・⌘⌥I = state の toggleViewerSide）= 本文（.pages）へ移す・閉じている間もタブの選択を覚える
{
  const v = await open();
  assert.ok(await waitFor(() => pane()));
  cmdF();
  await settle();
  assert.equal(document.activeElement, $(".v-side .sr-input"));
  pane().click();
  await settle();
  assert.equal(document.activeElement, $(".viewer-overlay .pages"), "右バーの中に focus があるまま閉じたら本文へ移らない（body へ落ちた）");
  S.toggleViewerSide(); // 開く（⌘⌥I と同じ経路）
  await settle();
  cmdF(); // 開いていて検索 → 注釈へ（focus は検索欄に残らない = 次で入れ直す）
  await settle();
  cmdF();
  await settle();
  assert.equal(document.activeElement, $(".v-side .sr-input"));
  S.toggleViewerSide(); // 閉じる（⌘⌥I と同じ経路）
  await settle();
  assert.equal(document.activeElement, $(".viewer-overlay .pages"), "⌘⌥I で閉じたら本文へ移らない");
  // 右バーの外に focus があるなら動かさない
  S.toggleViewerSide();
  await settle();
  const outside = document.createElement("input");
  document.body.append(outside);
  outside.focus();
  S.toggleViewerSide();
  await settle();
  assert.equal(document.activeElement, outside, "右バーの外の focus を本文へ動かした");
  outside.remove();
  // タブの記憶: [目次] を選んで閉じ、開き直すと [目次] のまま
  S.toggleViewerSide();
  await settle();
  [...document.querySelectorAll(".v-side .side-tabs button")].find((b) => b.textContent.trim() === "目次").click();
  await settle();
  pane().click();
  await settle();
  pane().click();
  await settle();
  assert.deepEqual(activeSideTab(), ["目次"], "閉じて開き直すと右バーのタブの選択を忘れた");
  unmount(v);
  tests++;
}

// ⑥ 注釈カードを編集中に閉じる: 開き直せば編集の続き・閉じている間の Esc は見えない編集を取り消さず、ビューアの Esc（タブを閉じる）になる・
// 開いている間の Esc は今どおり編集の取消（タブは閉じない）
{
  const v = await open();
  assert.ok(await waitFor(() => $(".v-side .ann button.edit")), "注釈カードが出ない");
  $(".v-side .ann button.edit").click(); // ✎
  await settle();
  assert.ok($(".v-side .ann.editing"), "✎ で編集にならない");
  pane().click();
  await settle();
  pane().click();
  await settle();
  assert.ok($(".v-side .ann.editing"), "閉じて開き直したら編集が解けた");
  pane().click();
  await settle();
  closed = 0;
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  await settle();
  assert.equal(closed, 1, "右バーを閉じている間の Esc を見えない編集の取消が吸った（ビューアの Esc にならない）");
  pane().click();
  await settle();
  assert.ok($(".v-side .ann.editing"), "閉じている間の Esc で見えない編集を取り消した");
  closed = 0;
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  await settle();
  assert.deepEqual([closed, !!$(".v-side .ann.editing")], [0, false], "開いている間の Esc が今どおり編集の取消にならない");
  unmount(v);
  tests++;
}

// pdf.js の開き方 = viewer/pdfdoc.ts の openPdf を通る: この読み手の読み方（attachment_data の全量 = data）と、本棚の読み手と
// 共通の補助データ 4 つの URL・useWorkerFetch: false・enableXfa: false・worker（無いと字や図が黙って消える）
{
  pdfOpts.length = 0;
  const v = await open();
  await waitFor(() => pdfOpts.length);
  const PJ = await import("pdfjs-dist");
  assert.equal(pdfOpts.length, 1, "getDocument を 1 回だけ呼ばない");
  const { data, ...rest } = pdfOpts[0];
  assert.ok(data instanceof Uint8Array && data.byteLength === 4, "data が attachment_data の Uint8Array でない");
  assert.deepEqual(rest, {
    enableXfa: false,
    cMapUrl: "http://localhost/pdfjs/cmaps/",
    standardFontDataUrl: "http://localhost/pdfjs/standard_fonts/",
    wasmUrl: "http://localhost/pdfjs/wasm/",
    iccUrl: "http://localhost/pdfjs/iccs/",
    useWorkerFetch: false,
  }, "文献の読み手の getDocument の引数が違う");
  assert.equal(PJ.GlobalWorkerOptions.workerSrc, "worker.js", "worker を設定しない");
  unmount(v);
  tests++;
}

// getDocument を呼ぶのは viewer/pdfdoc.ts だけ・2 つの読み手は openPdf を通る（片方だけが補助データを外した getDocument を持てない）
{
  const { readdirSync, readFileSync, statSync } = await import("node:fs");
  const src = new URL("../../", import.meta.url); // app/src/
  const files = [];
  const walk = (d) => {
    for (const n of readdirSync(d)) {
      const p = new URL(n, d);
      if (statSync(p).isDirectory()) walk(new URL(n + "/", d));
      else if (/\.(svelte|ts)$/.test(n) && !/\.test\./.test(n)) files.push(p);
    }
  };
  walk(src);
  const callers = files.filter((f) => /\bgetDocument\s*\(/.test(readFileSync(f, "utf8"))).map((f) => f.pathname.slice(src.pathname.length));
  assert.deepEqual(callers, ["lib/viewer/pdfdoc.ts"], "pdfdoc.ts の外で getDocument を呼んでいる");
  for (const f of ["lib/PdfViewer.svelte", "lib/shelf/ShelfViewer.svelte"]) {
    const s = readFileSync(new URL(f, src), "utf8");
    assert.match(s, /import \{ openPdf \} from "\.\.?\/viewer\/pdfdoc";/, `${f} が viewer/pdfdoc の openPdf を import しない`);
    assert.match(s, /loadingTask = openPdf\(\{/, `${f} が openPdf で開かない`);
    assert.doesNotMatch(s, /GlobalWorkerOptions\.|cMapUrl\s*:|useWorkerFetch\s*:\s*(?:true|false)\s*[,}]/, `${f} が pdf.js の設定を自分で持っている`);
  }
  tests++;
}

// ---------- ⑦〜⑩ 描画の後始末 ----------
/** getContext を呼ばれた canvas（⑭ = 生きている canvas の数） */
const made = [];
// ページごとの偽物: render を記録（finish で描き終わる・fail で失敗する・cancel は本物と同じく promise を RenderingCancelledException で reject）・cleanup を数える
// setTransform の倍率と、こちらから呼んだ setTransform / fillRect の順（その時の変換・fillStyle・引数）は canvas に覚えさせる（⑬）
dom.window.HTMLCanvasElement.prototype.getContext = function () {
  const canvas = this;
  if (!canvas.ops) made.push(canvas);
  canvas.ops ??= [];
  let cur = [1, 0, 0, 1, 0, 0];
  return {
    fillStyle: "#000000",
    setTransform(a, b, c, d, e, f) {
      canvas.xf = cur = [a, b, c, d, e, f];
      canvas.ops.push({ op: "setTransform", fillStyle: this.fillStyle });
    },
    fillRect(...args) {
      canvas.ops.push({ op: "fillRect", xf: cur, fillStyle: this.fillStyle, args });
    },
    measureText: (s) => ({ width: s.length * 5 }),
  };
};
let renders = [];
const drawPages = new Map();
/** ページごとの寸法（pt・既定 600 × 800）と getAnnotations の中身（⑫⑬）。annCalls = getAnnotations を呼ばれた回数 */
const spec = new Map();
const annCalls = new Map();
const drawPage = (n) => {
  if (!drawPages.has(n))
    drawPages.set(n, {
      rotate: 0,
      cleaned: 0,
      getViewport: ({ scale, rotation = 0 }) => {
        const [w, h] = spec.get(n)?.size ?? [600, 800];
        return { width: w * scale, height: h * scale, scale, rotation, transform: [scale, 0, 0, -scale, 0, h * scale], clone() { return this; } };
      },
      getAnnotations: async () => {
        annCalls.set(n, (annCalls.get(n) ?? 0) + 1);
        return spec.get(n)?.annots?.() ?? [];
      },
      streamTextContent: () => new ReadableStream({ start(c) { c.enqueue({ items: [], styles: {} }); c.close(); } }),
      getTextContent: async () => ({ items: [], styles: {} }),
      cleanup() {
        this.cleaned++;
        return true;
      },
      render({ viewport }) {
        const task = { n, scale: viewport.scale, cancelled: 0 };
        task.promise = new Promise((ok, no) => {
          task.finish = ok;
          task.fail = no;
          task.cancel = () => {
            task.cancelled++;
            no(Object.assign(new Error(`Rendering cancelled, page ${n}`), { name: "RenderingCancelledException" }));
          };
        });
        task.promise.catch(() => {});
        renders.push(task);
        return task;
      },
    });
  return drawPages.get(n);
};
const defaultPdf = globalThis.__pdf;
async function openDrawn(numPages = 4) {
  renders = [];
  drawPages.clear();
  ios.length = 0;
  globalThis.__pdf = () => ({ promise: Promise.resolve({ numPages, getPage: async (n) => drawPage(n), getOutline: async () => null, destroy: async () => {} }), destroy: async () => {} });
  const v = await open();
  assert.ok(await waitFor(() => pageEl(numPages)), "ページの枠が出ない");
  await settle();
  return v;
}
const pageEl = (n) => $(`.viewer-overlay .pdfpage[data-page="${n}"]`);
const observer = (prefix) => ios.filter((o) => !o.off && o.margin.startsWith(prefix)).at(-1);
/** 本文のページ n を描画帯と保持帯へ出し入れする */
const band = (n, on) => {
  const e = [{ target: pageEl(n), isIntersecting: on }];
  observer("2600px").f(e);
  observer("1500px").f(e);
};
/** 本文のページ n を描き終えるまで進め、枠の canvas を返す */
async function drawn(n) {
  band(n, true);
  assert.ok(await waitFor(() => renders.find((t) => t.n === n && !t.done)), `ページ ${n} の render を頼まない`);
  const task = renders.find((t) => t.n === n && !t.done);
  task.done = true;
  task.finish();
  assert.ok(await waitFor(() => pageEl(n).querySelector("canvas")), `ページ ${n} の canvas が枠に入らない`);
  await settle();
  return pageEl(n).querySelector("canvas");
}

// ⑦ 保持帯を出たページ = canvas の bitmap を返して page.cleanup（1 回）
{
  const v = await openDrawn();
  const canvas = await drawn(1);
  assert.ok(canvas.width > 0 && canvas.height > 0, "canvas に寸法が無い");
  band(1, false);
  await settle();
  assert.equal(pageEl(1).children.length, 0, "保持帯を出たページの中身が残った");
  assert.deepEqual([canvas.width, canvas.height], [0, 0], "保持帯を出たページの canvas の bitmap を返さない");
  await waitFor(() => drawPage(1).cleaned);
  assert.equal(drawPage(1).cleaned, 1, "保持帯を出たページの page.cleanup が 1 回でない");
  unmount(v);
  tests++;
}

// ⑧ ズーム（全ページの描き直し）= 古い canvas の bitmap は返すが page.cleanup はしない（描画命令を取り直させない）
{
  const v = await openDrawn();
  const canvas = await drawn(1);
  window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "=", bubbles: true, cancelable: true }));
  await settle();
  assert.deepEqual([canvas.width, canvas.height], [0, 0], "ズームで捨てた canvas の bitmap を返さない");
  assert.ok(await waitFor(() => renders.filter((t) => t.n === 1).length === 2), "ズームの後にページ 1 を描き直さない");
  await sleep(20);
  assert.equal(drawPage(1).cleaned, 0, "ズームの描き直しで page.cleanup を呼んだ");
  unmount(v);
  tests++;
}

// ⑨ ページ（サムネイル）のタブを外す = 描きかけを打ち切る・待ちは描かない・描いた canvas の bitmap を返す・「×」も console.error も出ない
{
  const v = await openDrawn();
  [...document.querySelectorAll(".v-side .side-tabs button")].find((b) => b.textContent.trim().startsWith("ページ")).click();
  await settle();
  const thumbs = observer("400px");
  assert.ok(thumbs, "サムネイルの IntersectionObserver が無い");
  const th = (n) => $(`.v-side .th[data-page="${n}"]`);
  thumbs.f([1, 2, 3].map((n) => ({ target: th(n), isIntersecting: true })));
  assert.ok(await waitFor(() => renders.length === 1), "サムネイルの render を頼まない");
  renders[0].finish();
  assert.ok(await waitFor(() => th(1).querySelector("canvas")), "サムネイルが描けない");
  const done = th(1).querySelector("canvas");
  assert.ok(await waitFor(() => renders.length === 2), "次のサムネイルを頼まない");
  const holder2 = th(2).querySelector(".th-canvas");
  const errors = [];
  const realError = console.error;
  console.error = (...a) => errors.push(a);
  try {
    [...document.querySelectorAll(".v-side .side-tabs button")].find((b) => b.textContent.trim() === "目次").click();
    await settle();
    await sleep(20);
  } finally {
    console.error = realError;
  }
  assert.equal(renders[1].cancelled, 1, "タブを外しても描きかけのサムネイルを打ち切らない");
  assert.deepEqual(renders.map((t) => t.n), [1, 2], "タブを外した後に待ちのサムネイルを描いた");
  assert.deepEqual([done.width, done.height], [0, 0], "タブを外しても描いたサムネイルの bitmap を返さない");
  assert.notEqual(holder2.textContent, "×", "打ち切ったサムネイルに「×」を出した");
  assert.deepEqual(errors, [], "打ち切ったサムネイルを console.error に出した");
  assert.equal(thumbs.off, true, "タブを外しても IntersectionObserver を外さない");
  unmount(v);
  tests++;
}

// ⑩ テキスト層の 8 秒の上限: 間に合えばタイマーを外す・切ったら TextLayer を cancel（遅れて終わった層が手組みの層へ足さない）
{
  const realSet = globalThis.setTimeout;
  const realClear = globalThis.clearTimeout;
  const limits = [];
  const cleared = new Set();
  let shorten = false;
  globalThis.setTimeout = (f, ms, ...a) => {
    if (ms !== 8000) return realSet(f, ms, ...a);
    const id = realSet(f, shorten ? 1 : ms, ...a);
    limits.push(id);
    return id;
  };
  globalThis.clearTimeout = (id) => {
    cleared.add(id);
    return realClear(id);
  };
  globalThis.__tls = [];
  try {
    // 間に合った = 上限のタイマーは外れている
    let v = await openDrawn();
    await drawn(1);
    assert.equal(globalThis.__tls.length, 1, "TextLayer を作らない");
    assert.equal(limits.length, 1, "テキスト層の上限のタイマーが無い");
    assert.ok(cleared.has(limits[0]), "間に合ったテキスト層の上限のタイマーが残った");
    assert.equal(globalThis.__tls[0].cancelled, 0, "間に合ったテキスト層を cancel した");
    unmount(v);
    // 8 秒で切る = TextLayer.cancel が 1 回
    globalThis.__tls = [];
    globalThis.__tlHang = true;
    shorten = true;
    v = await openDrawn();
    await drawn(1);
    assert.ok(await waitFor(() => globalThis.__tls[0]?.cancelled), "8 秒で切ったテキスト層を cancel しない");
    assert.equal(globalThis.__tls[0].cancelled, 1, "8 秒で切ったテキスト層の cancel が 1 回でない");
    unmount(v);
  } finally {
    globalThis.setTimeout = realSet;
    globalThis.clearTimeout = realClear;
    delete globalThis.__tls;
    delete globalThis.__tlHang;
  }
  tests++;
}
// ⑪ ビューアを閉じる（unmount）= 描いたページの canvas の bitmap を返す・page.cleanup はしない（文書ごと破棄する）・console.error を出さない
{
  const v = await openDrawn();
  const canvas = await drawn(1);
  assert.ok(canvas.width > 0 && canvas.height > 0, "canvas に寸法が無い");
  const errors = [];
  const realError = console.error;
  console.error = (...a) => errors.push(a);
  try {
    unmount(v);
    await settle();
    await sleep(20);
  } finally {
    console.error = realError;
  }
  assert.deepEqual([canvas.width, canvas.height], [0, 0], "ビューアを閉じても描いたページの canvas の bitmap を返さない");
  assert.equal(drawPage(1).cleaned, 0, "ビューアを閉じるときにページごとの page.cleanup を呼んだ");
  assert.deepEqual(errors, [], "ビューアを閉じるときに console.error を出した");
  tests++;
}
const zoomIn = () => window.dispatchEvent(new KeyboardEvent("keydown", { metaKey: true, key: "=", bubbles: true, cancelable: true }));
/** 頁 ns の render を k 回目まで描き終える（同時 2 枚の待ちがあるので頁の順に） */
async function finishRenders(ns, k) {
  for (const n of ns) {
    assert.ok(await waitFor(() => renders.filter((t) => t.n === n).length >= k), `ページ ${n} の ${k} 回目の render を頼まない`);
    for (const t of renders.filter((t) => t.n === n && !t.done)) {
      t.done = true;
      t.finish();
    }
  }
  await settle();
}
const sideText = () => $(".v-side")?.textContent ?? "";

// ⑫ 埋め込み注釈は頁ごとに 1 回（右バーの一覧の読み・頁の注釈の層・ズームの描き直しが同じ読みを使う）・失敗した頁は次に取り直す・共有の注釈を書き換えない
{
  const deepFreeze = (o) => {
    for (const x of Object.values(o)) if (x && typeof x === "object") deepFreeze(x);
    return Object.freeze(o);
  };
  /** 頁 n の注釈 = ハイライト 1 件（凍らせる = 読み手が書き換えると strict mode の例外 = 診断に出る） */
  const shared = new Map();
  const hl = (n) => {
    if (!shared.has(n))
      shared.set(n, deepFreeze([{ id: `${n}0R`, subtype: "Highlight", annotationType: 9, annotationFlags: 4, rect: [10, 10, 100, 30], quadPoints: [10, 30, 100, 30, 10, 10, 100, 10], color: [255, 255, 0], contentsObj: { str: `p${n} のコメント`, dir: "ltr" }, titleObj: { str: "著者", dir: "ltr" }, contents: `p${n} のコメント`, hasAppearance: true }]));
    return shared.get(n);
  };
  const all = [1, 2, 3, 4];
  globalThis.__annLayers = [];
  try {
    // 失敗なし: 読込（右バーの一覧）+ 4 頁の描画 + ズームの描き直し
    annCalls.clear();
    spec.clear();
    for (const n of all) spec.set(n, { annots: () => hl(n) });
    let v = await openDrawn();
    assert.ok(await waitFor(() => document.querySelectorAll(".v-side .embedded-card").length === 4), "右バーに埋め込み注釈が 4 件出ない");
    for (const n of all) await drawn(n);
    const layered = () => all.every((n) => pageEl(n).querySelector(".embedded-annotation-layer"));
    assert.ok(await waitFor(layered), "描いた頁に注釈の層が出ない");
    zoomIn();
    await settle();
    await finishRenders(all, 2);
    assert.ok(await waitFor(layered), "ズームで描き直した頁に注釈の層が出ない");
    assert.deepEqual(all.map((n) => annCalls.get(n)), [1, 1, 1, 1], "読込 + 全頁の描画 + ズームの後も getAnnotations が頁ごとに 1 回でない");
    assert.doesNotMatch(sideText(), /PDF 内注釈の読込に失敗/, "共有の注釈を読み手が書き換えた（凍らせた注釈で例外）");
    assert.equal(globalThis.__annLayers.length, 8, "注釈の層を描いた回数が 8（4 頁 × 2）でない");
    for (const a of globalThis.__annLayers) {
      assert.equal(a.length, 1);
      assert.ok(![...shared.values()].some((s) => s.includes(a[0])), "注釈の層に共有の注釈をそのまま渡した（浅い写しでない）");
      assert.equal(a[0].contentsObj.str, "", "注釈の層にコメントの文を渡した");
    }
    unmount(v);

    // 頁 2 だけ 1 回目の getAnnotations が失敗する: 一覧の読みは今どおり止まって診断を出す・頁 2 を描くときに取り直す・取り直した後は使い回す
    annCalls.clear();
    spec.clear();
    let fail = 1;
    for (const n of all) spec.set(n, { annots: () => hl(n) });
    spec.set(2, { annots: () => { if (fail-- > 0) throw new Error("壊れた注釈"); return hl(2); } });
    v = await openDrawn();
    assert.ok(await waitFor(() => /PDF 内注釈の読込に失敗: Error: 壊れた注釈/.test(sideText())), "一覧の読みの失敗を右バーに出さない");
    assert.equal(annCalls.get(2), 1);
    for (const n of [1, 2, 3]) await drawn(n);
    assert.ok(await waitFor(() => [1, 2, 3].every((n) => pageEl(n).querySelector(".embedded-annotation-layer"))), "失敗した頁を描くときに注釈を取り直さない（注釈の層が出ない）");
    zoomIn();
    await settle();
    await finishRenders([1, 2, 3], 2);
    assert.ok(await waitFor(() => [1, 2, 3].every((n) => pageEl(n).querySelector(".embedded-annotation-layer"))), "ズームで描き直した頁に注釈の層が出ない");
    assert.deepEqual(all.map((n) => annCalls.get(n)), [1, 2, 1, undefined], "失敗した頁だけを 1 回取り直す（ほかの頁は 1 回・描いていない頁は 0 回）でない");
    unmount(v);
  } finally {
    delete globalThis.__annLayers;
    spec.clear();
  }
  tests++;
}

// ⑬ 大きい頁の canvas = 総ピクセル 2^25 以下・CSS の寸法は上限なしのときと同じ・setTransform の倍率が canvas の実寸と合う・普通の頁は dpr のまま
{
  const realDpr = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
  Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true, writable: true });
  try {
    spec.clear();
    spec.set(2, { size: [20000, 30000] }); // ポスター大
    spec.set(3, { size: [600, 100000] }); // 細長い頁
    const v = await openDrawn();
    zoomIn(); // 倍率を決める（jsdom の枠は幅 0 = 自動の倍率は小さい → 1 段で 50%）
    await settle();
    const scale = Number(pageEl(1).style.getPropertyValue("--total-scale-factor"));
    assert.equal(scale, 0.5, "1 段のズームで 50% にならない");
    for (const n of [1, 2, 3]) {
      const canvas = await drawn(n);
      const [w, h] = spec.get(n)?.size ?? [600, 800];
      const cssW = w * scale;
      const cssH = h * scale;
      assert.deepEqual([canvas.style.width, canvas.style.height], [`${cssW}px`, `${cssH}px`], `ページ ${n} の canvas の CSS の寸法が変わった`);
      assert.deepEqual([pageEl(n).style.width, pageEl(n).style.height], [`${cssW}px`, `${cssH}px`], `ページ ${n} の枠の CSS の寸法が変わった`);
      assert.ok(canvas.width * canvas.height <= 2 ** 25, `ページ ${n} の canvas が 2^25 を超えた: ${canvas.width}×${canvas.height}`);
      assert.ok(canvas.width <= 32767 && canvas.height <= 32767, `ページ ${n} の canvas の 1 辺が 32767 を超えた: ${canvas.width}×${canvas.height}`);
      const [a, b, c, d, e, f] = canvas.xf;
      assert.deepEqual([b, c, e, f, a === d], [0, 0, 0, 0, true], `ページ ${n} の setTransform が等倍の拡大でない`);
      assert.deepEqual([Math.floor(cssW * a), Math.floor(cssH * d)], [canvas.width, canvas.height], `ページ ${n} の setTransform の倍率が canvas の実寸と合わない`);
      const fills = canvas.ops.filter((o) => o.op === "fillRect");
      if (n === 1) {
        assert.deepEqual([canvas.width, canvas.height, a], [600, 800, 2], "普通の頁の canvas が dpr 2 のままでない");
        assert.equal(fills.length, 0, "倍率 1 以上の頁をこちらから塗った");
      } else {
        assert.ok(a < 2, `大きい頁 ${n} の倍率が dpr のまま`);
        assert.ok(a < 1, `大きい頁 ${n} の倍率が 1 未満でない（試験の前提）`);
        // 倍率 1 未満 = pdf.js の白い下塗りは変換のまま塗る = 左上しか覆わない → 先に恒等変換のまま全面を白で塗る
        assert.equal(fills.length, 1, `倍率 1 未満の頁 ${n} を先に全面の白で塗らない（fillRect ${fills.length} 回）`);
        assert.deepEqual(canvas.ops[0], { op: "fillRect", xf: [1, 0, 0, 1, 0, 0], fillStyle: "#fff", args: [0, 0, canvas.width, canvas.height] }, `頁 ${n} の白の下塗りが setTransform の前に恒等変換で全面でない`);
        assert.deepEqual(canvas.ops[1], { op: "setTransform", fillStyle: "#000000" }, `頁 ${n} の下塗りの後に fillStyle を戻さない`);
      }
    }
    unmount(v);
  } finally {
    if (realDpr) Object.defineProperty(window, "devicePixelRatio", realDpr);
    else delete window.devicePixelRatio;
    spec.clear();
  }
  tests++;
}
// ---------- ⑭ サムネイル ----------
const th = (n) => $(`.v-side .th[data-page="${n}"]`);
const thCanvas = (n) => th(n)?.querySelector(".th-canvas canvas") ?? null;
/** サムネイルの canvas で bitmap を返していない物（本文の canvas・文字の幅を測る canvas は数えない） */
const liveThumbs = () => made.filter((c) => c.width > 0 && c.style.width === "150px").length;
/** count 頁の文書を開いてページのタブへ。draw = 描画帯の IO・keep = 保持帯の IO（ページ n の出入りを 1 つずつ知らせる） */
async function openThumbs(count) {
  const v = await openDrawn(count);
  [...document.querySelectorAll(".v-side .side-tabs button")].find((b) => b.textContent.trim().startsWith("ページ")).click();
  await settle();
  const draw = observer("400px");
  const keep = observer("1200px");
  assert.ok(draw, "サムネイルの描画帯の IntersectionObserver が無い");
  assert.ok(keep, "サムネイルの保持帯（1200px）の IntersectionObserver が無い");
  const all = [...document.querySelectorAll(".v-side .th")];
  assert.equal(all.length, count);
  assert.ok(all.every((el) => draw.targets?.has(el) && keep.targets?.has(el)), "サムネイルの枠を 2 つの IO で見ていない");
  const say = (o, ns, on) => o.f(ns.map((n) => ({ target: th(n), isIntersecting: on })));
  return { v, draw: (ns, on) => say(draw, ns, on), keep: (ns, on) => say(keep, ns, on), drawIO: draw, keepIO: keep };
}
const thumbRenders = () => renders.filter((t) => t.scale === 0.25); // サムネイル = 幅 150 / 600
/** 描きかけのサムネイル（1 枚まで）を描き終える */
async function finishThumb() {
  assert.ok(await waitFor(() => thumbRenders().some((t) => !t.done)), "描きかけのサムネイルが無い");
  const t = thumbRenders().find((t) => !t.done);
  t.done = true;
  t.finish();
  await settle();
  return t.n;
}

// ⑭-1 速く送る: 描画帯を出たページは待ちから外す = 通り過ぎたページを描かない
{
  const T = await openThumbs(30);
  T.draw([1, 2, 3, 4, 5], true);
  assert.ok(await waitFor(() => thumbRenders().length === 1), "サムネイルを描き始めない");
  T.draw([1, 2, 3, 4, 5], false); // 1 を描いている間に送った
  T.draw([26, 27, 28, 29, 30], true);
  while (thumbRenders().some((t) => !t.done) || thumbRenders().length < 6) {
    if (thumbRenders().length > 6) break;
    await finishThumb();
  }
  await sleep(20);
  assert.deepEqual(thumbRenders().map((t) => t.n), [1, 26, 27, 28, 29, 30], "速く送ったら通り過ぎたページ（2〜5）を描いた");
  unmount(T.v);
  tests++;
}

// ⑭-2 見えている所に近い順（同じ距離なら先に入った方）
{
  const T = await openThumbs(12);
  const scroller = $(".v-side .thumbs");
  // ページ n の枠 = 上から (n - 1) × 200px・高さ 200px。1000px 送ってある = 見えている所は 1000〜1400px（真ん中 1200px）= 画面上の位置で比べる
  scroller.getBoundingClientRect = () => ({ top: 0, bottom: 400, height: 400, left: 0, right: 300, width: 300 });
  Object.defineProperty(scroller, "clientHeight", { value: 400, configurable: true });
  for (let n = 1; n <= 12; n++) {
    const top = (n - 1) * 200 - 1000;
    th(n).getBoundingClientRect = () => ({ top, bottom: top + 200, height: 200, left: 0, right: 150, width: 150 });
  }
  T.draw([9, 7, 3, 6, 8], true); // 真ん中からの距離 = 9: 500・7: 100・3: 700・6: 100・8: 300（7 と 6 は同じ = 先に入った 7）
  for (let i = 0; i < 5; i++) await finishThumb();
  assert.deepEqual(thumbRenders().map((t) => t.n), [7, 6, 8, 9, 3], "見えている所に近い順に描かない（同じ距離は先に入った方）");
  unmount(T.v);
  tests++;
}

// ⑭-3 保持帯を出たページ = canvas を返して枠だけ（高さは同じ・cleanup も cancel もしない）・戻ると描き直す
{
  const T = await openThumbs(10);
  T.draw([1, 2], true);
  T.keep([1, 2, 3], true);
  await finishThumb();
  await finishThumb();
  const c1 = thCanvas(1);
  assert.ok(c1 && c1.width > 0, "ページ 1 のサムネイルが置かれない");
  const holder = th(1).querySelector(".th-canvas");
  const size = [holder.style.width, holder.style.height];
  T.draw([1], false);
  await settle();
  assert.equal(thCanvas(1), c1, "描画帯を出ただけ（保持帯の中）で canvas を外した");
  T.keep([1], false);
  await settle();
  assert.deepEqual([c1.width, c1.height], [0, 0], "保持帯を出たページの canvas の bitmap を返さない");
  assert.deepEqual([thCanvas(1), holder.childNodes.length, th(1).classList.contains("placeholder")], [null, 0, true], "保持帯を出たページが枠だけ（placeholder）に戻らない");
  assert.deepEqual([holder.style.width, holder.style.height], size, "保持帯を出たページの枠の寸法が変わった");
  assert.equal(drawPage(1).cleaned, 0, "保持帯を出たサムネイルで page.cleanup を呼んだ");
  assert.equal(thumbRenders().filter((t) => t.cancelled).length, 0, "保持帯を出たサムネイルで cancel を呼んだ");
  T.keep([1], true);
  T.draw([1], true);
  assert.equal(await finishThumb(), 1, "戻ったページを描き直さない");
  assert.equal(thumbRenders().filter((t) => t.n === 1).length, 2);
  assert.ok(thCanvas(1)?.width > 0 && !th(1).classList.contains("placeholder"), "描き直したサムネイルが置かれない");
  unmount(T.v);
  tests++;
}

// ⑭-4 描きかけで両方の帯を出たページは置かない（bitmap を返す）・描画帯だけを出たページは置く・保持帯の IO が知らせる前に描き終えたページは置く
{
  const T = await openThumbs(10);
  T.draw([3, 4], true);
  T.keep([3, 4], true);
  assert.ok(await waitFor(() => thumbRenders().length === 1));
  const before = made.length;
  T.draw([3], false);
  T.keep([3], false);
  assert.equal(await finishThumb(), 3);
  const c3 = made.slice(before - 1).find((c) => c.style.width === "150px" && !c.isConnected);
  assert.deepEqual([thCanvas(3), th(3).classList.contains("placeholder")], [null, true], "描きかけで両方の帯を出たページを置いた");
  assert.ok(c3 && c3.width === 0, "描きかけで両方の帯を出たページの canvas の bitmap を返さない");
  assert.equal(thumbRenders()[0].cancelled, 0, "帯を出た描きかけを cancel した（描き終えてから捨てる）");
  // 4 = 描いている間に描画帯だけを出た（保持帯の中）→ 置く
  assert.ok(await waitFor(() => thumbRenders().length === 2));
  T.draw([4], false);
  assert.equal(await finishThumb(), 4);
  assert.ok(thCanvas(4)?.width > 0, "描画帯だけを出た描きかけのページを置かない");
  // 5 = 保持帯の IO がまだ知らせていない（描画帯を出ても外と見なさない）→ 置く
  T.draw([5], true);
  assert.ok(await waitFor(() => thumbRenders().length === 3));
  T.draw([5], false);
  assert.equal(await finishThumb(), 5);
  assert.ok(thCanvas(5)?.width > 0, "保持帯の IO が知らせる前に描き終えたページを置かない");
  // 描きかけのページが描画帯を出て戻っても二重に描かない
  T.draw([6], true);
  assert.ok(await waitFor(() => thumbRenders().length === 4));
  T.draw([6], false);
  T.draw([6], true);
  assert.equal(await finishThumb(), 6);
  await sleep(20);
  assert.equal(thumbRenders().filter((t) => t.n === 6).length, 1, "描きかけで描画帯を出て戻ったページを二重に描いた");
  unmount(T.v);
  tests++;
}

// ⑭-5 打ち切り以外の失敗（「×」）= canvas を返す・保持帯を出れば枠だけに戻り、戻れば描き直す
{
  const T = await openThumbs(10);
  const errors = [];
  const realError = console.error;
  console.error = (...a) => errors.push(a);
  try {
    const before = made.length;
    T.draw([2], true);
    T.keep([2], true);
    assert.ok(await waitFor(() => thumbRenders().length === 1));
    thumbRenders()[0].done = true;
    thumbRenders()[0].fail(new Error("壊れた頁"));
    await settle();
    const c = made.slice(before).find((c) => c.style.width === "150px");
    assert.equal(th(2).querySelector(".th-canvas").textContent, "×", "失敗したサムネイルに「×」を出さない");
    assert.ok(c && c.width === 0 && c.height === 0, "失敗したサムネイルの canvas の bitmap を返さない");
    assert.equal(errors.length, 1, "失敗したサムネイルを console.error に 1 回出さない");
    T.draw([2], false);
    T.keep([2], false);
    await settle();
    assert.deepEqual([th(2).querySelector(".th-canvas").textContent, th(2).classList.contains("placeholder")], ["", true], "保持帯を出た「×」のページが枠だけに戻らない");
    T.keep([2], true);
    T.draw([2], true);
    assert.equal(await finishThumb(), 2, "戻った「×」のページを描き直さない");
    assert.ok(thCanvas(2)?.width > 0, "描き直した「×」のページが置かれない");
  } finally {
    console.error = realError;
  }
  unmount(T.v);
  tests++;
}

// ⑭-7 本文の頁が変わる・言語を切り替える = サムネイルの 2 つの IO は外れない（枠を組むのは scroller と文書が揃った 1 回だけ）・その後の知らせで描いて返す
{
  const T = await openThumbs(10);
  for (let n = 1; n <= 10; n++) pageEl(n).getBoundingClientRect = () => ({ top: (n - 3) * 1000, bottom: (n - 3) * 1000, height: 0, left: 0, right: 0, width: 0 });
  $(".viewer-overlay .pages").dispatchEvent(new Event("scroll"));
  assert.ok(await waitFor(() => th(3).classList.contains("active")), "前提: 本文の頁が 3 にならない（サムネイルの強調が移らない）");
  await settle();
  assert.deepEqual([!!T.drawIO.off, !!T.keepIO.off], [false, false], "本文の頁が変わったらサムネイルの IO が外れた");
  const I = await import("../i18n.svelte.ts");
  I.setLang("en");
  await settle();
  assert.ok(th(3).title.startsWith("Page"), "前提: 言語を切り替えてもサムネイルの title が変わらない");
  I.setLang("ja");
  await settle();
  assert.deepEqual([!!T.drawIO.off, !!T.keepIO.off], [false, false], "言語を切り替えたらサムネイルの IO が外れた");
  assert.equal(document.querySelectorAll(".v-side .th").length, 10, "枠を組み直した");
  T.draw([5], true);
  T.keep([5], true);
  assert.equal(await finishThumb(), 5, "本文の頁が変わった後の知らせでサムネイルを描かない");
  const c5 = thCanvas(5);
  assert.ok(c5?.width > 0, "本文の頁が変わった後に描いたサムネイルが置かれない");
  T.draw([5], false);
  T.keep([5], false);
  await settle();
  assert.deepEqual([c5.width, c5.height, thCanvas(5)], [0, 0, null], "本文の頁が変わった後に保持帯を出たサムネイルの canvas を返さない");
  unmount(T.v);
  tests++;
}

// ⑭-8 保持帯の 1 回の callback に同じ枠の [出た, 入った] が積まれる: 待ちのページも置いたページも描画帯の中なら描く（二重には描かない・返した canvas は 0×0）
{
  const T = await openThumbs(10);
  const keepRaw = (list) => T.keepIO.f(list.map(([n, on]) => ({ target: th(n), isIntersecting: on })));
  T.keep([2, 3], true);
  T.draw([2, 3], true); // 2 を描いている間 3 は待ち
  assert.ok(await waitFor(() => thumbRenders().length === 1));
  keepRaw([[3, false], [3, true]]);
  assert.equal(await finishThumb(), 2);
  assert.ok(await waitFor(() => thumbRenders().some((t) => t.n === 3)), "保持帯の 1 回の callback の [出た, 入った] で描画帯の中の待ちのページが落ちた");
  assert.equal(await finishThumb(), 3);
  const c2 = thCanvas(2);
  assert.ok(c2?.width > 0 && thCanvas(3)?.width > 0, "前提: 2・3 が置かれない");
  keepRaw([[2, false], [2, true]]); // 置いたページ = 一度返して描き直す
  assert.deepEqual([c2.width, c2.height], [0, 0], "保持帯を出た（同じ callback で戻った）ページの canvas を返さない");
  assert.ok(await waitFor(() => thumbRenders().filter((t) => t.n === 2).length === 2), "保持帯の 1 回の callback の [出た, 入った] で描画帯の中の置いたページを描き直さない");
  assert.equal(await finishThumb(), 2);
  await sleep(20);
  assert.ok(thCanvas(2)?.width > 0 && !th(2).classList.contains("placeholder"), "描き直したページが置かれない");
  assert.deepEqual([thumbRenders().filter((t) => t.n === 2).length, thumbRenders().filter((t) => t.n === 3).length], [2, 1], "[出た, 入った] の後に二重に描いた");
  assert.equal(th(2).querySelectorAll("canvas").length, 1, "1 つの枠に canvas が 2 枚");
  unmount(T.v);
  tests++;
}

// ⑭-9 描きかけのページに保持帯の「出た」が来る = 触らない（描き終えた時に見る）。「×」を描き直している途中でも:
// 両方の帯を出たまま描き終える = 置かない・canvas は 0×0 / 描き終える前に両方の帯へ戻る = 置く・二重に描かない
{
  const T = await openThumbs(10);
  const errors = [];
  const realError = console.error;
  console.error = (...a) => errors.push(a);
  try {
    // 2 を「×」にして、描画帯を出入りして描き直させる
    T.keep([2, 4], true);
    T.draw([2], true);
    assert.ok(await waitFor(() => thumbRenders().length === 1));
    thumbRenders()[0].done = true;
    thumbRenders()[0].fail(new Error("壊れた頁"));
    await settle();
    assert.equal(th(2).querySelector(".th-canvas").textContent, "×");
    T.draw([2], false);
    T.draw([2], true);
    assert.ok(await waitFor(() => thumbRenders().length === 2), "前提: 「×」のページを描き直さない");
    // 描き直しの途中で両方の帯を出て、描き終える前に戻る
    T.draw([2], false);
    T.keep([2], false);
    T.keep([2], true);
    T.draw([2], true);
    assert.equal(await finishThumb(), 2);
    await sleep(20);
    assert.equal(thumbRenders().filter((t) => t.n === 2).length, 2, "描きかけで保持帯を出て戻ったページを二重に描いた");
    assert.ok(thCanvas(2)?.width > 0 && th(2).querySelectorAll("canvas").length === 1, "描きかけで保持帯を出て戻ったページが置かれない");
    // 4 = 描きかけで両方の帯を出たまま描き終える = 置かない
    const before = made.length;
    T.draw([4], true);
    assert.ok(await waitFor(() => thumbRenders().length === 3));
    T.draw([4], false);
    T.keep([4], false);
    assert.equal(await finishThumb(), 4);
    const c4 = made.slice(before).find((c) => c.style.width === "150px");
    assert.deepEqual([thCanvas(4), c4?.width, c4?.height], [null, 0, 0], "描きかけで保持帯を出たページを置いた / canvas を返さない");
  } finally {
    console.error = realError;
  }
  unmount(T.v);
  tests++;
}

// ⑭-6 300 頁を端まで速く送る（1 段ごとに描画帯 6 枚・保持帯 14 枚が 3 頁ずつ下へ・描きかけは 1 段に 1 枚だけ描き終わる）:
// 生きている canvas は保持帯の枚数 + 描きかけ 1 枚まで・render は 300 頁に収まる。unmount で IO を 2 つとも外し canvas を全部返す
{
  const N = 300;
  const T = await openThumbs(N);
  const drawSet = (k) => new Set(Array.from({ length: 6 }, (_, i) => k + i).filter((n) => n >= 1 && n <= N));
  const keepSet = (k) => new Set(Array.from({ length: 14 }, (_, i) => k - 4 + i).filter((n) => n >= 1 && n <= N));
  let d0 = new Set();
  let k0 = new Set();
  let maxLive = 0;
  for (let k = 1; k <= N - 5; k += 3) {
    const d1 = drawSet(k);
    const k1 = keepSet(k);
    T.keep([...k1].filter((n) => !k0.has(n)), true);
    T.draw([...d1].filter((n) => !d0.has(n)), true);
    T.draw([...d0].filter((n) => !d1.has(n)), false);
    T.keep([...k0].filter((n) => !k1.has(n)), false);
    d0 = d1;
    k0 = k1;
    await Promise.resolve();
    const t = thumbRenders().find((t) => !t.done);
    if (t) {
      t.done = true;
      t.finish();
    }
    await sleep(0);
    maxLive = Math.max(maxLive, liveThumbs());
  }
  for (let i = 0; i < N && thumbRenders().some((t) => !t.done); i++) await finishThumb(); // 待ちを描き切る
  await settle();
  maxLive = Math.max(maxLive, liveThumbs());
  globalThis.__thumbStats = { renders: thumbRenders().length, maxLive };
  assert.ok(maxLive <= 15, `端まで送ったら生きているサムネイルの canvas が保持帯の枚数 + 1 を超えた: ${maxLive}`);
  assert.ok(thumbRenders().length <= N / 2, `速く送ったら通り過ぎたページも描いた（render ${thumbRenders().length} 回）`);
  unmount(T.v);
  await settle();
  assert.deepEqual([T.drawIO.off, T.keepIO.off], [true, true], "unmount でサムネイルの IO を 2 つとも外さない");
  assert.equal(liveThumbs(), 0, "unmount でサムネイルの canvas を全部返さない");
  tests++;
}
globalThis.__pdf = defaultPdf;

console.log(`pdf viewer side: ok (${tests} tests)`, globalThis.__thumbStats ?? "");
process.exit(0);
