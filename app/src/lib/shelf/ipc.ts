// 本棚の Tauri command の包み（契約 = app/src-tauri/src/shelf_gui.rs・引数は Note と同じ { args: {...} }）。
// state.svelte.ts の復元も使う = ここは state を import しない
import { invoke } from "@tauri-apps/api/core";
import type { EpubInfo } from "./epub";
import type { ShelfFolder, ShelfRoot } from "./tree";

export interface ShelfTreeReply {
  root: string;
  dir: null;
  tree: ShelfFolder;
  /** 読めなかったサブフォルダの数 */
  unreadable: number;
  used_find: boolean;
  /** 表紙の置き場（canonical）。無ければ表紙を描かない（in-memory の DB） */
  thumbs_dir: string | null;
  /** 走査した時刻（unix ミリ秒・Rust の表の結果は古い走査のことがある）。無ければ受け取った時刻 */
  scanned_at?: number;
}

/** 棚の取り寄せの進み具合（Rust の hydrate::ShelfProgress） */
export interface ShelfPullProgress {
  root: string;
  state: "pulling" | "waiting" | "done" | "stopped" | "low_space";
  /** 手元にある冊数（total のうち） */
  done: number;
  total: number;
  /** 残りの量（byte） */
  left: number;
  failed: number;
  /** 空き容量（low_space のとき） */
  free: number | null;
  /** 今読んでいる / 直前に揃った本の id */
  book: string | null;
}

/** event "shelf-pull"（Rust の hydrate::Event） */
export type ShelfPullEvent =
  | { kind: "book"; root: string; id: string; state: "pulling" | "done" | "stopped" | "failed"; local: number; size: number }
  | ({ kind: "shelf" } & ShelfPullProgress);

/** shelf_forget_root の結果（Rust の Forgot）。ids / keep は読書位置を片付ける手がかり（forgetPos） */
export interface ShelfForgot {
  thumbs: number;
  unknown: boolean;
  ids?: string[] | null;
  keep?: string[] | null;
}

const call = <T>(name: string, args: Record<string, unknown>) => invoke<T>(name, { args });

/** shelf_pull_book / shelf_pull_close の頼みの通し番号（増える一方）。頼みは待たずに続けて送り、Rust は各々を別のスレッドで処理する
    = 後の頼みが先に効きうる → Rust は同じ本に最後に効かせた番号以下の頼みで状態を変えない。画面を読み直しても戻らないよう、時刻（マイクロ秒）から始める */
let pullSeq = 0;
export function nextPullSeq(): number {
  pullSeq = Math.max(pullSeq + 1, Math.floor((performance.timeOrigin + performance.now()) * 1000));
  return pullSeq;
}

export const shelfIpc = {
  status: () => invoke<{ shelves: ShelfRoot[] } | null>("shelf_status"),
  setOpts: (root: string, opts: { collapse_single?: boolean }) => call<unknown>("shelf_set_opts", { root, ...opts }),
  /** native のフォルダの選択（取り消し = root: null）。失敗の toast は Rust */
  openRoot: () => call<{ root: string | null }>("shelf_open_root", {}),
  /** 履歴の本棚へ（走査し直す = 読み直しもこれ）。失敗の toast は Rust */
  switchRoot: (root: string) => call<{ root: string }>("shelf_switch_root", { root }),
  /** 履歴から外す（表と表紙も消す）。結果の toast は Rust。ids = 外した本棚の本・keep = 残る本棚の本の全部（外した本棚が読めなかったときの孤児の掃除）*/
  forgetRoot: (root: string) => call<ShelfForgot>("shelf_forget_root", { root }),
  /** 走査しない・asset scope だけ = 再起動で戻したタブ */
  frontRoot: (root: string) => call<{ root: string }>("shelf_front_root", { root }),
  tree: (root: string) => call<ShelfTreeReply>("shelf_tree", { root }),
  thumb: (root: string, id: string) => call<{ path: string }>("shelf_thumb", { root, id }),
  /** id なし = 本棚のフォルダ自身 */
  reveal: (root: string, id?: string) => call<null>("shelf_reveal", id ? { root, id } : { root }),
  openExternal: (root: string, id: string) => call<null>("shelf_open_external", { root, id }),
  /** EPUB の目録（DRM・壊れた本 = Err の理由の文） */
  epubInfo: (root: string, id: string) => call<EpubInfo>("shelf_epub_info", { root, id }),
  /** EPUB の 1 項目の中身（name = zip の中のパス）。本の全量は運ばない */
  epubEntry: (root: string, id: string, name: string) => call<ArrayBuffer>("shelf_epub_entry", { root, id, name }),
  /** 本を開いた: 今の状態。start（既定 true）= 未ダウンロードなら裏で取り寄せ始める（前の本は止める） */
  /** front = 前面のタブの本（未ダウンロードなら棚の取り寄せを待たせる・後ろのタブは待たせない） */
  pullBook: (root: string, id: string, start = true, front = true) =>
    call<{ dataless: boolean; size: number; local: number }>("shelf_pull_book", { root, id, start, front, seq: nextPullSeq() }),
  /** 本を閉じた: その本を取り寄せていれば止める */
  pullClose: (root: string, id: string) => call<null>("shelf_pull_close", { root, id, seq: nextPullSeq() }),
  /** この Mac に全部置く（切 = null） */
  keepLocal: (root: string, on: boolean) => call<ShelfPullProgress | null>("shelf_keep_local", { root, on }),
  pullStatus: () => invoke<{ book: [string, string] | null; shelves: ShelfPullProgress[] }>("shelf_pull_status"),
};
