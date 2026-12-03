<script lang="ts">
  /* 蔵書の同期の窓（core dbsync）。入口 = 設定 › Library › 同期…（Rust の "dbsync-open"）。
     切: 何が起きるかの説明 →「同期を始める…」= 下見（手元と置き場の各 Mac の件数・同じ DOI / PMID の組・Library/ の外の添付）→ 確かめて始める。
     置き場に既に蔵書があるときは繋ぎ方を選ぶ: 合わせて繋ぐ（既定）/ 置き換えて繋ぐ（この Mac の蔵書を外す = もう 1 段の確かめ・
     その段の焦点はキャンセル）。置き換えを選べない DB（一度同期した・置き場に他の Mac が無い）は選べず、理由を 1 行出す。
     置き場が未設定なら始められない（置き場の窓へ案内する）。
     入: 状態（最後に揃った時刻・繋がっている Mac・件数・止まっている理由）・今すぐ同期・同期をやめる（確かめてから）。
     件数の横の「見る…」で一覧（SyncLists = 重複の候補・上書きされた変更・止まった物）に置き換わる。Esc と「戻る」で状態へ戻り、
     開いたボタンへ焦点を戻す。
     開くたびに状態を取り直し、閉じる前に頼んだ応答（下見・状態）は捨てる（開き直した窓に古い下見を出さない）。
     置き場が見えない間もエラーの窓や toast は出さない（この窓にだけ理由が出る）。
     class は sy- 接頭辞（app.css は単一グローバル）。開いたら明示の focus()（WKWebView は autofocus が効かない場面がある）・閉じたら焦点を戻す */
  import { i18n, t } from "./i18n.svelte";
  import Modal from "./Modal.svelte";
  import { syncApi, type SyncCycle, type SyncPreview, type SyncView } from "./api";
  import { app, closeSync, openCarrel, reveal, takeSyncReturn, toast } from "./state.svelte";
  import SyncLists from "./SyncLists.svelte";
  import { errText } from "./err";

  const open = $derived(app.modal === "sync");

  let view = $state<SyncView | null>(null);
  let stage = $state<"main" | "loading" | "preview" | "replace" | "stop" | "list">("main");
  /** 繋ぎ方（既にある蔵書に繋ぐとき）。既定は合わせる */
  let how = $state<"merge" | "replace">("merge");
  /** 一覧の種類（stage = "list" のとき） */
  let listKind = $state<"dups" | "conflicts" | "stopped">("conflicts");
  /** 一覧を開いたボタン（戻ったら焦点を戻す） */
  let listOpener: HTMLElement | null = null;
  /** 開いた回の世代（閉じる・開き直すで進む = 前の回に頼んだ応答を捨てる） */
  let gen = 0;
  let pv = $state<SyncPreview | null>(null);
  let busy = $state(false);
  let error = $state("");
  /** 置き換えた前の蔵書の写しのファイル名（置き換えた後の状態に 1 行。開き直すと消える） */
  let replacedBackup = $state<string | null>(null);
  /** 置き換えで蔵書を外した後に止まった（同期は始まっていない）ときの文。開き直す・下見をやり直すまで出し続ける（状態の読み直しで消さない） */
  let replaceStopped = $state("");
  /** 置き換えた後の最初の取り込みが済まなかった回（状態に理由を出す。今すぐ同期が揃えたら消す） */
  let firstRun = $state<SyncCycle | null>(null);
  /** 今すぐ同期の結果（窓の中に 1 行） */
  let ran = $state<SyncCycle | null>(null);
  let bodyEl = $state<HTMLDivElement | null>(null);
  /** 開く前に焦点のあった要素（閉じたら戻す。開く口が裏の焦点を外す前に覚えた物） */
  let before: HTMLElement | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;

  const st = $derived(view?.status ?? null);

  /** 窓の中の最初の焦点（主のボタン → 無ければ最初のボタン。やめるの確かめでは「キャンセル」= Enter でやめない） */
  function focusFirst() {
    queueMicrotask(() => {
      const q = (sel: string) => bodyEl?.querySelector<HTMLButtonElement>(sel);
      (stage === "stop" || stage === "replace" ? q("button.sy-cancel:not(:disabled)") : (q("button.sy-primary:not(:disabled)") ?? q("button:not(:disabled)")))?.focus();
    });
  }

  async function load() {
    const g = gen;
    try {
      const v = await syncApi.status();
      if (g !== gen) return;
      view = v;
      error = "";
    } catch (e) {
      if (g === gen) error = errText(e, 300);
    }
  }

  $effect(() => {
    if (!open) return;
    gen++;
    before = takeSyncReturn();
    stage = "main";
    pv = null;
    how = "merge";
    replacedBackup = null;
    replaceStopped = "";
    firstRun = null;
    ran = null;
    view = null;
    error = "";
    void load().then(focusFirst);
    // 開いている間は様子を読み直す（常駐の周期の結果が出る）
    timer = setInterval(() => {
      if (!busy && stage === "main") void load();
    }, 10_000);
    return () => {
      gen++;
      if (timer) clearInterval(timer);
      timer = null;
      const b = before;
      before = null;
      if (b?.isConnected) queueMicrotask(() => b.focus());
    };
  });

  /** 閉じる（同期の操作の最中は閉じない = 結果を窓に出してから） */
  function close() {
    if (!busy) closeSync();
  }

  async function startPreview() {
    const g = gen;
    stage = "loading";
    error = "";
    replaceStopped = "";
    try {
      const p = await syncApi.preview();
      if (g !== gen || stage !== "loading") return;
      pv = p;
      how = "merge";
      stage = "preview";
      focusFirst();
    } catch (e) {
      if (g !== gen || stage !== "loading") return;
      stage = "main";
      error = errText(e, 300);
    }
  }

  function openList(k: "dups" | "conflicts" | "stopped", e: MouseEvent) {
    listOpener = e.currentTarget instanceof HTMLElement ? e.currentTarget : null;
    listKind = k;
    ran = null;
    stage = "list";
  }

  /** 一覧から状態へ戻る（開いたボタンへ焦点を戻す・件数を読み直す） */
  function backFromList() {
    stage = "main";
    const o = listOpener;
    listOpener = null;
    void load().then(() => {
      queueMicrotask(() => {
        const sel = o?.dataset.list ? `button[data-list="${o.dataset.list}"]` : "";
        const again = sel ? bodyEl?.querySelector<HTMLButtonElement>(sel) : null;
        if (again && !again.disabled) again.focus();
        else focusFirst();
      });
    });
  }

  /** 一覧の文献を開く（窓を閉じ、一覧でその文献を選ぶ） */
  function openItem(key: string) {
    closeSync();
    queueMicrotask(() => void reveal(key));
  }

  async function enable() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await syncApi.enable();
      stage = "main";
      pv = null;
      await load();
      toast(`✓ ${t("同期を始めました")}${r.backup ? ` (${t("始める前の蔵書の写し")}: ${r.backup})` : ""}`);
      focusFirst();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  /** 置き換えて繋ぐ（確かめの段から）。core が写し → 外す → 入、包みが続けて 1 回取り込む */
  async function enableReplace() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await syncApi.enableReplace();
      stage = "main";
      pv = null;
      how = "merge";
      if (r.stopped) {
        // 外した後で止まった = 蔵書は空・同期は切。何が起きたか・写し・繋ぎ直し方・元の理由を窓に出す
        replaceStopped = [
          t("この Mac の蔵書を外した後で止まりました。同期は始まっていません。この Mac の蔵書は今は空です。"),
          r.backup ? `${t("置き換える前の蔵書の写し")}: ${r.backup}${t("（アプリのデータのフォルダの中）")}` : "",
          t("もう一度「同期を始める…」から繋げます。"),
          `${t("理由")}: ${r.stopped}`,
        ].filter(Boolean).join("\n");
        await load();
        focusFirst();
        return;
      }
      replacedBackup = r.backup;
      firstRun = r.run && r.run.outcome !== "ok" ? r.run : null;
      await load();
      toast(`✓ ${t("この Mac の蔵書を置き換えて同期を始めました")}`);
      focusFirst();
    } catch (e) {
      // 外した後に落ちた場合もあるので、古い件数の確かめを出し続けない（下見からやり直す）。理由は読み直しの後に出す
      const why = errText(e, 300);
      stage = "main";
      pv = null;
      how = "merge";
      await load();
      error = why;
      focusFirst();
    } finally {
      busy = false;
    }
  }

  /** 下見の主のボタン: 合わせる = すぐ繋ぐ / 置き換える = 確かめの段へ */
  function join() {
    if (pv?.sync_exists && how === "replace" && !pv.replace_block) {
      stage = "replace";
      focusFirst();
    } else void enable();
  }

  async function runNow() {
    if (busy) return;
    busy = true;
    error = "";
    ran = null;
    try {
      ran = await syncApi.runNow();
      if (ran.outcome === "ok") firstRun = null;
      await load();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  async function disable() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await syncApi.disable();
      stage = "main";
      ran = null;
      await load();
      toast(`✓ ${t("この Mac の同期をやめました")}`);
      focusFirst();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  function chooseCarrel() {
    closeSync();
    queueMicrotask(() => openCarrel());
  }

  /** 日時（ISO）を手元の表記に */
  function when(iso: string | null): string {
    if (!iso) return t("まだありません");
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? iso : d.toLocaleString(i18n.lang === "en" ? "en-US" : "ja-JP");
  }

  const others = $derived((st?.devices ?? []).filter((d) => !d.me));
  /** 置き換えを選べない理由（下見の符号を文に） */
  const replaceWhy = $derived.by(() => {
    switch (pv?.replace_block ?? null) {
      case null: return "";
      case "synced_before": return t("この Mac の蔵書は一度同期しているため、置き換えられません（外した物が他の Mac の蔵書からも消えてしまうため）。");
      case "no_other_mac": return t("置き場に他の Mac の蔵書が無いため、置き換えられません。");
      case "remote_unknown": return t("置き場の蔵書の件数を確かめられない（または 0 件の）ため、置き換えられません。");
      case "enabled": return t("この Mac は既に同期しています。");
      case "no_library": return t("置き場が見えないため、置き換えられません。");
      default: return t("蔵書の写しを取れないため、置き換えられません。");
    }
  });
  /** 置き場の蔵書の文献の数（各 Mac の最新の pack の大きい方。どれも読めなければ null） */
  const remoteItems = $derived.by(() => {
    const known = (pv?.remote ?? []).filter((d) => d.counted).map((d) => d.counts.item ?? 0);
    return known.length ? Math.max(...known) : null;
  });
  /** 保留の出どころの Mac の名前 */
  const heldNames = $derived.by(() => {
    if (!st) return "";
    const ids = Object.keys(st.held_by);
    return ids.map((id) => st.devices.find((d) => d.id === id)?.name || id.slice(0, 4)).join(", ");
  });
  const ranText = $derived.by(() => {
    if (!ran) return "";
    if (ran.outcome === "ok") return t("揃えました。");
    if (ran.state === "busy") return t("ほかの同期が進んでいます。終わると揃います。");
    if (ran.outcome === "waiting") return `${t("待っています")}: ${ran.reason ?? ""}`;
    if (ran.outcome === "off") return t("同期は切です。");
    return `${t("同期できません")}: ${ran.reason ?? ""}`;
  });
</script>

<Modal {open} cls="sy-modal" label={t("蔵書の同期")} stopclicks onbackdrop={busy ? null : close} onescape={(e) => {
    e.stopPropagation();
    if (busy) return;
    if (stage === "list") return backFromList();
    if (stage === "replace") stage = "preview";
    else if (stage === "stop" || stage === "preview") stage = "main";
    else close();
    if (stage === "main" || stage === "preview") focusFirst();
  }}>
  <div class="modal-head">
    <h3>{t("蔵書の同期")}</h3>
    <button class="x" aria-label={t("閉じる")} disabled={busy} onclick={close}>×</button>
  </div>
  <div class="modal-body" bind:this={bodyEl}>
    {#if !view}
      <p class="sy-help" role="status">{error ? "" : t("読み込んでいます…")}</p>
    {:else if !view.status.enabled}
      <p class="sy-help">
        {t("この Mac の蔵書（文献・フォルダ・タグ・注釈・ノート・保存した検索）を、同じ置き場を使う他の Mac と同期します。置き場の Library フォルダの中に Mac ごとの変更を書き、他の Mac の変更を取り込みます。PDF は置き場の Library フォルダの中の物だけが他の Mac に出ます。")}
      </p>
      {#if !view.carrel}
        <p class="sy-warn">{t("置き場（OpenCarrel フォルダ）が未設定のため、同期を始められません。")}</p>
        <div class="sy-btns"><button class="sy-primary" onclick={chooseCarrel}>{t("置き場を選ぶ…")}</button></div>
      {:else if stage === "loading"}
        <p class="sy-help" role="status">{t("下見をしています…")}</p>
      {:else if stage === "preview" && pv}
        <div class="sy-box" role="group" aria-label={pv.sync_exists ? t("既にある蔵書に繋ぐ") : t("同期を始める")}>
          <h4>{pv.sync_exists ? t("既にある蔵書に繋ぐ") : t("同期を始める")}</h4>
          <dl class="sy-facts">
            <dt>{t("置き場")}</dt><dd class="sy-path">{view.carrel}</dd>
            <dt>{t("この Mac の文献")}</dt><dd>{pv.local.items}</dd>
            {#each pv.remote as d (d.id)}
              <dt>{t("他の Mac の文献")} ({d.name || d.id.slice(0, 4)})</dt><dd>{d.counted ? `${d.counts.item ?? 0}` : t("件数はまだ分かりません")}</dd>
            {/each}
            {#if pv.sync_exists}
              <dt>{t("同じ DOI / PMID の文献の組")}</dt><dd>{pv.duplicates.length}</dd>
            {/if}
            {#if pv.outside_library !== null}
              <dt>{t("Library フォルダの外にある PDF")}</dt><dd>{pv.outside_library}</dd>
            {/if}
          </dl>
          {#if pv.sync_exists}
            <fieldset class="sy-how" disabled={busy}>
              <legend>{t("繋ぎ方")}</legend>
              <label class="sy-choice">
                <input type="radio" name="sy-how" value="merge" bind:group={how} />
                <span><b>{t("合わせて繋ぐ")}</b><br /><span class="sy-dim">{t("この Mac の蔵書と置き場の蔵書を合わせます。同じ文献が両方にあると 2 件並びます（自動では統合しません）。")}</span></span>
              </label>
              <label class="sy-choice" class:sy-off={!!pv.replace_block}>
                <input type="radio" name="sy-how" value="replace" bind:group={how} disabled={!!pv.replace_block} />
                <span><b>{t("置き換えて繋ぐ")}</b><br /><span class="sy-dim">{t("この Mac の蔵書を外し、置き場の蔵書だけにします。")}</span></span>
              </label>
              {#if replaceWhy}<p class="sy-help sy-why">{replaceWhy}</p>{/if}
            </fieldset>
            {#if pv.duplicates.length}
              <p class="sy-help sy-hint">
                {t("同じ文献が両方にあります（{n} 組）。").replace("{n}", String(pv.duplicates.length))}{#if !pv.replace_block}{t("この Mac の蔵書が置き場の蔵書と同じ物なら「置き換えて繋ぐ」が向いています。")}{/if}
              </p>
            {/if}
          {/if}
          {#if pv.outside_library}
            <p class="sy-help">{t("それらの PDF は他の Mac には出ません（置き場の窓の「既にある PDF をまとめる…」で置き場に入れると出ます）。")}</p>
          {/if}
          {#if !(pv.sync_exists && how === "replace")}
            <p class="sy-help">
              {pv.sync_exists
                ? t("繋ぐ前にこの Mac の蔵書の写しを取ります。同期より前からこの Mac にあった値が他の Mac の値と違うときは他の Mac の値を使い、この Mac の値は「上書きされた変更」として残します。")
                : t("始める前にこの Mac の蔵書の写しを取ります。")}
            </p>
          {/if}
          <div class="sy-btns">
            <button class="sy-primary" disabled={busy} onclick={join}>{!pv.sync_exists ? t("始める") : how === "replace" ? t("置き換えて繋ぐ…") : t("繋ぐ")}</button>
            <button disabled={busy} onclick={() => { stage = "main"; focusFirst(); }}>{t("戻る")}</button>
          </div>
        </div>
      {:else if stage === "replace" && pv}
        <div class="sy-box" role="alertdialog" aria-label={t("この Mac の蔵書を置き換えます")}>
          <h4>{t("この Mac の蔵書を置き換えます")}</h4>
          <ul class="sy-list">
            <li>{t("この Mac の文献 {n} 件と、フォルダ・タグ・注釈・ノート・保存した検索を蔵書から外します。").replace("{n}", String(pv.local.items))}</li>
            <li>{remoteItems === null
              ? t("置き場の蔵書（他の Mac の文献。件数はまだ分かりません）に置き換えます。")
              : t("置き場の蔵書（他の Mac の文献 {n} 件）に置き換えます。").replace("{n}", String(remoteItems))}</li>
            <li>{t("始める前にこの Mac の蔵書の写しを取ります。")}</li>
            <li>{t("PDF のファイルは消しません。置き換えた後にこの Mac の一覧から開ける PDF は、置き場の蔵書の PDF（置き場の Library フォルダの中にある物）だけです。")}</li>
            <li>{t("この Mac の文献を指していた Word の引用と Note のリンクは、置き場の蔵書の同じ文献を指さなくなります（外した文献の識別子が無くなるため）。")}</li>
          </ul>
          <div class="sy-btns">
            <button class="sy-replace-yes" disabled={busy} onclick={enableReplace}>{busy ? t("置き換えています…") : t("置き換えて繋ぐ")}</button>
            <button class="sy-cancel" disabled={busy} onclick={() => { stage = "preview"; focusFirst(); }}>{t("キャンセル")}</button>
          </div>
        </div>
      {:else}
        <p class="sy-help">{t("置き場")}: <span class="sy-path">{view.carrel}</span></p>
        <div class="sy-btns"><button class="sy-primary" onclick={startPreview}>{t("同期を始める…")}</button></div>
      {/if}
    {:else if st && stage === "list"}
      <SyncLists kind={listKind} onback={backFromList} onopen={openItem} onchanged={() => void load()} />
    {:else if st}
      <dl class="sy-facts">
        <dt>{t("状態")}</dt>
        <dd>
          {#if !st.reachable}{t("置き場が見えないので待っています")}{:else if st.stopped}{t("止まっています")}{:else}{t("同期しています")}{/if}
          {#if st.stopped}<br /><span class="sy-dim">{st.stopped}</span>{/if}
        </dd>
        <dt>{t("置き場")}</dt><dd class="sy-path">{view.carrel ?? ""}</dd>
        <dt>{t("最後に揃った時刻")}</dt><dd>{when(st.last_ok_at)}</dd>
      </dl>
      <div class="sy-box" role="group" aria-label={t("繋がっている Mac")}>
        <h4>{t("繋がっている Mac")}</h4>
        {#if others.length === 0}
          <p class="sy-help">{st.devices_visible ? t("まだ他の Mac はありません。") : t("置き場の Mac の一覧が読めません。")}</p>
        {:else}
          <ul class="sy-macs">
            {#each others as d (d.id)}
              <li>
                <span>{d.name || d.id.slice(0, 4)}</span>
                <span class="sy-dim">{t("最後の更新")}: {when(d.updated_at)}</span>
                {#if d.sleeping}<span class="sy-tag">{t("眠っています")}</span>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
      <dl class="sy-facts">
        <dt>{t("届いていない PDF")}</dt><dd>{st.missing_pdfs}</dd>
        <dt>{t("保留（時計がずれている Mac）")}</dt><dd>{st.held}{#if st.held}<span class="sy-dim">{` (${heldNames})`}</span>{/if}</dd>
        <dt>{t("上書きされた変更")}</dt>
        <dd>{st.conflicts}{#if st.conflicts}<button class="sy-open" data-list="conflicts" disabled={busy} onclick={(e) => openList("conflicts", e)}>{t("見る…")}</button>{/if}</dd>
        <dt>{t("重複の候補")}</dt>
        <dd>{st.duplicates}{#if st.duplicates}<button class="sy-open" data-list="dups" disabled={busy} onclick={(e) => openList("dups", e)}>{t("見る…")}</button>{/if}</dd>
        <dt>{t("飛ばした行")}</dt><dd>{st.skipped}</dd>
        <dt>{t("止まった物")}</dt>
        <dd>{st.stuck + st.quarantined}{#if st.stuck + st.quarantined + st.skipped}<button class="sy-open" data-list="stopped" disabled={busy} onclick={(e) => openList("stopped", e)}>{t("見る…")}</button>{/if}</dd>
      </dl>
      {#if firstRun}
        <p class="sy-warn sy-first" role="status">{t("同期は始めましたが、最初の取り込みはまだ済んでいません。")} {firstRun.reason ?? firstRun.state}</p>
      {/if}
      {#if replacedBackup}
        <p class="sy-help sy-replaced" role="status">{t("置き換える前の蔵書の写し")}: <span class="sy-path">{replacedBackup}</span>{t("（アプリのデータのフォルダの中）")}</p>
      {/if}
      {#if st.clock_ahead_ms > 0}<p class="sy-warn">{t("この Mac の時計が他の Mac より進んでいます。")}</p>{/if}
      {#if stage === "stop"}
        <div class="sy-box" role="alertdialog" aria-label={t("同期をやめる")}>
          <p>{t("この Mac の同期をやめます。置き場のファイルとこの Mac の控えは消しません（他の Mac の同期は続きます）。もう一度始めると、やめていた間のこの Mac の変更も出します。")}</p>
          <div class="sy-btns">
            <button class="sy-stop-yes" disabled={busy} onclick={disable}>{t("やめる")}</button>
            <button class="sy-cancel" disabled={busy} onclick={() => { stage = "main"; focusFirst(); }}>{t("キャンセル")}</button>
          </div>
        </div>
      {:else}
        <div class="sy-btns">
          <button class="sy-primary" disabled={busy} onclick={runNow}>{busy ? t("同期しています…") : t("今すぐ同期")}</button>
        </div>
        {#if ranText}<p class="sy-help" role="status">{ranText}</p>{/if}
      {/if}
    {/if}
    {#if replaceStopped}<p class="sy-warn sy-stopped" role="alert">{replaceStopped}</p>{/if}
    {#if error}<p class="sy-warn">{error}</p>{/if}
  </div>
  <div class="modal-foot">
    {#if st?.enabled && stage !== "stop" && stage !== "list"}
      <button class="sy-stop" disabled={busy} onclick={() => { stage = "stop"; focusFirst(); }}>{t("同期をやめる…")}</button>
    {/if}
    <button disabled={busy} onclick={close}>{t("閉じる")}</button>
  </div>
</Modal>

<style>
  :global(.modal.sy-modal) { width: min(560px, 94vw); }
  .sy-help { font-size: 12px; line-height: 1.55; color: var(--dim); margin: 0; }
  .sy-warn { color: var(--danger); font-size: 12px; line-height: 1.5; margin: 0; white-space: pre-wrap; }
  .sy-path { overflow-wrap: anywhere; }
  .sy-dim { color: var(--dim); font-size: 12px; }
  .sy-box { border: 1px solid var(--border); border-radius: 6px; padding: 8px 10px; display: flex; flex-direction: column; gap: 8px; font-size: 12px; line-height: 1.5; }
  .sy-box h4 { margin: 0; font-size: 13px; }
  .sy-box p { margin: 0; }
  .sy-facts { display: grid; grid-template-columns: max-content 1fr; gap: 3px 14px; margin: 0; font-size: 12px; }
  .sy-facts dt { color: var(--dim); }
  .sy-facts dd { margin: 0; }
  .sy-macs { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
  .sy-macs li { display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap; }
  .sy-tag { font-size: 11px; padding: 1px 6px; border-radius: 4px; background: var(--accent-soft); color: var(--dim); }
  .sy-btns { display: flex; gap: 8px; justify-content: flex-end; }
  .sy-btns button { border: 1px solid var(--border); border-radius: 6px; padding: 4px 12px; background: var(--bg); }
  .sy-primary { font-weight: 600; }
  .sy-stop-yes, .sy-replace-yes { color: var(--danger); }
  .sy-how { border: 0; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 6px; }
  .sy-how legend { padding: 0; margin-bottom: 4px; color: var(--dim); }
  .sy-choice { display: flex; gap: 8px; align-items: flex-start; }
  .sy-choice input { margin-top: 3px; }
  .sy-off { opacity: 0.55; }
  .sy-list { margin: 0; padding-left: 18px; display: flex; flex-direction: column; gap: 4px; }
  .modal-foot .sy-stop { margin-right: auto; }
  .sy-open { margin-left: 10px; border: 1px solid var(--border); border-radius: 6px; padding: 0 8px; background: var(--bg); font-size: 11px; }
</style>
