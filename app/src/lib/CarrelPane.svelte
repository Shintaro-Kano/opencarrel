<script lang="ts">
  /* 保存先と同期の窓（StorageModal）の「保存先」タブ（core carrel_root）。殻が題・タブ・覆いを持ち、ここは本文（.modal-body）と
     足（.modal-foot）だけ。
     主の段 = 今の状態と操作だけ: PDF の保存先（OpenCarrel フォルダ: フォルダ名まで = core の display / Mac 内（アプリ管理）/
     Google Drive（以前の設定）= pdf_write_mode が drive で OpenCarrel フォルダが未設定のときだけ）・見えないときの理由・
     [変更…] か [OpenCarrel フォルダを選ぶ…]（= 候補を選ぶ段）・[Finder で開く]・[既にある PDF をまとめる…]（設定済みで見えるとき）・
     以前の設定の Google Drive のときだけ [Mac 内に切り替える]（確かめの段）・別の Mac の印 / 壊れた印の警告・
     足に [OpenCarrel フォルダを使うのをやめる…]（確かめの段）。同期が入の間は保存先を変える 2 つを押せなくし、理由と [同期・共有を開く]
     （Rust の包みも断る）。
     候補を選ぶ段 = 候補（既定の ~/OpenCarrel と見つけたクラウドの同期フォルダの中）+ ほかのフォルダを選ぶ… + 戻る。選べたら主の段へ戻って
     新しい状態を見せる（初回の案内は閉じる・印の警告があれば普通の窓として主の段に残す）。
     初回の案内（first）= 候補を選ぶ段から始める・戻るなし・足は「後で」（= 今の Mac 内のまま）。
     既にある PDF をまとめる（core consolidate）: 下見 → まとめる → 進み具合 → 結果。ジョブは Rust のプロセスに 1 つ（窓を閉じても続く・
     タブを出すと様子を読む）。元のファイルは消さない = 消すのは利用者（結果に Finder で開く口）。
     サブ段階（候補・確かめ・まとめる）は本文を全部使い、殻はタブの列を隠す（atMain）。Esc は殻から escape() = サブ段階 → 主の段。
     class は cr- 接頭辞（app.css は単一グローバル）。焦点は明示の focus()（WKWebView は autofocus が効かない） */
  import { untrack } from "svelte";
  import { t, tn } from "./i18n.svelte";
  import { carrelApi, type CarrelCandidate, type CarrelStatus, type ConsolidateOrigin, type ConsolidatePreview, type ConsolidateView } from "./api";
  import { app, closeStorage, toast } from "./state.svelte";
  import { errText } from "./err";

  let {
    open,
    active,
    onsync,
    busy = $bindable(false),
    atMain = $bindable(true),
  }: {
    /** 窓が開いているか */
    open: boolean;
    /** このタブが出ているか（出ている間だけ読む） */
    active: boolean;
    /** 同期・共有タブへ切り替える（別の Mac の印の警告・同期が入の守りのボタン） */
    onsync: () => void;
    /** 操作の最中（殻は閉じない） */
    busy?: boolean;
    /** 主の段にいて busy でない（殻がタブの列を出す） */
    atMain?: boolean;
  } = $props();

  const first = $derived(app.carrelFirstRun);

  let status = $state<CarrelStatus | null>(null);
  let cands = $state<CarrelCandidate[]>([]);
  let error = $state("");
  /** この回で 1 度は読み終えた（読む前は主の段を描かない・読めなかったら様子なしで描く） */
  let loaded = $state(false);
  /** 主の段 / 候補を選ぶ段 / 使うのをやめるの確かめ / Mac 内に切り替えるの確かめ */
  let stage = $state<"main" | "pick" | "clear" | "local">("main");
  /** 選んだ直後の印の状態（other_mac / broken なら警告を出す） */
  let warn = $state<"other_mac" | "broken" | null>(null);
  let bodyEl = $state<HTMLDivElement | null>(null);

  let cons = $state<null | "loading" | "preview" | "running" | "done">(null);
  let pv = $state<ConsolidatePreview | null>(null);
  let view = $state<ConsolidateView | null>(null);
  let timer: ReturnType<typeof setTimeout> | null = null;
  const MB = (b: number) => `${(b / 1_000_000).toFixed(b < 10_000_000 ? 1 : 0)} MB`;
  const originName: Record<ConsolidateOrigin, string> = $derived({
    internal: t("アプリの内部（Mac 内）"),
    openref: t("Google Drive の以前の保存先"),
    paperpile: t("Paperpile のフォルダ"),
    other: t("その他の場所"),
  });

  $effect(() => {
    atMain = stage === "main" && cons === null && !busy;
  });

  /** 今の段の最初の焦点（候補 = 最初の候補・確かめ = キャンセル（Enter で変えない）・まとめる = 主のボタン・主の段 = 最初のボタン） */
  export function focusFirst() {
    queueMicrotask(() => {
      if (!active) return;
      const q = (sel: string) => bodyEl?.querySelector<HTMLButtonElement>(sel);
      const el = cons
        ? (q(".cr-cons button.cr-primary:not(:disabled)") ?? q(".cr-cons button:not(:disabled)"))
        : stage === "pick"
          ? q("button.cr-cand:not(:disabled)")
          : stage === "clear" || stage === "local"
            ? q("button.cr-cancel:not(:disabled)")
            : q("button:not(:disabled)");
      el?.focus();
    });
  }

  async function poll() {
    timer = null;
    try {
      view = await carrelApi.consolidateStatus();
      if (view.running) {
        cons = "running";
        if (open && active) timer = setTimeout(poll, 300);
      } else if (cons === "running") {
        cons = "done";
        focusFirst();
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
      const p = await carrelApi.consolidatePreview();
      if (cons !== "loading") return; // 下見の最中に戻った
      pv = p;
      cons = "preview";
      focusFirst();
    } catch (e) {
      if (cons !== "loading") return;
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

  /** 様子と候補を別々に読む = 片方が読めなくても選び直す道（主の段の [OpenCarrel フォルダを選ぶ…]・候補の段の「ほかのフォルダを選ぶ…」）を残す。
      様子が読めないときは同期が入かも分からない = ボタンは押せる（Rust の包みが同期中は断る） */
  async function load() {
    const [s, c] = await Promise.allSettled([carrelApi.status(), carrelApi.candidates()]);
    const errs: string[] = [];
    if (s.status === "fulfilled") {
      status = s.value;
      if (status.mark === "other_mac" || status.mark === "broken") warn = status.mark;
    } else {
      status = null;
      errs.push(errText(s.reason, 300));
    }
    if (c.status === "fulfilled") cands = c.value;
    else {
      cands = [];
      errs.push(errText(c.reason, 300));
    }
    error = errs.join("\n");
    loaded = true;
  }

  // 開いた回ごとに段を戻す（初回の案内は候補から）
  $effect(() => {
    if (!open) return;
    warn = null;
    stage = untrack(() => app.carrelFirstRun) ? "pick" : "main";
    cons = null;
    error = "";
    loaded = false;
  });

  // タブが出たら様子を読み直す（同期・共有タブで同期を始めた / やめた後も守りが合う）。まとめている最中なら進み具合から・
  // 閉じている間に終わっていたら結果から
  $effect(() => {
    if (!open || !active) return;
    void load().then(focusFirst);
    void carrelApi.consolidateStatus().then((v) => {
      if (!open || !active || cons !== null) return;
      if (v.running) {
        view = v;
        cons = "running";
        void poll();
        focusFirst();
      } else if (v.unseen && (v.report || v.error)) {
        view = v;
        cons = "done";
        focusFirst();
      }
    }).catch(() => {});
    return () => {
      if (timer) clearTimeout(timer);
      timer = null;
    };
  });

  /** 候補を選ぶ段を開く（[変更…]・[OpenCarrel フォルダを選ぶ…]・同期・共有タブの [保存先を選ぶ…]） */
  export function startPick() {
    error = "";
    cons = null;
    stage = "pick";
    focusFirst();
  }

  async function choose(path: string | null) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await carrelApi.choose(path);
      if (!r) return; // ダイアログを取り消した
      toast(`✓ ${t("OpenCarrel フォルダ")}: ${r.display}`);
      const marked = r.mark === "other_mac" || r.mark === "broken";
      if (app.carrelFirstRun && !marked) {
        closeStorage();
        return;
      }
      // 印の警告は初回の案内でも見せる = 普通の窓の主の段に残す
      app.carrelFirstRun = false;
      stage = "main";
      await load();
      warn = marked ? (r.mark as "other_mac" | "broken") : null;
      focusFirst();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  /** 初回の案内の「後で」（= 今の Mac 内のまま。次から案内を出さない） */
  export async function later() {
    try {
      await carrelApi.later();
    } catch (e) {
      toast(errText(e, 200));
    }
    closeStorage();
  }

  async function clearRoot() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await carrelApi.clear();
      stage = "main";
      warn = null;
      await load();
      toast(`✓ ${t("OpenCarrel フォルダを使うのをやめました")}`);
      focusFirst();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  async function switchLocal() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await carrelApi.local();
      stage = "main";
      await load();
      toast(`✓ ${t("PDF の保存先を Mac 内に切り替えました")}`);
      focusFirst();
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

  /** 主の段へ戻る */
  function back() {
    stage = "main";
    cons = null;
    focusFirst();
  }

  /** Esc（殻から）: 扱ったら true（サブ段階 → 主の段・busy の間は何もしない）。主の段と、まとめている最中は false = 殻が閉じる
      （まとめるは窓を閉じても続く） */
  export function escape(): boolean {
    if (busy) return true;
    if (cons === "running") return false;
    if (cons !== null) {
      back();
      return true;
    }
    if (stage !== "main" && !app.carrelFirstRun) {
      back();
      return true;
    }
    return false;
  }

  /** 以前の設定の Google Drive（OpenCarrel フォルダが未設定で pdf_write_mode が drive） */
  const legacyDrive = $derived(!!status && !status.display && status.pdf_write_mode === "drive");
  /** 主の段の 1 行（訳は描くときに） */
  const current = $derived.by(() => {
    if (!status) return "";
    if (status.display) return `${t("OpenCarrel フォルダ")}: ${status.display}`;
    return legacyDrive ? t("Google Drive（以前の設定）") : t("Mac 内（アプリ管理）");
  });
  const syncOn = $derived(!!status?.sync_on);
</script>

<div class="modal-body" bind:this={bodyEl}>
  {#if cons}
    <div class="cr-cons" role="group" aria-label={t("既にある PDF をまとめる")}>
      <h4>{t("既にある PDF をまとめる")}</h4>
      {#if cons === "loading"}
        <p class="cr-help" role="status">{t("下見をしています…")}</p>
        <div class="cr-confirm-btns"><button onclick={back}>{t("戻る")}</button></div>
      {:else if cons === "preview" && pv}
        <p class="cr-help">{t("OpenCarrel フォルダの外にある PDF をこのフォルダの Library フォルダにコピーし、添付をコピーへ繋ぎ直します。元のファイルは消さず、動かしません。注釈・メモ・全文の索引はそのまま残ります。")}</p>
        <dl class="cr-facts">
          <dt>{t("まとめる PDF")}</dt><dd>{tn(pv.targets, "件::pdf")}{` (${MB(pv.bytes)})`}</dd>
          {#each pv.by_origin as o (o.origin)}<dt class="cr-sub">{originName[o.origin]}</dt><dd>{tn(o.count, "件::pdf")}{` (${MB(o.bytes)})`}</dd>{/each}
          <dt>{t("既に OpenCarrel フォルダの中")}</dt><dd>{tn(pv.inside, "件::pdf")}</dd>
          {#if pv.reusable}<dt>{t("前の回のコピーを使う")}</dt><dd>{tn(pv.reusable, "件::pdf")}</dd>{/if}
          <dt>{t("コピーする量 / 空き")}</dt><dd>{MB(pv.need_bytes)} / {pv.free_bytes === null ? t("不明") : MB(pv.free_bytes)}</dd>
        </dl>
        {#if pv.dataless}<p class="cr-help">{t("未ダウンロードの PDF")}: {tn(pv.dataless, "件::pdf")}{` (${MB(pv.dataless_bytes)}) — `}{t("コピーするとクラウドから取り寄せます（時間がかかります）。")}</p>{/if}
        {#if pv.missing.length}
          <details class="cr-skips"><summary>{t("元のファイルが見つからない・読めない PDF（飛ばします）")}: {tn(pv.missing.length, "件::pdf")}</summary>
            {#each pv.missing as m (m.key)}<p><b>{m.title || m.key}</b> — {m.reason}<br /><span class="cr-dim">{m.path}</span></p>{/each}
          </details>
        {/if}
        {#if !pv.enough_space}<p class="cr-warn">{t("OpenCarrel フォルダのボリュームの空きが足りないため、まとめられません。")}</p>{/if}
        <div class="cr-confirm-btns">
          <button class="cr-primary" disabled={pv.targets === 0 || !pv.enough_space} onclick={startRun}>{t("まとめる")}</button>
          <button onclick={back}>{t("戻る")}</button>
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
            <details class="cr-skips"><summary>{t("OpenCarrel フォルダに残したファイル")}: {r.kept_files.length}</summary>
              <p class="cr-dim">{t("OpenCarrel フォルダに同じ名前の別の中身のファイルがあったので残しました（新しいコピーは別の名前で置きました）。")}</p>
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
        <div class="cr-confirm-btns"><button class="cr-primary" onclick={back}>{t("戻る")}</button></div>
      {/if}
    </div>
  {:else if stage === "pick"}
    <p class="cr-help">
      {t("選んだ所に OpenCarrel フォルダを作り、新しい PDF はその中の Library フォルダに保存します。クラウドの同期フォルダの中も選べます。今ある PDF は動かしません。")}
    </p>
    <div class="cr-list" role="group" aria-label={t("OpenCarrel フォルダの候補")}>
      {#each cands as c (c.path)}
        <button class="cr-cand" disabled={busy || syncOn} onclick={() => choose(c.path)}>
          <span class="cr-path">{c.display}</span>
          {#if c.current && !first}<span class="cr-tag">{t("今の保存先")}</span>{/if}
          {#if c.kind === "default"}<span class="cr-tag">{t("既定")}</span>{/if}
          {#if c.exists}<span class="cr-tag">{t("既にあります")}</span>{/if}
        </button>
      {/each}
      <button class="cr-cand" disabled={busy || syncOn} onclick={() => choose(null)}>{t("ほかのフォルダを選ぶ…")}</button>
    </div>
    {#if !first}
      <div class="cr-confirm-btns"><button disabled={busy} onclick={back}>{t("戻る")}</button></div>
    {/if}
  {:else if stage === "clear"}
    <div class="cr-confirm" role="alertdialog" aria-label={t("OpenCarrel フォルダを使うのをやめる")}>
      <!-- やめると OpenCarrel フォルダを選ぶ前の保存先に戻る（pdf_write_mode は選んでいる間も元の値のまま） -->
      <p>
        {status?.pdf_write_mode === "drive"
          ? t("OpenCarrel フォルダを使うのをやめます。既にある PDF は動きません。これからの新しい PDF は元の保存先（Google Drive）に保存します。")
          : t("OpenCarrel フォルダを使うのをやめます。既にある PDF は動きません。これからの新しい PDF は Mac 内（アプリの中）に保存します。")}
      </p>
      <div class="cr-confirm-btns">
        <button class="cr-clear-yes" disabled={busy || syncOn} onclick={clearRoot}>{t("やめる")}</button>
        <button class="cr-cancel" disabled={busy} onclick={back}>{t("キャンセル")}</button>
      </div>
    </div>
  {:else if stage === "local"}
    <div class="cr-confirm" role="alertdialog" aria-label={t("Mac 内に切り替える")}>
      <p>{t("これからの新しい PDF は Mac 内に保存します。既にある PDF は動きません。この画面からは Google Drive（以前の設定）に戻せません。")}</p>
      <div class="cr-confirm-btns">
        <button class="cr-local-yes" disabled={busy} onclick={switchLocal}>{t("切り替える")}</button>
        <button class="cr-cancel" disabled={busy} onclick={back}>{t("キャンセル")}</button>
      </div>
    </div>
  {:else if status || loaded}
    {#if status}
      <div class="cr-now">
        <span class="cr-label">{t("PDF の保存先")}</span>
        <span class="cr-path">{current}</span>
      </div>
    {/if}
    {#if status?.display && !status.reachable}
      <p class="cr-warn" title={status.reason ?? ""}>{t("OpenCarrel フォルダが見えません。見えるようになるまで、新しい PDF は Mac 内に保存します。")}</p>
    {/if}
    <div class="cr-actions">
      <button class="cr-change" disabled={busy || syncOn} onclick={startPick}>{status?.display ? t("変更…") : t("OpenCarrel フォルダを選ぶ…")}</button>
      <button onclick={reveal}>{t("Finder で開く")}</button>
      {#if legacyDrive}
        <button class="cr-local" disabled={busy} onclick={() => { stage = "local"; focusFirst(); }}>{t("Mac 内に切り替える")}</button>
      {/if}
    </div>
    {#if syncOn}
      <div class="cr-guard">
        <p class="cr-help">{t("同期している間は保存先を変えられません。先に同期をやめてください。")}</p>
        <button class="cr-to-sync" onclick={onsync}>{t("同期・共有を開く")}</button>
      </div>
    {/if}
    {#if status?.display && status.reachable}
      <div class="cr-cons-entry">
        <button onclick={startPreview}>{t("既にある PDF をまとめる…")}</button>
        <span class="cr-help">{t("OpenCarrel フォルダの外にある PDF をこのフォルダへコピーして繋ぎ直します（元のファイルは残ります）。")}</span>
      </div>
    {/if}
    {#if warn === "other_mac"}
      <div class="cr-guard">
        <p class="cr-warn">{t("この OpenCarrel フォルダは別の Mac が作りました。PDF の保存先として使えます。蔵書（一覧・フォルダ・タグ）を他の Mac と揃えるには、同期を始めてください。")}</p>
        {#if !syncOn}<button class="cr-to-sync" onclick={onsync}>{t("同期・共有を開く")}</button>{/if}
      </div>
    {:else if warn === "broken"}
      <p class="cr-warn">{t("この OpenCarrel フォルダの蔵書の印が読めません。PDF の保存先としては使えます。")}</p>
    {/if}
  {/if}
  {#if error}<p class="cr-warn">{error}</p>{/if}
  {#if (error || view?.error || "").includes("consolidate-ledger")}
    <div class="cr-confirm-btns"><button onclick={() => void carrelApi.consolidateRevealLedger().catch((e) => toast(errText(e, 200)))}>{t("控えの場所を Finder で開く")}</button></div>
  {/if}
</div>
<div class="modal-foot">
  {#if first}
    <button onclick={later}>{t("後で")}</button>
  {:else}
    {#if status?.display && stage === "main" && !cons}
      <button class="cr-clear" disabled={busy || syncOn} onclick={() => { stage = "clear"; focusFirst(); }}>{t("OpenCarrel フォルダを使うのをやめる…")}</button>
    {/if}
    <button disabled={busy} onclick={closeStorage}>{t("閉じる")}</button>
  {/if}
</div>

<style>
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
  .cr-actions { display: flex; gap: 8px; flex-wrap: wrap; }
  .cr-actions button, .cr-guard button { border: 1px solid var(--border); border-radius: 6px; padding: 4px 12px; background: var(--bg); }
  .cr-guard { display: flex; gap: 10px; align-items: center; justify-content: space-between; }
  .cr-guard button { flex: none; }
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
