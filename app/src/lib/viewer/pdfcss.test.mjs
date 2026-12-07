/* pdf.js の層の CSS（viewer/pdf-layers.css）の試験（node app/src/lib/viewer/pdfcss.test.mjs・依存なし）。
   pdf.js の web/pdf_viewer.css の全体は読まない（800 余りの規則が画面の全体に効く・素の .sidebar ほか）。代わりに、このアプリが描く層
   （文字の層・埋め込み注釈の層・回転）に要る規則だけを上流から逐語で写した抜粋を読む。確かめること:
   ① 抜粋の（選択子・宣言）がすべて上流に在り、上流と同じ順・写した規則は宣言を抜かない（注釈の層の本体だけは配置の 6 宣言）・
      選択子の一覧が決めた物と同じ（入れ子は括弧を数えて展開して比べる）
   ② 頭の著作権表示が上流と同じ・頭に書いた版 = 入っている pdfjs-dist の版（版を上げたら写し直す）
   ③ 抜粋と pdf.mjs の setLayerDimensions（文字の層の寸法）が読む var(--x) は、抜粋の中で宣言するか、PdfViewer と ShelfViewer の両方が setProperty で決める
   ④ 一番外の選択子は .textLayer・.annotationLayer・[data-main-rotation= だけ（ほかの物に効かない・@ の規則なし）
   ⑤ app/src と app/harness に pdfjs-dist/web/pdf_viewer.css の import が無い・2 つのビューアは抜粋を読む */
import assert from "node:assert/strict";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const APP = new URL("../../../", import.meta.url);
const read = (u) => readFileSync(u, "utf8");
const MINE_URL = new URL("./pdf-layers.css", import.meta.url);
assert.ok(existsSync(MINE_URL), "app/src/lib/viewer/pdf-layers.css が無い");
const MINE = read(MINE_URL);
const UPSTREAM = read(new URL("node_modules/pdfjs-dist/web/pdf_viewer.css", APP));
const PKG = JSON.parse(read(new URL("node_modules/pdfjs-dist/package.json", APP)));
const PDF_MJS = read(new URL("node_modules/pdfjs-dist/" + PKG.main, APP));
const PDF_VIEWER = read(new URL("src/lib/PdfViewer.svelte", APP));
const SHELF_VIEWER = read(new URL("src/lib/shelf/ShelfViewer.svelte", APP));

let n = 0;
function test(name, fn) {
  try {
    fn();
    n++;
    console.log("ok", n, name);
  } catch (e) {
    console.log("FAIL", name);
    throw e;
  }
}

const norm = (s) => s.replace(/\s+/g, " ").trim();

/** i から始まる引用符の終わりの次の位置 */
function skipQuote(s, i) {
  const q = s[i];
  let j = i + 1;
  while (j < s.length && s[j] !== q) j += s[j] === "\\" ? 2 : 1;
  return j + 1;
}

/** i から始まる ( … ) の終わりの次の位置（中の引用符と入れ子の括弧を数える） */
function skipParen(s, i) {
  let d = 0;
  let j = i;
  while (j < s.length) {
    const c = s[j];
    if (c === '"' || c === "'") {
      j = skipQuote(s, j);
      continue;
    }
    if (c === "(") d++;
    else if (c === ")" && --d === 0) return j + 1;
    j++;
  }
  return j;
}

/** 括弧と引用符の外の , で分ける */
function splitList(s) {
  const out = [];
  let seg = "";
  for (let i = 0; i < s.length; ) {
    const c = s[i];
    if (c === '"' || c === "'" || c === "(") {
      const j = c === "(" ? skipParen(s, i) : skipQuote(s, i);
      seg += s.slice(i, j);
      i = j;
      continue;
    }
    if (c === ",") {
      out.push(norm(seg));
      seg = "";
    } else seg += c;
    i++;
  }
  out.push(norm(seg));
  return out.filter(Boolean);
}

/** 入れ子の選択子を親に繋ぐ（& は親に置き換え・& の無い子は親の子孫）。親の一覧 × 子の一覧 */
function expand(parents, prelude) {
  const kids = splitList(prelude);
  if (!parents) return kids;
  const out = [];
  for (const p of parents) for (const k of kids) out.push(norm(k.includes("&") ? k.replaceAll("&", p) : `${p} ${k}`));
  return out;
}

/**
 * CSS を（@ の文脈・展開した選択子・宣言）の列にする。入れ子は括弧を数えて展開する（上流と抜粋を同じやり方で読む）。
 * 戻り値: pairs = 出てきた順の {ctx, sel, decl} / tops = 一番外の規則の頭（選択子の一覧か @ の規則）
 */
function parseCss(src) {
  const s = src.replace(/\/\*[^]*?\*\//g, "");
  const pairs = [];
  const tops = [];
  let i = 0;
  const block = (parents, ctx, depth) => {
    let seg = "";
    const decl = () => {
      const d = norm(seg);
      seg = "";
      if (!d) return;
      assert.ok(parents, `一番外に宣言がある: ${d}`);
      for (const sel of parents) pairs.push({ ctx: ctx.join(" "), sel, decl: d });
    };
    while (i < s.length) {
      const c = s[i];
      if (c === '"' || c === "'" || c === "(") {
        const j = c === "(" ? skipParen(s, i) : skipQuote(s, i);
        seg += s.slice(i, j);
        i = j;
        continue;
      }
      i++;
      if (c === "{") {
        const prelude = norm(seg);
        seg = "";
        if (depth === 0) tops.push(prelude);
        if (prelude.startsWith("@")) block(parents, [...ctx, prelude], depth + 1);
        else block(expand(parents, prelude), ctx, depth + 1);
      } else if (c === "}") {
        decl();
        return;
      } else if (c === ";") decl();
      else seg += c;
    }
    assert.equal(depth, 0, "括弧が閉じていない");
  };
  block(null, [], 0);
  return { pairs, tops };
}

const up = parseCss(UPSTREAM);
const mine = parseCss(MINE);
const key = (p) => `${p.ctx}\u0000${p.sel}\u0000${p.decl}`;
const show = (p) => `${p.ctx ? p.ctx + " " : ""}${p.sel} { ${p.decl} }`;

/** 写す規則（入れ子を展開した選択子）。文字の層・埋め込み注釈の層の配置と中身・回転 */
const ROT = ["90", "180", "270"];
const EXPECTED_SELECTORS = [
  ".textLayer",
  ".textLayer :is(span, br)",
  ".textLayer > :not(.markedContent)",
  ".textLayer .markedContent span:not(.markedContent)",
  ".textLayer .markedContent",
  ".textLayer ::selection",
  ".textLayer br::selection",
  ".textLayer .endOfContent",
  ".textLayer.selecting .endOfContent",
  ".annotationLayer",
  ...ROT.map((r) => `.annotationLayer[data-main-rotation="${r}"] .norotate`),
  ".annotationLayer section",
  ".annotationLayer section .overlaidText",
  ".annotationLayer .textAnnotation img",
  ".annotationLayer section svg",
  ".annotationLayer .annotationTextContent",
  ".annotationLayer .annotationTextContent span",
  ".annotationLayer svg.quadrilateralsContainer",
  ...ROT.map((r) => `[data-main-rotation="${r}"]`),
];
/** 注釈の層の本体は配置の宣言だけ（Widget / Link 用の変数と forced-colors の塊は、このアプリの描く注釈に出ない） */
const ANNOTATION_LAYER_DECLS = ["color-scheme:only light", "position:absolute", "top:0", "left:0", "pointer-events:none", "transform-origin:0 0"];

test("① 抜粋の（選択子・宣言）がすべて上流の pdf_viewer.css に在る", () => {
  assert.ok(up.pairs.length > 1000, `上流を読めていない（${up.pairs.length} 組）`);
  assert.ok(mine.pairs.length > 0, "抜粋に規則が無い");
  const upKeys = new Set(up.pairs.map(key));
  const extra = mine.pairs.filter((p) => !upKeys.has(key(p))).map(show);
  assert.deepEqual(extra, [], `上流に無い（選択子・宣言）がある:\n  ${extra.join("\n  ")}`);
  assert.deepEqual(mine.pairs.filter((p) => p.ctx).map(show), [], "抜粋に @ の規則の中の宣言がある");
});

test("① 抜粋は上流と同じ順", () => {
  let j = 0;
  for (const p of mine.pairs) {
    const k = key(p);
    while (j < up.pairs.length && key(up.pairs[j]) !== k) j++;
    assert.ok(j < up.pairs.length, `上流と順が違う（この組が上流の前の組より前にある）: ${show(p)}`);
    j++;
  }
});

test("① 選択子の一覧が決めた物と同じ（足りない・余分が無い）", () => {
  const have = [...new Set(mine.pairs.map((p) => p.sel))];
  const missing = EXPECTED_SELECTORS.filter((s) => !have.includes(s));
  const unexpected = have.filter((s) => !EXPECTED_SELECTORS.includes(s));
  assert.deepEqual(missing, [], `抜粋に無い規則: ${missing.join(" / ")}`);
  assert.deepEqual(unexpected, [], `決めた一覧に無い規則: ${unexpected.join(" / ")}`);
});

test("① 写した規則は宣言を抜かない・注釈の層の本体は配置の 6 宣言だけ", () => {
  const declsOf = (pairs, sel) => pairs.filter((p) => !p.ctx && p.sel === sel).map((p) => p.decl);
  for (const sel of EXPECTED_SELECTORS) {
    const got = declsOf(mine.pairs, sel);
    if (sel === ".annotationLayer") {
      assert.deepEqual(got, ANNOTATION_LAYER_DECLS, ".annotationLayer の本体が配置の 6 宣言と違う");
      continue;
    }
    const want = declsOf(up.pairs, sel);
    assert.ok(want.length > 0, `上流に ${sel} が無い（版で変わった？）`);
    assert.deepEqual(got, want, `${sel} の宣言が上流と違う（抜けている）`);
  }
});

test("② 頭の著作権表示が上流と同じ・頭の版 = 入っている pdfjs-dist の版", () => {
  const license = /^\/\*[^]*?\*\//.exec(UPSTREAM)?.[0];
  assert.ok(license?.includes("Apache License, Version 2.0"), "上流の頭の著作権表示を読めない");
  assert.ok(MINE.startsWith(license), "抜粋の頭が上流の著作権表示（Apache-2.0）で始まらない");
  const head = MINE.slice(0, MINE.indexOf("{"));
  const v = /pdfjs-dist (\d+\.\d+\.\d+)/.exec(head)?.[1];
  assert.ok(v, "抜粋の頭に写した版（pdfjs-dist x.y.z）が無い");
  assert.equal(v, PKG.version, `抜粋の頭の版 ${v} が入っている pdfjs-dist ${PKG.version} と違う（上流から写し直す）`);
  assert.match(head, /抜粋/, "抜粋である旨が頭に無い");
});

/** 文字列の中の var(--x) の名前 */
const varsIn = (s) => new Set([...s.matchAll(/var\(\s*(--[\w-]+)/g)].map((m) => m[1]));
/** ソースの setProperty("--x", …) の名前（コメントの中の物は数えない） */
function setProps(src) {
  const s = src.replace(/\/\*[^]*?\*\//g, "").replace(/<!--[^]*?-->/g, "");
  const out = new Set();
  for (const line of s.split("\n")) {
    for (const m of line.matchAll(/\.setProperty\(\s*["'](--[\w-]+)["']/g)) if (!line.slice(0, m.index).includes("//")) out.add(m[1]);
  }
  return out;
}

test("③ 読む var(--x) は抜粋で宣言するか、両方のビューアが setProperty で決める", () => {
  const at = PDF_MJS.indexOf("function setLayerDimensions(");
  assert.ok(at >= 0, "pdf.mjs に setLayerDimensions が無い");
  let i = PDF_MJS.indexOf("{", at);
  for (let d = 0; ; i++) {
    if (PDF_MJS[i] === "{") d++;
    else if (PDF_MJS[i] === "}" && --d === 0) break;
  }
  const dims = varsIn(PDF_MJS.slice(at, i));
  assert.ok(dims.has("--total-scale-factor"), "setLayerDimensions が --total-scale-factor を読んでいない（版で変わった？）");
  const declared = new Set(mine.pairs.map((p) => /^(--[\w-]+)\s*:/.exec(p.decl)?.[1]).filter(Boolean));
  const read = new Set([...varsIn(mine.pairs.map((p) => p.decl).join("\n")), ...dims]);
  const pdf = setProps(PDF_VIEWER);
  const shelf = setProps(SHELF_VIEWER);
  const loose = [...read].filter((v) => !declared.has(v)).flatMap((v) => [...(pdf.has(v) ? [] : [`${v}（PdfViewer）`]), ...(shelf.has(v) ? [] : [`${v}（ShelfViewer）`])]);
  assert.deepEqual(loose, [], `どこでも決めていない変数: ${loose.join(" / ")}`);
});

test("④ 一番外の選択子は .textLayer・.annotationLayer・[data-main-rotation= だけ", () => {
  const bad = mine.tops.flatMap((t) => (t.startsWith("@") ? [t] : splitList(t))).filter((s) => !/^(\.textLayer|\.annotationLayer|\[data-main-rotation=)/.test(s));
  assert.deepEqual(bad, [], `ほかの物に効く一番外の規則: ${bad.join(" / ")}`);
});

test("⑤ app/src と app/harness に pdf_viewer.css の import が無い・2 つのビューアは抜粋を読む", () => {
  const files = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir)) {
      if (name === "node_modules") continue;
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p);
      else if (/\.(svelte|ts|js|mjs|css|html)$/.test(name)) files.push(p);
    }
  };
  for (const d of ["src", "harness"]) walk(fileURLToPath(new URL(d, APP)));
  assert.ok(files.length > 50, "app/src・app/harness を読めていない");
  const imp = /(?:\bimport\s*(?:[\w$*{}\s,]+\bfrom\s*)?|\bimport\s*\(\s*|@import\s+(?:url\(\s*)?)["'][^"']*pdf_viewer\.css["']/;
  const hits = files.filter((f) => imp.test(read(f))).map((f) => f.slice(fileURLToPath(APP).length));
  assert.deepEqual(hits, [], `pdf_viewer.css を import している: ${hits.join(" / ")}`);
  assert.match(PDF_VIEWER, /\bimport\s+["']\.\/viewer\/pdf-layers\.css["']/, "PdfViewer が viewer/pdf-layers.css を読まない");
  assert.match(SHELF_VIEWER, /\bimport\s+["']\.\.\/viewer\/pdf-layers\.css["']/, "ShelfViewer が viewer/pdf-layers.css を読まない");
});

console.log(`pdf layers css: ok (${n} tests)`);
