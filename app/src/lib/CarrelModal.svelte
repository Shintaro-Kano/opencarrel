<script lang="ts">
  /* 置き場（OpenCarrel フォルダ）の窓（core carrel_root）。入口 = 設定 › Library › 置き場（OpenCarrel フォルダ）…・
     設定 › Library › PDF の保存先 › Google Drive（新しく選ぶとき）・新しい利用者の最初の 1 回（蔵書が空・置き場も pdf_write_mode も未設定）。
     出す物: 今の置き場（フォルダ名まで = core の display）・見えないときの理由・別の Mac の印の警告・候補（既定の ~/OpenCarrel と
     見つけたクラウドの同期フォルダの中）・ほかのフォルダを選ぶ…・Finder で開く・初回だけ「後で」（= 今の Mac 内のまま）。
     class は cr- 接頭辞（app.css は単一グローバル）。開いたら明示の focus()（WKWebView は autofocus が効かない場面がある） */
  import { t, tn } from "./i18n.svelte";
  import Modal from "./Modal.svelte";
  import { carrelApi, type CarrelCandidate, type CarrelStatus, type ConsolidateOrigin, type ConsolidatePreview, type ConsolidateView } from "./api";
  import { app, closeCarrel, toast } from "./state.svelte";
  import { errText } from "./err";

  const open = $derived(app.modal === "carrel");
  const first = $derived(app.carrelFirstRun);

  let status = $state<CarrelStatus | null>(null);
  let cands = $state<CarrelCandidate[]>([]);
  let busy = $state(false);
  let error = $state("");
  /** 選んだ直後の印の状態（other_mac / broken なら警告を出したまま窓を残す） */
  let warn = $state<"other_mac" | "broken" | null>(null);
  /** 「置き場の設定を外す」の確かめの段 */
  let confirmClear = $state(false);
  let listEl = $state<HTMLDivElement | null>(null);

  /* 既にある PDF をまとめる（core consolidate）: 下見 → まとめる → 進み具合 → 結果。ジョブは Rust のプロセスに 1 つ
     （窓を閉じても続く・開き直すと様子を読む）。元のファイルは消さない = 消すのは利用者（結果に Finder で開く口） */
  let cons = $state<null | "loading" | "preview" | "running" | "done">(null);
  let pv = $state<ConsolidatePreview | null>(null);
  let view = $state<ConsolidateView | null>(null);
  let consEl = $state<HTMLDivElement | null>(null);
  let timer: ReturnType<typeof setTimeout> | null = null;
  const MB = (b: number) => `${(b / 1_000_000).toFixed(b < 10_000_000 ? 1 : 0)} MB`;
  const originName: Record<ConsolidateOrigin, string> = $derived({
    internal: t("アプリの内部（Mac 内）"),
    openref: t("Google Drive の以前の保存先"),
    paperpile: t("Paperpile のフォルダ"),
    other: t("その他の場所"),
  });
  function focusCons() {
    queueMicrotask(() => consEl?.querySelector<HTMLButtonElement>("button.cr-primary:not(:disabled), button:not(:disabled)")?.focus());
  }
  async function poll() {
    timer = null;
    try {
      view = await carrelApi.consolidateStatus();
      if (view.running) {
        cons = "running";
        if (open) timer = setTimeout(poll, 300);
      } else if (cons === "running") {
        cons = "done";
        focusCons();
      }
    } catch (e) {
      error = errText(e, 300);
    }
  }
  async function startPreview() {
    cons = "loading";
    pv = null;
    error = "";
    try {
      pv = await carrelApi.consolidatePreview();
      cons = "preview";
      focusCons();
    } catch (e) {
      cons = null;
      error = errText(e, 300);
    }
  }
  async function startRun() {
    error = "";
    try {
      await carrelApi.consolidateStart();
      cons = "running";
      void poll();
    } catch (e) {
      error = errText(e, 300);
    }
  }
  async function revealSource(i: number) {
    try {
      await carrelApi.consolidateReveal(i);
    } catch (e) {
      toast(errText(e, 200));
    }
  }

  async function load() {
    error = "";
    try {
      [status, cands] = await Promise.all([carrelApi.status(), carrelApi.candidates()]);
      if (status.mark === "other_mac" || status.mark === "broken") warn = status.mark;
    } catch (e) {
      error = errText(e, 300);
    }
  }

  $effect(() => {
    if (!open) return;
    warn = null;
    confirmClear = false;
    cons = null;
    void load().then(() => queueMicrotask(() => listEl?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus()));
    // まとめている最中に窓を開き直したら進み具合から・閉じている間に終わっていたら結果から
    void carrelApi.consolidateStatus().then((v) => {
      if (v.running) {
        view = v;
        cons = "running";
        void poll();
        focusCons();
      } else if (v.unseen && (v.report || v.error)) {
        view = v;
        cons = "done";
        focusCons();
      }
    }).catch(() => {});
    return () => {
      if (timer) clearTimeout(timer);
      timer = null;
    };
  });

  async function choose(path: string | null) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await carrelApi.choose(path);
      if (!r) return; // ダイアログを取り消した
      await load();
      toast(`✓ ${t("置き場")}: ${r.display}`);
      if (r.mark === "other_mac" || r.mark === "broken") warn = r.mark;
      else closeCarrel();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  async function later() {
    try {
      await carrelApi.later();
    } catch (e) {
      toast(errText(e, 200));
    }
    closeCarrel();
  }

  async function clearRoot() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await carrelApi.clear();
      confirmClear = false;
      warn = null;
      await load();
      toast(`✓ ${t("置き場の設定を外しました")}`);
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  async function reveal() {
    try {
      const msg = await carrelApi.reveal();
      if (msg) toast(msg);
    } catch (e) {
      toast(errText(e, 200));
    }
  }

  /** 今の置き場の 1 行（置き場が無いときは今までの書き先） */
  const current = $derived.by(() => {
    if (!status) return "";
    if (status.display) return status.display;
    return status.pdf_write_mode === "drive" ? t("Google Drive（今までの設定）") : t("Mac 内（アプリの中）");
  });
</script>

<Modal
  {open}
  cls="cr-modal"
  label={first ? t("PDF の置き場を選ぶ") : t("置き場（OpenCarrel フォルダ）")}
  stopclicks
  onbackdrop={first ? null : closeCarrel}
  onescape={(e) => {
    e.stopPropagation();
    if (first) void later();
    else closeCarrel();
  }}>
  <div class="modal-head">
    <h3>{first ? t("PDF の置き場を選ぶ") : t("置き場（OpenCarrel フォルダ）")}</h3>
    <button class="x" onclick={() => (first ? void later() : closeCarrel())}>×</button>
  </div>
  <div class="modal-body">
    <p class="cr-help">
      {t("選んだ所に OpenCarrel フォルダを作り、新しい PDF はその中の Library フォルダに保存します。クラウドの同期フォルダの中も選べます。今ある PDF は動かしません。")}
    </p>
    {#if status && !first}
      <div class="cr-now">
        <span class="cr-label">{t("今の置き場")}</span>
        <span class="cr-path">{current}</span>
      </div>
      {#if status.display && !status.reachable}
        <p class="cr-warn" title={status.reason ?? ""}>{t("置き場のフォルダが見えません。見えるようになるまで、新しい PDF は Mac 内に保存します。")}</p>
      {/if}
    {/if}
    {#if cons}
      <div class="cr-cons" role="group" aria-label={t("既にある PDF をまとめる")} bind:this={consEl}>
        <h4>{t("既にある PDF をまとめる")}</h4>
        {#if cons === "loading"}
          <p class="cr-help" role="status">{t("下見をしています…")}</p>
        {:else if cons === "preview" && pv}
          <p class="cr-help">{t("置き場の外にある PDF を置き場の Library フォルダにコピーし、添付をコピーへ繋ぎ直します。元のファイルは消さず、動かしません。注釈・メモ・全文の索引はそのまま残ります。")}</p>
          <dl class="cr-facts">
            <dt>{t("まとめる PDF")}</dt><dd>{tn(pv.targets, "件::pdf")}{` (${MB(pv.bytes)})`}</dd>
            {#each pv.by_origin as o (o.origin)}<dt class="cr-sub">{originName[o.origin]}</dt><dd>{tn(o.count, "件::pdf")}{` (${MB(o.bytes)})`}</dd>{/each}
            <dt>{t("既に置き場の中")}</dt><dd>{tn(pv.inside, "件::pdf")}</dd>
            {#if pv.reusable}<dt>{t("前の回のコピーを使う")}</dt><dd>{tn(pv.reusable, "件::pdf")}</dd>{/if}
            <dt>{t("コピーする量 / 空き")}</dt><dd>{MB(pv.need_bytes)} / {pv.free_bytes === null ? t("不明") : MB(pv.free_bytes)}</dd>
          </dl>
          {#if pv.dataless}<p class="cr-help">{t("未ダウンロードの PDF")}: {tn(pv.dataless, "件::pdf")}{` (${MB(pv.dataless_bytes)}) — `}{t("コピーするとクラウドから取り寄せます（時間がかかります）。")}</p>{/if}
          {#if pv.missing.length}
            <details class="cr-skips"><summary>{t("元のファイルが見つからない・読めない PDF（飛ばします）")}: {tn(pv.missing.length, "件::pdf")}</summary>
              {#each pv.missing as m (m.key)}<p><b>{m.title || m.key}</b> — {m.reason}<br /><span class="cr-dim">{m.path}</span></p>{/each}
            </details>
          {/if}
          {#if !pv.enough_space}<p class="cr-warn">{t("置き場のボリュームの空きが足りないため、まとめられません。")}</p>{/if}
          <div class="cr-confirm-btns">
            <button class="cr-primary" disabled={pv.targets === 0 || !pv.enough_space} onclick={startRun}>{t("まとめる")}</button>
            <button onclick={() => (cons = null)}>{t("戻る")}</button>
          </div>
        {:else if cons === "running"}
          {@const p = view?.progress}
          <progress class="cr-bar" max={p?.bytes_total || 1} value={p?.bytes_done ?? 0}></progress>
          <p class="cr-help" role="status">
            {#if p?.phase === "relink"}{t("添付を繋ぎ直しています…")}{:else if p}{p.done} / {tn(p.total, "件::pdf")} · {MB(p.bytes_done)} / {MB(p.bytes_total)}<br /><span class="cr-dim">{p.title}</span>{:else}{t("始めています…")}{/if}
          </p>
          <div class="cr-confirm-btns"><button class="cr-primary" onclick={() => void carrelApi.consolidateCancel()}>{t("止める")}</button></div>
          <p class="cr-help">{t("止めても、コピーが済んだ分は繋ぎ直します。もう一度まとめると残りだけ進みます。")}</p>
        {:else if cons === "done" && view}
          {#if view.error}
            <p class="cr-warn">{view.error}</p>
          {:else if view.report}
            {@const r = view.report}
            <p>{#if r.cancelled}{t("途中で止めました。")}{/if}{t("まとめた PDF")}: <b>{tn(r.consolidated, "件::pdf")}</b>{#if r.reused}{" ("}{t("うち前の回のコピーを使った")} {tn(r.reused, "件::pdf")}{")"}{/if}</p>
            {#if r.skipped.length}
              <details class="cr-skips" open><summary>{t("飛ばした PDF")}: {tn(r.skipped.length, "件::pdf")}</summary>
                {#each r.skipped as m (m.key)}<p><b>{m.title || m.key}</b> — {m.reason}<br /><span class="cr-dim">{m.path}</span></p>{/each}
              </details>
            {/if}
            {#if r.md5_updated.length}
              <details class="cr-skips" open><summary>{t("登録と違う中身でまとめた PDF")}: {tn(r.md5_updated.length, "件::pdf")}</summary>
                <p class="cr-dim">{t("登録したときと中身が変わっていたので、今の中身でまとめました。")}</p>
                {#each r.md5_updated as m (m.key)}<p><b>{m.title || m.key}</b> <span class="cr-dim">{m.key}</span></p>{/each}
              </details>
            {/if}
            {#if r.kept_files.length}
              <details class="cr-skips"><summary>{t("置き場に残したファイル")}: {r.kept_files.length}</summary>
                <p class="cr-dim">{t("置き場に同じ名前の別の中身のファイルがあったので残しました（新しいコピーは別の名前で置きました）。")}</p>
                {#each r.kept_files as m (m.path)}<p><span class="cr-dim">{m.path}</span></p>{/each}
              </details>
            {/if}
            {#if r.sources.length}
              <p class="cr-help">{t("元のファイルは残っています（OpenCarrel は消しません）。")}</p>
              {#each r.sources as s, i (i)}
                <div class="cr-src">
                  <span class="cr-path">{originName[s.origin]}: {s.display}<br /><span class="cr-dim">{s.origin === "internal" ? t("写しに戻す可能性があるうちは残してください。") : t("移行元や他のアプリが使っているかもしれないフォルダです。消さないでください。")}</span></span>
                  <button onclick={() => revealSource(i)}>{t("Finder で開く")}</button>
                </div>
              {/each}
            {/if}
            {#if r.backup_path}<p class="cr-help">{t("繋ぎ直す前の蔵書の写し")}: <span class="cr-dim">{r.backup_path}</span></p>{/if}
          {/if}
          <div class="cr-confirm-btns"><button class="cr-primary" onclick={() => (cons = null)}>{t("戻る")}</button></div>
        {/if}
      </div>
    {:else if status?.display && status.reachable && !first}
      <div class="cr-cons-entry">
        <button onclick={startPreview}>{t("既にある PDF をまとめる…")}</button>
        <span class="cr-help">{t("置き場の外にある PDF を置き場へコピーして繋ぎ直します（元のファイルは残ります）。")}</span>
      </div>
    {/if}
    {#if warn === "other_mac"}
      <p class="cr-warn">
        {t("この置き場は別の Mac が作りました。PDF の置き場として使えます。蔵書（一覧・フォルダ・タグ）を他の Mac と揃えるには、設定 › Library › 同期… から同期を始めてください。")}
      </p>
    {:else if warn === "broken"}
      <p class="cr-warn">{t("この置き場の蔵書の印が読めません。PDF の置き場としては使えます。")}</p>
    {/if}
    <div class="cr-list" role="group" aria-label={t("置き場の候補")} bind:this={listEl}>
      {#each cands as c (c.path)}
        <button class="cr-cand" disabled={busy} onclick={() => choose(c.path)}>
          <span class="cr-path">{c.display}</span>
          {#if c.kind === "default"}<span class="cr-tag">{t("既定")}</span>{/if}
          {#if c.exists}<span class="cr-tag">{t("既にあります")}</span>{/if}
        </button>
      {/each}
      <button class="cr-cand" disabled={busy} onclick={() => choose(null)}>{t("ほかのフォルダを選ぶ…")}</button>
    </div>
    {#if confirmClear}
      <div class="cr-confirm" role="alertdialog" aria-label={t("置き場の設定を外す")}>
        <!-- 外すと置き場を選ぶ前の保存先に戻る（pdf_write_mode は選んでいる間も元の値のまま） -->
        <p>
          {status?.pdf_write_mode === "drive"
            ? t("置き場の設定を外します。既にある PDF は動きません。これからの新しい PDF は元の保存先（Google Drive）に保存します。")
            : t("置き場の設定を外します。既にある PDF は動きません。これからの新しい PDF は Mac 内（アプリの中）に保存します。")}
        </p>
        <div class="cr-confirm-btns">
          <button class="cr-clear-yes" disabled={busy} onclick={clearRoot}>{t("外す")}</button>
          <button onclick={() => (confirmClear = false)}>{t("キャンセル")}</button>
        </div>
      </div>
    {/if}
    {#if error}<p class="cr-warn">{error}</p>{/if}
    {#if (error || view?.error || "").includes("consolidate-ledger")}
      <div class="cr-confirm-btns"><button onclick={() => void carrelApi.consolidateRevealLedger().catch((e) => toast(errText(e, 200)))}>{t("控えの場所を Finder で開く")}</button></div>
    {/if}
  </div>
  <div class="modal-foot">
    {#if status?.display && !first}
      <button class="cr-clear" disabled={busy || confirmClear} onclick={() => (confirmClear = true)}>{t("置き場の設定を外す")}</button>
    {/if}
    {#if status?.display}<button onclick={reveal}>{t("Finder で開く")}</button>{/if}
    {#if first}
      <button onclick={later}>{t("後で")}</button>
    {:else}
      <button onclick={closeCarrel}>{t("閉じる")}</button>
    {/if}
  </div>
</Modal>

<style>
  :global(.modal.cr-modal) { width: min(560px, 94vw); }
  .cr-help { font-size: 12px; line-height: 1.55; color: var(--dim); margin: 0; }
  .cr-now { display: flex; gap: 10px; align-items: baseline; }
  .cr-label { color: var(--dim); font-size: 12px; flex: none; }
  .cr-path { overflow-wrap: anywhere; }
  .cr-warn { color: var(--danger); font-size: 12px; line-height: 1.5; margin: 0; white-space: pre-wrap; }
  .cr-list { display: flex; flex-direction: column; gap: 6px; }
  .cr-cand {
    display: flex; gap: 8px; align-items: center; text-align: left;
    border: 1px solid var(--border); border-radius: 6px; padding: 7px 10px; background: var(--bg);
  }
  .cr-cand:hover:not(:disabled), .cr-cand:focus-visible { border-color: var(--accent); }
  .cr-cand:disabled { opacity: 0.5; cursor: default; }
  .cr-confirm { border: 1px solid var(--border); border-radius: 6px; padding: 8px 10px; font-size: 12px; line-height: 1.5; }
  .cr-confirm p { margin: 0 0 8px; }
  .cr-confirm-btns { display: flex; gap: 8px; justify-content: flex-end; }
  .cr-confirm-btns button { border: 1px solid var(--border); border-radius: 6px; padding: 4px 12px; background: var(--bg); }
  .cr-clear-yes { color: var(--danger); }
  .modal-foot .cr-clear { margin-right: auto; }
  .cr-cons { border: 1px solid var(--border); border-radius: 6px; padding: 8px 10px; display: flex; flex-direction: column; gap: 8px; }
  .cr-cons h4 { margin: 0; font-size: 13px; }
  .cr-cons p { margin: 0; font-size: 12px; line-height: 1.5; }
  .cr-facts { display: grid; grid-template-columns: max-content 1fr; gap: 3px 14px; margin: 0; font-size: 12px; }
  .cr-facts dt { color: var(--dim); }
  .cr-facts dd { margin: 0; }
  .cr-facts .cr-sub { padding-left: 1em; }
  .cr-skips { font-size: 12px; }
  .cr-skips p { margin: 4px 0 0; overflow-wrap: anywhere; }
  .cr-dim { color: var(--dim); }
  .cr-bar { width: 100%; }
  .cr-src { display: flex; gap: 8px; align-items: center; justify-content: space-between; font-size: 12px; }
  .cr-src button, .cr-cons-entry button { border: 1px solid var(--border); border-radius: 6px; padding: 4px 12px; background: var(--bg); flex: none; }
  .cr-cons-entry { display: flex; gap: 10px; align-items: center; }
  .cr-primary { font-weight: 600; }
  .cr-tag { font-size: 11px; padding: 1px 6px; border-radius: 4px; background: var(--accent-soft); color: var(--dim); flex: none; }
</style>
