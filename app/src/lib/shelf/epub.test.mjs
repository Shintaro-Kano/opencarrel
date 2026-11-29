/* 本棚の EPUB の読み手の土台の試験（node app/src/lib/shelf/epub.test.mjs・jsdom）。
   ① 相対 href の解決（Rust の shelf::epub::resolve と同じ規則・外へ出る / 絶対 URL / スキーム付きは null）
   ② 本文の無害化: script・on*・iframe / object / embed / form・meta refresh・base・外の URL（img・a・style・CSS の url() と
      エスケープした url()・@import）が残らない。本の項目は blob URL に・CSP の meta が頭の最初・data: の画像は残す
   ③ CSS の url() と @import の差し替え（入れ子の上限）・本の中の HTML を直接読む URL を作らない（application/octet-stream）
   ④ 読書位置の値（1 + 章 + 割合）の往復・既定 1 = 最初・spine の索引・固定レイアウトの viewport
   実際の描画・ページ送り・スクリプトが止まることは WebKit（WKWebView）の駆動で別に見る */
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";

const win = new JSDOM("").window;
globalThis.DOMParser = win.DOMParser;
globalThis.XMLSerializer = win.XMLSerializer;
const made = [];
const revoked = [];
URL.createObjectURL = (b) => {
  const u = `blob:test/${made.length}`;
  made.push({ u, b });
  return u;
};
URL.revokeObjectURL = (u) => revoked.push(u);

const E = await import("./epub.ts");
let tests = 0;

// ① 相対 href の解決
{
  const r = E.resolveHref;
  assert.equal(r("OEBPS/text/a.xhtml", "../img/b.png"), "OEBPS/img/b.png");
  assert.equal(r("OEBPS/text/a.xhtml", "b.xhtml#x"), "OEBPS/text/b.xhtml#x");
  assert.equal(r("OEBPS/text/a.xhtml", "#x"), "OEBPS/text/a.xhtml#x");
  assert.equal(r("OEBPS/a.xhtml", "c%20d.png"), "OEBPS/c d.png");
  assert.equal(r("OEBPS/a.xhtml", "./x/../y.png?v=1"), "OEBPS/y.png");
  for (const h of ["../../x", "https://e.invalid/x", "//e.invalid/x", "/etc/passwd", "data:image/png;base64,AA", "javascript:alert(1)", "file:///etc/passwd", "", "%E0%A4%A"]) {
    assert.equal(r("OEBPS/a.xhtml", h), null, h);
  }
  tests++;
}

const info = {
  title: "t",
  layout: "reflowable",
  dir: null,
  spine: [{ href: "OEBPS/text/a.xhtml", linear: true }, { href: "OEBPS/text/b.xhtml", linear: true }],
  toc: [],
  cover: null,
  types: { "OEBPS/style.css": "text/css", "OEBPS/img/p.png": "image/png", "OEBPS/text/b.xhtml": "application/xhtml+xml" },
};
const files = {
  "OEBPS/style.css": `@import "more.css"; body { background: url(img/p.png) } .x { background: url("https://e.invalid/a.png") } .y { background: \\75 rl(https://e.invalid/esc.png) } .z { background-image: image-set("https://e.invalid/s.png" 1x) }`,
  "OEBPS/more.css": `@import url(more.css); p { color: red; background: url(img/p.png) }`,
  "OEBPS/img/p.png": "PNG",
  "OEBPS/text/b.xhtml": "<html/>",
};
const enc = new TextEncoder();
const fetched = [];
const fetchEntry = async (name) => {
  fetched.push(name);
  if (!(name in files)) throw new Error(`本の中に無い項目です: ${name}`);
  return enc.encode(files[name]).buffer;
};

// ② 本文の無害化
{
  const res = new E.EpubResources(info, fetchEntry);
  const src = `<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink"><head><title>章</title>
<base href="https://e.invalid/"/><meta http-equiv="refresh" content="0;url=https://e.invalid/"/><link rel="stylesheet" href="../style.css"/><link rel="prefetch" href="https://e.invalid/p"/>
<script>parent.x = 1</script><style>p { background: url(../img/p.png) } q { background: url(https://e.invalid/q.png) }</style></head>
<body onload="parent.y = 1"><h1 id="top">章</h1>
<p onclick="alert(1)" style="background: url(https://e.invalid/s.png); color: red">段落</p>
<img id="ok" src="../img/p.png" srcset="https://e.invalid/2x.png 2x" alt=""/>
<img id="ext" src="https://e.invalid/x.png" alt=""/><img id="missing" src="../img/none.png" alt=""/><img id="data" src="data:image/png;base64,AAAA" alt=""/>
<a id="link" href="b.xhtml#top" target="_blank">次</a><a id="out" href="https://e.invalid/">外</a>
<svg xmlns="http://www.w3.org/2000/svg"><image id="svgimg" width="10" height="10" xlink:href="../img/p.png"/><a xlink:href="javascript:alert(1)"><text>x</text></a></svg>
<iframe src="https://e.invalid/f"></iframe><object data="https://e.invalid/o"></object><embed src="https://e.invalid/e"/>
<form action="https://e.invalid/post"><input name="q"/></form><noscript><img src="https://e.invalid/ns.png"/></noscript>
</body></html>`;
  const [doc, xhtml] = E.parseSection(src, "application/xhtml+xml");
  assert.equal(xhtml, true);
  await E.sanitizeSection(doc, "OEBPS/text/a.xhtml", res);
  const { text, type } = E.serializeSection(doc, xhtml);
  assert.equal(type, "application/xhtml+xml");
  for (const bad of ["<script", "onload", "onclick", "<iframe", "<object", "<embed", "<form", "<noscript", "<base", "refresh", "prefetch", "srcset", "javascript:", "target="]) {
    assert.ok(!text.includes(bad), `${bad} が残った`);
  }
  assert.ok(!/e\.invalid/.test(text), `外の URL が残った: ${text.match(/[^"]*e\.invalid[^"]*/)?.[0]}`);
  const out = new win.DOMParser().parseFromString(text, type);
  assert.equal(out.querySelector("head").firstElementChild.getAttribute("http-equiv"), "Content-Security-Policy", "CSP が頭の最初に無い");
  assert.equal(out.querySelector("head").firstElementChild.getAttribute("content"), E.EPUB_CSP);
  assert.equal(E.unsafeReason(text, type), "");
  assert.match(E.EPUB_CSP, /default-src 'none'/);
  assert.ok(!/script-src|unsafe-eval|https?:/.test(E.EPUB_CSP), "CSP がスクリプトか外を許した");
  assert.match(doc.getElementById("ok").getAttribute("src"), /^blob:test\//);
  assert.equal(doc.getElementById("ext").getAttribute("src"), null, "外の画像の src を残した");
  assert.equal(doc.getElementById("missing").getAttribute("src"), null, "本に無い画像の src を残した");
  assert.equal(doc.getElementById("data").getAttribute("src"), "data:image/png;base64,AAAA", "data: の画像を外した");
  assert.equal(doc.getElementById("link").getAttribute("href"), null, "本の中のリンクの href を残した（iframe が遷移する）");
  assert.equal(doc.getElementById("link").textContent, "次", "リンクの字を消した");
  assert.match(doc.getElementById("svgimg").getAttributeNS("http://www.w3.org/1999/xlink", "href"), /^blob:test\//, "SVG の画像を差し替えない");
  assert.match(doc.querySelector("link").getAttribute("href"), /^blob:test\//, "stylesheet を差し替えない");
  assert.equal(doc.querySelector("p[style]").getAttribute("style"), 'background: url("data:,"); color: red');
  assert.match(doc.querySelector("style").textContent, /p \{ background: url\("blob:test\/\d+"\) \} q \{ background: url\("data:,"\) \}/);
  // ③ CSS: @import と url() は blob へ・外とエスケープした url() と image-set は読まない・@import の自己参照は上限で止まる
  const css = made.map((m) => m.b).filter((b) => b.type === "text/css");
  assert.ok(css.length >= 2, "@import の CSS を blob にしない");
  const cssTexts = await Promise.all(css.map((b) => b.text()));
  for (const c of cssTexts) assert.ok(!/e\.invalid/.test(c), `CSS に外の URL が残った: ${c}`);
  assert.ok(cssTexts.some((c) => /@import url\("blob:test\/\d+"\)/.test(c)), "@import を差し替えない");
  assert.ok(fetched.filter((f) => f === "OEBPS/more.css").length <= 5, "@import の自己参照が止まらない");
  // 本の中の HTML を直接読む blob は application/octet-stream（読み手は文書を必ず無害化してから作る・許可表に無い型）
  assert.match(await res.url("OEBPS/text/b.xhtml"), /^blob:test\//);
  assert.equal(made.at(-1).b.type, "application/octet-stream");
  assert.equal(await res.url("OEBPS/none.png"), null, "無い項目が null にならない");
  const n = made.length;
  res.dispose();
  assert.equal(revoked.length, n, "閉じたときに blob URL を返さない");
  assert.equal(await res.url("OEBPS/img/p.png"), null, "閉じた後に blob を作った");
  tests++;
}

// HTML として（XHTML として解釈できない本文）: 同じく無害化・text/html で書き出す
{
  const res = new E.EpubResources(info, fetchEntry);
  const [doc, xhtml] = E.parseSection(`<html><head><title>x</title></head><body><p>a &nbsp; <br> b<script>x()</script><img src=https://e.invalid/a.png onerror=alert(1)></body></html>`, "application/xhtml+xml");
  assert.equal(xhtml, false, "壊れた XHTML を XHTML として扱った");
  await E.sanitizeSection(doc, "OEBPS/text/a.xhtml", res);
  const { text, type } = E.serializeSection(doc, xhtml);
  assert.equal(type, "application/xhtml+xml", "HTML として解釈した文書を HTML のまま書いた（iframe が解釈し直す）");
  assert.ok(!/script|onerror|e\.invalid/.test(text), text);
  assert.equal(E.unsafeReason(text, type), "");
  res.dispose();
  tests++;
}

// ⑤ WebKit で外へ出られた形（CSP の meta が document.head に入らない根・無害化のすり抜け）。
//    どの形でも、書き出した文書を解釈し直すと CSP の meta が document.head の最初にあり（cspHolds）、外の URL が文字として残らない
{
  files["OEBPS/evil.css"] = `@import"https://e.invalid/i1.css"; @import/**/"https://e.invalid/i2.css"; p{color:red} r{background:url("https://e.invalid/mismatch')} q{background:url(https://e.invalid/open`;
  files["OEBPS/pic.svg"] = `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><style>rect{fill:url(https://e.invalid/svgstyle)}</style><image xlink:href="https://e.invalid/svgimg.png"/><image href="img/p.png"/><use href="other.svg#x"/><script>parent.x=1</script></svg>`;
  files["OEBPS/other.svg"] = `<svg xmlns="http://www.w3.org/2000/svg"/>`;
  const evilInfo = { ...info, types: { ...info.types, "OEBPS/evil.css": "text/css; charset=utf-8", "OEBPS/pic.svg": "image/svg+xml", "OEBPS/other.svg": "image/svg+xml" } };
  const body = `<p style="background-image: image-set('https://e.invalid/is.png' 1x)">a</p><p style="background: u\\72l(https://e.invalid/esc.png)">b</p>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><filter id="f"><feImage href="https://e.invalid/fe.png"/><feImage xlink:href="../img/p.png"/></filter>
<image id="tgt" href="../img/p.png"><set attributeName="href" to="https://e.invalid/set.png"/></image><animate attributeName="href" values="https://e.invalid/an.png"/>
<rect fill="url(https://e.invalid/fill)" stroke="url(#g)" filter="u\\72l(https://e.invalid/flt)"/><use id="loc" href="#tgt"/></svg><img id="svgres" src="../pic.svg"/>`;
  const cases = {
    "名前空間の無い根": `<?xml version="1.0"?><html><head><title>x</title><link rel="stylesheet" href="../evil.css"/></head><body>${body}</body></html>`,
    "SVG の根": `<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10"><image href="https://e.invalid/root.png"/><image xlink:href="../img/p.png"/><style>@import "https://e.invalid/svgroot.css";</style></svg>`,
    "囮の head": `<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><f:head xmlns:f="urn:x"/><head><link rel="stylesheet" href="../evil.css"/></head><body>${body}</body></html>`,
    "head の無い XHTML": `<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body>${body}</body></html>`,
    "大文字の HTTP-EQUIV": `<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><meta HTTP-EQUIV="refresh" content="0;url=https://e.invalid/r"/></head><body>${body}</body></html>`,
  };
  for (const [name, src] of Object.entries(cases)) {
    made.length = 0;
    const res = new E.EpubResources(evilInfo, fetchEntry);
    const [doc, xhtml] = E.parseSection(src, "application/xhtml+xml");
    if (name !== "囮の head" && name !== "head の無い XHTML" && name !== "大文字の HTTP-EQUIV") assert.equal(xhtml, false, `${name}: HTML として解釈し直さない`);
    await E.sanitizeSection(doc, "OEBPS/text/a.xhtml", res);
    const { text, type } = E.serializeSection(doc, xhtml);
    assert.ok(E.cspHolds(text, type), `${name}: CSP の meta が document.head の最初に無い`);
    assert.equal(E.unsafeReason(text, type), "", `${name}: 載せる前の検査に落ちた`);
    assert.ok(!/e\.invalid/.test(text), `${name}: 外の URL が残った: ${text.match(/[^"'(]*e\.invalid[^"')]*/)?.[0]}`);
    assert.ok(!/<(set|animate|script)\b/i.test(text), `${name}: SMIL か script が残った`);
    assert.ok(!/refresh/i.test(text), `${name}: refresh が残った`);
    for (const m of made) {
      if (!/css|svg/.test(m.b.type)) continue;
      const t = await m.b.text();
      assert.ok(!/e\.invalid/.test(t), `${name}: ${m.b.type} の blob に外の URL が残った: ${t}`);
      assert.ok(!/<script/i.test(t), `${name}: SVG の blob に script が残った`);
    }
    if (name === "名前空間の無い根") {
      assert.ok(doc.querySelector("link")?.getAttribute("href")?.startsWith("blob:"), "charset 付きの text/css を無害化しない");
      assert.equal(doc.getElementById("loc").getAttribute("href"), "#tgt", "同じ文書の中の use の参照を消した");
      assert.equal(doc.querySelector("rect").getAttribute("stroke"), "url(#g)", "url(#…) の表示の属性を消した");
      assert.equal(doc.querySelector("rect").getAttribute("fill"), null);
      assert.ok(doc.getElementById("svgres").getAttribute("src").startsWith("blob:"), "SVG の画像を出さない");
    }
    res.dispose();
  }
  // HTML として解釈し直すと木が変わる形（mutation XSS）: <style> の中の CSS のエスケープで </style>・math / mglyph の名前空間の取り違え。
  // 書き出しは XHTML だけ = 解釈し直しても同じ木・外の img / meta refresh / link preconnect が生えない
  for (const [name, src] of Object.entries({
    "CSS のエスケープで </style>": `<html><head><style>q::before{content:"\\3c /style\\3e \\3c img src=https://e.invalid/m1.png\\3e \\3c link rel=preconnect href=https://e.invalid/pc\\3e "}</style></head><body><p>x</p></body></html>`,
    "math と mglyph": `<html><body><math><mtext><table><mglyph><style><img src=https://e.invalid/m3.png></style></mglyph></table></mtext></math></body></html>`,
  })) {
    const res = new E.EpubResources(info, fetchEntry);
    const [doc, xhtml] = E.parseSection(src, "text/html");
    await E.sanitizeSection(doc, "OEBPS/text/a.xhtml", res);
    const { text, type } = E.serializeSection(doc, xhtml);
    assert.equal(E.unsafeReason(text, type), "", `${name}: 載せる前の検査に落ちた`);
    const again = new win.DOMParser().parseFromString(text, type);
    assert.equal(again.querySelectorAll("img, link[rel=preconnect], meta[http-equiv=refresh]").length, 0, `${name}: 解釈し直すと要素が生えた`);
    res.dispose();
  }
  // 載せる前の検査（無害化とは別の目）が残り物を見つける
  const page = (head, body) => `<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><meta http-equiv="Content-Security-Policy" content="${E.EPUB_CSP}"/>${head}</head><body>${body}</body></html>`;
  const X = "application/xhtml+xml";
  assert.equal(E.unsafeReason(page("", "<p>ok</p>"), X), "");
  for (const [want, text] of [
    ["link", page(`<link rel="preconnect" href="https://e.invalid/"/>`, "")],
    ["link", page(`<link rel="stylesheet" href="https://e.invalid/s.css"/>`, "")],
    ["meta", page(`<meta http-equiv="refresh" content="0"/>`, "")],
    ["src img", page("", `<img src="https://e.invalid/a.png"/>`)],
    ["attr onclick", page("", `<p onclick="x()">a</p>`)],
    ["tag script", page("", `<script>x()</script>`)],
    ["style", page(`<style>p{background:url(https://e.invalid/b)}</style>`, "")],
    ["css style", page("", `<p style="background:u\\72l(https://e.invalid/c)">a</p>`)],
    ["href a", page("", `<a href="https://e.invalid/">a</a>`)],
    ["csp", `<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>x</title></head><body/></html>`],
    ["type", page("", "")],
  ]) {
    const got = E.unsafeReason(text, want === "type" ? "text/html" : X);
    assert.ok(got.startsWith(want), `残り物を見逃した: ${want} → "${got}"`);
  }
  assert.equal(E.cspHolds(`<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><f:head xmlns:f="urn:x"><meta xmlns="http://www.w3.org/1999/xhtml" http-equiv="Content-Security-Policy" content="${E.EPUB_CSP}"/></f:head><head/><body/></html>`, "application/xhtml+xml"), false, "囮の head の中の CSP を本物と見た");
  tests++;
}

// 3 巡目: 根の外の処理命令（<?xml-stylesheet?> は CSP の meta より先に読みに行く）・DTD の内部の実体（DOMParser が展開 = 固まる）・
// 宣言した文字コード（blob は UTF-8）。新しい XHTML の文書へ移すので、どれも書き出しに残らない / 解釈しない
{
  const res = new E.EpubResources(info, fetchEntry);
  const pi = `<?xml version="1.0" encoding="Shift_JIS"?><?xml-stylesheet type="text/css" href="https://e.invalid/pi.css"?><?xml-stylesheet type="text/xsl" href="data:text/xml,x"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml" lang="ja"><head><title>t</title></head><body dir="rtl"><?php x ?><!-- c --><p>本文</p></body></html>`;
  const [doc, xhtml] = E.parseSection(pi, "application/xhtml+xml");
  await E.sanitizeSection(doc, "OEBPS/text/a.xhtml", res);
  const { text, type } = E.serializeSection(doc, xhtml);
  assert.ok(!/<\?|DOCTYPE|Shift_JIS|e\.invalid/i.test(text), `処理命令・DOCTYPE・宣言が残った: ${text.slice(0, 200)}`);
  assert.match(text, /<html[^>]*lang="ja"/, "根の lang を落とした（書字の判定に使う）");
  assert.match(text, /<body[^>]*dir="rtl"/, "body の dir を落とした");
  assert.equal(E.unsafeReason(text, type), "");
  const page = `<html xmlns="http://www.w3.org/1999/xhtml"><head><meta http-equiv="Content-Security-Policy" content="${E.EPUB_CSP}"/></head><body/></html>`;
  assert.equal(E.unsafeReason(`<?xml-stylesheet type="text/css" href="blob:x"?>${page}`, "application/xhtml+xml"), "node", "根の外の処理命令を見逃した");
  const laughs = `<?xml version="1.0"?><!DOCTYPE html [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;">]><html xmlns="http://www.w3.org/1999/xhtml"><head/><body>&b;&b;</body></html>`;
  assert.equal(E.parseSection(laughs, "application/xhtml+xml"), null, "実体の宣言のある文書を解釈した");
  assert.equal(E.unsafeReason(laughs, "application/xhtml+xml"), "entity");
  files["OEBPS/pi.svg"] = `<?xml-stylesheet type="text/css" href="https://e.invalid/svgpi.css"?><svg xmlns="http://www.w3.org/2000/svg"><rect/></svg>`;
  files["OEBPS/ent.svg"] = `<!DOCTYPE svg [<!ENTITY a "x">]><svg xmlns="http://www.w3.org/2000/svg">&a;</svg>`;
  const r2 = new E.EpubResources({ ...info, types: { "OEBPS/pi.svg": "image/svg+xml", "OEBPS/ent.svg": "image/svg+xml" } }, fetchEntry);
  made.length = 0;
  assert.ok(await r2.url("OEBPS/pi.svg"));
  assert.ok(!/e\.invalid|<\?/.test(await made.at(-1).b.text()), "SVG の画像の処理命令が残った");
  assert.equal(await r2.url("OEBPS/ent.svg"), null, "実体の宣言のある SVG を解釈した");
  r2.dispose();
  res.dispose();
  tests++;
}

// 章ごとの置き場: 同時に読む数の上限・合計の上限・閉じたら待ちを放す
{
  let live = 0;
  let peak = 0;
  const slow = async (name) => {
    live++;
    peak = Math.max(peak, live);
    await new Promise((r) => setTimeout(r, 5));
    live--;
    return new ArrayBuffer(name === "big" ? 200 * 1024 * 1024 : 10);
  };
  const res = new E.EpubResources(info, slow);
  await Promise.all(Array.from({ length: 12 }, (_, i) => res.fetch(`f${i}`)));
  assert.ok(peak <= 4, `同時に読む数が上限を超えた: ${peak}`);
  await res.fetch("big");
  await assert.rejects(res.fetch("big"), /too large/, "章の合計の上限を超えて読んだ");
  await assert.rejects(res.fetch("f0"), /too large/);
  res.dispose();
  tests++;
}

// ④ 位置・spine・viewport・種類・文字コード
{
  assert.equal(E.encodePos(0, 0), 1, "最初が 1 でない（PDF と同じ既定）");
  assert.deepEqual(E.decodePos(1, 5), { section: 0, frac: 0 });
  const v = E.encodePos(3, 0.25);
  assert.deepEqual(E.decodePos(v, 5), { section: 3, frac: 0.25 });
  assert.ok(E.encodePos(2, 1) < 4, "割合 1 が次の章になった");
  assert.deepEqual(E.decodePos(99, 5), { section: 4, frac: 0 }, "章の数を超えた位置");
  for (const bad of [0, -1, NaN, Infinity]) assert.deepEqual(E.decodePos(bad, 5), { section: 0, frac: 0 });
  assert.equal(E.spineIndex(info, "OEBPS/text/b.xhtml#top"), 1);
  assert.equal(E.spineIndex(info, "OEBPS/x.xhtml"), -1);
  const d = new win.DOMParser().parseFromString(`<html><head><meta name="viewport" content="width=1200, height = 1600"/></head></html>`, "text/html");
  assert.deepEqual(E.viewportOf(d), { w: 1200, h: 1600 });
  assert.equal(E.viewportOf(new win.DOMParser().parseFromString("<html></html>", "text/html")), null);
  assert.equal(E.typeOf(info, "OEBPS/img/p.png"), "image/png");
  assert.equal(E.typeOf(info, "OEBPS/x.JPG"), "image/jpeg");
  assert.equal(E.typeOf(info, "OEBPS/x.bin"), "application/octet-stream");
  assert.equal(E.typeOf({ types: { a: "Text/CSS; charset=utf-8" } }, "a"), "text/css");
  const u16 = new Uint8Array([0xff, 0xfe, 0x42, 0x30]); // UTF-16LE の BOM + 「あ」
  assert.equal(E.decodeText(u16.buffer), "あ");
  assert.equal(E.decodeText(enc.encode("本").buffer), "本");
  // 宣言された Shift_JIS（古い EPUB 2）: 「本」= 0x96 0x7B
  const sjis = new Uint8Array([...enc.encode('<?xml version="1.0" encoding="Shift_JIS"?><p>'), 0x96, 0x7b, ...enc.encode("</p>")]);
  assert.match(E.decodeText(sjis.buffer), /<p>本<\/p>/, "Shift_JIS の宣言を見ない");
  tests++;
}

// ⑥ 固まる・溜まる・型を偽る・外の link・巨大な寸法
{
  const H = (body, head = "") => `<html xmlns="http://www.w3.org/1999/xhtml" xmlns:svg="http://www.w3.org/2000/svg"><head>${head}</head><body>${body}</body></html>`;
  /** 1 章を通す（読み手と同じ順）。calls = fetchEntry が呼ばれた回数 */
  async function section(xhtml, book = {}, types = {}, slow = 0) {
    const all = { "OEBPS/a.xhtml": xhtml, ...book };
    const inf = { title: "t", layout: "reflowable", dir: null, spine: [{ href: "OEBPS/a.xhtml", linear: true }], toc: [], cover: null, types };
    const o = { calls: 0, blobs: [] };
    const first = made.length;
    const res = new E.EpubResources(inf, async (name) => {
      o.calls++;
      if (slow) await new Promise((r) => setTimeout(r, slow));
      const v = typeof all[name] === "function" ? all[name](name) : all[name];
      if (v === undefined) throw new Error(`本の中に無い項目です: ${name}`);
      return enc.encode(v).buffer;
    });
    o.res = res;
    const [doc] = E.parseSection(E.decodeText(await res.fetch("OEBPS/a.xhtml")), "application/xhtml+xml");
    await E.sanitizeSection(doc, "OEBPS/a.xhtml", res);
    o.doc = doc;
    ({ text: o.text } = E.serializeSection(doc));
    o.why = E.unsafeReason(o.text, "application/xhtml+xml");
    o.blobs = made.slice(first).map((m) => m.b);
    return o;
  }
  const quiet = console.warn;
  console.warn = () => {};

  // CSS の正規表現が入力の長さの 2 乗にならない（`url(` を並べて最後に `"` で 64 KB = 0.94 s・256 KB = 14.9 s）。
  // <style>・style 属性・.css のどれも 256 KB で 1.5 秒以内
  {
    const k = 64 * 1024; // url( × 64 Ki = 256 KB
    // 後ろ 4 種 = 引用符・括弧の形・空白の並び 3 種 = 空白の形（url( の後の空白を 2 つの \s* が分け合う 2 乗。64 Ki 個で 1.6 秒だった）
    for (const bad of [...['"', "'", "(", '"x)'].map((t) => "url(".repeat(k) + t), "url(" + " ".repeat(4 * k) + "x(", "url(" + "\t".repeat(4 * k) + "x(", "url(" + " ".repeat(4 * k) + '"a"x']) {
      const tail = JSON.stringify(bad.slice(0, 6) + "…" + bad.slice(-3));
      for (const [name, x, book, types] of [
        ["style", H("<p>x</p>", `<style>${bad}</style>`), {}, {}],
        ["attr", H(`<p style='${bad.replaceAll("'", "&apos;")}'>x</p>`), {}, {}],
        ["file", H("<p>x</p>", `<link rel="stylesheet" href="s.css"/>`), { "OEBPS/s.css": bad }, { "OEBPS/s.css": "text/css" }],
      ]) {
        const t0 = Date.now();
        const o = await section(x, book, types);
        const ms = Date.now() - t0;
        assert.ok(ms < 1500, `CSS ${name} の ${tail}（${bad.length} 字）に ${ms} ms（2 乗）`);
        assert.equal(o.why, "", `${name}: ${o.why}`);
      }
    }
    // 終わりの無い文字列・引用符の混ざった物も外の URL を残さない（壁は線形のまま）
    const r = new E.EpubResources(info, fetchEntry);
    // 引用符の前後の空白は今まで通り読む
    assert.match(await r.css(`p{background:url( "../img/p.png" )} q{background:url( '../img/p.png' )} s{background:url( ../img/p.png )}`, "OEBPS/text/a.xhtml", 0), /^p\{background:url\("blob:[^"]+"\)\} q\{background:url\("blob:[^"]+"\)\} s\{background:url\("blob:[^"]+"\)\}$/);
    for (const c of [`p{background:url("https://e.invalid/a`, `p{background:url('https://e.invalid/a`, `p{background:url(https://e.invalid/a"b)}`, `@import "https://e.invalid/c`, `p{background:url( "https://e.invalid/d" x)}`]) {
      const out = await r.css(c, "OEBPS/text/a.xhtml", 0);
      assert.ok(!/e\.invalid/.test(out), `${c} → ${out}`);
    }
    r.dispose();
    tests++;
  }

  // 1 章で読む回数と CSS の出力に上限がある
  {
    // A: @import を 8 回ずつ並べた 5 段の鎖（a → b → c → d → e）。上限が無いと 1 + 8 + 64 + 512 + 4096 回読む（60 回ずつだと 21.9 万回）
    const chain = { "OEBPS/e.css": "" };
    for (const [x, y] of [["a", "b"], ["b", "c"], ["c", "d"], ["d", "e"]]) chain[`OEBPS/${x}.css`] = `@import "${y}.css";`.repeat(8);
    let o = await section(H("<p>x</p>", `<link rel="stylesheet" href="a.css"/>`), chain);
    assert.ok(o.calls <= 12, `@import の鎖で ${o.calls} 回読んだ（同じ物を読み直した）`);
    assert.equal(o.why, "");
    // 循環（a ↔ b）も止まる
    o = await section(H("<p>x</p>", `<link rel="stylesheet" href="a.css"/>`), { "OEBPS/a.css": `@import "b.css";`.repeat(50), "OEBPS/b.css": `@import "a.css";`.repeat(50) });
    assert.ok(o.calls <= 12, `@import の循環で ${o.calls} 回読んだ`);
    // B: 無い / 空の項目を 6000 個（バイト数 0 = 合計の上限に掛からない）→ 回数の上限 4096 で止まる
    const empties = Array.from({ length: 6000 }, (_, i) => `<img src="e${i}.png"/>`).join("");
    o = await section(H(empties), { "OEBPS/e0.png": "" });
    assert.ok(o.calls <= 4096, `項目を ${o.calls} 回読んだ（回数の上限が無い）`);
    assert.equal(o.why, "");
    // C: CSS の url() を 3 万個（どれも違う名前・1 つ 6 字からの url() は 8 Mi 字で 140 万個 = 約束と部品が溜まる）→ 2 万個で、その CSS は外れる
    o = await section(H("<p>x</p>", `<style>${Array.from({ length: 30000 }, (_, i) => `.c${i}{background:url(i${i}.png)}`).join("")}</style>`));
    assert.equal(o.doc.querySelector("style").textContent, "", "url() の数の上限を超えた CSS を残した");
    assert.ok(o.calls <= 20001, `CSS の url() で ${o.calls} 回読んだ`);
    // D: `<` を 9 MiB 並べた CSS（出力は 4 倍に膨らむ）→ 字数の上限で空・章の合計も上限の中
    const r = new E.EpubResources(info, fetchEntry);
    const t0 = Date.now();
    assert.equal(await r.css("<".repeat(9 << 20), "OEBPS/x.css", 0), "", "字数の上限を超えた CSS を書き出した");
    let total = 0;
    for (let i = 0; i < 3; i++) total += (await r.css("<".repeat(3 << 20), "OEBPS/x.css", 0)).length;
    assert.ok(total <= 4 * 8 * 1024 * 1024, `章の CSS の出力が ${total} 字`);
    assert.ok(Date.now() - t0 < 5000, `巨大な CSS に ${Date.now() - t0} ms`);
    r.dispose();
    const r2 = new E.EpubResources(info, fetchEntry); // 字数の上限を使い切っていない置き場で（上の r は上限で空を返す）
    assert.equal(await r2.css("p{color:red}", "OEBPS/x.css", 0), "p{color:red}");
    r2.dispose();
    assert.equal(await r2.css("p{color:red}", "OEBPS/x.css", 0), "", "閉じた後に CSS を処理した");
    // E: 閉じたら（dispose）読み込み途中の章もそれ以上読まない（読み手がタブを閉じたときに呼ぶ口）
    {
      let calls = 0;
      const inf = { ...info, types: {} };
      const res = new E.EpubResources(inf, async () => {
        calls++;
        await new Promise((ok) => setTimeout(ok, 5));
        return enc.encode("P").buffer;
      });
      const [doc] = E.parseSection(H(Array.from({ length: 200 }, (_, i) => `<img src="i${i}.png"/>`).join("")), "application/xhtml+xml");
      const running = E.sanitizeSection(doc, "OEBPS/a.xhtml", res);
      await new Promise((ok) => setTimeout(ok, 30));
      res.dispose();
      const at = calls;
      await running;
      assert.ok(at < 200 && calls <= at + 4, `閉じた後も読んだ（閉じた時 ${at} 回 → ${calls} 回）`);
      assert.equal(doc.querySelectorAll("img[src]").length <= at, true);
    }
    tests++;
  }

  // 型は参照する側で決める（目録の media-type を偽っても CSS / SVG の無害化を迂回できない・blob の型は許可表）
  {
    let o = await section(H("<p>x</p>", `<link rel="stylesheet" href="s.css"/>`), { "OEBPS/s.css": `@import "https://e.invalid/a"; p{background:url(https://e.invalid/b)}` }, { "OEBPS/s.css": "text/css\u00e9" });
    const css = o.blobs.find((b) => b.type === "text/css");
    assert.ok(css, `link の先を CSS として書かない: ${o.blobs.map((b) => b.type)}`);
    assert.ok(!/e\.invalid/.test(await css.text()), "型を偽った CSS が未加工");
    assert.ok(o.blobs.every((b) => /^[\x20-\x7e]*$/.test(b.type)), "ASCII でない型を blob に付けた");
    o = await section(H(`<svg:svg><svg:use href="u.svg#a"/></svg:svg>`), { "OEBPS/u.svg": `<svg xmlns="http://www.w3.org/2000/svg"><g id="a"><script>alert(1)</script><image href="https://e.invalid/i"/></g></svg>` }, { "OEBPS/u.svg": "image/png" });
    const svg = o.blobs.find((b) => b.type === "image/svg+xml");
    assert.ok(svg, `use の先を SVG として書かない: ${o.blobs.map((b) => b.type)}`);
    assert.ok(!/script|e\.invalid/.test(await svg.text()), "型を偽った SVG が未加工");
    assert.ok(!o.blobs.some((b) => b.type === "image/png"), "SVG の中身に image/png を付けた");
    o = await section(H(`<img src="x.xhtml"/><img src="y.bin"/><img src="z.png"/>`), { "OEBPS/x.xhtml": "<p/>", "OEBPS/y.bin": "?", "OEBPS/z.png": "P" }, { "OEBPS/x.xhtml": "application/xhtml+xml", "OEBPS/y.bin": "application/x-evil", "OEBPS/z.png": "IMAGE/PNG" });
    assert.deepEqual(o.blobs.map((b) => b.type).sort(), ["application/octet-stream", "application/octet-stream", "image/png"], "許可表に無い型をそのまま付けた");
    // 古い本に多い別名は許可表に（動画・音声・字幕が再生できなくならない）
    o = await section(H(`<img src="j.jpg"/><audio src="m.mp3"/><video src="q.mov"/>`), { "OEBPS/j.jpg": "J", "OEBPS/m.mp3": "M", "OEBPS/q.mov": "Q" }, { "OEBPS/j.jpg": "image/jpg", "OEBPS/m.mp3": "audio/mp3", "OEBPS/q.mov": "video/quicktime" });
    assert.deepEqual(o.blobs.map((b) => b.type).sort(), ["audio/mp3", "image/jpg", "video/quicktime"]);
    // 文書・CSS の型は許可表に無い（中を読まない参照から CSS / HTML の blob を作らない）。SVG の中の image も別名のラスタを読む
    o = await section(H(`<img src="s.css"/><audio src="h.html"/><svg:svg xmlns:xlink="http://www.w3.org/1999/xlink"><svg:image xlink:href="j.jpg"/></svg:svg>`), { "OEBPS/s.css": "p{}", "OEBPS/h.html": "<p/>", "OEBPS/j.jpg": "J" }, { "OEBPS/s.css": "text/css", "OEBPS/h.html": "text/html", "OEBPS/j.jpg": "image/jpg" });
    assert.deepEqual(o.blobs.map((b) => b.type).sort(), ["application/octet-stream", "application/octet-stream", "image/jpg"], "CSS / HTML の型を中を読まない参照に付けた・SVG の image が別名のラスタを読まない");
    tests++;
  }

  // 解決できない / 本に無い stylesheet の link は要素ごと外す（章ごと出せなくしない）
  {
    const o = await section(H("<p>本文</p>", `<link rel="stylesheet" href="https://e.invalid/x.css"/><link rel="stylesheet" href="none.css"/><link rel="stylesheet" href="ok.css"/>`), { "OEBPS/ok.css": "p{color:red}" });
    assert.equal(o.why, "", `外の link 1 つで章を出せない: ${o.why}`);
    assert.equal(o.doc.querySelectorAll("link").length, 1, "外 / 無い link を残した");
    assert.match(o.text, /本文/);
    tests++;
  }

  // 固定レイアウトの寸法に上限（縦横比を保って 10000 に縮める・小さすぎる値は寸法と見なさない）
  {
    const vp = (c) => E.viewportOf(new win.DOMParser().parseFromString(`<html><head><meta name="viewport" content="${c}"/></head></html>`, "text/html"));
    assert.deepEqual(vp("width=30000000, height=40000000"), { w: 7500, h: 10000 });
    assert.deepEqual(vp("width=1536, height=2048"), { w: 1536, h: 2048 });
    assert.equal(vp("width=0.001, height=900"), null);
    assert.equal(vp(`width=${"9".repeat(400)}, height=900`), null, "桁の多い寸法が NaN / Infinity になった");
    const empty = new win.DOMParser().parseFromString("<html></html>", "text/html");
    assert.deepEqual(E.fixedPageSize(empty, { width: 3e7, height: 3e5 }), { w: 10000, h: 100 });
    assert.deepEqual(E.fixedPageSize(empty, null), { w: 1000, h: 1400 });
    assert.deepEqual(E.fixedPageSize(empty, { width: 0, height: NaN }), { w: 1000, h: 1400 });
    tests++;
  }
  console.warn = quiet;
}

console.log(`shelf epub: ok (${tests} tests)`);
