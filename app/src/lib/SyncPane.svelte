<script lang="ts">
  /* 保存先と同期の窓（StorageModal）の「同期・共有」タブ（core dbsync）。殻が題・タブ・覆い・閉じた後の焦点の戻りを持ち、ここは本文
     （.modal-body）と足（.modal-foot）だけ。入口 = 殻のタブ・ヘッダーの「読むだけ」「繋ぎ直しが必要」の印（openSync）。
     切: 何が起きるかの説明 →「同期を始める…」= 下見（手元と置き場の各 Mac の件数・同じ DOI / PMID の組・Library/ の外の添付）→ 確かめて始める。
     置き場に既に蔵書があるときは繋ぎ方を選ぶ: 合わせて繋ぐ（既定）/ 置き換えて繋ぐ（この Mac の蔵書を外す = もう 1 段の確かめ・
     その段の焦点はキャンセル）。置き換えを選べない DB（一度同期した・置き場に他の Mac が無い）は選べず、理由を 1 行出す。
     置き場に既に蔵書があるときは、この Mac でできることも選ぶ: 読み書き（既定）/ 読むだけ（置き場に何も書かない・この Mac では
     蔵書を変えられない = 共有された蔵書を見るとき）。置き場の履歴が別の Mac で畳まれていて、この Mac が前に同期していたなら
     繋ぎ直すだけを出す（確かめの段 = 焦点はキャンセル）。
     置き場が未設定なら始められない（[保存先を選ぶ…] = 保存先タブの候補を選ぶ段へ = onpick）。
     入: 状態（最後に揃った時刻・繋ぎ方・この Mac の名前・繋がっている Mac・件数・止まっている理由）・今すぐ同期・繋ぎ方を変える・
     名前を変える・共有用に履歴を畳む（確かめてから）・繋ぎ直す（履歴が畳まれて止まったとき・確かめてから）・同期をやめる（確かめてから）。
     件数の横の「見る…」で一覧（SyncLists = 重複の候補・上書きされた変更・止まった物）に置き換わる。Esc と「戻る」で状態へ戻り、
     開いたボタンへ焦点を戻す。
     開くたびに状態を取り直し、閉じる前に頼んだ応答（下見・状態）は捨てる（開き直した窓に古い下見を出さない）。様子の読み直し（10 秒ごと）は
     このタブが出ている間だけ。サブ段階（下見・確かめ・一覧・名前の欄）は本文を全部使い、殻はタブの列を隠す（atMain）。Esc は殻から escape()。
     置き場が見えない間もエラーの窓や toast は出さない（この窓にだけ理由が出る）。
     class は sy- 接頭辞（app.css は単一グローバル）。タブが出たら明示の focus()（WKWebView は autofocus が効かない場面がある） */
  import { i18n, t } from "./i18n.svelte";
  import { COMPACT_WRITE_REFUSED, syncApi, type SyncCycle, type SyncPreview, type SyncReplaced, type SyncView } from "./api";
  import { app, closeStorage, reveal, toast } from "./state.svelte";
  import SyncLists from "./SyncLists.svelte";
  import { errText } from "./err";

  let {
    open,
    active,
    onpick,
    busy = $bindable(false),
    atMain = $bindable(true),
  }: {
    /** 窓が開いているか */
    open: boolean;
    /** このタブが出ているか（出ている間だけ読む・読み直す） */
    active: boolean;
    /** 保存先タブの候補を選ぶ段を開く（OpenCarrel フォルダが未設定のとき） */
    onpick: () => void;
    /** 同期の操作の最中（殻は閉じない） */
    busy?: boolean;
    /** 主の段にいて busy でない（殻がタブの列を出す） */
    atMain?: boolean;
  } = $props();

  let view = $state<SyncView | null>(null);
  let stage = $state<"main" | "loading" | "preview" | "replace" | "stop" | "list" | "compact" | "rejoin">("main");
  /** 繋ぎ方（既にある蔵書に繋ぐとき）。既定は合わせる */
  let how = $state<"merge" | "replace">("merge");
  /** この Mac でできること（既にある蔵書に繋ぐとき）。既定は読み書き */
  let access = $state<"rw" | "ro">("rw");
  /** 名前を変える欄（開いている間だけ値を持つ） */
  let naming = $state(false);
  let nameDraft = $state("");
  /** 繋ぎ直す・畳むの段から戻る先 */
  let backTo: "main" | "preview" = "main";
  /** 繋ぎ直すと置き場に入らなくなる変更のある物の数（確かめの段を開くたびに数える。null = 数えている / 数えられない） */
  let rejoinUnsent = $state<number | null>(null);
  let rejoinCountErr = $state("");
  /** 一覧の種類（stage = "list" のとき） */
  let listKind = $state<"dups" | "conflicts" | "stopped">("conflicts");
  /** 一覧を開いたボタン（戻ったら焦点を戻す） */
  let listOpener: HTMLElement | null = null;
  /** 開いた回の世代（閉じる・開き直すで進む = 前の回に頼んだ応答を捨てる） */
  let gen = 0;
  let pv = $state<SyncPreview | null>(null);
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
  let timer: ReturnType<typeof setInterval> | null = null;

  const st = $derived(view?.status ?? null);

  $effect(() => {
    atMain = stage === "main" && !naming && !busy;
  });

  /** タブの中の最初の焦点（主のボタン → 無ければ最初のボタン。やめるの確かめでは「キャンセル」= Enter でやめない） */
  export function focusFirst() {
    queueMicrotask(() => {
      if (!active) return;
      const q = (sel: string) => bodyEl?.querySelector<HTMLButtonElement>(sel);
      (stage === "stop" || stage === "replace" || stage === "compact" || stage === "rejoin" ? q("button.sy-cancel:not(:disabled)") : (q("button.sy-primary:not(:disabled)") ?? q("button:not(:disabled)")))?.focus();
    });
  }

  async function load() {
    const g = gen;
    try {
      const v = await syncApi.status();
      if (g !== gen) return;
      view = v;
      app.readonly = v.status.enabled && v.status.readonly ? (v.status.epoch_moved ? "epoch" : "readonly") : null;
      error = "";
    } catch (e) {
      if (g === gen) error = errText(e, 300);
    }
  }

  // 開いた回ごとに段と回の中の文を戻す（前の回に頼んだ応答は gen で捨てる）
  $effect(() => {
    if (!open) return;
    gen++;
    stage = "main";
    pv = null;
    how = "merge";
    access = "rw";
    naming = false;
    replacedBackup = null;
    replaceStopped = "";
    firstRun = null;
    ran = null;
    view = null;
    error = "";
    return () => {
      gen++;
    };
  });

  // タブが出たら状態を読み、出ている間は読み直す（常駐の周期の結果が出る）
  $effect(() => {
    if (!open || !active) return;
    void load().then(focusFirst);
    timer = setInterval(() => {
      if (!busy && stage === "main") void load();
    }, 10_000);
    return () => {
      if (timer) clearInterval(timer);
      timer = null;
    };
  });

  /** 閉じる（同期の操作の最中は閉じない = 結果を窓に出してから） */
  function close() {
    if (!busy) closeStorage();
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
      access = "rw";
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
    closeStorage();
    queueMicrotask(() => void reveal(key));
  }

  async function enable() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await syncApi.enable(!!pv?.sync_exists && access === "ro");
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
      const r = await syncApi.enableReplace(access === "ro");
      stage = "main";
      pv = null;
      how = "merge";
      if (afterReplace(r)) {
        await load();
        focusFirst();
        return;
      }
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

  /** 置き換えた・繋ぎ直した結果を窓に写す。外した後で止まった（同期は始まっていない）なら true */
  function afterReplace(r: SyncReplaced): boolean {
    if (r.stopped) {
      // 外した後で止まった = 蔵書は空・同期は切。何が起きたか・写し・繋ぎ直し方・元の理由を窓に出す
      replaceStopped = [
        t("この Mac の蔵書を外した後で止まりました。同期は始まっていません。この Mac の蔵書は今は空です。"),
        r.backup ? `${t("置き換える前の蔵書の写し")}: ${r.backup}${t("（アプリのデータのフォルダの中）")}` : "",
        t("もう一度「同期を始める…」から繋げます。"),
        `${t("理由")}: ${r.stopped}`,
      ].filter(Boolean).join("\n");
      return true;
    }
    replacedBackup = r.backup;
    firstRun = r.run && r.run.outcome !== "ok" ? r.run : null;
    return false;
  }

  /** 繋ぎ直す（確かめの段から）。core が写し → 外す → 同じ繋ぎ方で入、包みが続けて 1 回取り込む */
  async function rejoin() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      const r = await syncApi.rejoin();
      stage = "main";
      pv = null;
      const stopped = afterReplace(r);
      await load();
      if (!stopped) toast(`✓ ${t("繋ぎ直しました")}`);
      focusFirst();
    } catch (e) {
      const why = errText(e, 300);
      stage = "main";
      pv = null;
      await load();
      error = why;
      focusFirst();
    } finally {
      busy = false;
    }
  }

  /** 繋ぎ方を変える（読むだけ / 読み書き） */
  async function setMode(ro: boolean) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await syncApi.setReadonly(ro);
      await load();
      toast(`✓ ${ro ? t("読むだけで繋ぎます") : t("読み書きで繋ぎます")}`);
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  /** 共有用に履歴を畳む（確かめの段から）。ゴミ箱の物は完全に削除してから（確かめの段に件数を出している） */
  async function compact() {
    if (busy || !st) return;
    busy = true;
    error = "";
    try {
      const r = await syncApi.compact(st.trash > 0);
      stage = "main";
      await load();
      toast(`✓ ${t("履歴を畳みました")}${r.backup ? ` (${t("畳む前の蔵書の写し")}: ${r.backup})` : ""}`);
      if (r.leftovers.length) error = `${t("OpenCarrel フォルダから消せずに残ったファイルがあります")}: ${r.leftovers.join(", ")}`;
      focusFirst();
    } catch (e) {
      const s = String(e);
      error = s.startsWith(COMPACT_WRITE_REFUSED)
        ? t("OpenCarrel フォルダが書き込みを拒んだため、履歴を畳めませんでした（{e}）。このフォルダに書き込めるようにしてから、もう一度畳んでください").replace("{e}", s.slice(COMPACT_WRITE_REFUSED.length))
        : errText(e, 300);
    } finally {
      busy = false;
    }
  }

  function startNaming() {
    nameDraft = st?.device_name_custom ? st.device_name : "";
    naming = true;
    queueMicrotask(() => bodyEl?.querySelector<HTMLInputElement>("input.sy-name")?.focus());
  }

  async function saveName() {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await syncApi.setName(nameDraft.trim() || null);
      naming = false;
      await load();
    } catch (e) {
      error = errText(e, 300);
    } finally {
      busy = false;
    }
  }

  function ask(s: "compact" | "rejoin") {
    backTo = stage === "preview" ? "preview" : "main";
    stage = s;
    focusFirst();
    if (s === "rejoin") void countUnsent();
  }

  /** 繋ぎ直す前に、置き場に入らなくなる変更の数を数える（何も書かない） */
  async function countUnsent() {
    const g = gen;
    rejoinUnsent = null;
    rejoinCountErr = "";
    try {
      const r = await syncApi.rejoinPreview();
      if (g === gen && stage === "rejoin") rejoinUnsent = r.unsent;
    } catch (e) {
      if (g === gen && stage === "rejoin") rejoinCountErr = errText(e, 200);
    }
  }

  /** 下見の主のボタン: 合わせる = すぐ繋ぐ / 置き換える = 確かめの段へ */
  function join() {
    if (pv?.rejoin_needed) return ask("rejoin");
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

  /** Esc（殻から）: 扱ったら true（busy の間は何もしない・一覧 / 名前の欄 / 確かめ / 下見 → 一つ前の段）。主の段は false = 殻が閉じる */
  export function escape(): boolean {
    if (busy) return true;
    if (stage === "list") {
      backFromList();
      return true;
    }
    if (naming) {
      naming = false;
      return true;
    }
    if (stage === "main" || stage === "loading") return false; // 下見の最中は閉じる（開き直すと取り直す）
    if (stage === "compact" || stage === "rejoin") stage = backTo;
    else if (stage === "replace") stage = "preview";
    else stage = "main"; // stop・preview
    if (stage === "main" || stage === "preview") focusFirst();
    return true;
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
      case "no_other_mac": return t("OpenCarrel フォルダに他の Mac の蔵書が無いため、置き換えられません。");
      case "remote_unknown": return t("OpenCarrel フォルダの蔵書の件数を確かめられない（または 0 件の）ため、置き換えられません。");
      case "enabled": return t("この Mac は既に同期しています。");
      case "no_library": return t("OpenCarrel フォルダが見えないため、置き換えられません。");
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

  <div class="modal-body" bind:this={bodyEl}>
    {#if !view}
      <p class="sy-help" role="status">{error ? "" : t("読み込んでいます…")}</p>
    {:else if stage === "rejoin"}
      <div class="sy-box" role="alertdialog" aria-label={t("繋ぎ直す")}>
        <h4>{t("繋ぎ直す")}</h4>
        <ul class="sy-list">
          <li>{t("OpenCarrel フォルダの同期の履歴は別の Mac で畳まれています。この Mac の同期の控えを捨て、この Mac の蔵書をこのフォルダの蔵書に置き換えます。")}</li>
          <li>{t("繋ぐ前にこの Mac の蔵書の写しを取ります。")}</li>
          <li>{t("PDF のファイルは消しません。繋ぎ方（読むだけ / 読み書き）と、この Mac の名前はそのままです。")}</li>
          <li class:sy-lose={!!rejoinUnsent}>
            {#if rejoinCountErr}
              {t("OpenCarrel フォルダに出していない変更の数を数えられません")}: {rejoinCountErr}
            {:else if rejoinUnsent === null}
              {t("OpenCarrel フォルダに出していない変更を数えています…")}
            {:else if rejoinUnsent === 0}
              {t("この Mac がまだ OpenCarrel フォルダに出していない変更はありません。")}
            {:else}
              <b>{t("この Mac がまだ OpenCarrel フォルダに出していない変更（{n} 件の文献・ノートなど）は、このフォルダの蔵書に入りません。").replace("{n}", String(rejoinUnsent))}</b>
              {t("繋ぐ前に取る蔵書の写し（アプリのデータのフォルダの中）にだけ残ります。繋いだ後に写しのファイル名を出します。")}
            {/if}
          </li>
          <li>{t("OpenCarrel フォルダに出した後、畳んだ Mac に届く前だった変更は数えられません（それもこのフォルダの蔵書には入らず、写しにだけ残ります）。")}</li>
        </ul>
        <div class="sy-btns">
          <button class="sy-replace-yes" disabled={busy} onclick={rejoin}>{busy ? t("繋ぎ直しています…") : t("繋ぎ直す")}</button>
          <button class="sy-cancel" disabled={busy} onclick={() => { stage = backTo; focusFirst(); }}>{t("キャンセル")}</button>
        </div>
      </div>
    {:else if !view.status.enabled}
      <p class="sy-help">
        {t("この Mac の蔵書（文献・フォルダ・タグ・注釈・ノート・保存した検索）を、同じ OpenCarrel フォルダを使う他の Mac と同期します。このフォルダの Library フォルダの中に Mac ごとの変更を書き、他の Mac の変更を取り込みます。PDF は Library フォルダの中の物だけが他の Mac に出ます。")}
      </p>
      {#if !view.carrel}
        <p class="sy-warn">{t("OpenCarrel フォルダが未設定のため、同期を始められません。")}</p>
        <div class="sy-btns"><button class="sy-primary" onclick={onpick}>{t("保存先を選ぶ…")}</button></div>
      {:else if stage === "loading"}
        <p class="sy-help" role="status">{t("下見をしています…")}</p>
      {:else if stage === "preview" && pv && pv.rejoin_needed}
        <div class="sy-box" role="group" aria-label={t("繋ぎ直す")}>
          <h4>{t("繋ぎ直す")}</h4>
          <p>{t("OpenCarrel フォルダの同期の履歴が別の Mac で畳まれました。この Mac は前にこのフォルダと同期していたため、繋ぎ直すと続けられます（この Mac の蔵書はこのフォルダの蔵書に置き換わります）。")}</p>
          <div class="sy-btns">
            <button class="sy-primary" disabled={busy} onclick={() => ask("rejoin")}>{t("繋ぎ直す…")}</button>
            <button disabled={busy} onclick={() => { stage = "main"; focusFirst(); }}>{t("戻る")}</button>
          </div>
        </div>
      {:else if stage === "preview" && pv}
        <div class="sy-box" role="group" aria-label={pv.sync_exists ? t("既にある蔵書に繋ぐ") : t("同期を始める")}>
          <h4>{pv.sync_exists ? t("既にある蔵書に繋ぐ") : t("同期を始める")}</h4>
          <dl class="sy-facts">
            <dt>{t("OpenCarrel フォルダ")}</dt><dd class="sy-path">{view.carrel}</dd>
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
                <span><b>{t("合わせて繋ぐ")}</b><br /><span class="sy-dim">{t("この Mac の蔵書と OpenCarrel フォルダの蔵書を合わせます。同じ文献が両方にあると 2 件並びます（自動では統合しません）。")}</span></span>
              </label>
              <label class="sy-choice" class:sy-off={!!pv.replace_block}>
                <input type="radio" name="sy-how" value="replace" bind:group={how} disabled={!!pv.replace_block} />
                <span><b>{t("置き換えて繋ぐ")}</b><br /><span class="sy-dim">{t("この Mac の蔵書を外し、OpenCarrel フォルダの蔵書だけにします。")}</span></span>
              </label>
              {#if replaceWhy}<p class="sy-help sy-why">{replaceWhy}</p>{/if}
            </fieldset>
            <fieldset class="sy-how" disabled={busy}>
              <legend>{t("この Mac でできること")}</legend>
              <label class="sy-choice">
                <input type="radio" name="sy-access" value="rw" bind:group={access} />
                <span><b>{t("読み書き")}</b><br /><span class="sy-dim">{t("この Mac でも文献を足したり直したりでき、変更を OpenCarrel フォルダに書きます。")}</span></span>
              </label>
              <label class="sy-choice" class:sy-off={!pv.format_ok}>
                <input type="radio" name="sy-access" value="ro" bind:group={access} disabled={!pv.format_ok} />
                <span><b>{t("読むだけ")}</b><br /><span class="sy-dim">{t("OpenCarrel フォルダに何も書きません。この Mac では蔵書を変えられません（共有された蔵書を見るとき・書き込めない共有フォルダのとき）。後で読み書きに変えられます。")}</span></span>
              </label>
            </fieldset>
            {#if pv.duplicates.length}
              <p class="sy-help sy-hint">
                {t("同じ文献が両方にあります（{n} 組）。").replace("{n}", String(pv.duplicates.length))}{#if !pv.replace_block}{t("この Mac の蔵書が OpenCarrel フォルダの蔵書と同じ物なら「置き換えて繋ぐ」が向いています。")}{/if}
              </p>
            {/if}
          {/if}
          {#if pv.outside_library}
            <p class="sy-help">{t("それらの PDF は他の Mac には出ません（保存先タブの「既にある PDF をまとめる…」で OpenCarrel フォルダに入れると出ます）。")}</p>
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
              ? t("OpenCarrel フォルダの蔵書（他の Mac の文献。件数はまだ分かりません）に置き換えます。")
              : t("OpenCarrel フォルダの蔵書（他の Mac の文献 {n} 件）に置き換えます。").replace("{n}", String(remoteItems))}</li>
            <li>{t("始める前にこの Mac の蔵書の写しを取ります。")}</li>
            <li>{t("PDF のファイルは消しません。置き換えた後にこの Mac の一覧から開ける PDF は、OpenCarrel フォルダの蔵書の PDF（このフォルダの Library フォルダの中にある物）だけです。")}</li>
            <li>{t("この Mac の文献を指していた Word の引用と Note のリンクは、OpenCarrel フォルダの蔵書の同じ文献を指さなくなります（外した文献の識別子が無くなるため）。")}</li>
          </ul>
          <div class="sy-btns">
            <button class="sy-replace-yes" disabled={busy} onclick={enableReplace}>{busy ? t("置き換えています…") : t("置き換えて繋ぐ")}</button>
            <button class="sy-cancel" disabled={busy} onclick={() => { stage = "preview"; focusFirst(); }}>{t("キャンセル")}</button>
          </div>
        </div>
      {:else}
        <p class="sy-help">{t("OpenCarrel フォルダ")}: <span class="sy-path">{view.carrel}</span></p>
        <div class="sy-btns"><button class="sy-primary" onclick={startPreview}>{t("同期を始める…")}</button></div>
      {/if}
    {:else if st && stage === "list"}
      <SyncLists kind={listKind} onback={backFromList} onopen={openItem} onchanged={() => void load()} />
    {:else if st}
      <dl class="sy-facts">
        <dt>{t("状態")}</dt>
        <dd>
          {#if !st.reachable}{t("OpenCarrel フォルダが見えないので待っています")}{:else if st.stopped}{t("止まっています")}{:else}{t("同期しています")}{/if}
          {#if st.stopped}<br /><span class="sy-dim">{st.stopped}</span>{/if}
        </dd>
        <dt>{t("OpenCarrel フォルダ")}</dt><dd class="sy-path">{view.carrel ?? ""}</dd>
        <dt>{t("最後に揃った時刻")}</dt><dd>{when(st.last_ok_at)}</dd>
        <dt>{t("繋ぎ方")}</dt>
        <dd>
          {(st.epoch_moved ? st.readonly_chosen : st.readonly) ? t("読むだけ") : t("読み書き")}
          {#if !st.epoch_moved}
            {#if st.readonly_chosen}
              <button class="sy-open sy-mode" disabled={busy} onclick={() => setMode(false)}>{t("読み書きにする")}</button>
            {:else if !st.readonly}
              <button class="sy-open sy-mode" disabled={busy} onclick={() => setMode(true)}>{t("読むだけにする")}</button>
            {/if}
          {/if}
          {#if st.epoch_moved}
            <br /><span class="sy-dim">{t("繋ぎ直すまで、この Mac では蔵書を変えられません。")}</span>
          {:else if st.readonly}
            <br /><span class="sy-dim">{st.readonly_why ?? (st.readonly_format && !st.readonly_chosen
              ? t("OpenCarrel フォルダの同期の形式が新しい版のため読むだけです。アプリを新しくすると読み書きできます。")
              : t("この Mac では文献の追加・編集・削除はできません。OpenCarrel フォルダには何も書きません。"))}</span>
          {/if}
        </dd>
        <dt>{t("この Mac の名前")}</dt>
        <dd>
          {#if naming}
            <span class="sy-naming">
              <input class="sy-name" maxlength="40" placeholder={t("空にすると既定の名前")} aria-label={t("この Mac の名前")} bind:value={nameDraft}
                onkeydown={(e) => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); void saveName(); } }} />
              <button class="sy-open" disabled={busy} onclick={saveName}>{t("保存")}</button>
              <button class="sy-open" disabled={busy} onclick={() => (naming = false)}>{t("キャンセル")}</button>
            </span>
          {:else}
            {st.device_name}{#if !st.device_name_custom}<span class="sy-dim"> ({t("既定")})</span>{/if}
            <button class="sy-open" disabled={busy} onclick={startNaming}>{t("変える…")}</button>
            <br /><span class="sy-dim">{t("この OpenCarrel フォルダを使う他の Mac（共有の相手を含む）に見える名前です。この Mac のホスト名やユーザー名は書きません。")}</span>
          {/if}
        </dd>
      </dl>
      {#if st.epoch_moved}
        <div class="sy-box sy-epoch" role="group" aria-label={t("繋ぎ直す")}>
          <p>{t("OpenCarrel フォルダの同期の履歴が別の Mac で畳まれました。繋ぎ直すまで、この Mac は同期しません。")}</p>
          <div class="sy-btns"><button class="sy-primary" disabled={busy} onclick={() => ask("rejoin")}>{t("繋ぎ直す…")}</button></div>
        </div>
      {/if}
      <div class="sy-box" role="group" aria-label={t("繋がっている Mac")}>
        <h4>{t("繋がっている Mac")}</h4>
        {#if others.length === 0}
          <p class="sy-help">{st.devices_visible ? t("まだ他の Mac はありません。") : t("OpenCarrel フォルダの Mac の一覧が読めません。")}</p>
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
      {#if stage === "compact"}
        <div class="sy-box" role="alertdialog" aria-label={t("共有用に履歴を畳む")}>
          <h4>{t("共有用に履歴を畳む")}</h4>
          <ul class="sy-list">
            <li>{t("OpenCarrel フォルダの同期の履歴（消したメモ・注釈、上書きされた値、削除した文献の跡、上書きされた変更の記録）をこのフォルダから消し、今の蔵書だけを書き直します。共有する前に、見せたくない昔の値をこのフォルダに残さないための操作です。")}</li>
            {#if st.trash > 0}
              <li><b>{t("ゴミ箱の {n} 件（文献・フォルダ）を完全に削除します。").replace("{n}", String(st.trash))}</b></li>
            {/if}
            <li>{t("この OpenCarrel フォルダを使う他の Mac は止まり、それぞれで「繋ぎ直す」まで同期しません（繋ぎ直すと、その Mac の蔵書はこのフォルダの蔵書に置き換わります）。古い版のアプリでは読むだけになります。")}</li>
            <li><b>{t("他の Mac がまだ OpenCarrel フォルダに出していない変更は入りません。他の Mac で「揃った」と出ていても、その変更がこの Mac に届くまで少しかかることがあります。他の Mac を同期させ、その変更がこの Mac に入ったのを確かめてから畳んでください。")}</b></li>
            <li>{t("畳む前にこの Mac の蔵書の写しを取ります。OpenCarrel フォルダの PDF と、本棚・Note のフォルダは変えません。")}</li>
          </ul>
          <div class="sy-btns">
            <button class="sy-replace-yes" disabled={busy} onclick={compact}>{busy ? t("畳んでいます…") : t("畳む")}</button>
            <button class="sy-cancel" disabled={busy} onclick={() => { stage = "main"; focusFirst(); }}>{t("キャンセル")}</button>
          </div>
        </div>
      {:else if stage === "stop"}
        <div class="sy-box" role="alertdialog" aria-label={t("同期をやめる")}>
          <p>{t("この Mac の同期をやめます。OpenCarrel フォルダのファイルとこの Mac の控えは消しません（他の Mac の同期は続きます）。もう一度始めると、やめていた間のこの Mac の変更も出します。")}</p>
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
    {#if st?.enabled && stage === "main"}
      <button class="sy-stop" disabled={busy} onclick={() => { stage = "stop"; focusFirst(); }}>{t("同期をやめる…")}</button>
      {#if !st.readonly && !st.epoch_moved && st.reachable}
        <button class="sy-compact" disabled={busy} onclick={() => ask("compact")}>{t("共有用に履歴を畳む…")}</button>
      {/if}
    {/if}
    <button disabled={busy} onclick={close}>{t("閉じる")}</button>
  </div>

<style>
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
  .sy-lose { color: var(--danger); }
  .sy-naming { display: inline-flex; gap: 6px; align-items: center; }
  .sy-name { width: 14em; font-size: 12px; padding: 1px 6px; }
  .sy-naming .sy-open { margin-left: 0; }
  .sy-open { margin-left: 10px; border: 1px solid var(--border); border-radius: 6px; padding: 0 8px; background: var(--bg); font-size: 11px; }
</style>
