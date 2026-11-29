// 本棚の EPUB の読み手の土台（Svelte 非依存）: 項目を Rust から 1 つずつ受けて blob URL にする・本文（XHTML）を信用しない HTML として
// 無害化してから blob の文書にする。読み手（ShelfEpub.svelte）は iframe に sandbox="allow-same-origin"（allow-scripts なし）で載せる。
// 守り = ① sandbox でスクリプトを動かさない ② 文書の頭の CSP（default-src 'none'・blob: と data: だけ）でネットワークへ出さない
// ③ ここで script・on* 属性・外の URL・iframe / object / embed・meta refresh・base を外す（①② が効かない場合の重ね）。
// 本の中の URL は zip の中のパスに解決できた物だけ blob URL に差し替え、それ以外は外す（外の URL を残さない）

import { decodeCss } from "../wiki/render/css.ts";

export interface EpubToc {
  label: string;
  href: string;
  children: EpubToc[];
}
export interface EpubInfo {
  title: string;
  layout: "reflowable" | "pre-paginated";
  dir: "ltr" | "rtl" | null;
  spine: { href: string; linear: boolean }[];
  toc: EpubToc[];
  cover: string | null;
  types: Record<string, string>;
}

/** 本の文書の頭に置く CSP（スクリプトもネットワークも無し・本の項目の blob と data: だけ） */
export const EPUB_CSP = "default-src 'none'; img-src blob: data:; style-src blob: 'unsafe-inline'; font-src blob: data:; media-src blob:";

/** 相対の href を zip の中のパスへ（base = 参照する側のパス）。外へ出る・絶対 URL・スキーム付き = null（Rust の shelf::epub::resolve と同じ規則） */
export function resolveHref(base: string, href: string): string | null {
  const h = href.trim();
  if (!h || /^[a-z][a-z0-9+.-]*:/i.test(h) || h.startsWith("/") || h.startsWith("\\")) return null;
  const hash = h.indexOf("#");
  const pathPart = (hash >= 0 ? h.slice(0, hash) : h).split("?")[0];
  const frag = hash >= 0 ? h.slice(hash + 1) : "";
  let decoded: string;
  try {
    decoded = decodeURIComponent(pathPart);
  } catch {
    return null;
  }
  let segs: string[];
  if (!decoded) segs = base.split("/");
  else {
    segs = base.includes("/") ? base.slice(0, base.lastIndexOf("/")).split("/") : [];
    for (const s of decoded.split("/")) {
      if (s === "" || s === ".") continue;
      if (s === "..") {
        if (!segs.length) return null;
        segs.pop();
      } else segs.push(s);
    }
  }
  const joined = segs.join("/");
  return frag ? `${joined}#${frag}` : joined;
}

const EXT_TYPES: Record<string, string> = {
  xhtml: "application/xhtml+xml",
  html: "text/html",
  htm: "text/html",
  css: "text/css",
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  svg: "image/svg+xml",
  otf: "font/otf",
  ttf: "font/ttf",
  woff: "font/woff",
  woff2: "font/woff2",
  mp3: "audio/mpeg",
  mp4: "video/mp4",
};

/** 項目の media-type（目録 → 拡張子）。分からなければ application/octet-stream */
export function typeOf(info: Pick<EpubInfo, "types">, path: string): string {
  const t = info.types[path]?.split(/[;,\s]/)[0].trim().toLowerCase();
  if (t) return t;
  const ext = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
  return EXT_TYPES[ext] ?? "application/octet-stream";
}

/** 本文のバイト列 → 文字列（BOM で UTF-16 を見分ける・既定は UTF-8） */
export function decodeText(buf: ArrayBuffer): string {
  const b = new Uint8Array(buf);
  let enc = b[0] === 0xfe && b[1] === 0xff ? "utf-16be" : b[0] === 0xff && b[1] === 0xfe ? "utf-16le" : "utf-8";
  if (enc === "utf-8") {
    // 古い EPUB 2 の Shift_JIS / EUC-JP（XML 宣言の encoding か meta の charset。先頭 1 KB の ASCII だけ見る）
    const head = String.fromCharCode(...b.subarray(0, 1024)).replace(/[^\x20-\x7e]/g, " ");
    const label = /<\?xml[^>]*encoding\s*=\s*["']([\w.:-]+)["']/i.exec(head)?.[1] ?? /<meta[^>]*charset\s*=\s*["']?([\w.:-]+)/i.exec(head)?.[1];
    if (label && !/^utf-?8$/i.test(label)) {
      try {
        return new TextDecoder(label).decode(b);
      } catch {
        // 知らない名前 = UTF-8 のまま
      }
    }
  }
  return new TextDecoder(enc).decode(b);
}

/** 1 項目を受ける関数（Rust の shelf_epub_entry） */
export type FetchEntry = (name: string) => Promise<ArrayBuffer>;

const XHTML = "http://www.w3.org/1999/xhtml";
const XLINK = "http://www.w3.org/1999/xlink";
/** 消す要素（中身ごと）。form は送れば iframe が外へ出る = 外す。SMIL（set / animate…）は属性を外の URL へ差し替えられる = 外す */
const DROP_TAGS = new Set(["script", "noscript", "iframe", "frame", "frameset", "object", "embed", "applet", "base", "portal", "form", "template", "set", "animate", "animatemotion", "animatetransform", "animatecolor", "discard"]);
/** href 以外の URL の属性（要素 → 属性）。href（どの名前空間でも）は別に扱う */
const SRC_ATTRS: [string, string][] = [
  ["img", "src"],
  ["source", "src"],
  ["video", "src"],
  ["video", "poster"],
  ["audio", "src"],
  ["track", "src"],
  ["input", "src"],
];
/** href を本の項目へ差し替えてよい要素（ほかの要素の href は # の参照だけ残す） */
const HREF_LOAD = new Set(["image", "feimage", "use"]);
/** 何に使われても外す属性 */
const DROP_ATTRS = new Set(["srcset", "imagesrcset", "ping", "action", "formaction", "srcdoc", "background", "lowsrc", "dynsrc", "longdesc", "manifest", "codebase", "data", "archive"]);
/** SVG の画像の中で読んでよい種類（ラスタだけ = SVG の入れ子を作らない） */
const RASTER = /^image\/(png|jpeg|jpg|pjpeg|gif|webp|avif|bmp)$/;
/** blob に付けてよい型（ASCII の許可表）。ほかは application/octet-stream。text/css と image/svg+xml は無害化した物にだけ付ける
    （目録の media-type をそのまま blob に渡さない = 型を偽って CSS / SVG の無害化を迂回させない） */
const BLOB_TYPES = new Set([
  "image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/bmp",
  "font/otf", "font/ttf", "font/woff", "font/woff2", "font/sfnt", "application/font-woff", "application/font-sfnt", "application/vnd.ms-opentype", "application/x-font-ttf", "application/x-font-otf", "application/x-font-truetype", "application/x-font-opentype",
  "audio/mpeg", "audio/mp4", "audio/ogg", "video/mp4", "video/webm",
  // 古い本に多い別名（中身はただの画像・フォント・音声 / 動画・字幕 = 文書としても CSS としても読まれない）
  "image/jpg", "image/pjpeg", "application/x-font-woff", "application/font-woff2", "audio/mp3", "audio/aac", "audio/x-m4a", "audio/m4a", "audio/wav", "audio/x-wav", "audio/webm", "video/quicktime", "video/x-m4v", "video/ogg", "text/vtt",
]);
/** 1 冊の 1 区切り（章）で読む量の上限: 展開後の合計・項目を読む回数（成功も失敗も・空の項目も 1 回）・CSS の入力の字数の合計・
    CSS の url() / @import の数。超えた分は読まない（項目 = 無い扱い・CSS = その CSS を外す）。同時に読む数 */
const SECTION_BYTES = 256 * 1024 * 1024;
const SECTION_FETCHES = 4096;
const SECTION_CSS_CHARS = 8 * 1024 * 1024;
const SECTION_CSS_URLS = 20_000;
const PARALLEL = 4;

/** 参照する側が決める項目の使い道（目録の media-type でなく）: css = link の stylesheet（必ず CSS として無害化）/
    svg = use（必ず SVG として無害化）/ image = img・CSS の url() 等（SVG なら無害化・ほかは許可表の型）/ raster = SVG の画像の中（ラスタだけ） */
export type EpubUse = "css" | "svg" | "image" | "raster";

/** 本の項目の blob URL の置き場（章ごとに 1 つ・章を替えたら dispose で全部返す = 本の全部をメモリに溜めない） */
export class EpubResources {
  private urls = new Map<string, Promise<string | null>>();
  private made: string[] = [];
  private disposed = false;
  private info: EpubInfo;
  private fetchRaw: FetchEntry;
  private bytes = 0;
  private live = 0;
  private waiting: (() => void)[] = [];
  private imports = new Map<string, Promise<string | null>>();
  /** 読んだ回数・CSS の入力の字数・CSS の url() / @import の数（上限は SECTION_*。試験が読む） */
  fetches = 0;
  cssChars = 0;
  cssUrls = 0;
  private warned = false;
  constructor(info: EpubInfo, fetchEntry: FetchEntry) {
    this.info = info;
    this.fetchRaw = fetchEntry;
  }

  private over(what: string) {
    if (!this.warned) console.warn(`shelf epub: section limit reached (${what})`);
    this.warned = true;
  }

  /** 項目を読む（同時に PARALLEL まで・回数が SECTION_FETCHES・合計が SECTION_BYTES を超えたら読まない）。dispose の後は読まない */
  async fetch(name: string): Promise<ArrayBuffer> {
    while (this.live >= PARALLEL) await new Promise<void>((r) => this.waiting.push(r));
    this.live++;
    try {
      if (this.disposed) throw new Error("closed");
      if (++this.fetches > SECTION_FETCHES) {
        this.over("items");
        throw new Error("too many items");
      }
      if (this.bytes > SECTION_BYTES) throw new Error("too large");
      const b = await this.fetchRaw(name);
      this.bytes += b.byteLength;
      if (this.bytes > SECTION_BYTES) throw new Error("too large");
      return b;
    } finally {
      this.live--;
      this.waiting.shift()?.();
    }
  }

  /** zip の中のパス → blob URL（無い・読めない = null）。use = 参照する側が決める使い道（EpubUse）。型は目録を信じない */
  url(path: string, use: EpubUse = "image"): Promise<string | null> {
    if (use === "raster" && !RASTER.test(typeOf(this.info, path))) return Promise.resolve(null);
    const key = `${use}:${path}`;
    let p = this.urls.get(key);
    if (!p) {
      p = this.make(path, use).catch(() => null);
      this.urls.set(key, p);
    }
    return p;
  }

  private blob(data: BlobPart, type: string): string | null {
    if (this.disposed) return null;
    const u = URL.createObjectURL(new Blob([data], { type }));
    this.made.push(u);
    return u;
  }

  private async make(path: string, use: EpubUse): Promise<string | null> {
    const type = typeOf(this.info, path);
    const buf = await this.fetch(path);
    if (use === "css") return this.blob(await this.css(decodeText(buf), path, 0), "text/css");
    if (use === "svg" || (use === "image" && type === "image/svg+xml")) {
      // SVG の画像も中を無害化（use の外のファイル・中の image / style）。中から読むのはラスタだけ = 入れ子にならない
      const text = decodeText(buf);
      if (hasEntityDecl(text)) return null;
      const d = new DOMParser().parseFromString(text, "image/svg+xml");
      if (d.getElementsByTagName("parsererror").length || !d.documentElement) return null;
      dropNonElements(d);
      await sanitizeTree(d, path, this, true);
      return this.blob(new XMLSerializer().serializeToString(d), "image/svg+xml");
    }
    // ほかは中を読まない物だけ: 許可表の型（CSS・SVG・HTML・知らない型 = application/octet-stream = 文書としても CSS としても読まれない）
    return this.blob(buf, BLOB_TYPES.has(type) ? type : "application/octet-stream");
  }

  /** @import の先（depth ごとに 1 回だけ読む = 同じ物を何度並べても読み直さない・循環は depth が増えて 4 で止まる） */
  private imported(p: string, depth: number): Promise<string | null> {
    const key = `${depth}:${p}`;
    let v = this.imports.get(key);
    if (!v) {
      v = (async () => {
        const inner = await this.fetch(p).then(decodeText, () => null);
        if (inner === null) return null;
        return this.blob(await this.css(inner, p, depth + 1), "text/css");
      })().catch(() => null);
      this.imports.set(key, v);
    }
    return v;
  }

  /** CSS の url() と @import を blob URL へ（解決できない物は data:, = 何も読まない）。depth = @import の入れ子の上限。
      最後に、差し替えた blob / data: でない url() と @import を全部外す（正規表現をすり抜けた物の最後の壁）。
      正規表現はどれも入力の長さに比例（引用符なしの url( は ( ・引用符・空白で必ず止まる = 失敗しても次の url( より先を読まない・
      空白の並びを 2 つの \s* が分け合わない = 中身の後ろの \s* は中身がある枝の中だけ）。
      章の上限（SECTION_CSS_CHARS・SECTION_CSS_URLS）を超えたら、その CSS は空にする */
  async css(raw: string, base: string, depth: number, rasterOnly = false): Promise<string> {
    if (this.disposed) return "";
    this.cssChars += raw.length;
    if (this.cssChars > SECTION_CSS_CHARS) {
      this.over("css size");
      return "";
    }
    // CSS のエスケープ（`\75 rl(` = url(）を先に解く（Note の掃除と同じ関数）・注釈を外す・image-set() の文字列の URL は外す
    const text = decodeCss(raw)
      .replace(/\/\*[\s\S]*?(?:\*\/|$)/g, " ")
      .replace(/(?:-webkit-)?image-set\s*\([^)]*\)?/gi, "none");
    const re = /@import\s*(?:url\(\s*)?(["']?)([^"')\s;]+)\1\s*\)?([^;]*)(?:;|$)|url\(\s*(?:"([^"]*)(?:"|$)\s*|'([^']*)(?:'|$)\s*|([^"'()\s]+)\s*)?(?:\)|$)/gi;
    const parts: (string | Promise<string>)[] = [];
    let last = 0;
    for (let m = re.exec(text); m; m = re.exec(text)) {
      if (!m[0]) {
        re.lastIndex++;
        continue;
      }
      if (++this.cssUrls > SECTION_CSS_URLS) {
        this.over("css urls");
        return "";
      }
      parts.push(text.slice(last, m.index));
      last = m.index + m[0].length;
      if (m[2] !== undefined) {
        const target = resolveHref(base, m[2]);
        const media = (m[3] ?? "").replace(/[^\w\s,:()-]/g, "");
        if (!target || depth >= 4 || rasterOnly) {
          parts.push("");
          continue;
        }
        parts.push(this.imported(target.split("#")[0], depth).then((u) => (u ? `@import url("${u}")${media};` : "")));
      } else {
        const v = (m[4] ?? m[5] ?? m[6] ?? "").trim();
        if (/^data:/i.test(v) || v.startsWith("#")) {
          parts.push(`url("${v.replace(/["\\\n]/g, "")}")`); // data: と同じ文書の中の参照（SVG のフィルタ等）
          continue;
        }
        const target = resolveHref(base, v);
        parts.push(target ? this.url(target.split("#")[0], rasterOnly ? "raster" : "image").then((u) => `url("${u ?? "data:,"}")`) : 'url("data:,")');
      }
    }
    parts.push(text.slice(last));
    return (await Promise.all(parts))
      .join("")
      .replace(/url\((?!"(?:blob:|data:|#))[^)]*\)?/gi, 'url("data:,")')
      .replace(/@import(?!\s+url\("blob:)[^;]*(?:;|$)/gi, "")
      .replace(/</g, "\\3c "); // 書き出しで </style> にならない（CSS のエスケープ = 同じ字）
  }

  dispose() {
    this.disposed = true;
    for (const u of this.made) URL.revokeObjectURL(u);
    this.made = [];
    this.urls.clear();
    this.imports.clear();
    for (const w of this.waiting.splice(0)) w();
  }
}

/** 本文の文書を解釈する。根が XHTML の html の物だけ XHTML として・それ以外（名前空間の無い根・SVG の根・解釈できない物）は
    HTML として解釈し直す = 文書に必ず本物の head がある（CSP の meta は document.head の中でしか効かない）。戻り値 = [文書, XHTML か] */
export function parseSection(text: string, type: string): [Document, boolean] | null {
  if (hasEntityDecl(text)) return null; // DOMParser は内部の実体を展開する（billion laughs = 画面ごと固まる）
  const p = new DOMParser();
  if (type !== "text/html") {
    const d = p.parseFromString(text, "application/xhtml+xml");
    const r = d.documentElement;
    if (!d.getElementsByTagName("parsererror").length && r && r.namespaceURI === XHTML && r.localName === "html") return [d, true];
  }
  return [p.parseFromString(text, "text/html"), false];
}

/** 実体の宣言（DTD の内部）を含むか。含む文書は解釈しない */
export function hasEntityDecl(text: string): boolean {
  return /<!ENTITY/i.test(text);
}

/** 処理命令（<?xml-stylesheet?> 等 = CSP の meta より先に読みに行く）・DOCTYPE・注釈を消し、CDATA はただの文字にする */
function dropNonElements(doc: Document) {
  const w = doc.createTreeWalker(doc, 0x40 | 0x200 | 0x80 | 0x8); // PROCESSING_INSTRUCTION | DOCUMENT_TYPE | COMMENT | CDATA_SECTION
  const found: Node[] = [];
  for (let n = w.nextNode(); n; n = w.nextNode()) found.push(n);
  for (const n of found) {
    if (n.nodeType === 4) n.parentNode?.replaceChild(doc.createTextNode(n.nodeValue ?? ""), n);
    else n.parentNode?.removeChild(n);
  }
}

function localName(el: Element) {
  return (el.localName || el.nodeName).toLowerCase();
}

/** 値に外を指す url() があるか（SVG の fill / filter / clip-path 等の表示の属性。url(#…) は同じ文書の中 = 残す） */
function externalUrlIn(v: string): boolean {
  const d = decodeCss(v);
  const urls = d.match(/url\s*\(\s*(["']?)([^"')]*)/gi) ?? [];
  return /image-set|@import/i.test(d) || urls.some((u) => !/^url\s*\(\s*["']?#/i.test(u));
}

/** 文書（本文・SVG の画像）を無害化して本の項目への参照を blob URL へ。rasterOnly = SVG の画像の中（ラスタだけ読む・use は # だけ） */
async function sanitizeTree(doc: Document, base: string, res: EpubResources, rasterOnly: boolean): Promise<void> {
  const all = () => Array.from(doc.getElementsByTagName("*"));
  for (const el of all()) {
    const n = localName(el);
    const equiv = Array.from(el.attributes).some((a) => a.localName.toLowerCase() === "http-equiv");
    if (DROP_TAGS.has(n) || (n === "meta" && equiv) || (n === "link" && (rasterOnly || !/\bstylesheet\b/i.test(el.getAttribute("rel") ?? "")))) el.remove();
    else if (n === "link") el.setAttribute("rel", "stylesheet"); // preconnect 等を混ぜた rel を残さない
  }
  const jobs: Promise<void>[] = [];
  for (const el of all()) {
    const n = localName(el);
    for (const a of Array.from(el.attributes)) {
      const an = a.localName.toLowerCase();
      const qn = a.name.toLowerCase();
      if (an.startsWith("on") || DROP_ATTRS.has(an) || DROP_ATTRS.has(qn)) {
        el.removeAttributeNode(a);
        continue;
      }
      if (an === "style") continue;
      if (an === "href") {
        const v = a.value.trim();
        // 遷移（a / area / link 以外の href）は外す。# の参照（use・グラデーション等）は残す。画像（image / feImage / use）は本の項目へ
        if (n === "link") continue;
        if (n === "a" || n === "area") {
          el.removeAttributeNode(a);
          continue;
        }
        if (v.startsWith("#")) continue;
        const ns = a.namespaceURI;
        const qname = a.name;
        el.removeAttributeNode(a);
        const target = HREF_LOAD.has(n) && !(rasterOnly && n === "use") && !/^data:/i.test(v) ? resolveHref(base, v) : null;
        if (HREF_LOAD.has(n) && /^data:image\/(png|jpeg|gif|webp)/i.test(v)) el.setAttributeNS(ns, qname, v);
        if (target)
          jobs.push(
            res.url(target.split("#")[0], n === "use" ? "svg" : "raster").then((u) => {
              if (u) el.setAttributeNS(ns, qname, n === "use" && target.includes("#") ? `${u}#${target.slice(target.indexOf("#") + 1)}` : u);
            }),
          );
        continue;
      }
      if ((a.value.includes("(") || a.value.includes("@") || a.value.includes("\\")) && externalUrlIn(a.value)) el.removeAttributeNode(a); // エスケープした url( も（解いてから見る）
    }
    if (n === "a" || n === "area") el.removeAttribute("target");
    if (n === "link") {
      // stylesheet の link は本の中の CSS だけ（必ず CSS として無害化）。解決できない・読めない link は要素ごと外す（章ごと出せなくしない）
      const href = el.getAttribute("href");
      el.removeAttribute("href");
      const target = href ? resolveHref(base, href) : null;
      if (!target) el.remove();
      else
        jobs.push(
          res.url(target.split("#")[0], "css").then((u) => {
            if (u) el.setAttribute("href", u);
            else el.remove();
          }),
        );
    }
    for (const [tag, attr] of SRC_ATTRS) {
      if (n !== tag) continue;
      const v = el.getAttribute(attr);
      if (v === null) continue;
      if (/^data:image\/(png|jpeg|gif|webp)/i.test(v.trim())) continue; // data: のラスタ画像はネットワークに出ない
      const target = resolveHref(base, v);
      el.removeAttribute(attr);
      if (target)
        jobs.push(
          res.url(target.split("#")[0], rasterOnly ? "raster" : "image").then((u) => {
            if (u) el.setAttribute(attr, u);
          }),
        );
    }
    const style = el.getAttribute("style");
    if (style !== null) jobs.push(res.css(style, base, 0, rasterOnly).then((s) => el.setAttribute("style", s)));
    if (n === "style")
      jobs.push(
        res.css(el.textContent ?? "", base, 0, rasterOnly).then((s) => {
          el.textContent = s;
        }),
      );
  }
  await Promise.all(jobs);
}

/** 本文の文書を無害化して、本の項目への参照を blob URL へ差し替える（文書をその場で書き換える）。base = この文書の zip の中のパス。
    CSP の meta は書き出し（serializeSection）が新しい文書の head の最初に置く */
export async function sanitizeSection(doc: Document, base: string, res: EpubResources): Promise<void> {
  await sanitizeTree(doc, base, res, false);
}

/** XML の名前として書ける属性名か（HTML の解釈は `a<b` 等も属性にする = そのまま書くと XML として読めない） */
const XML_NAME = /^[A-Za-z_][\w.-]*(?::[A-Za-z_][\w.-]*)?$/;

/** 文書を blob の型と文字列に。いつも新しい XHTML の文書を作り、head と body の中身だけを移して XMLSerializer で書く:
    iframe が HTML として解釈し直して無害化と違う木になる道（<style> の中の </style>・math / svg の名前空間の取り違え）・
    根の外の処理命令（<?xml-stylesheet?> は CSP の meta より先に読みに行く）・DOCTYPE・XML 宣言の文字コードを持ち込まない */
export function serializeSection(doc: Document, _xhtml?: boolean): { text: string; type: string } {
  const x = doc.implementation.createDocument(XHTML, "html", null);
  const root = x.documentElement;
  const head = x.createElementNS(XHTML, "head");
  const body = x.createElementNS(XHTML, "body");
  root.append(head, body);
  const src = doc.documentElement;
  const copyAttrs = (from: Element | null, to: Element) => {
    for (const a of Array.from(from?.attributes ?? [])) {
      if (XML_NAME.test(a.name) && !a.name.includes(":") && a.name !== "xmlns") to.setAttribute(a.name, a.value);
      else if (a.name === "xml:lang") to.setAttribute("lang", a.value);
    }
  };
  // 根の直下の XHTML の head / body（名前空間の違う囮は数えない）
  const kid = (name: string) => Array.from(src.children).find((c) => c.namespaceURI === XHTML && c.localName === name) ?? null;
  const srcHead = kid("head");
  const srcBody = kid("body");
  const meta = x.createElementNS(XHTML, "meta");
  meta.setAttribute("http-equiv", "Content-Security-Policy");
  meta.setAttribute("content", EPUB_CSP);
  head.append(meta);
  copyAttrs(src, root);
  copyAttrs(srcBody, body);
  for (const c of Array.from(srcHead?.childNodes ?? [])) head.append(x.importNode(c, true));
  // body が無い（根の直下に中身）= head 以外の根の子を body へ
  const rest = srcBody ? Array.from(srcBody.childNodes) : Array.from(src.childNodes).filter((c) => !(c.nodeType === 1 && (c as Element).namespaceURI === XHTML && (c as Element).localName === "head"));
  for (const c of rest) body.append(x.importNode(c, true));
  dropNonElements(x);
  for (const el of Array.from(x.getElementsByTagName("*"))) for (const a of Array.from(el.attributes)) if (!XML_NAME.test(a.name)) el.removeAttributeNode(a);
  return { text: new XMLSerializer().serializeToString(x), type: "application/xhtml+xml" };
}

/** 書き出した文書を同じ型で解釈し直して、CSP の meta が document.head の最初にあるかを確かめる */
export function cspHolds(text: string, type: string): boolean {
  const d = new DOMParser().parseFromString(text, type as DOMParserSupportedType);
  const m = d.head?.firstElementChild;
  return !!m && m.namespaceURI === XHTML && m.localName === "meta" && m.getAttribute("http-equiv") === "Content-Security-Policy" && m.getAttribute("content") === EPUB_CSP;
}

/** CSS の文字が差し替え済みか（blob / data / # の url() だけ・@import は blob だけ・image-set と < が無い） */
function cssClean(t: string): boolean {
  const d = decodeCss(t);
  return !/</.test(t) && !/image-set/i.test(d) && !/url\((?!"(?:blob:|data:|#))/i.test(d) && !/@import(?!\s+url\("blob:)/i.test(d);
}

/** 載せる直前の独立の検査（無害化とは別の目）: 書き出した文書を解釈し直し、CSP の meta が効く位置にあって、外へ出る・動く物が
    1 つも無いこと。1 つでもあれば載せない（閉じる側に倒す）。戻り値 = 理由（空 = 載せてよい） */
export function unsafeReason(text: string, type: string): string {
  if (type !== "application/xhtml+xml") return "type";
  const d = new DOMParser().parseFromString(text, type);
  const r = d.documentElement;
  if (d.getElementsByTagName("parsererror").length || !r || r.namespaceURI !== XHTML || r.localName !== "html") return "parse";
  if (hasEntityDecl(text)) return "entity";
  if (!cspHolds(text, type)) return "csp";
  const w = d.createTreeWalker(d, 0x40 | 0x200 | 0x80 | 0x8); // 処理命令・DOCTYPE・注釈・CDATA は 1 つも無いはず（作った文書には生まれない）
  if (w.nextNode()) return "node";
  const csp = d.head!.firstElementChild;
  for (const el of Array.from(d.getElementsByTagName("*"))) {
    const n = localName(el);
    if (DROP_TAGS.has(n)) return `tag ${n}`;
    if (n === "meta" && el !== csp && Array.from(el.attributes).some((a) => a.localName.toLowerCase() === "http-equiv")) return "meta";
    if (n === "link" && (el.getAttribute("rel") !== "stylesheet" || !(el.getAttribute("href") ?? "").startsWith("blob:"))) return "link";
    if (n === "style" && !cssClean(el.textContent ?? "")) return "style";
    for (const a of Array.from(el.attributes)) {
      const an = a.localName.toLowerCase();
      const v = a.value.trim();
      if (an.startsWith("on") || DROP_ATTRS.has(an)) return `attr ${an}`;
      if (an === "href" && n !== "link" && !(v.startsWith("#") || (HREF_LOAD.has(n) && (v.startsWith("blob:") || /^data:image\/(png|jpeg|gif|webp)/i.test(v))))) return `href ${n}`;
      if ((an === "src" || an === "poster") && !(v.startsWith("blob:") || /^data:image\/(png|jpeg|gif|webp)/i.test(v))) return `src ${n}`;
      if (an === "style" ? !cssClean(v) : (v.includes("(") || v.includes("@") || v.includes("\\")) && externalUrlIn(v)) return `css ${an}`;
    }
  }
  return "";
}

/** 固定レイアウトのページの寸法（viewport の meta・無ければ null） */
export function viewportOf(doc: Document): { w: number; h: number } | null {
  const c = doc.querySelector('meta[name="viewport"]')?.getAttribute("content") ?? "";
  const w = Number(/width\s*=\s*(\d+(?:\.\d+)?)/i.exec(c)?.[1]);
  const h = Number(/height\s*=\s*(\d+(?:\.\d+)?)/i.exec(c)?.[1]);
  return Number.isFinite(w) && Number.isFinite(h) && w >= PAGE_MIN && h >= PAGE_MIN ? clampPage(w, h) : null;
}

/** 固定レイアウトの 1 ページの寸法の上限と下限（CSS px）。本が書く寸法で iframe の大きさを決める = 上限が無いと width=30000000 で
    巨大な層を作る。実物の固定レイアウトは長い辺で 2000〜4000 程度 → 10000 で縦横比を保って縮める・16 未満は寸法と見なさない */
const PAGE_MAX = 10000;
const PAGE_MIN = 16;
function clampPage(w: number, h: number): { w: number; h: number } {
  const k = Math.min(1, PAGE_MAX / Math.max(w, h));
  return { w: Math.max(1, Math.round(w * k)), h: Math.max(1, Math.round(h * k)) };
}

/** 固定レイアウトの 1 ページの寸法: viewport の meta → 無ければ最初の画像の大きさ（box）→ 1000x1400。どれも上限の中に縮める・
    16 未満は寸法と見なさない（1x1 の spacer の画像で 700 倍に拡大しない） */
export function fixedPageSize(doc: Document, box?: { width: number; height: number } | null): { w: number; h: number } {
  const bw = Number(box?.width);
  const bh = Number(box?.height);
  return viewportOf(doc) ?? clampPage(Number.isFinite(bw) && bw >= PAGE_MIN ? bw : 1000, Number.isFinite(bh) && bh >= PAGE_MIN ? bh : 1400);
}

/** 読書位置（ui_shelf_pos の値）: 1 + 章の番号 + 章の中の割合。1 = 最初（PDF の 1 ページ目と同じ既定） */
export function encodePos(section: number, frac: number): number {
  return Math.round((1 + section + Math.min(Math.max(frac, 0), 0.9999)) * 10000) / 10000;
}
export function decodePos(v: number, sections: number): { section: number; frac: number } {
  if (!Number.isFinite(v) || v < 1 || sections <= 0) return { section: 0, frac: 0 };
  const section = Math.min(Math.floor(v - 1), sections - 1);
  return { section, frac: section === Math.floor(v - 1) ? v - 1 - section : 0 };
}

/** spine の何番目か（href の断片は落とす）。無ければ -1 */
export function spineIndex(info: Pick<EpubInfo, "spine">, href: string): number {
  const p = href.split("#")[0];
  return info.spine.findIndex((s) => s.href === p);
}
