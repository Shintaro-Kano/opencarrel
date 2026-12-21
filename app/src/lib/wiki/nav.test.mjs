/* Note の遷移の部品テスト（node app/src/lib/wiki/nav.test.mjs・実部品 state.svelte.ts / wiki.svelte.ts / files.svelte.ts /
   WikiHeader / WikiPage / ShadowPage / WikiLinkMenu + jsdom・invoke は差し替え）。確かめること:
   ① 戻る / 進む（タブの中の履歴）: 同じタブの遷移で前のページ（ホームも）とスクロール位置を積む・戻ると位置ごと戻る・進むで往復・
      新しい遷移で「進む」を捨てる・同じページ（見出しへの移動）と新しいタブは積まない・タブごとに別・上限 100・表示で着地・結果一覧を畳む
   ② 編集中の未保存は保存してから戻る・保存できず「破棄して移る」を断ったら移らない（履歴も崩さない）・保存を待つ間にタブを移った /
      リンクで別のページへ移ったら何もしない
   ③ 改名・ゴミ箱を履歴に映す（改名 = 新しい名前へ・ゴミ箱 = 捨てて隣り合った同じページを 1 つに・端が今のページなら捨てる = 押せるのに動かない ‹ を作らない・
      別の root のタブは触らない・最後の 1 枚で今のページを捨ててホームへ戻っても履歴は残る）
   ④ ヘッダーの ‹ ›（実部品 WikiHeader）: 押せないときは disabled・押すと戻る / 進む
   ⑤ ⌘[ / ⌘]（実部品 WikiPage）: 戻る / 進む・入力欄の中では奪わない（shadow の中の入力欄も）・覆い（参照エディタ等）の下では動かさない・
      ⌘⇧[ はタブの巡回（ここでは扱わない）・戻った先の位置に後から伸びる中身で届かなければ伸びるたびに追う（利用者の操作で止める）
   ⑤' 検索の結果一覧を出したまま戻る（‹ / ⌘[）= 結果一覧を畳んで今のページの読んでいた位置へ・履歴は動かさない・履歴の無いタブでも ‹ が押せる
   ⑥ リンクの右クリック（実部品 ShadowPage + WikiLinkMenu）: 既定のメニューを止めて種類ごとの項目（効く物だけ）・リンクの外は既定のまま・
      「新しいタブで開く」= onNavigate(nav, true)・「リンクをコピー」= 書かれたまま・文字を選んでいれば頭に「コピー」・
      閉じる = Esc（背後へ流さない）/ 外側の左ボタン / 外側の右クリック（右ボタンの mousedown では閉じない）/ メニューを出した部品を動かすスクロール
      （別の箱のスクロール = チャットの自動追従では閉じない）
   ⑦ 中クリック = 新しいタブ・右ボタンの auxclick では開かない
   ⑦' 検索の結果の行の右クリック（実部品 WikiResults + WikiLinkMenu）: 既定のメニューを止めて 開く / 新しいタブで開く（md 以外の行も同じ）・
      見出し = パス・「新しいタブで開く」= 前に出た新しいタブにそのページの本文が出る（⌘クリック / 中クリックも・開けなかったら元のタブはそのまま・
      元のタブの中身と履歴は変えない）・結果一覧の表示はタブごと = 元のタブへ戻ると結果一覧が読んでいた位置で残る（そこからもう 1 件開ける・
      ページのタブの読んでいた位置も保つ）・⌘T の新しいタブはホーム・「開く」= 同じタブで開いてそのタブの結果一覧を畳む（別のタブの結果一覧は残る）・
      語を消すと全部のタブで畳む（後で別のタブに打った新しい語で前のタブが結果一覧へ戻らない・新しい語の一覧は先頭から）・
      裏のタブの結果一覧も監視の読み直しで回す・表示と位置は ui_tabs に書かない・
      結果一覧を出したまま他の道（木・被リンク・チャット = openWikiPage）で開いても本文が出る・
      （⑦'' = 結果一覧のタブ同士の切替でそれぞれの位置・同じタブの新しい語で先頭・新しい語の応答待ちに裏の読み直しが勝っても先頭 / 選択 0・
      位置を覚えていないタブは選んだ行へ寄せる・別のワークスペースのタブの旗は読み直しの理由にならず語を消しても下りない）・
      右クリックで行の中にできた選択は消す（行の外の選択は残す）・結果一覧のスクロールで閉じる（別の箱のスクロールでは閉じない）・
      右ボタンの mousedown は止める（焦点を検索欄から移さない）
   ⑧ linkItems（項目の表）: md / md 以外 / 参照フォルダ / 外部で開くだけ / 文献 / URL / 見出し / 未解決・
      参照フォルダのページから指す md（ワークスペースの外 = 外部のアプリで開く だけ・中 = 開く / 新しいタブで開く）と refNav の表
   ⑨ 隠しフォルダ（設定 › Note ▸ 隠しフォルダを表示 = wiki_settings の show_hidden・実部品 WikiSidebar / WikiDialogs / WikiPage / WikiInfo）:
      切 = 木に出ない・一覧も読まない・リンク / 最近 / 履歴から開こうとしても開かずに案内（readPage も読まずに断る）・
      入（wiki-state で読み直す）= いちばん上の隠しフォルダが薄い色の行・開いたときに直下を読む・多すぎれば一言・右クリックは「Finder で表示」だけ
      （除外フォルダの右クリックの 2 項目も、閉じた後に押した行の path で呼ぶ）・
      ページは読むだけ（[編集] も [⋯] も無い・[外部で開く] はボタン・新規の場所は vault の直下・バックリンクを読まない・最近開いたページに記録しない）・
      入 → 切 = 隠しフォルダのページのタブ（どれでも）はホームへ・戻る / 進むから外す・木から消える・知らせは 1 回・
      起動時に戻したタブ（ui_tabs）が隠しフォルダのページで表示が切 = 状態の読みでホームへ
   ⑨' 起動時に設定を読めない / 設定を読む前に wiki-state が届く = 切と決めない（戻した隠しフォルダのタブを片付けない・ページは読みに行く）・
      読めた値が入ならタブはそのまま（この試験は設定を一度も読んでいない状態で走る = ⑨ より前に置く）
   出力 = `wiki nav: ok (N tests)`（N = 列 0 のブロックの数） */
import assert from "node:assert/strict";
import { setupHarness } from "./test-harness.mjs";

const { calls, handlers, emit, sleep, waitFor } = setupHarness();
let tests = 0;

const { mount, unmount, flushSync } = await import("svelte");
const S = await import("../state.svelte.ts");
const W = await import("./wiki.svelte.ts");
const E = await import("./edit.svelte.ts");
const FL = await import("./files.svelte.ts");
const LM = await import("./linkmenu.svelte.ts");
const { createEditor } = await import("./editor/cm.ts");
E.cfg.retry = 100000;

const page = (path, content, sha = path + "-0") => ({ path, abs_path: "/v/" + path, kind: "md", title: path, size: content.length, mtime: 0, content, sha256: sha, truncated: false, links: [] });
const tab = S.app.tabs[0];
W.wk.status = { enabled: true, root: "/v" };
handlers.wiki_list = () => ({ total: 0, count: 0, pages: [] });
handlers.wiki_tags = () => ({ tags: [], total: 0 });
handlers.wiki_inbox = () => ({ files: [], total: 0 });
handlers.wiki_chat_log = () => ({ pages: [], total: 0 });
handlers.wiki_backlinks = () => ({ total: 0, pages: [] });
handlers.list_items = () => [];
handlers.get_ui_pref = () => null;
handlers.set_ui_pref = () => null;
const hist = (w) => ({ back: (w.back ?? []).map((h) => [h.path, h.scrollTop]), fwd: (w.fwd ?? []).map((h) => [h.path, h.scrollTop]) });

// ---------- ① 戻る / 進む ----------
{
  tab.wiki = { path: null, root: "/v", scrollTop: 0, editing: false };
  S.app.tab = tab.id;
  assert.deepEqual([W.canGo(-1), W.canGo(1)], [false, false], "履歴が無いのに押せる");
  await W.openWikiPage("a.md");
  tab.wiki.scrollTop = 120;
  await W.openWikiPage("b.md");
  tab.wiki.scrollTop = 40;
  await W.openWikiPage("c.md");
  assert.equal(tab.wiki.path, "c.md");
  assert.deepEqual(hist(tab.wiki), { back: [[null, 0], ["a.md", 120], ["b.md", 40]], fwd: [] }, "離れたページと位置を積まない");
  assert.deepEqual([W.canGo(-1), W.canGo(1)], [true, false]);
  // 同じページ（見出しへ）・新しいタブでは積まない
  await W.openWikiPage("c.md", false, "見出し");
  assert.equal(tab.wiki.back.length, 3, "同じページの見出しへの移動を積んだ");
  // 戻る = 位置ごと・表示で・結果一覧を畳む
  tab.wiki.scrollTop = 7;
  tab.wiki.editing = true;
  W.setResultsShown(true);
  assert.equal(tab.wiki.results, true, "前面のタブに結果一覧の旗が立たない（試験の前提）");
  W.wk.scrollTo = { id: "x", nonce: 1 };
  await W.goHistory(-1);
  assert.deepEqual([tab.wiki.path, tab.wiki.scrollTop, tab.wiki.editing], ["b.md", 40, false], "戻った先の位置 / 表示");
  assert.equal(W.resultsShown(), false, "結果一覧を畳まない");
  assert.equal(W.wk.scrollTo, null, "前のページの見出しへの着地を残した");
  assert.deepEqual(hist(tab.wiki), { back: [[null, 0], ["a.md", 120]], fwd: [["c.md", 7]] });
  await W.goHistory(-1);
  await W.goHistory(-1);
  assert.deepEqual([tab.wiki.path, W.canGo(-1), W.canGo(1)], [null, false, true], "ホームまで戻らない");
  await W.goHistory(-1); // 端 = 何もしない
  assert.equal(tab.wiki.path, null);
  await W.goHistory(1);
  await W.goHistory(1);
  assert.deepEqual([tab.wiki.path, tab.wiki.scrollTop], ["b.md", 40], "進むで戻らない");
  // 新しい遷移 = 進むを捨てる
  await W.openWikiPage("d.md");
  assert.deepEqual([W.canGo(1), tab.wiki.back.at(-1).path], [false, "b.md"], "新しい遷移で進むを捨てない");
  // 新しいタブ = 元のタブの履歴は変えない・新しいタブは空
  const before = JSON.stringify(hist(tab.wiki));
  await W.openWikiPage("e.md", true);
  const other = S.app.tabs.find((x) => x.id === S.app.tab);
  assert.notEqual(other.id, tab.id, "新しいタブを開かない");
  assert.deepEqual([W.canGo(-1), W.canGo(1)], [false, false], "新しいタブに履歴がある");
  assert.equal(JSON.stringify(hist(tab.wiki)), before, "新しいタブで元のタブの履歴が変わった");
  await S.closeTab(other.id);
  assert.equal(S.app.tab, tab.id);
  // 上限 = 100（古い方から捨てる）
  tab.wiki = { path: "p0.md", root: "/v", scrollTop: 0, editing: false };
  for (let i = 1; i <= 130; i++) await W.openWikiPage(`p${i}.md`);
  assert.equal(tab.wiki.back.length, 100, "上限で捨てない");
  assert.equal(tab.wiki.back[0].path, "p30.md");
  // ui_tabs には履歴を書かない（path と root だけ）
  assert.ok(!S.tabsPref().includes("p29.md") && S.tabsPref().includes("p130.md"), S.tabsPref());
  tests++;
}

// ---------- ② 編集中の未保存は保存してから・断ったら移らない・待つ間にタブを移ったら何もしない ----------
{
  const host = document.createElement("div");
  document.body.append(host);
  const session = (path) => {
    E.startEdit(page(path, "x", path + "-0"), "/v");
    const h = createEditor(host, { doc: "x", mode: "md", onChange: E.changed });
    E.attach(h);
    h.view.dispatch({ changes: { from: 1, insert: "y" }, userEvent: "input" });
    return h;
  };
  const close = (h) => {
    E.detach(h);
    h.destroy();
    E.discardEdit();
  };
  tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
  await W.openWikiPage("b.md");
  tab.wiki.editing = true;
  // 保存できる = 保存してから戻る
  handlers.wiki_save = (a) => ({ ok: true, path: a.path, sha256: "S1", size: a.content.length, mtime: 1, created: false });
  let h = session("b.md");
  calls.length = 0;
  await W.goHistory(-1);
  assert.equal(calls.filter((c) => c.name === "wiki_save").at(-1)?.args.content, "xy", "戻る前に保存しない");
  assert.equal(tab.wiki.path, "a.md");
  close(h);
  // 保存できない → 「破棄して移る」を断る = 移らない・履歴もそのまま
  await W.goHistory(1);
  tab.wiki.editing = true;
  handlers.wiki_save = () => {
    throw new Error("disk full");
  };
  h = session("b.md");
  const p = W.goHistory(-1);
  assert.ok(await waitFor(() => W.wk.dialog?.kind === "discard"), "保存できないのに尋ねない");
  W.answerDiscard(false);
  await p;
  assert.equal(tab.wiki.path, "b.md", "保存できないのに移った");
  assert.deepEqual(hist(tab.wiki), { back: [["a.md", 0]], fwd: [] }, "移らなかったのに履歴が変わった");
  close(h);
  // 保存を待つ間に別のタブへ = 何もしない
  let release;
  handlers.wiki_save = (a) => new Promise((r) => (release = () => r({ ok: true, path: a.path, sha256: "S2", size: a.content.length, mtime: 1, created: false })));
  tab.wiki.editing = true;
  h = session("b.md");
  const q = W.goHistory(-1);
  assert.ok(await waitFor(() => !!release), "保存に行かない");
  // 別のタブ（一覧）を足して前面へ（tabOpsAllowed は編集中でも通る = 前面の id だけ変える）
  S.app.tabs.push({ ...S.app.tabs[0], id: 9999, wiki: null });
  S.app.tab = 9999;
  release();
  await q;
  assert.equal(tab.wiki.path, "b.md", "待つ間にタブを移ったのに元のタブを戻した");
  assert.equal(tab.wiki.back.length, 1, "待つ間にタブを移ったのに履歴が変わった");
  S.app.tabs.splice(S.app.tabs.findIndex((x) => x.id === 9999), 1);
  S.app.tab = tab.id;
  close(h);
  // 保存を待つ間にリンクで別のページへ移った = 戻らない（押したリンクの行き先を奪わない・移る前のページを履歴から落とさない）
  release = null;
  tab.wiki.editing = true;
  h = session("b.md");
  const r1 = W.goHistory(-1);
  assert.ok(await waitFor(() => !!release));
  const r2 = W.openWikiPage("c.md");
  release();
  await r1;
  await r2;
  assert.equal(tab.wiki.path, "c.md", "保存を待つ間に押したリンクの行き先を戻るが奪った");
  assert.deepEqual(hist(tab.wiki).back.map((x) => x[0]), ["a.md", "b.md"], "移る前のページを履歴から落とした");
  close(h);
  tab.wiki.editing = false;
  tests++;
}

// ---------- ③ 改名・ゴミ箱を履歴に映す ----------
{
  tab.wiki = { path: "x.md", root: "/v", scrollTop: 0, editing: false };
  for (const p of ["old.md", "k.md", "d/g.md", "k.md"]) await W.openWikiPage(p);
  await W.goHistory(-1); // 今 = d/g.md・進む = k.md
  // 別の root のタブ（同じ相対パス = 別のファイル）は触らない
  S.app.tabs.push({ ...S.app.tabs[0], id: 9998, wiki: { path: "z.md", root: "/other", scrollTop: 0, editing: false, back: [{ path: "old.md", scrollTop: 0 }], fwd: [] } });
  handlers.wiki_rename = (a) => ({ path: "new.md", rewritten: [], skipped: [] });
  await FL.doRename("old.md", "new.md", false);
  assert.deepEqual(hist(tab.wiki).back.map((x) => x[0]), ["x.md", "new.md", "k.md"], "改名を履歴に映さない");
  assert.equal(S.app.tabs.find((x) => x.id === 9998).wiki.back[0].path, "old.md", "別の root のタブの履歴を書き換えた");
  // ゴミ箱 = 戻る / 進むの k.md を捨てる（今のページ d/g.md は残る）
  handlers.wiki_trash = () => ({ trashed: true });
  await FL.doTrash("k.md");
  assert.deepEqual(hist(tab.wiki), { back: [["x.md", 0], ["new.md", 0]], fwd: [] }, "ゴミ箱のページを履歴から捨てない");
  // 捨てて隣り合った同じページは 1 つ
  tab.wiki.back = [{ path: "a.md", scrollTop: 0 }, { path: "gone.md", scrollTop: 0 }, { path: "a.md", scrollTop: 5 }];
  W.rewriteHistory((p) => (p === "gone.md" ? null : p));
  assert.deepEqual(hist(tab.wiki).back, [["a.md", 0]], "隣り合った同じページを詰めない");
  // 今と同じページの項目は飛ばす（戻ったのに画面が変わらない、を作らない）
  tab.wiki.back = [{ path: "a.md", scrollTop: 3 }, { path: tab.wiki.path, scrollTop: 0 }];
  await W.goHistory(-1);
  assert.deepEqual([tab.wiki.path, tab.wiki.scrollTop], ["a.md", 3], "今と同じページの項目で止まった");
  // A → B → A の後に B を捨てる = 戻る先が今のページだけになる → ‹ は押せない（押しても動かない ‹ を作らない）
  tab.wiki = { path: "A.md", root: "/v", scrollTop: 0, editing: false };
  await W.openWikiPage("B.md");
  await W.openWikiPage("A.md");
  await FL.doTrash("B.md");
  assert.equal(W.canGo(-1), false, "戻る先が今のページだけなのに ‹ が押せる");
  // 最後の 1 枚で今のページを捨てた = ホームへ・履歴は残る
  S.app.tabs.splice(S.app.tabs.findIndex((x) => x.id === 9998), 1);
  assert.equal(S.app.tabs.length, 1);
  tab.wiki = { path: "s.md", root: "/v", scrollTop: 0, editing: false };
  await W.openWikiPage("t.md");
  await FL.doTrash("t.md");
  assert.equal(tab.wiki.path, null, "捨てたページのままホームへ戻らない");
  assert.deepEqual(hist(tab.wiki).back, [["s.md", 0]], "ホームへ戻したら履歴が消えた");
  tests++;
}

// ---------- ④ ヘッダーの ‹ ›（実部品 WikiHeader） ----------
{
  tab.wiki = { path: null, root: "/v", scrollTop: 0, editing: false };
  const { default: Header } = await import("./WikiHeader.svelte");
  const target = document.createElement("div");
  document.body.append(target);
  const cmp = mount(Header, { target });
  flushSync();
  const [back, fwd] = target.querySelectorAll(".wk-head-histbtn");
  assert.ok(back && fwd, "‹ › が無い");
  assert.deepEqual([back.disabled, fwd.disabled], [true, true], "履歴が無いのに押せる");
  assert.equal(back.getAttribute("title"), "戻る（⌘[）");
  await W.openWikiPage("h.md");
  flushSync();
  assert.deepEqual([back.disabled, fwd.disabled], [false, true]);
  back.click();
  assert.ok(await waitFor(() => tab.wiki.path === null), "‹ で戻らない");
  flushSync();
  assert.deepEqual([back.disabled, fwd.disabled], [true, false]);
  fwd.click();
  assert.ok(await waitFor(() => tab.wiki.path === "h.md"), "› で進まない");
  unmount(cmp);
  target.remove();
  tests++;
}

// ---------- ⑤ ⌘[ / ⌘]（実部品 WikiPage） ----------
{
  const files = { "a.md": "# A\n", "b.md": "# B\n" };
  handlers.wiki_read_gui = (a) => page(a.path, files[a.path]);
  W.wk.page = null;
  tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
  const { default: WikiPage } = await import("./WikiPage.svelte");
  const target = document.createElement("div");
  document.body.append(target);
  const cmp = mount(WikiPage, { target });
  assert.ok(await waitFor(() => W.wk.page?.path === "a.md"), "ページを読まない");
  await W.openWikiPage("b.md");
  assert.ok(await waitFor(() => W.wk.page?.path === "b.md"));
  const key = (k, at = window, mod = {}) => {
    const ev = new KeyboardEvent("keydown", { key: k, metaKey: true, bubbles: true, cancelable: true, ...mod });
    at.dispatchEvent(ev);
    return ev;
  };
  let ev = key("[");
  assert.ok(ev.defaultPrevented, "⌘[ を奪わない");
  assert.ok(await waitFor(() => tab.wiki.path === "a.md" && W.wk.page?.path === "a.md"), "⌘[ で戻らない");
  key("]");
  assert.ok(await waitFor(() => tab.wiki.path === "b.md"), "⌘] で進まない");
  // 入力欄の中（検索欄・チャット・CodeMirror）では奪わない
  const input = document.createElement("textarea");
  document.body.append(input);
  ev = key("[", input);
  await sleep(20);
  assert.ok(!ev.defaultPrevented && tab.wiki.path === "b.md", "入力欄の中の ⌘[ を奪った");
  input.remove();
  // shadow の中の入力欄（html ページのフォーム）= target は host に付け替わる → composedPath の頭で見る
  const shost = document.createElement("div");
  document.body.append(shost);
  const sinput = shost.attachShadow({ mode: "open" }).appendChild(document.createElement("input"));
  ev = new KeyboardEvent("keydown", { key: "[", metaKey: true, bubbles: true, composed: true, cancelable: true });
  sinput.dispatchEvent(ev);
  await sleep(20);
  assert.ok(!ev.defaultPrevented && tab.wiki.path === "b.md", "shadow の中の入力欄の ⌘[ を奪った");
  shost.remove();
  // 覆い（参照エディタ等 = タブの操作と同じ門）の下では動かさない
  S.app.editorOpen = true;
  ev = key("[");
  await sleep(20);
  assert.ok(!ev.defaultPrevented && tab.wiki.path === "b.md", "参照エディタの下で戻った");
  S.app.editorOpen = false;
  // ⌘⇧[ はタブの巡回（App）= ここでは戻らない
  ev = key("[", window, { shiftKey: true });
  await sleep(20);
  assert.equal(tab.wiki.path, "b.md", "⌘⇧[ で戻った");
  // 戻った先の位置: 後から伸びる中身で届かなければ、伸びるたびに追う（ResizeObserver）・利用者の操作で止める
  const el = target.querySelector(".wk-body");
  let max = 1000;
  let st = 0;
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => st,
    set: (v) => {
      st = Math.max(0, Math.min(v, max));
      el.dispatchEvent(new Event("scroll"));
    },
  });
  const ros = [];
  globalThis.ResizeObserver = class {
    constructor(cb) {
      this.cb = cb;
      this.dead = false;
      ros.push(this);
    }
    observe() {}
    disconnect() {
      this.dead = true;
    }
  };
  await W.openWikiPage("a.md");
  assert.ok(await waitFor(() => W.wk.page?.path === "a.md"));
  el.scrollTop = 600;
  assert.equal(tab.wiki.scrollTop, 600, "スクロールをタブに持たない");
  await W.openWikiPage("b.md");
  assert.ok(await waitFor(() => W.wk.page?.path === "b.md"));
  max = 100; // 戻った直後の a.md はまだ短い（画像・埋め込みが後から伸びる）
  await W.goHistory(-1);
  assert.ok(await waitFor(() => W.wk.page?.path === "a.md" && ros.length === 1), "届かないのに追わない");
  assert.equal(st, 100);
  max = 400;
  ros[0].cb();
  assert.equal(st, 400, "伸びたのに追わない");
  assert.equal(ros[0].dead, false);
  max = 2000;
  ros[0].cb();
  assert.deepEqual([st, ros[0].dead, tab.wiki.scrollTop], [600, true, 600], "届いたのに止めない / 位置をタブに残さない");
  // 利用者の操作（ホイール）で止める
  await W.goHistory(1);
  assert.ok(await waitFor(() => W.wk.page?.path === "b.md"));
  el.scrollTop = 0;
  await W.openWikiPage("a.md"); // 進むを捨てて a.md（位置 0）→ b.md の位置を残して戻る
  assert.ok(await waitFor(() => W.wk.page?.path === "a.md"));
  max = 50;
  tab.wiki.back.at(-1).scrollTop = 300; // b.md の位置
  await W.goHistory(-1);
  assert.ok(await waitFor(() => W.wk.page?.path === "b.md" && ros.length === 2));
  el.dispatchEvent(new Event("wheel"));
  assert.equal(ros[1].dead, true, "ホイールで追うのを止めない");
  delete globalThis.ResizeObserver;
  unmount(cmp);
  target.remove();
  tests++;
}

// ---------- ⑤' 検索の結果一覧を出したままの戻る（実部品 WikiPage + WikiHeader） ----------
{
  const files = { "a.md": "# A\n", "b.md": "# B\n" + "本文\n\n".repeat(50) };
  handlers.wiki_read_gui = (a) => page(a.path, files[a.path]);
  W.wk.page = null;
  tab.wiki = { path: "b.md", root: "/v", scrollTop: 0, editing: false, back: [{ path: "a.md", scrollTop: 5 }], fwd: [] };
  S.app.tab = tab.id;
  const { default: WikiPage } = await import("./WikiPage.svelte");
  const { default: Header } = await import("./WikiHeader.svelte");
  const target = document.createElement("div");
  const htarget = document.createElement("div");
  document.body.append(htarget, target);
  const proto = HTMLElement.prototype;
  Object.defineProperty(proto, "scrollTop", { configurable: true, get() { return this.__st ?? 0; }, set(v) { this.__st = v; } });
  const cmp = mount(WikiPage, { target });
  const hcmp = mount(Header, { target: htarget });
  try {
    assert.ok(await waitFor(() => W.wk.page?.path === "b.md" && target.querySelector(".wk-body")), "ページを描かない");
    tab.wiki.scrollTop = 240;
    const key = (k) => window.dispatchEvent(new KeyboardEvent("keydown", { key: k, metaKey: true, bubbles: true, cancelable: true }));
    const showResults = async () => {
      W.wk.q = "本文";
      W.wk.results = [];
      W.setResultsShown(true);
      assert.ok(await waitFor(() => target.querySelector(".wk-res") && !target.querySelector(".wk-body")), "結果一覧が出ない");
    };
    // ⌘[ = 結果一覧を畳んで今のページの読んでいた位置へ（前のページへは行かない・履歴は動かさない）
    await showResults();
    key("[");
    assert.ok(await waitFor(() => target.querySelector(".wk-body")), "⌘[ で結果一覧を畳まない");
    assert.equal(tab.wiki.path, "b.md", "結果一覧を飛ばして前のページへ移った");
    assert.equal(W.resultsShown(), false);
    assert.deepEqual(hist(tab.wiki), { back: [["a.md", 5]], fwd: [] }, "履歴が動いた");
    assert.ok(await waitFor(() => target.querySelector(".wk-body").scrollTop === 240), `読んでいた位置へ戻らない（${target.querySelector(".wk-body").scrollTop}）`);
    // 畳んだ後の ⌘[ = いつもの戻る
    key("[");
    assert.ok(await waitFor(() => tab.wiki.path === "a.md" && W.wk.page?.path === "a.md"), "畳んだ後の ⌘[ で戻らない");
    // 履歴の無いタブでも、結果一覧を出していれば ‹ は押せて畳む
    tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
    flushSync();
    const [back] = htarget.querySelectorAll(".wk-head-histbtn");
    assert.equal(back.disabled, true, "履歴が無いのに押せる");
    await showResults();
    flushSync();
    assert.equal(back.disabled, false, "結果一覧を出しているのに ‹ が押せない");
    back.click();
    assert.ok(await waitFor(() => !W.resultsShown() && target.querySelector(".wk-body")), "‹ で結果一覧を畳まない");
    flushSync();
    assert.deepEqual([tab.wiki.path, back.disabled], ["a.md", true]);
    // 検索の語は残る（欄に戻れば結果一覧をまた出せる）
    assert.equal(W.wk.q, "本文");
  } finally {
    delete proto.scrollTop;
    W.wk.q = "";
    W.setResultsShown(false);
  }
  unmount(hcmp);
  unmount(cmp);
  target.remove();
  htarget.remove();
  tests++;
}

// ---------- ⑥ リンクの右クリック（実部品 ShadowPage + WikiLinkMenu）・⑦ 中クリック ----------
{
  const { default: ShadowPage } = await import("./render/ShadowPage.svelte");
  const { default: Menu } = await import("./WikiLinkMenu.svelte");
  const copied = [];
  Object.defineProperty(navigator, "clipboard", { value: { writeText: async (s) => void copied.push(s) }, configurable: true });
  const navs = [];
  const content = "[[x]] [[doc.pdf]] [[gone]] [外](https://example.com/a) [節](#h-a) 地の文\n\n## A\n";
  const links = [
    { kind: "wiki", target: "x", path: "notes/x.md", ambiguous: false },
    { kind: "wiki", target: "doc.pdf", path: "docs/doc.pdf", ambiguous: false },
    { kind: "wiki", target: "gone", path: null, ambiguous: false },
  ];
  const target = document.createElement("div");
  document.body.append(target);
  const view = mount(ShadowPage, { target, props: { mode: "md", page: { ...page("p.md", content), links }, root: "/v", refs: [], onNavigate: (n, nt) => navs.push([n, !!nt]), readPage: async () => page("x", "") } });
  const mtarget = document.createElement("div");
  document.body.append(mtarget);
  const menu = mount(Menu, { target: mtarget });
  flushSync();
  const sr = () => target.querySelector(".wk-md")?.shadowRoot;
  assert.ok(await waitFor(() => sr()?.querySelectorAll("a").length >= 5), "リンクを描かない");
  const a = (text) => [...sr().querySelectorAll("a")].find((x) => x.textContent.trim() === text);
  const ctx = (el) => {
    const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, composed: true, clientX: 30, clientY: 40 });
    el.dispatchEvent(ev);
    flushSync();
    return ev;
  };
  const labels = () => [...mtarget.querySelectorAll(".wk-lm button")].map((b) => b.textContent.trim());
  const head = () => mtarget.querySelector(".wk-lm-head")?.textContent.trim();

  // md のページ = 開く / 新しいタブで開く / リンクをコピー（既定のメニューは止める）
  let ev = ctx(a("x"));
  assert.ok(ev.defaultPrevented, "WebView の既定のメニューを止めない");
  assert.deepEqual(labels(), ["開く", "新しいタブで開く", "リンクをコピー"]);
  assert.equal(head(), "[[x]]");
  assert.equal(mtarget.querySelectorAll(".wk-lm-sep").length, 1);
  [...mtarget.querySelectorAll(".wk-lm button")][1].click();
  flushSync();
  assert.deepEqual(navs.at(-1), [{ kind: "page", path: "notes/x.md" }, true], "新しいタブで開かない");
  assert.equal(LM.linkMenu.cur, null, "押したのに閉じない");
  assert.equal(mtarget.querySelector(".wk-lm"), null);
  // 開く = 同じタブ
  ctx(a("x"));
  [...mtarget.querySelectorAll(".wk-lm button")][0].click();
  assert.deepEqual(navs.at(-1), [{ kind: "page", path: "notes/x.md" }, false]);
  // リンクをコピー = 書かれたまま
  ctx(a("x"));
  [...mtarget.querySelectorAll(".wk-lm button")][2].click();
  assert.ok(await waitFor(() => copied.length === 1), "コピーしない");
  assert.deepEqual(copied, ["[[x]]"]);
  // md 以外（PDF）= 開く / 外部のアプリで開く（絶対パス）
  ctx(a("doc.pdf"));
  assert.deepEqual(labels(), ["開く", "外部のアプリで開く", "リンクをコピー"]);
  [...mtarget.querySelectorAll(".wk-lm button")][1].click();
  assert.deepEqual(navs.at(-1), [{ kind: "open", abs: "/v/docs/doc.pdf" }, false]);
  // URL = ブラウザで開く / リンクをコピー
  ctx(a("外"));
  assert.deepEqual(labels(), ["ブラウザで開く", "リンクをコピー"]);
  assert.equal(head(), "https://example.com/a");
  [...mtarget.querySelectorAll(".wk-lm button")][0].click();
  assert.deepEqual(navs.at(-1), [{ kind: "external", url: "https://example.com/a" }, false]);
  // 同じページの見出し = 移動（遷移の要求は出さない）
  const n0 = navs.length;
  ctx(a("節"));
  assert.deepEqual(labels(), ["この見出しへ移動", "リンクをコピー"]);
  [...mtarget.querySelectorAll(".wk-lm button")][0].click();
  assert.equal(navs.length, n0, "見出しへの移動で遷移を要求した");
  // 未解決 = コピーだけ（見出しで未解決と知らせる）
  ctx(a("gone"));
  assert.deepEqual(labels(), ["リンクをコピー"]);
  assert.equal(head(), "未解決のリンク: [[gone]]");
  // Esc = 閉じる・背後（App の Esc）へ流さない
  let behind = 0;
  const spy = () => behind++;
  window.addEventListener("keydown", spy);
  const esc = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
  document.body.dispatchEvent(esc);
  flushSync();
  assert.equal(LM.linkMenu.cur, null, "Esc で閉じない");
  assert.equal(behind, 0, "Esc を背後へ流した");
  window.removeEventListener("keydown", spy);
  // 外側の押下 = 閉じる・中の押下では閉じない
  ctx(a("x"));
  mtarget.querySelector(".wk-lm button").dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
  flushSync();
  assert.ok(LM.linkMenu.cur, "中の押下で閉じた");
  // 右ボタンの mousedown では閉じない（WebView が contextmenu より後に送っても、開いたばかりのメニューを閉じない）
  document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 2 }));
  flushSync();
  assert.ok(LM.linkMenu.cur, "右ボタンの mousedown で閉じた");
  // 別の箱のスクロール（チャットの応答の自動追従）では閉じない・メニューを出した部品を動かすスクロールでは閉じる
  const other = document.createElement("div");
  document.body.append(other);
  other.dispatchEvent(new Event("scroll"));
  flushSync();
  assert.ok(LM.linkMenu.cur, "別の箱のスクロールで閉じた");
  other.remove();
  target.dispatchEvent(new Event("scroll"));
  flushSync();
  assert.equal(LM.linkMenu.cur, null, "ページのスクロールで閉じない");
  // 外側の左ボタン = 閉じる
  ctx(a("x"));
  document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }));
  flushSync();
  assert.equal(LM.linkMenu.cur, null, "外側の押下で閉じない");
  // 外側の右クリック = 閉じる（リンクならそこで開き直す）
  ctx(a("x"));
  ctx(a("外"));
  assert.deepEqual(labels(), ["ブラウザで開く", "リンクをコピー"], "別のリンクの右クリックで開き直さない");
  document.body.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  flushSync();
  assert.equal(LM.linkMenu.cur, null, "外側の右クリックで閉じない");
  // 文字を選んでいる = 頭に「コピー」（選んだ文字）
  const origSel = window.getSelection;
  window.getSelection = () => ({ toString: () => "選んだ字" });
  ctx(a("x"));
  assert.deepEqual(labels(), ["コピー", "開く", "新しいタブで開く", "リンクをコピー"]);
  [...mtarget.querySelectorAll(".wk-lm button")][0].click();
  assert.ok(await waitFor(() => copied.length === 2), "選んだ字をコピーしない");
  assert.equal(copied[1], "選んだ字");
  window.getSelection = origSel;
  // リンクの外 = 既定のメニューのまま（選択のコピー・調べる）
  const text = [...sr().querySelectorAll("p")].at(0);
  ev = ctx(text);
  assert.ok(!ev.defaultPrevented && LM.linkMenu.cur === null, "リンクの外の右クリックを奪った");
  // ⑦ 中クリック = 新しいタブ・右ボタンの auxclick は開かない
  const n1 = navs.length;
  a("x").dispatchEvent(new MouseEvent("auxclick", { bubbles: true, cancelable: true, composed: true, button: 1 }));
  assert.deepEqual(navs.at(-1), [{ kind: "page", path: "notes/x.md" }, true], "中クリックで新しいタブに開かない");
  a("x").dispatchEvent(new MouseEvent("auxclick", { bubbles: true, cancelable: true, composed: true, button: 2 }));
  assert.equal(navs.length, n1 + 1, "右ボタンの auxclick で開いた");
  // 素のクリック・⌘クリックは従来どおり
  a("x").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, composed: true }));
  a("x").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, composed: true, metaKey: true }));
  assert.deepEqual(navs.slice(-2).map((x) => x[1]), [false, true]);
  unmount(menu);
  unmount(view);
  target.remove();
  mtarget.remove();
  tests++;
}

// ---------- ⑦' 検索の結果の行の右クリック（実部品 WikiPage = WikiResults を載せる + WikiLinkMenu）・結果一覧の表示はタブごと ----------
{
  const { default: WikiPage } = await import("./WikiPage.svelte");
  const { default: Menu } = await import("./WikiLinkMenu.svelte");
  const { clearSearch } = await import("./search.svelte.ts");
  const files = { "a.md": "# A\n\n元のページ\n", "notes/y.md": "# Y\n\nyの本文\n", "notes/z.md": "# Z\n\nzの本文\n" };
  handlers.wiki_read_gui = (a) => page(a.path, files[a.path] ?? "");
  const HITS = [
    { path: "notes/y.md", kind: "md", title: "y", snippet: "本文の抜粋", tags: ["t1"] },
    { path: "img/a.png", kind: "media", title: "a.png", snippet: null, tags: [] },
    { path: "notes/z.md", kind: "md", title: "z", snippet: null, tags: [] },
  ];
  let searched = 0;
  handlers.wiki_search = () => (searched++, { pages: HITS.map((h) => ({ ...h })), total: HITS.length });
  await S.activateTab(tab.id);
  for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
  W.wk.page = null;
  tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
  S.app.tab = tab.id;
  const target = document.createElement("div");
  const mtarget = document.createElement("div");
  document.body.append(target, mtarget);
  // jsdom は layout が無い = scrollTop を差し替える（⑤' と同じ）
  const proto = HTMLElement.prototype;
  Object.defineProperty(proto, "scrollTop", { configurable: true, get() { return this.__st ?? 0; }, set(v) { this.__st = v; } });
  // 選んだ行を見せる scrollIntoView（WikiResults の effect）を数える = 戻した位置を選んだ行へ寄せ直さない
  const hadInto = Object.hasOwn(proto, "scrollIntoView");
  const into0 = proto.scrollIntoView;
  const intoView = [];
  proto.scrollIntoView = function () {
    intoView.push(this.dataset?.i);
  };
  const cmp = mount(WikiPage, { target });
  const menu = mount(Menu, { target: mtarget });
  let stopWiki = null;
  try {
    assert.ok(await waitFor(() => W.wk.page?.path === "a.md" && target.querySelector(".wk-body")), "ページを描かない");
    // 前面のタブに結果一覧を出す（検索欄に入った / 語を打った = setResultsShown）
    const showResults = async () => {
      W.wk.q = "本文";
      W.wk.results = HITS.map((h) => ({ ...h }));
      W.wk.resultsTotal = 3;
      W.setResultsShown(true);
      assert.ok(await waitFor(() => target.querySelectorAll(".wk-hit").length === 3 && !target.querySelector(".wk-body")), "結果一覧が出ない");
    };
    // 画面に描いたページの本文（shadow の中）・結果一覧が出ているか（描かれた DOM で見る = 旗の値だけで見ない）
    const shown = () => target.querySelector(".wk-body .wk-md")?.shadowRoot?.textContent ?? "";
    const resOn = () => !!target.querySelector(".wk-res");
    const rows = () => [...target.querySelectorAll(".wk-hit")];
    const list = () => target.querySelector(".wk-res-list");
    const front = () => S.app.tabs.find((x) => x.id === S.app.tab);
    // 利用者のスクロール（scroll の event で前面のタブに覚える）
    const scrollList = (top) => {
      list().scrollTop = top;
      list().dispatchEvent(new Event("scroll"));
      flushSync();
    };
    // 元のタブ（tab）へ戻ると結果一覧がそのまま（行の数・語・読んでいた位置）
    const backToResults = async (top, what) => {
      intoView.length = 0;
      await S.activateTab(tab.id);
      assert.ok(await waitFor(() => rows().length === 3 && !target.querySelector(".wk-body")), `${what}: 元のタブに戻ると結果一覧が無い（本文 = ${shown().slice(0, 30)}）`);
      assert.equal(W.wk.q, "本文", `${what}: 検索の語が変わった`);
      assert.equal(target.querySelector(".wk-res-count")?.textContent.trim(), "3 件", `${what}: 件数`);
      assert.ok(await waitFor(() => list().scrollTop === top), `${what}: 結果一覧の位置が戻らない（${list().scrollTop}・覚えた位置 = ${top}）`);
      await sleep(10);
      assert.deepEqual(intoView, [], `${what}: 戻した位置を選んだ行へ寄せ直した`);
    };
    const closeOthers = async () => {
      await S.activateTab(tab.id);
      for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
    };
    const ctx = (el) => {
      const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, composed: true, clientX: 30, clientY: 40 });
      el.dispatchEvent(ev);
      flushSync();
      return ev;
    };
    const labels = () => [...mtarget.querySelectorAll(".wk-lm button")].map((b) => b.textContent.trim());
    const item = (label) => [...mtarget.querySelectorAll(".wk-lm button")].find((b) => b.textContent.trim() === label);
    await showResults();

    // 行の中（抜粋・tag のボタンの上でも）= 既定のメニューを止めて 開く / 新しいタブで開く・見出し = パス
    scrollList(120);
    let ev = ctx(rows()[0].querySelector(".wk-hit-snip"));
    assert.ok(ev.defaultPrevented, "WebView の既定のメニューを止めない");
    assert.deepEqual(labels(), ["開く", "新しいタブで開く"]);
    assert.equal(mtarget.querySelector(".wk-lm-head")?.textContent.trim(), "notes/y.md");
    // a. 新しいタブで開く = 新しいタブ（前面）に **そのページの本文が出る**（結果一覧が覆ったままにならない）・
    // 元のタブの中身と履歴は変えない・検索の語は残る
    item("新しいタブで開く").click();
    assert.ok(await waitFor(() => S.app.tabs.length === 2), "新しいタブを開かない");
    const other = S.app.tabs.find((x) => x.id !== tab.id);
    assert.deepEqual([other.wiki?.path, S.app.tab === other.id], ["notes/y.md", true], "新しいタブの中身 / 前面");
    assert.ok(await waitFor(() => !resOn() && shown().includes("yの本文")), `新しいタブにページが出ない（結果一覧 = ${resOn()}・本文 = ${shown().slice(0, 40)}）`);
    assert.deepEqual([tab.wiki.path, hist(tab.wiki), W.wk.q], ["a.md", { back: [], fwd: [] }, "本文"], "元のタブ / 履歴 / 検索の語");
    assert.equal(LM.linkMenu.cur, null, "押したのに閉じない");
    // 新しいタブのページで読み進めた位置（WikiPage の onScroll がタブに覚える）
    target.querySelector(".wk-body").scrollTop = 200;
    target.querySelector(".wk-body").dispatchEvent(new Event("scroll"));
    assert.equal(other.wiki.scrollTop, 200, "ページの位置を覚えない（試験の前提）");
    // b / c. 元のタブへ戻る = 結果一覧がそのまま・読んでいた位置
    await backToResults(120, "右クリックの新しいタブの後");
    // 結果一覧のタブ → ページのタブ = ページの読んでいた位置が保たれる（fromResults を壊さない）
    await S.activateTab(other.id);
    assert.ok(await waitFor(() => !resOn() && shown().includes("yの本文") && target.querySelector(".wk-body")?.scrollTop === 200), `結果一覧のタブから移ったページの位置が保たれない（${target.querySelector(".wk-body")?.scrollTop}）`);
    // そこからもう 1 件（⌘クリック・中クリック）新しいタブで開ける・戻るたびに結果一覧が同じ位置で残る
    await backToResults(120, "ページのタブから");
    scrollList(60);
    rows()[2].dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, metaKey: true }));
    assert.ok(await waitFor(() => S.app.tabs.length === 3 && !resOn() && shown().includes("zの本文")), "⌘クリックの新しいタブにページが出ない");
    await backToResults(60, "⌘クリックの後");
    rows()[0].dispatchEvent(new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 }));
    assert.ok(await waitFor(() => S.app.tabs.length === 4 && !resOn() && shown().includes("yの本文")), "中クリックの新しいタブにページが出ない");
    await backToResults(60, "中クリックの後");
    // i. 結果一覧の表示と位置は ui_tabs に書かない（path と root だけ）
    assert.deepEqual([tab.wiki.results, tab.wiki.resultsTop], [true, 60], "タブに覚えていない（試験の前提）");
    assert.ok(!/results/.test(S.tabsPref()), `ui_tabs に結果一覧の表示を書いた: ${S.tabsPref()}`);
    await closeOthers();

    // e. 結果一覧を出したまま ⌘T（新しい Note のタブ）= 新しいタブはホーム（結果一覧に覆われない）・元のタブに戻ると結果一覧
    await S.openTabInMode();
    assert.ok(await waitFor(() => S.app.tabs.length === 2 && target.querySelector(".wk-home") && !resOn()), "⌘T の新しいタブが結果一覧に覆われた");
    const fresh = front();
    await backToResults(60, "⌘T の後");
    // d. 結果一覧のタブで「開く」（同じタブ）= そのタブはページ・別のタブ（tab）が出していた結果一覧は残る
    await S.activateTab(fresh.id);
    W.setResultsShown(true); // 検索欄に入った（WikiSearch の onFocus）
    assert.ok(await waitFor(() => rows().length === 3 && !target.querySelector(".wk-home")), "⌘T のタブに結果一覧が出ない");
    ctx(rows()[2]);
    item("開く").click();
    assert.ok(await waitFor(() => fresh.wiki.path === "notes/z.md" && !resOn() && shown().includes("zの本文")), "同じタブで開かない");
    assert.deepEqual([S.app.tabs.length, hist(fresh.wiki).back], [2, [[null, 0]]], "タブが増えた / 履歴");
    await backToResults(60, "別のタブで「開く」の後");

    // h. 裏のタブ（tab）が結果一覧を出しているとき、監視の読み直し（wiki-changed）が検索を回し直す・どのタブも出していなければ回さない
    stopWiki = W.initWiki();
    await sleep(5);
    await S.activateTab(fresh.id);
    assert.ok(await waitFor(() => shown().includes("zの本文")));
    searched = 0;
    emit("wiki-changed", { all: false, added: [], removed: [], modified: ["notes/q.md"] });
    assert.ok(await waitFor(() => searched === 1, 3000), "裏のタブが結果一覧を出しているのに検索を読み直さない");
    await backToResults(60, "裏の読み直しの後");

    // f. 語を消す（「検索を閉じる」）= どのタブも結果一覧を出さない。その後に別のタブで新しい語 = そのタブだけ結果一覧
    await S.activateTab(fresh.id);
    W.setResultsShown(true);
    assert.ok(await waitFor(() => rows().length === 3), "⌘T のタブに結果一覧が出ない（2 回目）");
    target.querySelector(".wk-res-close").click();
    assert.ok(await waitFor(() => !resOn() && shown().includes("zの本文")), "「検索を閉じる」で結果一覧が消えない");
    assert.equal(W.wk.q, "");
    await S.activateTab(tab.id);
    assert.ok(await waitFor(() => !resOn() && shown().includes("元のページ")), "語を消したのに元のタブに結果一覧が出た");
    // 語を消した後は監視の読み直しで検索を回さない
    searched = 0;
    emit("wiki-changed", { all: false, added: [], removed: [], modified: ["notes/q.md"] });
    await sleep(1200);
    assert.equal(searched, 0, "どのタブも結果一覧を出していないのに検索を読み直した");
    await S.activateTab(fresh.id);
    W.wk.q = "別の語";
    W.searchSoon(0); // 検索欄に打った
    assert.ok(await waitFor(() => rows().length === 3 && searched === 1), "新しい語の結果一覧が出ない");
    await S.activateTab(tab.id);
    assert.ok(await waitFor(() => W.wk.page?.path === "a.md"), "元のタブのページを読まない");
    await sleep(20);
    assert.ok(!resOn() && shown().includes("元のページ"), "語を消す前に結果一覧を出していたタブが、別のタブの新しい語で結果一覧へ戻った");
    // 新しい語の結果 = 一覧は先頭から（前の語の位置へ飛ばない）
    W.setResultsShown(true);
    assert.ok(await waitFor(() => rows().length === 3), "元のタブに結果一覧が出ない");
    assert.equal(list().scrollTop, 0, "新しい語の結果一覧が前の語の位置へ飛んだ");
    clearSearch();
    await closeOthers();
    flushSync();

    // g. 結果一覧を出したまま他の道（木・被リンク・チャットの行 = openWikiPage）で開いても、開いたページの本文が出る
    // （同じタブで別のページ・今のページ・新しいタブ = 新しいタブは本文・元のタブは結果一覧のまま）
    await showResults();
    await W.openWikiPage("notes/z.md");
    assert.ok(await waitFor(() => !resOn() && shown().includes("zの本文")), "結果一覧を出したまま同じタブで開いたページが出ない");
    await showResults();
    await W.openWikiPage("notes/z.md");
    assert.ok(await waitFor(() => !resOn() && shown().includes("zの本文")), "結果一覧を出したまま今のページを開いても出ない");
    await showResults();
    await W.openWikiPage("notes/y.md", true);
    assert.ok(await waitFor(() => S.app.tabs.length === 2 && !resOn() && shown().includes("yの本文")), "結果一覧を出したまま新しいタブで開いたページが出ない");
    await S.activateTab(tab.id);
    assert.ok(await waitFor(() => rows().length === 3), "openWikiPage の新しいタブの後に元のタブの結果一覧が消えた");
    await closeOthers();
    tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
    assert.ok(await waitFor(() => W.wk.page?.path === "a.md"));
    // md 以外の行も同じ 2 項目（クリック / ⌘クリックと同じ）
    await showResults();
    ctx(rows()[1]);
    assert.deepEqual(labels(), ["開く", "新しいタブで開く"]);
    assert.equal(mtarget.querySelector(".wk-lm-head")?.textContent.trim(), "img/a.png");
    // 別の箱のスクロール（チャットの自動追従など）では閉じない・結果一覧のスクロールで閉じる（メニューを出した行を動かす）
    const box = document.createElement("div");
    document.body.append(box);
    box.dispatchEvent(new Event("scroll"));
    flushSync();
    assert.ok(LM.linkMenu.cur, "別の箱のスクロールで閉じた");
    box.remove();
    list().dispatchEvent(new Event("scroll"));
    flushSync();
    assert.equal(LM.linkMenu.cur, null, "結果一覧のスクロールで閉じない");
    // 右クリックで行の中にできた選択（WebKit が下の語を選ぶ）は消す・行の外の選択は残す
    const sel = window.getSelection();
    sel.selectAllChildren(rows()[0].querySelector(".wk-hit-title"));
    assert.equal(sel.rangeCount, 1);
    ctx(rows()[0]);
    assert.equal(sel.rangeCount, 0, "行の中の選択を消さない");
    LM.closeLinkMenu();
    const outside = document.createElement("p");
    outside.textContent = "外の字";
    document.body.append(outside);
    sel.selectAllChildren(outside);
    ctx(rows()[0]);
    assert.equal(sel.rangeCount, 1, "行の外の選択を消した");
    sel.removeAllRanges();
    outside.remove();
    // 右ボタンの mousedown は止める（焦点を検索欄から行へ移さない）・左ボタンは止めない
    const down = (button) => {
      const e = new MouseEvent("mousedown", { bubbles: true, cancelable: true, button });
      rows()[0].querySelector(".wk-hit-title").dispatchEvent(e);
      return e.defaultPrevented;
    };
    assert.equal(down(2), true, "右ボタンの mousedown を止めない");
    flushSync();
    assert.ok(LM.linkMenu.cur, "右ボタンの mousedown で閉じた");
    assert.equal(down(0), false, "左ボタンの mousedown を止めた");
    // 開く = 同じタブで開いて結果一覧を畳む（ページの本文が出る・離れたページを履歴に積む）
    scrollList(90);
    W.wk.sel = 2;
    ctx(rows()[0]);
    item("開く").click();
    assert.ok(await waitFor(() => tab.wiki.path === "notes/y.md" && !resOn() && shown().includes("yの本文")), "同じタブで開かない");
    assert.deepEqual([S.app.tabs.length, W.resultsShown(), hist(tab.wiki).back], [1, false, [["a.md", 0]]], "タブが増えた / 結果一覧を畳まない / 履歴");
    // ページから検索欄に戻る（実部品 WikiSearch の onFocus）= 同じタブに結果一覧が読んでいた位置・選んでいた行のまま戻る（語は同じ = 読み直しは裏の形）
    const { default: WikiSearch } = await import("./WikiSearch.svelte");
    const starget = document.createElement("div");
    document.body.append(starget);
    const scmp = mount(WikiSearch, { target: starget });
    try {
      flushSync();
      searched = 0;
      starget.querySelector("#wk-search").dispatchEvent(new FocusEvent("focus"));
      assert.ok(await waitFor(() => rows().length === 3 && searched === 1), "検索欄に戻っても結果一覧が出ない");
      await sleep(10);
      assert.deepEqual([list().scrollTop, W.wk.sel], [90, 2], "ページから結果一覧へ戻ると位置 / 選んだ行が変わった");
    } finally {
      unmount(scmp);
      starget.remove();
    }
  } finally {
    stopWiki?.();
    delete proto.scrollTop;
    if (hadInto) proto.scrollIntoView = into0;
    else delete proto.scrollIntoView;
    W.wk.q = "";
    for (const x of S.app.tabs) if (x.wiki) delete x.wiki.results;
    W.wk.results = [];
    W.wk.resultsTotal = 0;
  }
  unmount(menu);
  unmount(cmp);
  target.remove();
  mtarget.remove();
  tests++;
}

// ---------- ⑦'' 結果一覧の表示と位置はタブごと（続き・実部品 WikiPage）: 結果一覧のタブ同士の切替（部品は作り直さない）でそれぞれの位置・
// 同じタブで新しい語 = 一覧を先頭へ・新しい語の応答を待つ間に裏の読み直しが勝っても新しい語の結果として入る（先頭・選択 = 0）・
// 位置を覚えていないタブは選んだ行を見える所へ寄せる・別のワークスペースのタブの旗は読み直しの理由にならず、語を消しても下りない ----------
{
  const { default: WikiPage } = await import("./WikiPage.svelte");
  const { clearSearch } = await import("./search.svelte.ts");
  const files = { "a.md": "# A\n\n元のページ\n" };
  handlers.wiki_read_gui = (a) => page(a.path, files[a.path] ?? "");
  const HITS = ["p", "q", "r"].map((p) => ({ path: `notes/${p}.md`, kind: "md", title: p, snippet: null, tags: [] }));
  let searched = 0;
  let hold = null; // 次の 1 回の応答を待たせる（release で返す）
  handlers.wiki_search = () => {
    searched++;
    const r = { pages: HITS.map((h) => ({ ...h })), total: HITS.length };
    if (!hold) return r;
    const h = hold;
    hold = null;
    return new Promise((res) => (h.release = () => res(r)));
  };
  await S.activateTab(tab.id);
  for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
  W.wk.page = null;
  tab.wiki = { path: "a.md", root: "/v", scrollTop: 0, editing: false };
  const target = document.createElement("div");
  document.body.append(target);
  const proto = HTMLElement.prototype;
  Object.defineProperty(proto, "scrollTop", { configurable: true, get() { return this.__st ?? 0; }, set(v) { this.__st = v; } });
  const hadInto = Object.hasOwn(proto, "scrollIntoView");
  const into0 = proto.scrollIntoView;
  const intoView = [];
  proto.scrollIntoView = function () {
    intoView.push(this.dataset?.i);
  };
  const cmp = mount(WikiPage, { target });
  const stopWiki = W.initWiki();
  try {
    assert.ok(await waitFor(() => W.wk.page?.path === "a.md" && target.querySelector(".wk-body")), "ページを描かない");
    const rows = () => [...target.querySelectorAll(".wk-hit")];
    const list = () => target.querySelector(".wk-res-list");
    const resOn = () => !!target.querySelector(".wk-res");
    const front = () => S.app.tabs.find((x) => x.id === S.app.tab);
    const scrollList = (top) => {
      list().scrollTop = top;
      list().dispatchEvent(new Event("scroll"));
      flushSync();
    };
    const changed = () => emit("wiki-changed", { all: false, added: [], removed: [], modified: ["notes/zz.md"] });
    W.wk.q = "本文";
    W.wk.results = HITS.map((h) => ({ ...h }));
    W.wk.resultsTotal = 3;
    W.wk.sel = 0;
    W.setResultsShown(true);
    assert.ok(await waitFor(() => rows().length === 3), "結果一覧が出ない");
    scrollList(50);
    // 結果一覧を出しているタブ同士（A = tab の 50・B の 80）の切替 = 部品は作り直さずにそれぞれの位置へ
    await S.openTabInMode();
    const b = front();
    assert.ok(await waitFor(() => target.querySelector(".wk-home") && !resOn()), "⌘T のタブがホームでない");
    W.setResultsShown(true);
    assert.ok(await waitFor(() => rows().length === 3), "B に結果一覧が出ない");
    scrollList(80);
    const el = list();
    for (const [id, top, what] of [[tab.id, 50, "A"], [b.id, 80, "B"], [tab.id, 50, "A（2 回目）"]]) {
      await S.activateTab(id);
      assert.ok(await waitFor(() => list()?.scrollTop === top), `結果一覧のタブ同士の切替で ${what} の位置に戻らない（${list()?.scrollTop}・覚えた位置 = ${top}）`);
      assert.equal(list(), el, "結果一覧を作り直した（試験の前提 = 部品が残る切替）");
    }
    // 同じタブで一覧を下へ送った後に新しい語（選択は元から 0）= 一覧が先頭へ
    assert.equal(W.wk.sel, 0);
    scrollList(70);
    searched = 0;
    W.wk.q = "新しい語";
    W.searchSoon(0);
    assert.ok(await waitFor(() => searched === 1 && !W.wk.searching), "新しい語で検索しない");
    assert.ok(await waitFor(() => list().scrollTop === 0), `同じタブで新しい語を打っても一覧が先頭へ戻らない（${list().scrollTop}）`);
    // 新しい語の応答を待つ間に裏の読み直し（wiki-changed）が走って勝つ = それでも新しい語の結果として入る（先頭・選択 = 0）
    scrollList(60);
    W.wk.sel = 2;
    flushSync();
    hold = {};
    const held = hold;
    searched = 0;
    W.wk.q = "遅い語";
    W.searchSoon(0);
    assert.ok(await waitFor(() => searched === 1 && held.release), "新しい語の検索を待たせられない（試験の前提）");
    changed();
    assert.ok(await waitFor(() => searched === 2 && !W.wk.searching, 3000), "待つ間に裏の読み直しが走らない（試験の前提）");
    await sleep(10);
    assert.deepEqual([list().scrollTop, W.wk.sel], [0, 0], "新しい語の応答を待つ間に裏の読み直しが勝つと、前の語の位置 / 選択のまま出た");
    held.release();
    await sleep(10);
    // 裏の読み直しが新しい語の扱いを使い切った = 次の読み直しは選択を保つ
    W.wk.sel = 1;
    searched = 0;
    changed();
    assert.ok(await waitFor(() => searched === 1 && !W.wk.searching, 3000), "裏の読み直しが走らない");
    assert.equal(W.wk.sel, 1, "新しい語の結果が入った後の裏の読み直しで選択を 0 に戻した");
    // 位置を覚えていないタブで一覧を出す = 選んだ行を見える所へ寄せる（覚えていれば寄せない = ⑦'）
    await S.openTabInMode();
    const c = front();
    assert.ok(await waitFor(() => target.querySelector(".wk-home")), "⌘T のタブがホームでない（2 回目）");
    assert.equal(c.wiki.resultsTop, undefined);
    W.wk.sel = 2;
    intoView.length = 0;
    W.setResultsShown(true);
    assert.ok(await waitFor(() => rows().length === 3), "C に結果一覧が出ない");
    assert.ok(await waitFor(() => intoView.includes("2")), `位置を覚えていないタブで選んだ行へ寄せない（${JSON.stringify(intoView)}）`);
    // 別のワークスペースのタブ（root が画面の root と違う・裏）の旗: 監視の読み直しの理由にならない・画面のワークスペースの語を消しても下りない
    await S.activateTab(tab.id);
    c.wiki = { path: null, root: "/other", scrollTop: 0, editing: false, results: true }; // 裏のタブ
    W.setResultsShown(false);
    delete b.wiki.results;
    assert.ok(await waitFor(() => !resOn() && W.wk.page?.path === "a.md"), "A がページに戻らない");
    assert.ok(W.hasQuery(), "語が無い（試験の前提）");
    searched = 0;
    changed();
    await sleep(1200);
    assert.equal(searched, 0, "別のワークスペースのタブの旗で画面のワークスペースの検索を読み直した");
    W.setResultsShown(true);
    clearSearch();
    assert.deepEqual([tab.wiki.results, c.wiki.results], [undefined, true], "語を消して別のワークスペースのタブの旗を下ろした / 画面のタブの旗が残った");
  } finally {
    stopWiki();
    if (hold?.release) hold.release();
    delete proto.scrollTop;
    if (hadInto) proto.scrollIntoView = into0;
    else delete proto.scrollIntoView;
    W.wk.q = "";
    for (const x of S.app.tabs) if (x.wiki) delete x.wiki.results;
    W.wk.results = [];
    W.wk.resultsTotal = 0;
    W.wk.sel = 0;
  }
  await S.activateTab(tab.id);
  for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
  unmount(cmp);
  target.remove();
  tests++;
}

// ---------- ⑧ linkItems（項目の表） ----------
{
  const got = [];
  W.wk.status = { enabled: true, root: "/v" };
  // c = 参照フォルダのページ（描画の root = /ref・workspace = ワークスペースの root）・cv = ワークスペースのページ（workspace なし）
  const c = { go: (n, nt) => got.push([n, !!nt]), anchor: (id) => got.push(["anchor", id]), root: "/ref", workspace: "/v" };
  const cv = { ...c, root: "/v", workspace: undefined };
  const labels = (items) => items.map((x) => (x ? x.label : "—"));
  assert.deepEqual(labels(LM.linkItems({ t: "page", path: "n/a.md", heading: "H" }, "[[a#H]]", cv)), ["開く", "新しいタブで開く", "—", "リンクをコピー"]);
  LM.linkItems({ t: "page", path: "n/a.md", heading: "H" }, "[[a#H]]", cv)[1].run();
  assert.deepEqual(got.at(-1), [{ kind: "page", path: "n/a.md", heading: "H" }, true], "見出しを落とした");
  // 参照フォルダのページ（root = /ref）から指す md: ワークスペースの外 = ホストが開く = 外部のアプリで開く だけ（「新しいタブで開く」で外部のアプリを開かない）
  const refMd = LM.linkItems({ t: "page", path: "n/a.md", heading: null }, "n/a.md", c);
  assert.deepEqual(labels(refMd), ["外部のアプリで開く", "—", "リンクをコピー"], "参照フォルダの md に新しいタブの項目");
  refMd[0].run();
  assert.deepEqual(got.at(-1), [{ kind: "open", abs: "/ref/n/a.md" }, false]);
  // 参照フォルダが vault を含む（/ref = /v の親）: vault の中の md は開く / 新しいタブで開く（onNavigate = refNav がワークスペースのページへ）
  const cp = { ...c, root: "/", workspace: "/v" };
  const inV = LM.linkItems({ t: "page", path: "v/n/a.md", heading: null }, "v/n/a.md", cp);
  assert.deepEqual(labels(inV), ["開く", "新しいタブで開く", "—", "リンクをコピー"]);
  inV[1].run();
  assert.deepEqual(got.at(-1), [{ kind: "page", path: "v/n/a.md" }, true]);
  assert.deepEqual(W.refNav(got.at(-1)[0], "/", "/v"), { kind: "page", path: "n/a.md" });
  // 絶対パス（file://）でワークスペースの中の md を指す = 開く / 新しいタブで開く。md 以外 = 開く / 外部のアプリで開く
  const absMd = LM.linkItems({ t: "open", abs: "/v/n/a.md" }, "file:///v/n/a.md", c);
  assert.deepEqual(labels(absMd), ["開く", "新しいタブで開く", "—", "リンクをコピー"]);
  absMd[1].run();
  assert.deepEqual(got.at(-1), [{ kind: "open", abs: "/v/n/a.md" }, true]);
  assert.deepEqual(W.refNav(got.at(-1)[0], "/ref", "/v"), { kind: "page", path: "n/a.md" }, "ワークスペースの中の md を外部のアプリで開く");
  assert.deepEqual(labels(LM.linkItems({ t: "open", abs: "/v/s/x.pdf" }, "file:///v/s/x.pdf", c)), ["開く", "外部のアプリで開く", "—", "リンクをコピー"]);
  // 参照フォルダのページかどうかは描画部品の props の workspace だけで決める（クリックの refNav と同じ出所）:
  // 画面の状態の root（/v1）と描画の root（/v2 = タブの root）がずれている間も、ワークスペースのページの md は 開く / 新しいタブで開く
  W.wk.status = { enabled: true, root: "/v1" };
  assert.deepEqual(labels(LM.linkItems({ t: "page", path: "n/a.md", heading: null }, "n/a.md", { ...cv, root: "/v2" })), ["開く", "新しいタブで開く", "—", "リンクをコピー"], "状態の root とタブの root のずれで外部のアプリだけになった");
  W.wk.status = { enabled: true, root: "/v" };
  // 参照フォルダの html ページから file:// で vault の中の md の見出しを指す: 描画 → navOf → メニュー / クリック → refNav で見出しが残る
  const { purify, finish, navOf } = await import("./render/sanitize.ts");
  const frag = purify(window, `<a href="file:///v/n/a.md#%E8%A6%8B%E5%87%BA%E3%81%97">x</a><a href="file:///v/n/b.md">y</a>`);
  finish(frag, { root: "/ref", path: "p.html", kind: "html", refs: ["/ref"], links: [], labels: { openExternal: "o", playFailed: "f", moreRows: (n) => `${n}`, externalImage: "i", unresolved: "u", pdf: "p" } });
  const [ah, an] = frag.querySelectorAll("a");
  assert.deepEqual(navOf(ah), { t: "open", abs: "/v/n/a.md", heading: "見出し" });
  assert.deepEqual(navOf(an), { t: "open", abs: "/v/n/b.md" }, "見出しの無いリンクに heading が付いた");
  const hm = LM.linkItems(navOf(ah), "file:///v/n/a.md#見出し", c);
  hm[1].run();
  assert.deepEqual(got.at(-1), [{ kind: "open", abs: "/v/n/a.md", heading: "見出し" }, true]);
  assert.deepEqual(W.refNav(got.at(-1)[0], "/ref", "/v"), { kind: "page", path: "n/a.md", heading: "見出し" }, "file:// の見出しが落ちた");
  // 相対リンクの page と同じ着地（参照フォルダが vault を含む）
  assert.deepEqual(W.refNav({ kind: "page", path: "v/n/a.md", heading: "見出し" }, "/", "/v"), { kind: "page", path: "n/a.md", heading: "見出し" });
  // ワークスペースの外の open は見出しごとそのまま（ホストの open は abs だけを使う）
  assert.deepEqual(W.refNav({ kind: "open", abs: "/x/a.md", heading: "h" }, "/ref", "/v"), { kind: "open", abs: "/x/a.md", heading: "h" });
  // refNav の表: root 相対のページ → 絶対パス（ref で開ける種類 = ref・md 等 = open）・見出しは保つ・ワークスペースの外の open はそのまま
  assert.deepEqual(W.refNav({ kind: "page", path: "a.md" }, "/ref", "/v"), { kind: "open", abs: "/ref/a.md" });
  assert.deepEqual(W.refNav({ kind: "page", path: "s/p.html" }, "/ref", "/v"), { kind: "ref", abs: "/ref/s/p.html" });
  assert.deepEqual(W.refNav({ kind: "page", path: "v/a.md", heading: "H" }, "/", "/v"), { kind: "page", path: "a.md", heading: "H" });
  assert.deepEqual(W.refNav({ kind: "open", abs: "/x/k.key" }, "/ref", "/v"), { kind: "open", abs: "/x/k.key" });
  assert.deepEqual(W.refNav({ kind: "item", key: "K" }, "/ref", "/v"), { kind: "item", key: "K" });
  // html ページ・画像も自分のタブ = 開く / 外部のアプリで開く（root = 描画の root = 参照フォルダならそのフォルダ）
  for (const p of ["s/p.html", "img/a.png"]) {
    const it = LM.linkItems({ t: "page", path: p, heading: null }, p, c);
    assert.deepEqual(labels(it), ["開く", "外部のアプリで開く", "—", "リンクをコピー"], p);
    it[1].run();
    assert.deepEqual(got.at(-1), [{ kind: "open", abs: `/ref/${p}` }, false]);
  }
  const ref = LM.linkItems({ t: "ref", abs: "/r/x.pdf" }, "file:///r/x.pdf", c);
  assert.deepEqual(labels(ref), ["開く", "外部のアプリで開く", "—", "リンクをコピー"]);
  ref[0].run();
  assert.deepEqual(got.at(-1), [{ kind: "ref", abs: "/r/x.pdf" }, false]);
  assert.deepEqual(labels(LM.linkItems({ t: "open", abs: "/r/x.key" }, "file:///r/x.key", c)), ["外部のアプリで開く", "—", "リンクをコピー"]);
  const item = LM.linkItems({ t: "item", key: "K1", page: 3, att: null }, "openref://item/K1?page=3", c);
  assert.deepEqual(labels(item), ["LIBRARY に表示", "—", "リンクをコピー"]);
  item[0].run();
  assert.deepEqual(got.at(-1), [{ kind: "item", key: "K1", page: 3 }, false]);
  assert.deepEqual(labels(LM.linkItems({ t: "none" }, "", c)), [], "コピーする物の無いリンクに空でないメニュー");
  // 書かれたままが空 = コピーを出さない（区切りも）
  assert.deepEqual(labels(LM.linkItems({ t: "ext", url: "https://e" }, "", c)), ["ブラウザで開く"]);
  tests++;
}

// ---------- ⑨' 起動時に隠しフォルダの設定を読めない / 読む前に状態が届く ----------
{
  const stopWiki = W.initWiki();
  let fail = true;
  let release = null;
  handlers.wiki_settings = () => {
    if (fail) throw new Error("設定を読めない");
    return new Promise((r) => (release = () => r({ enabled: true, root: "/v", show_hidden: true })));
  };
  handlers.wiki_status = () => ({ enabled: true, root: "/v", workspaces: [{ root: "/v", last_used: 1, exists: true, current: true }] });
  handlers.wiki_ref_dirs_get = () => ({ dirs: [] });
  handlers.wiki_front_root = () => ({ root: "/v" });
  handlers.wiki_list = () => ({ total: 0, count: 0, pages: [], excluded: [] });
  handlers.wiki_hidden_list = (a) => (a.dir ? { dir: a.dir, entries: [], truncated: false } : { dirs: [".github"] });
  handlers.wiki_read_hidden = (a) => ({ ...page(a.path, "# 隠し\n"), hidden: true });
  for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
  tab.wiki = { path: ".github/README.md", root: "/v", scrollTop: 0, editing: false }; // ui_tabs から戻したタブ
  S.app.tab = tab.id;
  // 起動の設定の読みが失敗 → 状態の読み: 切と決めない = タブを片付けない
  await W.loadWikiSettings();
  assert.equal(W.wk.showHidden, false);
  await W.loadWikiStatus();
  await sleep(10);
  assert.equal(tab.wiki.path, ".github/README.md", "設定を読めないのに戻した隠しフォルダのタブをホームへ戻した");
  // 読めない間はページを読みに行く（切かどうかは Rust の門 = code hidden_off に任せる）
  calls.length = 0;
  assert.equal((await W.readPage(".github/README.md")).hidden, true);
  assert.ok(calls.some((c) => c.name === "wiki_read_hidden"), "設定を読めない間に隠しフォルダのページを読みに行かない");
  // wiki-state が設定の読みより先に届いた（読みは遅れて、値は入）= その間も片付けない・読めた値が入ならタブはそのまま
  fail = false;
  emit("wiki-state");
  assert.ok(await waitFor(() => !!release));
  await sleep(10);
  assert.equal(tab.wiki.path, ".github/README.md", "設定を読む前に届いた wiki-state で隠しフォルダのタブを片付けた");
  release();
  assert.ok(await waitFor(() => W.wk.showHidden), "遅れて読めた入の値が画面に入らない");
  await sleep(10);
  assert.equal(tab.wiki.path, ".github/README.md", "入なのに隠しフォルダのタブを片付けた");
  stopWiki();
  tests++;
}

// ---------- ⑨ 隠しフォルダ ----------
{
  const R = await import("./recent.svelte.ts");
  const { default: WikiSidebar } = await import("./WikiSidebar.svelte");
  const { default: WikiDialogs } = await import("./WikiDialogs.svelte");
  const { default: WikiPage } = await import("./WikiPage.svelte");
  const { default: WikiInfo } = await import("./WikiInfo.svelte");
  const stopWiki = W.initWiki();
  const stopRecent = R.initRecent();
  const OFF = W.hiddenOffText();
  let show = false;
  const off = () => JSON.stringify({ code: "hidden_off", message: "切" });
  const kids = {
    ".github": {
      dir: ".github",
      truncated: false,
      entries: [
        { path: ".github/README.md", dir: false, kind: "md", media: null, title: "README", size: 10, mtime: 0 },
        { path: ".github/img.png", dir: false, kind: "media", media: "image", title: "img.png", size: 3, mtime: 0 },
        { path: ".github/workflows", dir: true },
      ],
    },
    ".github/workflows": { dir: ".github/workflows", truncated: true, entries: [{ path: ".github/workflows/ci.yml", dir: false, kind: "other", media: null, title: "ci.yml", size: 1, mtime: 0 }] },
    "a/.obsidian": { dir: "a/.obsidian", truncated: false, entries: [] },
  };
  const entry = (path) => ({ path, kind: "md", title: path, tags: [], items: [], mtime: 0, size: 1 });
  handlers.wiki_settings = () => ({ enabled: true, root: "/v", show_hidden: show });
  handlers.wiki_hidden_list = (a) => {
    if (!show) throw off();
    return a.dir ? kids[a.dir] : { dirs: [".github", "a/.obsidian"] };
  };
  handlers.wiki_read_hidden = (a) => {
    if (!show) throw off();
    return { ...page(a.path, "# 隠し\n[[index]]\n"), hidden: true, title: "隠し" };
  };
  handlers.wiki_read_gui = (a) => page(a.path, "# " + a.path + "\n");
  handlers.wiki_list = () => ({ total: 2, count: 2, pages: [entry("index.md"), entry("a/x.md")], excluded: [] });
  handlers.wiki_open_path = () => false;
  handlers.wiki_status = () => ({ enabled: true, root: "/v", workspaces: [{ root: "/v", last_used: 1, exists: true, current: true }] });
  handlers.wiki_ref_dirs_get = () => ({ dirs: [] });
  handlers.wiki_front_root = () => ({ root: "/v" });
  handlers.wiki_chat_status = () => ({ enabled: false });
  for (const x of S.app.tabs.filter((x) => x.id !== tab.id)) await S.closeTab(x.id);
  tab.wiki = { path: null, root: "/v", scrollTop: 0, editing: false };
  S.app.tab = tab.id;
  W.applyShowHidden(false);
  await sleep(10); // 前の場面（⑨'）の読みを済ませてから数える
  calls.length = 0;
  await W.loadTree();
  const target = document.createElement("div");
  document.body.append(target);
  const side = mount(WikiSidebar, { target });
  const dlg = mount(WikiDialogs, { target });
  flushSync();
  const rows = () => [...target.querySelectorAll(".wk-tree .wk-row")];
  const row = (name) => rows().find((b) => b.querySelector(".wk-name")?.textContent.trim() === name);
  const tick = async () => {
    flushSync();
    await sleep(0);
    flushSync();
  };

  // 切: 木に出ない・一覧を読まない・開こうとしても開かずに案内・readPage も読まずに断る
  assert.ok(row("index") && !row(".github"), "切なのに隠しフォルダが木に出た");
  assert.ok(!calls.some((c) => c.name === "wiki_hidden_list"), "切なのに隠しフォルダの一覧を読んだ");
  S.app.toast = "";
  await W.openWikiPage(".github/README.md");
  assert.deepEqual([tab.wiki.path, S.app.toast], [null, OFF], "切なのに隠しフォルダのページを開いた / 案内が無い");
  await assert.rejects(W.readPage(".github/README.md"), (e) => e.message === OFF, "切の readPage が案内の文で断らない");
  assert.ok(!calls.some((c) => c.name === "wiki_read_hidden"), "切なのに wiki_read_hidden を呼んだ");
  // 検索の結果から新しいタブで開こうとしても開かない = 結果一覧は畳まない（⑦' の続き・openHit）
  W.setResultsShown(true);
  await (await import("./search.svelte.ts")).openHit(".github/README.md", true);
  assert.deepEqual([S.app.tabs.length, S.app.tab, W.resultsShown()], [1, tab.id, true], "開けなかったのに結果一覧を畳んだ");
  W.setResultsShown(false);

  // 入（メニュー → wiki-state）: いちばん上の隠しフォルダが薄い色の行・普通のフォルダの中の物はそのフォルダを開くと出る
  show = true;
  emit("wiki-state");
  assert.ok(await waitFor(() => W.wk.showHidden && W.wk.hiddenDirs.length === 2), "入にしても一覧を読まない");
  await tick();
  assert.ok(row(".github")?.classList.contains("wk-hid"), "隠しフォルダが薄い色の行で出ない");
  row("a").click();
  await tick();
  assert.ok(row(".obsidian")?.classList.contains("wk-hid"), "普通のフォルダの中の隠しフォルダが出ない");
  // 開いたときに直下を読む（開かなければ読まない）・中のファイルも薄い色・直下が多ければ一言
  assert.ok(!calls.some((c) => c.name === "wiki_hidden_list" && c.args.dir === ".github"), "開く前に直下を読んだ");
  row(".github").click();
  assert.ok(await waitFor(() => W.wk.hiddenKids.has(".github")), "開いても直下を読まない");
  await tick();
  assert.ok(row("README")?.classList.contains("wk-hid") && row("img.png") && row("workflows"), "直下が木に出ない");
  row("workflows").click();
  assert.ok(await waitFor(() => W.wk.hiddenKids.has(".github/workflows")));
  await tick();
  assert.ok(row("ci.yml") && target.querySelector(".wk-trunc")?.textContent.includes("1"), "多すぎる直下の一言が無い");
  // 右クリック = 「Finder で表示」だけ（名前の変更・複製・ゴミ箱・新規は出さない）
  row("README").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }));
  await tick();
  assert.equal(W.wk.menu?.kind, "hidden");
  const items = [...target.querySelectorAll(".wk-menu [role=menuitem]")].map((b) => b.textContent.trim());
  assert.deepEqual(items, ["Finder で表示"], "隠しフォルダの物の右クリックに書く項目がある");
  calls.length = 0;
  target.querySelector(".wk-menu [role=menuitem]").click();
  assert.ok(await waitFor(() => calls.some((c) => c.name === "wiki_open_path")));
  assert.deepEqual(calls.find((c) => c.name === "wiki_open_path").args, { path: ".github/README.md", root: "/v", reveal: true });
  // 除外フォルダの右クリック（同じ形）: 「索引に入れる」「Finder で表示」はメニューを閉じた後も押した行の path で呼ぶ
  handlers.wiki_exclude_set = () => ({ ok: true });
  for (const [label, name, want] of [
    ["索引に入れる", "wiki_exclude_set", { dir: "node_modules", excluded: false, root: "/v" }],
    ["Finder で表示", "wiki_open_path", { path: "node_modules", root: "/v", reveal: true }],
  ]) {
    W.wk.menu = { kind: "excluded", path: "node_modules", x: 0, y: 0 };
    await tick();
    calls.length = 0;
    [...target.querySelectorAll(".wk-menu [role=menuitem]")].find((b) => b.textContent.trim() === label).click();
    assert.ok(await waitFor(() => calls.some((c) => c.name === name)), `除外フォルダの「${label}」が何も呼ばない`);
    assert.deepEqual(calls.find((c) => c.name === name).args, want, label);
    assert.equal(W.wk.menu, null, `「${label}」でメニューが閉じない`);
  }

  // ページは読むだけ: wiki_read_hidden で読み・[編集] も [⋯] も無い・[外部で開く] はボタン・新規の場所は vault の直下・
  // バックリンクを読まない・最近開いたページに記録しない（対照 = 普通のページは記録する）
  const ptarget = document.createElement("div");
  document.body.append(ptarget);
  const pg = mount(WikiPage, { target: ptarget });
  const info = mount(WikiInfo, { target: ptarget });
  await W.openWikiPage("index.md");
  assert.ok(await waitFor(() => W.wk.page?.path === "index.md"));
  assert.ok(await waitFor(() => R.recent.map["/v"]?.[0] === "index.md"), "対照: 普通のページを最近開いたページに記録しない");
  calls.length = 0;
  row("README").click();
  assert.ok(await waitFor(() => W.wk.page?.path === ".github/README.md" && W.wk.page.hidden), "隠しフォルダのページを読まない");
  await tick();
  assert.ok(calls.some((c) => c.name === "wiki_read_hidden" && c.args.path === ".github/README.md" && c.args.root === "/v"));
  assert.ok(!calls.some((c) => c.name === "wiki_read_gui"), "隠しフォルダのページを普通の読み口で読んだ");
  const ro = [...ptarget.querySelectorAll(".wk-ro")].map((e) => e.textContent.trim());
  assert.ok(ro.includes("隠しフォルダ（読み取り専用）"), `読み取り専用の印が無い: ${ro}`);
  assert.ok(!ptarget.querySelector(".wk-edit-btn") && !ptarget.querySelector(".wk-more"), "隠しフォルダのページに [編集] / [⋯] がある");
  assert.ok([...ptarget.querySelectorAll(".wk-btn")].some((b) => b.textContent.trim() === "外部で開く"), "[外部で開く] が無い");
  assert.ok(ptarget.textContent.includes("隠しフォルダ（読み取り専用・検索とバックリンクの外）"), "右ペインに隠しフォルダの一行が無い");
  assert.ok(!calls.some((c) => c.name === "wiki_backlinks"), "隠しフォルダのページのバックリンクを読んだ");
  assert.equal(FL.currentDir(), "", "隠しフォルダのページから新規を作る場所が vault の直下でない");
  await sleep(20);
  assert.equal(R.recent.map["/v"]?.[0], "index.md", "隠しフォルダのページを最近開いたページに記録した");
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "e", metaKey: true, bubbles: true, cancelable: true }));
  await tick();
  assert.equal(tab.wiki.editing, false, "⌘E で隠しフォルダのページを編集にした");

  // 入 → 切: 隠しフォルダのページのタブ（どれでも）はホームへ・戻る / 進むから外す・木から消える・知らせは 1 回
  await W.openWikiPage("a/x.md");
  await W.openWikiPage(".github/img.png", true); // 2 枚目のタブ = 隠しフォルダの画像
  const second = S.app.tabs.find((x) => x.id === S.app.tab);
  await S.activateTab(tab.id);
  assert.deepEqual(hist(tab.wiki).back.map((h) => h[0]), [null, "index.md", ".github/README.md"]);
  await W.goHistory(-1);
  assert.equal(tab.wiki.path, ".github/README.md");
  assert.deepEqual(hist(tab.wiki), { back: [[null, 0], ["index.md", 0]], fwd: [["a/x.md", 0]] });
  S.app.toast = "";
  show = false;
  emit("wiki-state");
  assert.ok(await waitFor(() => !W.wk.showHidden), "切にしても画面が切にならない");
  await tick();
  assert.deepEqual([tab.wiki.path, second.wiki.path], [null, null], "隠しフォルダのページのタブをホームに戻さない");
  assert.deepEqual(hist(tab.wiki), { back: [[null, 0], ["index.md", 0]], fwd: [["a/x.md", 0]] }, "履歴を壊した");
  assert.equal(S.app.toast, "隠しフォルダの表示が切なので、隠しフォルダのページのタブをホームに戻しました");
  assert.ok(!row(".github") && !row(".obsidian") && !row("README"), "切にしても木に隠しフォルダが残った");
  assert.equal(W.wk.hiddenKids.size, 0);
  // 履歴に隠しフォルダのページがあった場合も外す（ホームに戻ったタブの戻る先に残さない）
  tab.wiki.back = [{ path: "index.md", scrollTop: 0 }, { path: ".github/c.md", scrollTop: 0 }];
  W.settleHidden();
  assert.deepEqual(hist(tab.wiki).back, [["index.md", 0]], "履歴から隠しフォルダのページを外さない");
  // 起動時に戻したタブ（ui_tabs）が隠しフォルダのページ・表示は切 = 状態の読みでホームへ
  second.wiki.path = ".github/README.md";
  await W.loadWikiStatus();
  assert.equal(second.wiki.path, null, "起動時に戻した隠しフォルダのタブを切のまま残した");

  unmount(info);
  unmount(pg);
  unmount(dlg);
  unmount(side);
  target.remove();
  ptarget.remove();
  stopRecent();
  stopWiki();
  await S.closeTab(second.id);
  tests++;
}

console.log(`wiki nav: ok (${tests} tests)`);
process.exit(0);
