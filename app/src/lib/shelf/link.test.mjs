/* 本棚の本を指すリンク（openref://shelf?shelf=&path=&page=）の解釈と引き当て（node app/src/lib/shelf/link.test.mjs・Node 22.18+ の type stripping・jsdom）。
   ① 解釈: パーセントエンコード・`+` は空白（名前の `+` は %2B）・NFC / NFD・絶対パス / `..` / `.` / 空の成分の拒否・頁の形・host の大小
   ② 描画の分類: md と html のリンクが本棚の遷移になる（markdown-it の正規化を通っても同じ値）・本棚のリンクとして読めなければ今までどおり
      （key があれば文献・無ければ何もしない）・
      作者の HTML が本棚の遷移の印を作れない・右クリックの項目は「開く」と「リンクをコピー」
   ③ 棚の引き当て: 自動の棚が先・同じ順位に同じ名前が 2 つなら開かない・無い棚・root の名前が NFD
   ④ 本の引き当て: 相対パスの一致（NFD のファイル名）・1 冊として表示の棚の original.pdf・棚の外 / 前方一致だけの本は引かない
   ⑤ toast に入れる利用者の文字列: 空白の並びを 1 つ・制御文字と向きの制御文字を除く・長ければ「…」で切る
   出力 = `shelf link: ok (N tests)` */
import assert from "node:assert/strict";
import { JSDOM } from "jsdom";
import { findBookByRel, isShelfLink, oneLine, parseShelfLink, rootName, shelfByName } from "./link.ts";
import { renderMarkdown } from "../wiki/render/md.ts";
import { finish, navOf, purify } from "../wiki/render/sanitize.ts";

let tests = 0;
const q = (s) => encodeURIComponent(s);
const NFC = "教科書_ガイドブック";
const NFD = NFC.normalize("NFD");
assert.notEqual(NFC, NFD, "試験の前提: 濁点を含む名前は NFD で別の綴りになる");

// ---- ① 解釈 ----
{
  assert.deepEqual(parseShelfLink(`openref://shelf?shelf=${q(NFC)}&path=${q("胸部/Sample Atlas (2nd).pdf")}&page=12`), {
    shelf: NFC,
    path: "胸部/Sample Atlas (2nd).pdf",
    page: 12,
  });
  // `+` は空白・名前の `+` は %2B
  assert.deepEqual(parseShelfLink("openref://shelf?shelf=A+B&path=C%2BD/E+F.pdf"), { shelf: "A B", path: "C+D/E F.pdf", page: null });
  // NFD で書かれても NFC にそろえる（棚の名前とパスの両方）
  const d = parseShelfLink(`openref://shelf?shelf=${q(NFD)}&path=${q(`${NFD}/ガイド.pdf`.normalize("NFD"))}`);
  assert.equal(d.shelf, NFC);
  assert.equal(d.path, `${NFC}/ガイド.pdf`);
  // 全角の `／` は区切りでなく字のまま
  assert.equal(parseShelfLink(`openref://shelf?shelf=x&path=${q("a／b.pdf")}`).path, "a／b.pdf");
  // 順序は問わない・# の後は読まない・host と scheme の大小は無視
  assert.deepEqual(parseShelfLink("OPENREF://Shelf?page=3&path=a.pdf&shelf=x#frag"), { shelf: "x", path: "a.pdf", page: 3 });
  // 断る形（null）: 絶対パス・`..`・`.`・空の成分・末尾の `/`・空・無い・棚の名前の `/`・`..`・空
  for (const bad of [
    "openref://shelf?shelf=x&path=%2FUsers%2Fa.pdf",
    "openref://shelf?shelf=x&path=/a.pdf",
    "openref://shelf?shelf=x&path=a/../b.pdf",
    "openref://shelf?shelf=x&path=..%2Fb.pdf",
    "openref://shelf?shelf=x&path=./b.pdf",
    "openref://shelf?shelf=x&path=a//b.pdf",
    "openref://shelf?shelf=x&path=a/",
    "openref://shelf?shelf=x&path=",
    "openref://shelf?shelf=x",
    "openref://shelf?shelf=a%2Fb&path=c.pdf",
    "openref://shelf?shelf=..&path=c.pdf",
    "openref://shelf?shelf=&path=c.pdf",
    "openref://shelf?path=c.pdf",
    "openref://shelf",
  ]) {
    assert.equal(parseShelfLink(bad), null, bad);
  }
  // 頁: 1 以上の整数だけ・違う形は省いたのと同じ（読書位置から開く）
  const pg = (v) => parseShelfLink(`openref://shelf?shelf=x&path=a.pdf&page=${v}`).page;
  assert.equal(pg("1"), 1);
  assert.equal(pg("007"), 7);
  for (const v of ["0", "-3", "2.5", "abc", "", "1e3", "%20", "99999999999999999999"]) assert.equal(pg(v), null, v);
  // 本棚の形でないもの
  for (const not of ["openref://open?key=K", "openref://shelves?shelf=x&path=a.pdf", "openref://shelfx", "openref:shelf?shelf=x&path=a.pdf", "https://shelf?shelf=x&path=a.pdf"]) {
    assert.equal(isShelfLink(not), false, not);
    assert.equal(parseShelfLink(not), null, not);
  }
  tests++;
}

// ---- ② 描画の分類 ----
{
  const win = new JSDOM("").window;
  const labels = { openExternal: "open", playFailed: "fail", moreRows: (n) => `more ${n}`, externalImage: "img:", unresolved: "unres", pdf: "pdf" };
  const ctx = (over = {}) => ({ root: "/Users/me/vault", path: "notes/page.md", kind: "md", links: [], labels, ...over });
  const md = (src) => {
    const frag = purify(win, renderMarkdown(src));
    finish(frag, ctx());
    const box = win.document.createElement("div");
    box.append(frag);
    return [...box.querySelectorAll("a")].map(navOf);
  };
  const html = (src) => {
    const frag = purify(win, src);
    finish(frag, ctx({ kind: "html", path: "pages/p.html" }));
    const box = win.document.createElement("div");
    box.append(frag);
    return [...box.querySelectorAll("a")].map(navOf);
  };
  const want = { t: "shelf", shelf: NFC, path: "胸部/Sample Atlas (2nd).pdf", page: 12 };
  // md: エンコードした形・エンコードしない和文（markdown-it が %XX に直す）・NFD
  assert.deepEqual(md(`[p.12](openref://shelf?shelf=${q(NFC)}&path=${q("胸部/Sample Atlas (2nd).pdf")}&page=12)`), [want]);
  assert.deepEqual(md(`[p.12](<openref://shelf?shelf=${NFC}&path=胸部/Sample%20Atlas%20%282nd%29.pdf&page=12>)`), [want]);
  assert.deepEqual(md(`[p.12](openref://shelf?shelf=${q(NFD)}&path=${q("胸部/Sample Atlas (2nd).pdf")}&page=12)`), [want]);
  // 頁なし = page: null
  assert.deepEqual(md(`[x](openref://shelf?shelf=x&path=a.pdf)`), [{ t: "shelf", shelf: "x", path: "a.pdf", page: null }]);
  // html（属性の &amp; も同じ）
  assert.deepEqual(html(`<a href="openref://shelf?shelf=${q(NFC)}&amp;path=${q("胸部/Sample Atlas (2nd).pdf")}&amp;page=12">p</a>`), [want]);
  // 本棚のリンクとして読めない = 今までどおり（key があれば文献・無ければ何もしない）。読めれば key が付いていても本棚
  assert.deepEqual(md(`[a](openref://shelf?shelf=x&path=../a.pdf) [b](openref://shelf?shelf=x&path=a.pdf&key=K)`), [
    { t: "none" },
    { t: "shelf", shelf: "x", path: "a.pdf", page: null },
  ]);
  assert.deepEqual(md(`[a](openref://shelf?key=K)`), [{ t: "item", key: "K", page: null, att: null }]);
  assert.deepEqual(md(`[a](openref://shelf?shelf=a&path=../x&key=K)`), [{ t: "item", key: "K", page: null, att: null }]);
  // 文献のリンクは今のまま
  assert.deepEqual(md(`[k](openref://open?key=K&page=3)`), [{ t: "item", key: "K", page: 3, att: null }]);
  // 作者の HTML は本棚の遷移の印を作れない（data-* は消える・ほかの遷移の分類で上書き）
  assert.deepEqual(html(`<a href="https://e.org" data-wk-shelf="x" data-wk-shelf-path="a.pdf">e</a>`), [{ t: "ext", url: "https://e.org" }]);
  assert.deepEqual(html(`<a data-wk-shelf="x" data-wk-shelf-path="a.pdf">e</a>`), [{ t: "none" }]);
  tests++;
}

// ---- ③ 棚の引き当て ----
{
  const shelves = [
    { root: "/Users/u/Drive/OpenCarrel/Shelf/教科書", auto: true },
    { root: "/Volumes/外付け/教科書", auto: false },
    { root: "/Users/u/本/雑誌", auto: false },
    { root: "/Volumes/古い/雑誌", auto: false },
    { root: `/Users/u/Drive/OpenCarrel/Shelf/${NFD}`, auto: true },
    { root: "/Users/u/末尾/", auto: false },
  ];
  // 自動の棚が先（履歴に同じ名前があっても）
  assert.deepEqual(shelfByName(shelves, "教科書"), { root: "/Users/u/Drive/OpenCarrel/Shelf/教科書" });
  // 履歴だけに 2 つ = 開かない
  assert.deepEqual(shelfByName(shelves, "雑誌"), { error: "ambiguous" });
  // 自動の棚に 2 つ（NFC と NFD の綴り）= 開かない
  assert.deepEqual(shelfByName([...shelves, { root: `/Users/u/Drive/OpenCarrel/Shelf/${NFC}`, auto: true }], NFC), { error: "ambiguous" });
  // root の名前が NFD でも NFC の名前で引ける
  assert.deepEqual(shelfByName(shelves, NFC), { root: `/Users/u/Drive/OpenCarrel/Shelf/${NFD}` });
  // 無い棚・途中の成分では引かない・末尾の `/`
  assert.deepEqual(shelfByName(shelves, "辞書"), { error: "missing" });
  assert.deepEqual(shelfByName(shelves, "Shelf"), { error: "missing" });
  assert.deepEqual(shelfByName(shelves, "末尾"), { root: "/Users/u/末尾/" });
  assert.equal(rootName(`/a/${NFD}/`), NFC);
  // 履歴だけの 1 つ
  assert.deepEqual(shelfByName(shelves.slice(1), "教科書"), { root: "/Volumes/外付け/教科書" });
  tests++;
}

// ---- ④ 本の引き当て ----
{
  const root = "/Users/u/Shelf/雑誌";
  const books = [
    { id: "a", path: `${root}/2025-01/特集_肝臓/記事_1/original.pdf` }, // 1 冊として表示の棚では題名が「記事_1」になる本
    { id: "b", path: `${root}/総論/${"ガイドブック.pdf".normalize("NFD")}` },
    { id: "c", path: `${root}-別/総論/x.pdf` }, // 名前の前方が同じ別の棚
    { id: "d", path: `${root}/総論/x.pdf` },
  ];
  assert.equal(findBookByRel(root, books, "2025-01/特集_肝臓/記事_1/original.pdf")?.id, "a");
  assert.equal(findBookByRel(root, books, "総論/ガイドブック.pdf")?.id, "b", "ディスクの名前が NFD");
  assert.equal(findBookByRel(root, books, "総論/ガイドブック.pdf".normalize("NFD"))?.id, "b", "渡した名前も NFD");
  assert.equal(findBookByRel(root, books, "総論/x.pdf")?.id, "d", "前方が同じ別の棚の本を引かない");
  assert.equal(findBookByRel(`${root}/`, books, "総論/x.pdf")?.id, "d", "root の末尾の /");
  assert.equal(findBookByRel(root, books, "x.pdf"), null, "ファイル名だけでは引かない");
  assert.equal(findBookByRel(root, books, "総論/X.pdf"), null, "大小は区別する");
  assert.equal(findBookByRel(root, books, "2025-01/特集_肝臓/記事_1"), null, "フォルダは本でない");
  tests++;
}

// ---- ⑤ toast の 1 行 ----
{
  assert.equal(oneLine("本の\n棚\t  名前\r\n"), "本の 棚 名前", "改行・タブ・空白の並び");
  assert.equal(oneLine("a\u0000b\u0007c\u007fd\u009fe"), "abcde", "制御文字");
  assert.equal(oneLine("\u202efdp.txt\u202c \u2066x\u2069\u200f\u061c"), "fdp.txt x", "向きの制御文字");
  assert.equal(oneLine("$&$1$$"), "$&$1$$");
  const long = "あ".repeat(100);
  assert.equal(oneLine(long), "あ".repeat(79) + "…");
  assert.equal(Array.from(oneLine(long)).length, 80);
  assert.equal(oneLine("😀".repeat(81)), "😀".repeat(79) + "…", "サロゲートの途中で切らない");
  assert.equal(oneLine("x".repeat(80)), "x".repeat(80), "80 字ちょうどは切らない");
  assert.equal(oneLine("abcdef", 4), "abc…");
  tests++;
}

console.log(`shelf link: ok (${tests} tests)`);
