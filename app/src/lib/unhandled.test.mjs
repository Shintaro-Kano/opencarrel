/* CSP の違反の toast（node app/src/lib/unhandled.test.mjs・lib/unhandled.ts + jsdom）。確かめること:
   ① 鍵 = 指定 + 止めた物。URL は scheme だけ（パス・host・query を画面に出さない）・inline / eval はそのまま・空は ?
   ② toastCspViolations: securitypolicyviolation で toast・同じ鍵は起動の間に 1 回だけ（別の鍵は出す）・toast にパスが入らない
   ③ 起動の経路: main.ts が unhandled から import し、mount の前に最上位で 1 回呼ぶ（app.test の main.ts の読む順序と同じ型 = 文字列で見る） */
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { setupHarness } from "./wiki/test-harness.mjs";

setupHarness({ fakes: { "@tauri-apps/plugin-dialog": "export const open = async () => null; export const save = async () => null;" } });
const { cspViolationKey, toastCspViolations } = await import("./unhandled.ts");
const { app } = await import("./state.svelte.ts");
let tests = 0;

// ①
{
  const k = (effectiveDirective, blockedURI) => cspViolationKey({ effectiveDirective, blockedURI });
  assert.equal(k("img-src", "asset://localhost//Users/u/vault/secret%20name.png"), "img-src asset:");
  assert.equal(k("connect-src", "https://evil.example/path?q=/Users/u"), "connect-src https:");
  assert.equal(k("frame-src", "blob:tauri://localhost/0b6ec1d4-9852-4c87-88d6-1544c5ff5b7d"), "frame-src blob:");
  assert.equal(k("script-src-elem", "inline"), "script-src-elem inline");
  assert.equal(k("script-src", "eval"), "script-src eval");
  assert.equal(k("font-src", ""), "font-src ?");
  for (const s of ["/Users/u", "evil.example", "localhost", "secret"]) {
    assert.ok(![k("img-src", "asset://localhost//Users/u/vault/secret.png"), k("connect-src", "https://evil.example/x")].some((x) => x.includes(s)), s);
  }
  tests++;
}

// ②
{
  toastCspViolations();
  const fire = (effectiveDirective, blockedURI) => {
    const e = new Event("securitypolicyviolation", { bubbles: true, composed: true });
    Object.assign(e, { effectiveDirective, blockedURI, sourceFile: "", lineNumber: 0 });
    document.body.dispatchEvent(e);
  };
  const warn = console.warn;
  console.warn = () => {};
  try {
    app.toast = "";
    fire("img-src", "asset://localhost//Users/u/vault/a.png");
    assert.match(app.toast, /^✗ .*: img-src asset:$/);
    assert.ok(!app.toast.includes("/Users/"), "toast にパス");
    app.toast = "";
    fire("img-src", "asset://localhost//Users/u/vault/b.png");
    assert.equal(app.toast, "", "同じ鍵（img-src asset:）の 2 回目を出した");
    fire("script-src-attr", "inline");
    assert.match(app.toast, /: script-src-attr inline$/, "別の鍵を出さない");
  } finally {
    console.warn = warn;
  }
  tests++;
}

// ③
{
  const src = readFileSync(new URL("../main.ts", import.meta.url), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/^\s*\/\/.*$/gm, "");
  assert.match(src, /^import \{[^}]*\btoastCspViolations\b[^}]*\} from "\.\/lib\/unhandled";$/m, "main.ts が toastCspViolations を import しない");
  const calls = [...src.matchAll(/^toastCspViolations\(\);$/gm)];
  assert.equal(calls.length, 1, "main.ts の最上位で toastCspViolations() を 1 回呼ばない");
  const mountAt = src.indexOf("mount(App");
  assert.ok(mountAt > 0 && calls[0].index < mountAt, "toastCspViolations() が mount の前に無い");
  tests++;
}

console.log(`csp toast: ok (${tests} tests)`);
process.exit(0);
