/* 呼び手が catch しない reject（onclick から呼ぶ IPC・onMount の読込など）と、CSP（tauri.conf.json の app.security.csp）が
   止めた読み込み・実行を握りつぶさず toast へ。main.ts が起動時に 1 回ずつ呼ぶ。console への既定の出力（preventDefault しない）は残す */
import { toast } from "./state.svelte";
import { t } from "./i18n.svelte";
import { errText } from "./err";

/** 意図的な中断の reject（toast に出さない）: pdf.js の描画取消（RenderingCancelledException = PdfViewer の
    invalidateAll / 解放 / unmount）・ストリーム中断（AbortException。worker 終了の "Worker was terminated." もこの型）・
    unmount の loadingTask.destroy による文書の破棄（pdfjs-dist 6.1.200 の文言: 読込中の getDocument が
    "Worker was destroyed" / "Loading aborted"・破棄の後に届いた getPage の応答が "Transport destroyed"）・
    AbortController（AbortError） */
export function intentionalAbort(r: unknown): boolean {
  const name = (r as { name?: unknown } | null)?.name;
  if (name === "RenderingCancelledException" || name === "AbortException" || name === "AbortError") return true;
  return r instanceof Error && /^(Worker was (destroyed|terminated)|Loading aborted|Transport destroyed)/.test(r.message);
}

export function toastUnhandledRejections() {
  window.addEventListener("unhandledrejection", (e) => {
    if (intentionalAbort(e.reason)) return;
    toast(`✗ ${t("処理に失敗しました")}: ${errText(e.reason, 200)}`);
  });
}

/** CSP の違反の toast の鍵（指定 + 止めた物）。止めた物 = URL なら scheme だけ（パスを画面に出さない）・inline / eval はそのまま */
export function cspViolationKey(e: { effectiveDirective: string; blockedURI: string }): string {
  const b = e.blockedURI;
  const what = /^[a-z][a-z0-9+.-]*:/i.test(b) ? b.slice(0, b.indexOf(":") + 1) : b || "?";
  return `${e.effectiveDirective} ${what}`;
}

/** CSP が止めた物を toast へ（同じ鍵は起動の間に 1 回だけ）。詳細（URL の全体・場所）は console へ */
export function toastCspViolations() {
  const seen = new Set<string>();
  document.addEventListener(
    "securitypolicyviolation",
    (e) => {
      console.warn("CSP", e.effectiveDirective, e.blockedURI, `${e.sourceFile}:${e.lineNumber}`);
      const key = cspViolationKey(e);
      if (seen.has(key)) return;
      seen.add(key);
      toast(`✗ ${t("安全のための制限で読み込みを止めました")}: ${key}`);
    },
    true,
  );
}
