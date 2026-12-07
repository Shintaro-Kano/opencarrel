// dotm-render.js（Startup テンプレート版の整形 = connectd が JavaScriptCore で動かすもの）を node で実際に動かす試験。
// HTML → 本文 + 書式 run の変換と、本物の citeproc（vendor/citeproc.js）+ 同梱スタイルでの render。
// 実行: node word/test-dotm-render.cjs
"use strict";
const assert = require("assert");
const { loadCite } = require("./test-lib.cjs");

const { locale: EN, style } = loadCite({ dotm: true }); // global に CSL・OpenRefCite・OpenRefDotm
const R = OpenRefDotm;

let failures = 0;
function check(name, fn) {
  try {
    fn();
    console.log("OK   " + name);
  } catch (e) {
    failures++;
    console.log("FAIL " + name + ": " + e.message);
  }
}
/** runs の文字列 → [[本文の部分, 書式]] */
function spans(r) {
  if (!r.runs) return [];
  return r.runs.split(",").map((s) => {
    const [a, b, f] = s.split(":");
    return [r.text.substr(+a, +b), f];
  });
}

// ---------- HTML → run ----------
const CASES = [
  // [名前, html, block, 期待 text, 期待 runs]
  ["上付きの引用", "<sup>1,2</sup>", false, "1,2", "0:3:s"],
  ["書式なし", "(1)", false, "(1)", ""],
  ["打ち消し（font-style:normal）", '<i>Title <span style="font-style:normal;">Species</span> end</i>', false, "Title Species end", "0:6:i,13:4:i"],
  ["入れ子の太字 + 斜体", "<b><i>x</i>y</b>", false, "xy", "0:1:ib,1:1:b"],
  ["small-caps / 下線 / 下付き", '<span style="font-variant:small-caps;">Abc</span><span style="text-decoration:underline;">u</span>H<sub>2</sub>O', false, "AbcuH2O", "0:3:c,3:1:u,5:1:d"],
  ["font-weight:normal は太字を消す", '<b>A<span style="font-weight:normal;">B</span>C</b>', false, "ABC", "0:1:b,2:1:b"],
  ["baseline（citeproc の style=\"baseline\"）", '<sup>1<span style="baseline">x</span></sup>', false, "1x", "0:1:s"],
  ["nocase は書式なし", '<span class="nocase">pH</span> value', false, "pH value", ""],
  ["文字参照", "A &#38; B &#60;C&#62; &amp;&#160;x &#x1F600;", false, "A & B <C> & x \u{1F600}", ""],
  ["リンクは文字だけ", '<a href="https://doi.org/10.1/x">https://doi.org/10.1/x</a>', false, "https://doi.org/10.1/x", ""],
  ["サロゲートペアは 2 単位", "\u{1F600}<i>a</i>", false, "\u{1F600}a", "2:1:i"],
  ["本文中の改行・タブは空白 1 つ・制御文字は落とす", "a\n  b\tc\u0001d", false, "a b cd", ""],
  ["タグでない < は文字", "a < b", false, "a < b", ""],
  ["引用に div が来たら空白で続ける", '<div class="csl-block">A</div><div class="csl-block">B</div>', false, "A B", ""],
  [
    "文献リスト: entry ごとに改行・番号と本文は空白 1 つ（Vancouver の 1.）",
    '  <div class="csl-entry">\n    <div class="csl-left-margin">1.</div><div class="csl-right-inline">Stoffel EM. <i>Gastro</i>.</div>\n  </div>\n  <div class="csl-entry">\n    <div class="csl-left-margin">2.</div><div class="csl-right-inline">Müller J. 小児.</div>\n  </div>\n',
    true,
    "1. Stoffel EM. Gastro.\n2. Müller J. 小児.",
    "15:6:i",
  ],
  [
    "文献リスト: 番号が空白で終わるなら足さない（Radiology の 1. ）",
    '<div class="csl-entry">\n    <div class="csl-left-margin">1. </div><div class="csl-right-inline">A.</div>\n  </div>',
    true,
    "1. A.",
    "",
  ],
  ["文献リスト: csl-block / csl-indent は空白で続ける", '<div class="csl-entry"><div class="csl-block">Title</div>\n<div class="csl-indent">Body</div></div>', true, "Title Body", ""],
  ["文献リスト: 番号なしスタイル（div 1 段）", '<div class="csl-bib-body">\n  <div class="csl-entry">Smith J. <i>A</i>.</div>\n  <div class="csl-entry">Doe K.</div>\n</div>', true, "Smith J. A.\nDoe K.", "9:1:i"],
  ["(no items)", "<p>(no items)</p>", true, "(no items)", ""],
];
for (const [name, html, block, wantText, wantRuns] of CASES) {
  check("htmlToRuns " + name, () => {
    const r = R.htmlToRuns(html, block);
    assert.strictEqual(r.text, wantText);
    assert.strictEqual(r.runs, wantRuns);
  });
}

// ---------- render（本物の citeproc + 同梱スタイル） ----------
const K1 = {
  type: "article-journal",
  title: "Pancreatic cancer: changing epidemiology",
  author: [{ family: "Stoffel", given: "Elena M" }, { family: "Goggins", given: "Michael" }],
  "container-title": "Gastroenterology",
  "container-title-short": "Gastroenterology",
  issued: { "date-parts": [[2023, 2]] },
  volume: "164", issue: "5", page: "752-765",
  DOI: "10.1053/j.gastro.2023.02.012",
};
const K2 = {
  type: "article-journal",
  title: "小児の架空症例の画像所見",
  author: [{ family: "Corrêa", given: "José" }],
  "container-title": "日本小児放射線学会雑誌",
  issued: { "date-parts": [[2024]] },
  volume: "44", issue: "8", page: "e230216",
};
const K3 = { ...K1, title: "Old snapshot title", DOI: "10.1000/k3", author: [{ family: "Zed", given: "A" }] };
function input(styleId, cites, extra) {
  return Object.assign({ styleXml: style(styleId), locales: { "en-US": EN }, doiAlways: false, cites: cites, fresh: {} }, extra || {});
}
const P = (...keys) => ({ items: keys.map((k) => ({ key: k, csl: { K1, K2, K3 }[k] })) });

check("render vancouver: 番号は文書順の初出順・複製 CC も 1 個ずつ・アクセントと和文", () => {
  // 文書順 = [K2], [K1,K2], [K2]（複製）→ K2 = 1・K1 = 2
  const out = R.render(input("vancouver", [P("K2"), P("K1", "K2"), P("K2")]));
  assert.deepStrictEqual(out.cites.map((c) => c.text), ["(1)", "(1,2)", "(1)"]);
  assert.strictEqual(out.items, 2);
  const lines = out.bib.text.split("\n");
  assert.strictEqual(lines.length, 2);
  assert.ok(lines[0].startsWith("1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌. 2024;44(8):e230216"), lines[0]);
  assert.ok(lines[1].startsWith("2. Stoffel EM, Goggins M. Pancreatic cancer: changing epidemiology. Gastroenterology."), lines[1]);
  assert.strictEqual(out.bib.runs, "", "Vancouver の文献リストは書式なし");
});

check("render AMA: 上付きの引用と斜体の誌名（run の位置）", () => {
  const out = R.render(input("american-medical-association", [P("K1"), P("K1", "K2")]));
  assert.deepStrictEqual(out.cites.map((c) => [c.text, c.runs]), [["1", "0:1:s"], ["1,2", "0:3:s"]]);
  const sp = spans(out.bib);
  assert.ok(sp.some(([t, f]) => t === "Gastroenterology" && f === "i"), JSON.stringify(sp));
  assert.ok(out.bib.text.startsWith("1. Stoffel EM"), out.bib.text);
});

check("render: 蔵書（fresh）の最新を優先・無い key は snapshot（後の payload の snapshot が勝つ）", () => {
  const fresh = { K1: { ...K1, title: "Fresh title from library" } };
  const oldK3 = { items: [{ key: "K3", csl: { ...K3, title: "First snapshot" } }] };
  const out = R.render(input("vancouver", [P("K1"), oldK3, P("K3")], { fresh }));
  assert.ok(out.bib.text.includes("Fresh title from library"), out.bib.text);
  assert.ok(!out.bib.text.includes("Pancreatic cancer"), "snapshot の題名は使わない");
  assert.ok(out.bib.text.includes("Old snapshot title") && !out.bib.text.includes("First snapshot"), out.bib.text);
});

check("render AJR + doiAlways: DOI を末尾に足す（cite-core の withIdentifiers）", () => {
  const off = R.render(input("american-journal-of-roentgenology", [P("K2")]));
  const k2 = { ...K2, DOI: "10.1000/xyz" };
  const on = R.render(input("american-journal-of-roentgenology", [{ items: [{ key: "K2", csl: k2 }] }], { doiAlways: true }));
  assert.ok(!off.bib.text.includes("DOI"), off.bib.text);
  assert.ok(on.bib.text.endsWith("DOI: 10.1000/xyz"), on.bib.text);
  assert.strictEqual(on.cites[0].text, "[1]");
});

check("render radiology: 番号の後ろの空白はスタイルのまま（足さない）", () => {
  const out = R.render(input("radiology", [P("K1")]));
  assert.ok(out.bib.text.startsWith("1. Stoffel EM"), out.bib.text);
  assert.ok(!out.bib.text.startsWith("1.  "), "空白は 1 つ");
});

// ---------- エンジンは 1 回だけ・足りない言語は need で返す ----------
const fs = require("fs");
const path = require("path");
const harness = (f) => fs.readFileSync(path.join(__dirname, "../app/harness/cite", f), "utf8");
const DE = harness("locales-de-DE.xml");
const DER = harness("der-radiologe.csl"); // default-locale="de-DE"
const W = { type: "webpage", title: "Web thing", URL: "https://example.org/x", accessed: { "date-parts": [[2024, 3, 5]] }, issued: { "date-parts": [[2020]] }, author: [{ family: "A", given: "B" }] };
const B = { type: "chapter", title: "Ch", editor: [{ family: "Ed", given: "X" }], "container-title": "Book", publisher: "Pub", "publisher-place": "Berlin", issued: { "date-parts": [[2019]] }, page: "1-10", author: [{ family: "C", given: "D" }] };
const DCITES = [P("K1"), { items: [{ key: "W", csl: W }, { key: "B", csl: B }] }];

/** fn の間に作られた CSL.Engine の数（Proxy で包む = citeproc の中から CSL.Engine.xxx を読んでも同じ物が見える） */
function engines(fn) {
  const orig = CSL.Engine;
  let n = 0;
  CSL.Engine = new Proxy(orig, {
    construct(t, args) {
      n++;
      return Reflect.construct(t, args);
    },
  });
  try {
    return [fn(), n];
  } finally {
    CSL.Engine = orig;
  }
}

check("render: en-US だけのスタイルはエンジン 1 回・need なし", () => {
  const [out, n] = engines(() => R.render(input("vancouver", [P("K1"), P("K1", "K2")])));
  assert.strictEqual(n, 1);
  assert.ok(!("need" in out), JSON.stringify(out.need));
  assert.deepStrictEqual(out.cites.map((c) => c.text), ["(1)", "(1,2)"]);
});

check("render: default-locale=de-DE を locales 無しで呼ぶと結果（en-US の語彙）と need: [de-DE]・エンジン 1 回", () => {
  const [out, n] = engines(() => R.render({ styleXml: DER, locales: { "en-US": EN }, cites: DCITES, fresh: {} }));
  assert.strictEqual(n, 1);
  assert.deepStrictEqual(out.need, ["de-DE"]);
  assert.strictEqual(out.items, 3);
  assert.ok(out.bib.text.includes("Accessed: 05. March 2024"), out.bib.text);
});

check("render: locales の値が null の言語は need に入れない（en-US の語彙で代用）", () => {
  const out = R.render({ styleXml: DER, locales: { "en-US": EN, "de-DE": null }, cites: DCITES, fresh: {} });
  assert.ok(!("need" in out), JSON.stringify(out.need));
  assert.ok(out.bib.text.includes("(ed) Book"), out.bib.text);
});

check("render: de-DE を渡せば need なしで独語の語彙", () => {
  const out = R.render({ styleXml: DER, locales: { "en-US": EN, "de-DE": DE }, cites: DCITES, fresh: {} });
  assert.ok(!("need" in out), JSON.stringify(out.need));
  assert.ok(out.bib.text.includes("Zugegriffen: 05. März 2024"), out.bib.text);
});

check("render: default-locale=de（言語だけ）は citeproc の解釈どおり need: [de-DE]", () => {
  const xml = style("vancouver").replace("<style ", '<style default-locale="de" ');
  const out = R.render(input("vancouver", [P("K1")], { styleXml: xml }));
  assert.deepStrictEqual(out.need, ["de-DE"]);
});

// 先に取り揃える言語 = citeproc がエンジンを作るときに要求する名前（en-US を除く・基 → 本）
const STYLE_LOCALES = [
  ["de", ["de-DE"]],
  ["de-AT", ["de-DE", "de-AT"]],
  ["pt-BR", ["pt-PT", "pt-BR"]],
  ["en-GB", ["en-GB"]],
  ["xx-YY", ["xx-YY"]],
  ["de-de", ["de-DE"]],
  ["de_AT", ["de-DE", "de-AT"]],
  ["fr", ["fr-FR"]],
  ["en-us", []],
  ["en-US", []],
  ["", []],
  [undefined, []],
  ["zz-ZZ-zz", []],
  ["de-DE de-AT", []],
];
for (const [dl, want] of STYLE_LOCALES) {
  check(`styleLocales(${JSON.stringify(dl)}) = ${JSON.stringify(want)}`, () => {
    assert.deepStrictEqual(R.styleLocales(dl), want);
  });
}
check("styleLocales は citeproc が実際に要求する名前とずれない（同じ default-locale のスタイルでエンジンを作った後の requested）", () => {
  for (const [dl] of STYLE_LOCALES) {
    if (!dl) continue;
    const xml = style("vancouver").replace("<style ", `<style default-locale="${dl}" `);
    const core = new OpenRefCite.CiteCore(CSL, xml, { "en-US": EN });
    core.setItems({ K1 });
    let broken = false;
    try {
      core.register(["K1"]);
    } catch (e) {
      broken = true; // エンジンを作れない default-locale = 先に取りに行かない
    }
    if (broken) assert.deepStrictEqual(R.styleLocales(dl), [], dl);
    else assert.deepStrictEqual(R.styleLocales(dl), core.requested.filter((l) => l !== "en-US"), dl);
  }
  // 壊れた例は本当にエンジンが落ちること（上の分岐の対照）
  for (const dl of ["zz-ZZ-zz", "de-DE de-AT"]) {
    const xml = style("vancouver").replace("<style ", `<style default-locale="${dl}" `);
    assert.throws(() => new OpenRefCite.CiteCore(CSL, xml, { "en-US": EN }).register([]), /language tag/i, dl);
  }
});

check("OpenRefDotm.locales は無い（言語は render の need で返す）", () => {
  assert.strictEqual(R.locales, undefined);
});

// ---------- 出力は前の実装と同じ（前の実装の render の出力を固定値にした物） ----------
const GOLDEN = {
  "vancouver": {
    cites: [["(1)",""],["(1,2)",""],["(2,3)",""],["(1)",""]],
    bib: ["1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌. 2024;44(8):e230216.\n2. Stoffel EM, Goggins M. Fresh title. Gastroenterology. 2023 Feb;164(5):752–65. doi:10.1053/j.gastro.2023.02.012\n3. Zed A. Old snapshot title. Gastroenterology. 2023 Feb;164(5):752–65. doi:10.1000/k3",""],
    items: 3,
  },
  "american-medical-association": {
    cites: [["1","0:1:s"],["1,2","0:3:s"],["2,3","0:3:s"],["1","0:1:s"]],
    bib: ["1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌. 2024;44(8):e230216.\n2. Stoffel EM, Goggins M. Fresh title. Gastroenterology. 2023;164(5):752-765. doi:10.1053/j.gastro.2023.02.012\n3. Zed A. Old snapshot title. Gastroenterology. 2023;164(5):752-765. doi:10.1000/k3","99:16:i,201:16:i"],
    items: 3,
  },
  "american-journal-of-roentgenology": {
    cites: [["[1]",""],["[1, 2]",""],["[2, 3]",""],["[1]",""]],
    bib: ["1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌 2024; 44:e230216\n2. Stoffel EM, Goggins M. Fresh title. Gastroenterology 2023; 164:752–765\n3. Zed A. Old snapshot title. Gastroenterology 2023; 164:752–765","95:16:i,160:16:i"],
    items: 3,
  },
  "american-journal-of-roentgenology+doi": {
    cites: [["[1]",""],["[1, 2]",""],["[2, 3]",""],["[1]",""]],
    bib: ["1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌 2024; 44:e230216\n2. Stoffel EM, Goggins M. Fresh title. Gastroenterology 2023; 164:752–765. DOI: 10.1053/j.gastro.2023.02.012\n3. Zed A. Old snapshot title. Gastroenterology 2023; 164:752–765. DOI: 10.1000/k3","95:16:i,195:16:i"],
    items: 3,
  },
  "radiology": {
    cites: [["(1)",""],["(1,2)",""],["(2,3)",""],["(1)",""]],
    bib: ["1. Corrêa J. 小児の架空症例の画像所見. 日本小児放射線学会雑誌. 2024;44(8):e230216.\n2. Stoffel EM, Goggins M. Fresh title. Gastroenterology. 2023;164(5):752–765. doi: 10.1053/j.gastro.2023.02.012.\n3. Zed A. Old snapshot title. Gastroenterology. 2023;164(5):752–765. doi: 10.1000/k3.",""],
    items: 3,
  },
  "der-radiologe": {
    cites: [["[3]",""],["[1, 2]",""]],
    bib: ["1. A B (2020) Web thing. https://example.org/x. Zugegriffen: 05. März 2024\n2. C D (2019) Ch. In: Ed X (Hrsg) Book. Pub, Berlin, S 1–10\n3. Stoffel EM, Goggins M (2023) Pancreatic cancer: changing epidemiology. Gastroenterology 164:752–765. https://doi.org/10.1053/j.gastro.2023.02.012",""],
    items: 3,
  },
  "der-radiologe-en": {
    cites: [["[3]",""],["[1, 2]",""]],
    bib: ["1. A B (2020) Web thing. https://example.org/x. Accessed: 05. March 2024\n2. C D (2019) Ch. In: Ed X (ed) Book. Pub, Berlin, pp 1–10\n3. Stoffel EM, Goggins M (2023) Pancreatic cancer: changing epidemiology. Gastroenterology 164:752–765. https://doi.org/10.1053/j.gastro.2023.02.012",""],
    items: 3,
  },
};
const GCITES = [P("K2"), P("K1", "K2"), P("K3", "K1"), P("K2")];
for (const [name, want] of Object.entries(GOLDEN)) {
  check("render の出力が前の実装と同じ: " + name, () => {
    let inp;
    if (name.startsWith("der-radiologe")) {
      inp = { styleXml: DER, locales: name === "der-radiologe" ? { "en-US": EN, "de-DE": DE } : { "en-US": EN }, doiAlways: false, cites: DCITES, fresh: {} };
    } else {
      const id = name.replace(/\+doi$/, "");
      inp = input(id, GCITES, { doiAlways: name.endsWith("+doi"), fresh: { K1: { ...K1, title: "Fresh title" } } });
    }
    const out = R.render(inp);
    assert.deepStrictEqual(out.cites.map((c) => [c.text, c.runs]), want.cites);
    assert.deepStrictEqual([out.bib.text, out.bib.runs], want.bib);
    assert.strictEqual(out.items, want.items);
  });
}

// ---------- citeproc の警告 ----------
check("render: citeproc の警告はその回の warnings に入り、次の回へ持ち越さない・console へ出さない", () => {
  const bad = style("vancouver").replace(/<text /, '<text bogus-attr="1" ');
  assert.notStrictEqual(bad, style("vancouver"));
  const debug = CSL.debug;
  const logged = [];
  const log = console.log;
  console.log = (...a) => logged.push(a.join(" "));
  let w1, w2;
  try {
    w1 = R.render(input("vancouver", [P("K1")], { styleXml: bad })).warnings;
    w2 = R.render(input("vancouver", [P("K1")])).warnings;
  } finally {
    console.log = log;
  }
  assert.strictEqual(w1.length, 1, JSON.stringify(w1));
  assert.ok(w1[0].includes("bogus-attr"), w1[0]);
  assert.deepStrictEqual(w2, []);
  assert.deepStrictEqual(logged, []);
  assert.strictEqual(CSL.debug, debug, "CSL.debug は元に戻す");
});

check("render: 警告は 1 回の render で 50 件まで", () => {
  const attrs = Array.from({ length: 60 }, (_, i) => `bogus${i}="1"`).join(" ");
  const bad = style("vancouver").replace(/<text /, `<text ${attrs} `);
  const w = R.render(input("vancouver", [P("K1")], { styleXml: bad })).warnings;
  assert.strictEqual(w.length, 50);
});

check("render: 例外で抜けても CSL.debug は元に戻す", () => {
  const debug = CSL.debug;
  assert.throws(() => R.render(input("vancouver", [P("K1")], { styleXml: "<style" })));
  assert.strictEqual(CSL.debug, debug);
});

// ---------- 原型の名前の key ----------
check("render: key が原型の名前の引用も整形される・蔵書（fresh の own）があれば蔵書が勝ち、無ければ snapshot", () => {
  const snap = (key, title) => ({ items: [{ key, csl: { ...K2, title } }] });
  // fresh の own = toString / constructor。hasOwnProperty / __proto__ は fresh に無い（原型から受け継ぐだけ = 蔵書の書誌として読まない）
  const fresh = { toString: { ...K2, title: "Fresh toString" }, constructor: { ...K2, title: "Fresh constructor" } };
  const out = R.render(
    input("vancouver", [snap("toString", "Title toString"), snap("__proto__", "Title proto"), snap("constructor", "Title constructor"), snap("hasOwnProperty", "Title hasOwnProperty"), snap("toString", "Title toString")], { fresh })
  );
  assert.deepStrictEqual(out.cites.map((c) => c.text), ["(1)", "(2)", "(3)", "(4)", "(1)"]);
  assert.strictEqual(out.items, 4);
  const lines = out.bib.text.split("\n");
  assert.ok(lines[0].includes("Fresh toString"), lines[0]);
  assert.ok(lines[1].includes("Title proto"), lines[1]);
  assert.ok(lines[2].includes("Fresh constructor"), lines[2]);
  assert.ok(lines[3].includes("Title hasOwnProperty"), lines[3]);
});

// ---------- connectd の入口（JSON の文字列）: "__proto__" という名前のプロパティはどの深さでも読まない ----------
const json = (o) => JSON.stringify(o);
check("renderJson: csl の最上位の __proto__ の DOI / URL を doiAlways で書誌に付けない", () => {
  const text = json(input("american-journal-of-roentgenology", [], { doiAlways: true }))
    .replace('"cites":[]', '"cites":[{"items":[{"key":"S","csl":{"type":"article-journal","title":"Proto title","author":[{"family":"P","given":"Q"}],"container-title":"J","issued":{"date-parts":[[2020]]},"__proto__":{"DOI":"10.1000/inherited"}}}]},{"items":[{"key":"F","csl":{"title":"x"}}]}]')
    .replace('"fresh":{}', '"fresh":{"F":{"type":"article-journal","title":"Fresh proto","__proto__":{"URL":"https://example.org/inherited"}}}');
  assert.ok(text.includes('"__proto__":{"DOI"') && text.includes('"__proto__":{"URL"'), text.slice(-400));
  const out = R.renderJson(text);
  assert.ok(out.bib.text.includes("Proto title") && out.bib.text.includes("Fresh proto"), out.bib.text);
  assert.ok(!out.bib.text.includes("inherited"), out.bib.text);
});

check("renderJson: 入れ子（issued）の __proto__ の season を受け継がない", () => {
  const text = json(input("vancouver", [], {})).replace(
    '"cites":[]',
    '"cites":[{"items":[{"key":"S","csl":{"type":"article-journal","title":"Season title","author":[{"family":"P","given":"Q"}],"container-title":"J","issued":{"__proto__":{"season":"1"},"date-parts":[[2021]]}}}]}]'
  );
  assert.ok(text.includes('"__proto__":{"season"'));
  const out = R.renderJson(text);
  assert.ok(out.bib.text.endsWith("2021."), out.bib.text);
  assert.ok(!out.bib.text.includes("Spring"), out.bib.text);
});

check("renderJson: key の値が __proto__ の引用は整形される・fresh の \"__proto__\" という名前の項目は読まない（snapshot で整形）", () => {
  const snap = (key, title) => ({ items: [{ key, csl: { ...K2, title } }] });
  const text = json(input("vancouver", [snap("__proto__", "Title proto"), snap("toString", "Title toString")], { fresh: { PLACEHOLDER: { ...K2, title: "Fresh proto" } } })).replace('"PLACEHOLDER"', '"__proto__"');
  const out = R.renderJson(text);
  assert.deepStrictEqual(out.cites.map((c) => c.text), ["(1)", "(2)"]);
  const lines = out.bib.text.split("\n");
  assert.ok(lines[0].includes("Title proto"), lines[0]);
  assert.ok(lines[1].includes("Title toString"), lines[1]);
  assert.ok(!out.bib.text.includes("Fresh proto"), out.bib.text);
});

console.log(failures ? `\n${failures} FAILED` : "\nALL PASS");
process.exit(failures ? 1 : 0);
