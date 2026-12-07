// OpenRef Dialog.app（word/dialog-host/host.js = JXA）の node テスト。Cocoa の部品と時計を偽物にして show() の回し方を確かめる:
// 前面化の診断は「開いて 3 秒たっても前面・キー窓でないとき 1 回だけ」・前面なら送らない・閉じた後や結果の後は送らない。
// ログの送信だけ timeout 2 秒（ほかの要求は 15 秒のまま）。
// 実行: node word/test-dialog-host.cjs
"use strict";
const fs = require("fs");
const path = require("path");
const vm = require("vm");
const assert = require("assert");

const SRC = fs.readFileSync(path.join(__dirname, "dialog-host", "host.js"), "utf8");

function nsstr(s) {
  return { isNil: () => false, js: s };
}

/** host.js を偽の Cocoa で読む。戻り値 = 文脈（関数は文脈のグローバル）と記録 */
function load() {
  const rec = { reqs: [], clock: 0 };
  const ctx = {
    ObjC: { import() {}, unwrap: (x) => x },
    Ref: function () {},
    Date: { now: () => rec.clock },
    JSON: JSON,
    Math: Math,
    // $(文字列) = NSString（本文を NSData にするだけ）+ Cocoa のクラス
    $: Object.assign((v) => ({ dataUsingEncoding: () => ({ body: v }) }), {
      NSMakeRect: (x, y, w, h) => ({ x, y, w, h }),
      NSURL: { URLWithString: (u) => ({ url: u }) },
      NSURLRequest: { requestWithURL: (u) => u },
      NSDate: { dateWithTimeIntervalSinceNow: (s) => s },
      WKWebViewConfiguration: { alloc: { init: {} } },
      NSMutableURLRequest: {
        requestWithURL: (u) => {
          const r = { url: u.url, headers: {}, setValueForHTTPHeaderField(v, k) { this.headers[k] = v; } };
          rec.reqs.push(r);
          return r;
        },
      },
      NSURLConnection: { sendSynchronousRequestReturningResponseError: () => null },
      NSString: {},
    }),
  };
  vm.createContext(ctx);
  vm.runInContext(SRC, ctx);
  return { ctx, rec };
}

/** 偽の窓・WKWebView・NSApplication（戻り値）。step(t, st) が 50 ms ごとに状態 st（active・key・visible・title）を変える */
function fakeWindow(ctx, rec, step) {
  const st = { active: false, key: false, visible: true, title: "OpenRef" };
  const win = {
    get isVisible() {
      return st.visible;
    },
    get isKeyWindow() {
      return st.key;
    },
    center: null,
    makeKeyAndOrderFront() {},
    makeFirstResponder() {},
    orderOut() {
      st.visible = false;
    },
  };
  const wv = {
    loadRequest() {},
    get title() {
      return nsstr(st.title);
    },
  };
  ctx.$.NSWindow = { alloc: { initWithContentRectStyleMaskBackingDefer: () => win } };
  ctx.$.WKWebView = { alloc: { initWithFrameConfiguration: () => wv } };
  const app = {
    get isActive() {
      return st.active;
    },
    activateIgnoringOtherApps() {},
    sendEvent() {},
    nextEventMatchingMaskUntilDateInModeDequeue() {
      rec.clock += 50;
      if (rec.clock > 60000) throw new Error("窓の回しが止まらない");
      step(rec.clock, st);
      return null;
    },
  };
  return app;
}

/** 窓 1 枚を開いて閉じるまで回す（show() だけ。report は記録に差し替える） */
function runShow(step) {
  const { ctx, rec } = load();
  const reports = [];
  ctx.report = (base, level, message) => reports.push({ t: rec.clock, level, message });
  const app = fakeWindow(ctx, rec, step);
  ctx.show(app, { sid: "s1", url: "https://localhost:23120/word/x.html", width: 600, height: 400, title: "t" }, "https://localhost:23120");
  return { reports, clock: rec.clock };
}

let failures = 0;
function check(name, fn) {
  try {
    fn();
    console.log("OK   " + name);
  } catch (e) {
    failures++;
    console.log("FAIL " + name + ": " + e.message);
  }
}

check("前面・キー窓のまま: 送らない", () => {
  const r = runShow((t, st) => {
    st.active = st.key = true;
    if (t >= 8000) st.title = "openref:done";
  });
  assert.deepStrictEqual(r.reports, []);
  assert.strictEqual(r.clock, 8000);
});

check("3 秒たっても前面でない: 3 秒の時点で 1 回だけ（開いている間ずっと前面でなくても）", () => {
  const r = runShow((t, st) => {
    st.active = false;
    st.key = true;
    if (t >= 10000) st.visible = false;
  });
  assert.strictEqual(r.reports.length, 1, JSON.stringify(r.reports));
  assert.strictEqual(r.reports[0].t, 3000);
  assert.strictEqual(r.reports[0].level, "info");
  assert.strictEqual(r.reports[0].message, "shown s1 +3000ms active=false key=true");
});

check("前面だがキー窓でない: 1 回", () => {
  const r = runShow((t, st) => {
    st.active = true;
    st.key = false;
    if (t >= 5000) st.title = "openref:done";
  });
  assert.strictEqual(r.reports.length, 1);
  assert.strictEqual(r.reports[0].message, "shown s1 +3000ms active=true key=false");
});

check("3 秒より前に前面になった（Word から open -a し直した）: 送らない", () => {
  const r = runShow((t, st) => {
    st.active = st.key = t >= 2000;
    if (t >= 6000) st.visible = false;
  });
  assert.deepStrictEqual(r.reports, []);
});

check("3 秒より前に閉じた（×）: 前面でなくても送らない", () => {
  const r = runShow((t, st) => {
    if (t >= 2950) st.visible = false;
  });
  assert.deepStrictEqual(r.reports, []);
  assert.strictEqual(r.clock, 2950);
});

check("3 秒ちょうどに結果を送った: 送らない（結果の後は見ない）", () => {
  const r = runShow((t, st) => {
    if (t >= 3000) st.title = "openref:done";
  });
  assert.deepStrictEqual(r.reports, []);
});

check("ログの送信は timeout 2 秒・ほかの要求は 15 秒", () => {
  const { ctx, rec } = load();
  ctx.report("https://localhost:23120", "warn", "x");
  ctx.http("GET", "https://localhost:23120/word/v2/dialog/next");
  ctx.http("POST", "https://localhost:23120/word/v2/dialog/s1/closed", "{}");
  assert.deepStrictEqual(
    rec.reqs.map((r) => [r.url, r.timeoutInterval]),
    [
      ["https://localhost:23120/word/v2/log", 2],
      ["https://localhost:23120/word/v2/dialog/next", 15],
      ["https://localhost:23120/word/v2/dialog/s1/closed", 15],
    ]
  );
  assert.strictEqual(rec.reqs[0].headers["X-OpenRef"], "word");
});

check("run(): next → 窓（前面にならない）→ closed → next（応答なし）で終わる・要求ごとの timeout は next / closed 15 秒・ログ 2 秒", () => {
  const { ctx, rec } = load();
  const app = fakeWindow(ctx, rec, (t, st) => {
    if (t >= 4000) st.visible = false;
  });
  const menu = () => ({ addItem() {}, submenu: null });
  Object.assign(ctx.$, {
    NSApplication: { sharedApplication: app },
    NSProcessInfo: { processInfo: { arguments: { count: 2, objectAtIndex: (i) => ["applet", "https://localhost:23999/"][i] } } },
    NSMenu: { alloc: { init: menu(), initWithTitle: () => menu() } },
    NSMenuItem: { alloc: { init: menu(), initWithTitleActionKeyEquivalent: () => ({}) } },
    NSString: { alloc: { initWithDataEncoding: (d) => nsstr(d.body) } },
  });
  // 応答の本文（null = 応答なし）。next は 1 件目だけセッションを返す
  const next = [JSON.stringify({ sid: "s1", url: "https://localhost:23999/word/x.html", width: 600, height: 400, title: "t" })];
  ctx.$.NSURLConnection = {
    sendSynchronousRequestReturningResponseError: (req) => {
      const body = /\/dialog\/next$/.test(req.url) ? next.shift() || null : /\/closed$/.test(req.url) ? '{"ok":true}' : "OK\n";
      return body === null ? null : { isNil: () => false, body };
    },
  };
  ctx.run();
  assert.deepStrictEqual(
    rec.reqs.map((r) => [r.url.replace("https://localhost:23999", ""), r.timeoutInterval]),
    [
      ["/word/v2/dialog/next", 15],
      ["/word/v2/log", 2],
      ["/word/v2/dialog/s1/closed", 15],
      ["/word/v2/dialog/next", 15],
    ]
  );
});

if (failures) {
  console.log("FAILED: " + failures);
  process.exit(1);
}
console.log("all passed");
