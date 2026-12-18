// 本棚の本を頁つきで指すリンク `openref://shelf?shelf=<棚のフォルダ名>&path=<棚の root からの相対パス>&page=<n>` の
// 解釈と引き当て（純関数・Svelte 非依存）。開くのは shelf.svelte.ts の openShelfLink・リンクの分類は wiki/render/sanitize.ts。
// 本は棚の走査の結果の中から相対パスで引く = ファイルをパスで直に開かない（棚の外・隠しファイル・symlink の先へは出ない）

export interface ShelfLink {
  /** 棚の root のフォルダ名（最後の成分・NFC） */
  shelf: string;
  /** 棚の root からの相対パス（`/` 区切り・NFC） */
  path: string;
  /** PDF の頁（1 始まり）。無い = 覚えている読書位置から */
  page: number | null;
}

/** `openref://shelf` の形か（scheme と host の大小は無視） */
export function isShelfLink(url: string): boolean {
  return /^openref:\/\/shelf(?=[?#]|$)/i.test(url.trim());
}

/** 相対パスの成分として使えるか（空・`.`・`..` は断る） */
const goodPart = (s: string) => s !== "" && s !== "." && s !== "..";

/** リンク → 棚・相対パス・頁。値は URLSearchParams で読む（`+` は空白 = 名前の `+` は `%2B` と書く決まり）。
    棚の名前と相対パスは NFC にそろえる（NFD で書かれても同じ物を指す）。形が違えば null:
    棚の名前が空 / `/` を含む・相対パスが空 / 絶対パス / 空の成分・`.`・`..` を含む。頁は 1 以上の整数だけ（違う形は省いたのと同じ） */
export function parseShelfLink(url: string): ShelfLink | null {
  const u = url.trim();
  if (!isShelfLink(u)) return null;
  const q = u.indexOf("?");
  const params = new URLSearchParams(q < 0 ? "" : u.slice(q + 1).split("#")[0]);
  const shelf = (params.get("shelf") ?? "").normalize("NFC");
  const path = (params.get("path") ?? "").normalize("NFC");
  if (!goodPart(shelf) || shelf.includes("/")) return null;
  if (!path.split("/").every(goodPart)) return null; // 絶対パス（頭の `/`）・末尾の `/`・`//` は空の成分
  const raw = params.get("page") ?? "";
  const n = /^\d+$/.test(raw) ? Number(raw) : NaN;
  return { shelf, path, page: Number.isSafeInteger(n) && n >= 1 ? n : null };
}

/** 利用者の書いた文字列（リンクの棚の名前・相対パス）を toast の 1 行に: 空白の並び（改行・タブを含む）を 1 つに・
    制御文字と向きの制御文字を除く・前後の空白を落とす・max 字（コードポイント）を超えれば末尾を「…」で切る */
export function oneLine(s: string, max = 80): string {
  const t = s
    .replace(/\s+/g, " ")
    .replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "")
    .trim();
  const cps = Array.from(t);
  return cps.length > max ? cps.slice(0, max - 1).join("") + "…" : t;
}

/** root のフォルダ名（最後の成分・NFC）= リンクの shelf と比べる名前（表示名の設定 name は使わない = 改名で切れる） */
export function rootName(root: string): string {
  const r = root.replace(/\/+$/, "");
  return r.slice(r.lastIndexOf("/") + 1).normalize("NFC");
}

export type ShelfPick = { root: string } | { error: "missing" | "ambiguous" };

/** 名前で棚を引く。引く順 = 置き場の Shelf/ の直下の棚（auto）→ 履歴の棚。同じ順位に同じ名前が 2 つ以上あれば ambiguous（開かない） */
export function shelfByName(shelves: readonly { root: string; auto?: boolean }[], name: string): ShelfPick {
  const want = name.normalize("NFC");
  const hits = shelves.filter((s) => rootName(s.root) === want);
  for (const tier of [hits.filter((s) => s.auto), hits.filter((s) => !s.auto)]) {
    if (tier.length === 1) return { root: tier[0].root };
    if (tier.length > 1) return { error: "ambiguous" };
  }
  return { error: "missing" };
}

/** 走査の結果の本（絶対パス）から、棚の root（rootPath = 木の path）からの相対パスが rel（NFC）の本。両側を NFC にそろえて比べる。無ければ null */
export function findBookByRel<T extends { path: string }>(rootPath: string, books: readonly T[], rel: string): T | null {
  const prefix = rootPath.replace(/\/+$/, "") + "/";
  const want = rel.normalize("NFC");
  return books.find((b) => b.path.startsWith(prefix) && b.path.slice(prefix.length).normalize("NFC") === want) ?? null;
}
