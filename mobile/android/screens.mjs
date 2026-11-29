// The phone app's screens on an emulator (D160): drives the app's webview over its DevTools
// socket (debug builds) and takes each screenshot with adb, system bars included.
// Usage: node screens.mjs <forwarded devtools port> <out dir>
// Run by screens.sh in the Android workflow, against the fixture hub (synced.rs phone_fixture).
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";

const [port, out] = process.argv.slice(2);
mkdirSync(out, { recursive: true });
const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
const page = targets.find((t) => t.type === "page" && t.url.includes("127.0.0.1"));
if (!page) throw new Error(`no app page: ${JSON.stringify(targets.map((t) => t.url))}`);
const ws = new WebSocket(page.webSocketDebuggerUrl);
let id = 0;
const pend = new Map();
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.id && pend.has(d.id)) {
    pend.get(d.id)(d);
    pend.delete(d.id);
  }
  if (d.method === "Runtime.exceptionThrown") console.log("page exception:", d.params.exceptionDetails?.exception?.description?.slice(0, 300));
};
await new Promise((r) => (ws.onopen = r));
const send = (method, params = {}) =>
  new Promise((r) => {
    const i = ++id;
    pend.set(i, r);
    ws.send(JSON.stringify({ id: i, method, params }));
  });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const js = async (expr) => (await send("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true })).result?.result?.value;
const shot = (name) => {
  writeFileSync(`${out}/${name}.png`, execFileSync("adb", ["exec-out", "screencap", "-p"], { maxBuffer: 64 << 20 }));
  console.log("screen", name);
};
const click = (sel) => js(`(() => { const e = document.querySelector(${JSON.stringify(sel)}); if (!e) return "missing ${sel}"; e.click(); return "ok"; })()`);
const typeInto = (sel, text) =>
  js(`(() => { const e = document.querySelector(${JSON.stringify(sel)}); if (!e) return "missing"; Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(e, ${JSON.stringify(text)}); e.dispatchEvent(new Event("input", { bubbles: true })); return "typed"; })()`);
const tab = async (t) => {
  console.log("tab", t, await click(`[data-testid=nav-${t}]`));
  await sleep(3000);
};

await send("Runtime.enable");
for (let i = 0; i < 30 && !(await js(`!!document.querySelector("[data-testid=mobile-app]")`)); i++) await sleep(1000);
console.log("app:", await js(`document.querySelector("[data-testid=mobile-app]") ? "phone layout" : document.title`));
await sleep(2000);
shot("01-chat");

await tab("shared");
shot("02-shared-list");
console.log("session:", await click("[data-testid=synced-item]"));
await sleep(3000);
shot("03-shared-session");
execFileSync("adb", ["shell", "input", "keyevent", "KEYCODE_BACK"]);
await sleep(1500);
console.log("after back:", await js(`document.querySelector("[data-testid=synced-session]") ? "still the session" : "the list"`), await js(`document.querySelector("[data-testid=mobile-app]")?.dataset.tab`));

await tab("voice");
shot("04-voice");
await js(`document.querySelector("[data-testid=ptt]").dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))`);
await sleep(2500);
shot("05-voice-listening");
await js(`document.querySelector("[data-testid=ptt]").dispatchEvent(new PointerEvent("pointerup", { bubbles: true }))`);
await sleep(8000);
console.log("voice:", await js(`(document.querySelector("[data-testid=voice-turns]")?.innerText || "").slice(0, 160)`), await js(`document.querySelector("[data-testid=voice-error]")?.innerText`));
shot("06-voice-reply");

await tab("media");
await typeInto("[data-testid=media-prompt]", "The Abhoth mascot as an app icon, flat, cyan on navy");
await sleep(500);
shot("07-media");
await click("[data-testid=media-make]");
await sleep(5000);
shot("08-media-fullscreen");
console.log("share and save:", await js(`!!document.querySelector("[data-testid=media-save]") && !!document.querySelector("[data-testid=media-share]")`));
await click("[data-testid=media-save]");
await sleep(2000);
console.log("save:", await js(`document.querySelector("[data-testid=media-fullscreen]")?.innerText.slice(-80)`));
shot("09-media-saved");
// Android's back button closes the viewer.
execFileSync("adb", ["shell", "input", "keyevent", "KEYCODE_BACK"]);
await sleep(1500);
console.log("viewer after back:", await js(`!!document.querySelector("[data-testid=media-fullscreen]")`));
shot("10-media-grid");
await click("[data-testid=media-kind-video]");
await typeInto("[data-testid=media-prompt]", "Waves rolling onto a beach at sunset, slow pan");
await sleep(300);
await click("[data-testid=media-make]");
await sleep(4000);
shot("11-media-no-video-engine");

await tab("admin");
await sleep(2000);
shot("12-admin-sothoth");
await click("[data-testid=admin-jobs]");
await sleep(2500);
shot("13-admin-jobs");
await click("[data-testid=admin-approvals]");
await sleep(2500);
shot("14-admin-approvals");

await tab("chat");
await click("[data-testid=mobile-menu]");
await sleep(1500);
shot("15-menu");
await click("[data-testid=check-update]");
await sleep(4000);
console.log("update:", await js(`document.querySelector("[data-testid=update-result]")?.innerText`));
shot("16-menu-update");
execFileSync("adb", ["shell", "input", "keyevent", "KEYCODE_BACK"]);
await sleep(1000);
console.log("menu after back:", await js(`!!document.querySelector("[data-testid=app-menu]")`));
ws.close();
process.exit(0);
