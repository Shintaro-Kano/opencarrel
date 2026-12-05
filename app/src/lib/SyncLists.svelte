<script lang="ts">
  /* 同期の窓の中の 3 つの一覧（core dbsync::lists）。同期・共有タブ（SyncPane）の本文に置き換わって出る。
     重複の候補: 同じ DOI / PMID の文献の組。文献の題名で一覧の行を選んで開く（state の reveal）・片方をゴミ箱へ（既存のゴミ箱の操作）。
       自動では統合しない（統合・項目の写しは無い）。
     上書きされた変更: 物・項目・負けた値・今の値・どの Mac・時刻。長い値は畳む。「この値に戻す」= core がその項目を普段書く口で書く
       （普通の編集として相手に届く）。戻せない行はボタンを出さず理由を 1 行。「片付ける」= 記録を消すだけ（全部は確かめてから）。
     止まった物: 隔離・表に書けない物・飛ばした行（見るだけ）。案内は理由から言える物だけ。
     class は sy- 接頭辞（app.css は単一グローバル）。読み込んだら明示の focus()（WKWebView は autofocus が効かない場面がある） */
  import { i18n, t, tn } from "./i18n.svelte";
  import { api, syncApi, type SyncConflict, type SyncDupGroup, type SyncStopped } from "./api";
  import { refreshAll, toast } from "./state.svelte";
  import { errText } from "./err";

  let {
    kind,
    onback,
    onopen,
    onchanged,
  }: {
    kind: "dups" | "conflicts" | "stopped";
    /** 一覧を閉じて状態へ戻る */
    onback: () => void;
    /** 文献を一覧で選んで開く（窓は閉じる） */
    onopen: (key: string) => void;
    /** 蔵書か件数が変わった（状態を読み直す） */
    onchanged: () => void;
  } = $props();

  let dups = $state<SyncDupGroup[] | null>(null);
  let rows = $state<SyncConflict[] | null>(null);
  let stop = $state<SyncStopped | null>(null);
  let error = $state("");
  let busy = $state(false);
  /** 全部片付けるの確かめ */
  let askAll = $state(false);
  let rootEl = $state<HTMLDivElement | null>(null);
  /** 読み込みの世代（古い応答で上書きしない） */
  let gen = 0;

  function focusFirst() {
    queueMicrotask(() => {
      const q = (sel: string) => rootEl?.querySelector<HTMLButtonElement>(sel);
      (askAll ? q("button.sy-cancel") : (q(".sy-list button:not(:disabled)") ?? q("button.sy-back")))?.focus();
    });
  }

  async function load(focus = true) {
    const g = ++gen;
    error = "";
    try {
      if (kind === "dups") {
        const r = await syncApi.duplicates();
        if (g === gen) dups = r;
      } else if (kind === "conflicts") {
        const r = await syncApi.conflicts();
        if (g === gen) rows = r;
      } else {
        const r = await syncApi.stopped();
        if (g === gen) stop = r;
      }
    } catch (e) {
      if (g === gen) error = errText(e, 300);
    }
    if (g === gen && focus) focusFirst();
  }

  $effect(() => {
    void kind;
    dups = null;
    rows = null;
    stop = null;
    askAll = false;
    void load();
    return () => {
      gen++;
    };
  });

  async function act(f: () => Promise<unknown>, done: string) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await f();
      toast(`✓ ${done}`);
      onchanged();
      await load(false);
      focusFirst();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  function trash(key: string) {
    void act(async () => {
      await api.trashItem(key);
      await refreshAll();
    }, t("ゴミ箱へ移動（復元可）"));
  }

  function restore(r: SyncConflict) {
    void act(() => syncApi.restoreConflict(r.id), t("この値に戻しました"));
  }

  function dismiss(r: SyncConflict) {
    void act(() => syncApi.dismissConflicts([r.id]), t("片付けました"));
  }

  function dismissAll() {
    askAll = false;
    void act(() => syncApi.dismissConflicts(null), t("片付けました"));
  }

  // ---- 言葉にする ----

  function kindName(k: string): string {
    switch (k) {
      case "item": return t("文献");
      case "collection": return t("フォルダ::kind");
      case "tag": return t("タグ");
      case "attachment": return t("添付::kind");
      case "annotation": return t("注釈::kind");
      case "note": return t("ノート");
      case "search": return t("保存した検索");
      default: return k;
    }
  }

  function cslName(k: string): string {
    switch (k) {
      case "title": return t("題名");
      case "author": return t("著者::field");
      case "editor": return t("編者");
      case "container-title": return t("誌名");
      case "issued": return t("発行日");
      case "volume": return t("巻");
      case "issue": return t("号");
      case "page": return t("ページ::field");
      case "abstract": return t("抄録");
      case "type": return t("種類");
      case "note": return t("メモ::field");
      default: return k;
    }
  }

  function fieldName(r: SyncConflict): string {
    const l = r.label;
    if (l.kind === "csl") return cslName(l.name);
    if (l.kind === "tag") return `${t("タグ「::sync-field")}${l.name}${t("」::sync-field")}`;
    if (l.kind === "col") return `${t("フォルダ「::sync-field")}${l.name}${t("」::sync-field")}`;
    switch (l.name) {
      case "starred": return t("星");
      case "deleted_at": return t("ゴミ箱");
      case "date_added": return t("追加した日");
      case "name": return t("名前");
      case "color": return t("色");
      case "parent": return t("親フォルダ");
      case "sort_order": return t("並び順");
      case "alive": return t("あるかどうか");
      case "comment": return t("コメント");
      case "content_md": return t("本文");
      case "query_json": return t("検索の条件");
      case "kind": return t("種類");
      case "path": return t("パス");
      default: return l.name;
    }
  }

  /** 値を人が読める字に */
  function valText(r: SyncConflict, v: unknown): string {
    // 読めない・項目に合わない値は解釈せずに字のまま
    if (r.restore_blocked === "bad_value" && v === r.lost) return typeof v === "string" ? v : JSON.stringify(v);
    if (r.label.kind === "tag" || r.label.kind === "col") return v === true ? t("付いている") : t("付いていない");
    if (r.field === "starred") return v === true ? "★" : t("なし");
    if (r.field === "deleted_at") return v ? t("ゴミ箱の中") : t("ゴミ箱の外");
    if (r.field === "alive") return v === true ? t("ある") : t("消した");
    if (v === null || v === undefined || v === "") return t("（なし）");
    if (typeof v === "string") return v;
    if (r.label.kind === "csl" && Array.isArray(v) && (r.label.name === "author" || r.label.name === "editor"))
      return v.map((a: any) => [a?.family ?? a?.literal ?? "", a?.given ?? ""].filter(Boolean).join(" ")).join("; ");
    if (r.label.kind === "csl" && r.label.name === "issued" && Array.isArray((v as any)?.["date-parts"]?.[0])) return (v as any)["date-parts"][0].join("-");
    return JSON.stringify(v);
  }

  function blockedText(code: string): string {
    switch (code) {
      case "gone": return t("この物はもう蔵書にありません");
      case "folder_missing": return t("フォルダが蔵書にありません");
      case "tag_missing": return t("タグが蔵書にありません");
      case "tag_overlap": return t("同じ名前のタグが 2 つあります");
      case "bad_folder_name": return t("フォルダの名前に使えない値です");
      case "bad_tag_name": return t("タグの名前に使えない値です");
      case "bad_color": return t("タグの色に使えない値です");
      case "no_color_clear": return t("タグの色を消す操作はありません");
      case "empty_note": return t("空のノートには戻せません");
      case "bad_value": return t("上書きされた値が読めないか、この項目に合わない値です");
      default: return t("この項目を戻す操作はありません");
    }
  }

  function stopReason(reason: string, lines: number | null, detail: string | null): string {
    switch (reason) {
      case "collision": return `${t("別の蔵書で作られた同じ識別子の物")} (${tn(lines ?? 0, "行::sync-lines")})`;
      case "overlap": return t("手元に同期で同じ名前と見なす物が 2 つあります");
      case "library": return t("OpenCarrel フォルダの Library フォルダが見えません");
      default: return detail ? `${t("表に書けません")}: ${detail}` : t("表に書けません");
    }
  }

  function hintText(h: string | null): string {
    switch (h) {
      case "newer": return t("アプリを新しい版にすると読み直します");
      case "retry": return t("原因が無くなると次の同期で書き直します");
      case "overlap": return t("同じ名前の片方を改名するか消すと書き直します");
      default: return "";
    }
  }

  function when(iso: string): string {
    // SQLite の datetime（UTC・"YYYY-MM-DD HH:MM:SS"）と ISO の両方
    const d = new Date(/T/.test(iso) ? iso : `${iso.replace(" ", "T")}Z`);
    return Number.isNaN(d.getTime()) ? iso : d.toLocaleString(i18n.lang === "en" ? "en-US" : "ja-JP");
  }

  function authors(i: { first_author: string | null; author_count: number }): string {
    if (!i.first_author) return t("著者なし");
    return i.author_count > 1 ? `${i.first_author} ${t("ほか::et-al")}` : i.first_author;
  }

  /** 畳む長さ（これより長い・改行のある値は畳む） */
  const LONG = 120;
  const isLong = (s: string) => s.length > LONG || s.includes("\n");
  const head = (s: string) => `${s.split("\n")[0].slice(0, 80)}…`;

  const title = $derived(kind === "dups" ? t("重複の候補") : kind === "conflicts" ? t("上書きされた変更") : t("止まった物"));
</script>

{#snippet val(text: string)}
  {#if isLong(text)}
    <details class="sy-long"><summary>{head(text)}</summary><div class="sy-full">{text}</div></details>
  {:else}
    <span class="sy-val">{text}</span>
  {/if}
{/snippet}

<div class="sy-lists" bind:this={rootEl} role="group" aria-label={title}>
  <div class="sy-lhead">
    <button class="sy-back" disabled={busy} onclick={onback}>← {t("戻る")}</button>
    <h4>{title}</h4>
    {#if kind === "conflicts" && rows && rows.length > 1 && !askAll}
      <button class="sy-dismiss-all" disabled={busy} onclick={() => { askAll = true; focusFirst(); }}>{t("全部片付ける…")}</button>
    {/if}
  </div>
  {#if askAll}
    <div class="sy-box" role="alertdialog" aria-label={t("全部片付ける")}>
      <p>{t("上書きされた変更の記録を全部消します。蔵書の今の値は変わりません。消した記録の値には戻せなくなります。")}</p>
      <div class="sy-btns">
        <button class="sy-stop-yes" disabled={busy} onclick={dismissAll}>{t("片付ける")}</button>
        <button class="sy-cancel" disabled={busy} onclick={() => { askAll = false; focusFirst(); }}>{t("キャンセル")}</button>
      </div>
    </div>
  {/if}

  {#if kind === "dups"}
    {#if dups === null}
      <p class="sy-help" role="status">{error ? "" : t("読み込んでいます…")}</p>
    {:else if dups.length === 0}
      <p class="sy-help">{t("重複の候補はありません。")}</p>
    {:else}
      <p class="sy-help">{t("同じ DOI / PMID の文献です。自動では統合しません。要らない方をゴミ箱へ移せます（ゴミ箱から戻せます）。")}</p>
      <ul class="sy-list">
        {#each dups as g (g.by + g.value)}
          <li class="sy-group">
            <div class="sy-gid">{g.by === "doi" ? "DOI" : "PMID"} <span class="sy-path">{g.value}</span></div>
            {#each g.items as i (i.key)}
              <div class="sy-item">
                <button class="sy-link" disabled={busy} title={t("一覧で開く")} onclick={() => onopen(i.key)}>{i.title || t("（題名なし）")}</button>
                <span class="sy-dim">
                  {[authors(i), i.year ? String(i.year) : "", `${t("追加した日")} ${i.date_added.slice(0, 10)}`, i.has_pdf ? t("PDF あり") : t("PDF なし")].filter(Boolean).join(" · ")}
                </span>
                <button class="sy-trash" disabled={busy} onclick={() => trash(i.key)}>{t("ゴミ箱へ")}</button>
              </div>
            {/each}
          </li>
        {/each}
      </ul>
    {/if}
  {:else if kind === "conflicts"}
    {#if rows === null}
      <p class="sy-help" role="status">{error ? "" : t("読み込んでいます…")}</p>
    {:else if rows.length === 0}
      <p class="sy-help">{t("上書きされた変更はありません。")}</p>
    {:else}
      <p class="sy-help">{t("同じ項目を 2 台で変えたときは新しい方が残ります。残らなかった値をここから戻せます（戻した値は他の Mac にも届きます）。")}</p>
      <ul class="sy-list">
        {#each rows as r (r.id)}
          <li class="sy-row">
            <div class="sy-what">
              <span class="sy-tag">{kindName(r.kind)}</span>
              {#if r.item_key}
                <button class="sy-link" disabled={busy} title={t("一覧で開く")} onclick={() => onopen(r.item_key!)}>{r.object || r.key}</button>
              {:else}
                <span>{r.object || r.key}</span>
              {/if}
              <span class="sy-dim">· {fieldName(r)}</span>
            </div>
            <dl class="sy-vals">
              <dt>{t("上書きされた値")}</dt><dd>{@render val(valText(r, r.lost))}</dd>
              <dt>{t("今の値")}</dt><dd>{@render val(valText(r, r.current))}</dd>
            </dl>
            <div class="sy-meta">
              <span class="sy-dim">{r.device_me ? t("この Mac") : r.device} · {when(r.at)}</span>
              <span class="sy-acts">
                {#if r.restore_blocked}
                  <span class="sy-dim sy-why">{blockedText(r.restore_blocked)}</span>
                {:else}
                  <button class="sy-restore" disabled={busy} onclick={() => restore(r)}>{t("この値に戻す")}</button>
                {/if}
                <button class="sy-dismiss" disabled={busy} onclick={() => dismiss(r)}>{t("片付ける")}</button>
              </span>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    {#if stop === null}
      <p class="sy-help" role="status">{error ? "" : t("読み込んでいます…")}</p>
    {:else if stop.quarantined.length + stop.stuck.length + stop.skipped_total === 0}
      <p class="sy-help">{t("止まった物はありません。")}</p>
    {:else}
      <div class="sy-list">
        {#if stop.quarantined.length}
          <h5>{t("識別子の衝突で止めた物")} ({stop.quarantined.length})</h5>
          <p class="sy-help">{t("別の蔵書で作られた物が同じ識別子を使っていたので、混ぜずに止めています。")}</p>
          <ul class="sy-objs">
            {#each stop.quarantined as o (o.kind + o.key)}
              <li><span class="sy-tag">{kindName(o.kind)}</span> {o.name || o.key} <span class="sy-dim">· {o.key} · {stopReason(o.reason, o.lines, o.detail)}</span></li>
            {/each}
          </ul>
        {/if}
        {#if stop.stuck.length}
          <h5>{t("表に書けなかった物")} ({stop.stuck.length})</h5>
          <ul class="sy-objs">
            {#each stop.stuck as o (o.kind + o.key)}
              <li>
                <span class="sy-tag">{kindName(o.kind)}</span> {o.name || o.key}
                <span class="sy-dim">· {stopReason(o.reason, o.lines, o.detail)}</span>
                {#if o.hint}<br /><span class="sy-dim sy-hint">{hintText(o.hint)}</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
        {#if stop.skipped.length}
          <h5>{t("飛ばした行")} ({stop.skipped_total})</h5>
          <ul class="sy-objs">
            {#each stop.skipped as g (g.reason)}
              <li>
                <details class="sy-long">
                  <summary>{g.reason} <span class="sy-dim">({g.count})</span></summary>
                  <ul class="sy-skips">
                    {#each g.rows as s, n (n)}
                      <li class="sy-dim">{s.device_me ? t("この Mac") : s.device} · {s.file}{#if s.line !== null}:{s.line}{/if} · {s.reason}</li>
                    {/each}
                    {#if g.count > g.rows.length}<li class="sy-dim">… {tn(g.count - g.rows.length, "行::sync-lines")}</li>{/if}
                  </ul>
                </details>
                {#if g.hint}<span class="sy-dim sy-hint">{hintText(g.hint)}</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}
  {/if}
  {#if error}<p class="sy-warn">{error}</p>{/if}
</div>

<style>
  .sy-lists { display: flex; flex-direction: column; gap: 8px; font-size: 12px; line-height: 1.5; }
  .sy-lhead { display: flex; gap: 10px; align-items: center; }
  .sy-lhead h4 { margin: 0; font-size: 13px; flex: 1; }
  .sy-lists button { border: 1px solid var(--border); border-radius: 6px; padding: 2px 10px; background: var(--bg); font-size: 12px; }
  .sy-lists .sy-link { border: none; padding: 0; background: none; color: var(--accent); text-align: left; cursor: pointer; }
  .sy-help { font-size: 12px; line-height: 1.55; color: var(--dim); margin: 0; }
  .sy-warn { color: var(--danger); font-size: 12px; margin: 0; white-space: pre-wrap; }
  .sy-dim { color: var(--dim); font-size: 12px; }
  .sy-path { overflow-wrap: anywhere; }
  .sy-tag { font-size: 11px; padding: 1px 6px; border-radius: 4px; background: var(--accent-soft); color: var(--dim); }
  .sy-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 8px; max-height: 52vh; overflow: auto; }
  .sy-list h5 { margin: 4px 0 0; font-size: 12px; }
  .sy-group, .sy-row { border: 1px solid var(--border); border-radius: 6px; padding: 6px 8px; display: flex; flex-direction: column; gap: 4px; }
  .sy-gid { color: var(--dim); }
  .sy-item { display: flex; gap: 8px; align-items: baseline; flex-wrap: wrap; }
  .sy-item .sy-link { flex: 1 1 100%; }
  .sy-item .sy-dim { flex: 1; }
  .sy-what { display: flex; gap: 6px; align-items: baseline; flex-wrap: wrap; }
  .sy-vals { display: grid; grid-template-columns: max-content 1fr; gap: 2px 12px; margin: 0; }
  .sy-vals dt { color: var(--dim); }
  .sy-vals dd { margin: 0; overflow-wrap: anywhere; }
  .sy-meta { display: flex; gap: 8px; align-items: center; justify-content: space-between; flex-wrap: wrap; }
  .sy-acts { display: flex; gap: 6px; align-items: center; }
  .sy-why { max-width: 260px; }
  .sy-long summary { cursor: pointer; overflow-wrap: anywhere; }
  .sy-full { white-space: pre-wrap; overflow-wrap: anywhere; max-height: 30vh; overflow: auto; padding: 4px 0; }
  .sy-objs, .sy-skips { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
  .sy-skips { padding-left: 10px; }
  .sy-hint { font-style: italic; }
  .sy-btns { display: flex; gap: 8px; justify-content: flex-end; }
  .sy-box { border: 1px solid var(--border); border-radius: 6px; padding: 8px 10px; display: flex; flex-direction: column; gap: 8px; }
  .sy-box p { margin: 0; }
  .sy-stop-yes { color: var(--danger); }
</style>
