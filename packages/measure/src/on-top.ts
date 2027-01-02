#!/usr/bin/env bun
// End-to-end test of Keep on Top of All Windows (docs/windows.md) in the running app, beside another app (other-app.m)
// that has an ordinary window, a window of its own kept on top, and a full-screen window. What is over what comes from
// the window server's list. Clips from scripts/shape-clips.sh, muted; nothing goes to YouTube. Needs a desktop session
// and a build with debug assertions. About 45 s.
//   bun packages/measure/src/on-top.ts --bin target/debug/<command> --clips fixtures/shapes
//     [--drive <library>] [--other <program>]
// # PROCESS-STORM-OK: two apps; every command is awaited before the next, one at a time.
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";

const bin = resolve(opt("bin"));
const clips = resolve(opt("clips"));
const fx = mkdtempSync(join(tmpdir(), "on-top-"));
const program = argv.includes("--other") ? resolve(opt("other")) : join(fx, "other");
if (!argv.includes("--other")) {
  const flags = "-fobjc-arc -framework Cocoa -Wno-deprecated-declarations".split(" ");
  const r = Bun.spawnSync(["/usr/bin/xcrun", "clang", ...flags, "-o", program, join(import.meta.dir, "other-app.m")]);
  if (r.exitCode !== 0) throw new Error(`other-app.m: ${r.stderr}`);
}

interface Other {
  active: boolean;
  key: boolean;
  typing: boolean;
  full: boolean;
  plain: number;
  floating: number;
  modal: number;
  screen: { number: number; level: number }[];
}
const other = Bun.spawn([program], { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
const lines = (async function* () {
  let text = "";
  for await (const part of other.stdout.pipeThrough(new TextDecoderStream())) {
    text += part;
    for (let at = text.indexOf("\n"); at >= 0; at = text.indexOf("\n")) {
      yield text.slice(0, at);
      text = text.slice(at + 1);
    }
  }
})();
const ask = async (cmd: string) => {
  other.stdin.write(`${cmd}\n`);
  other.stdin.flush();
  return JSON.parse((await lines.next()).value ?? "{}") as Other & { spaces?: number[] };
};
const front = async () => {
  for (let i = 0; i < 20; i++) {
    const s = await ask("front");
    if (s.active && s.key) return s;
    const asn = Bun.spawnSync(["/usr/bin/lsappinfo", "find", `pid=${other.pid}`]).stdout.toString();
    if (asn.trim()) Bun.spawnSync(["/usr/bin/lsappinfo", "setfront", asn.trim().replace(/:$/, "")]);
    await sleep(0.3);
  }
  other.kill();
  throw new Error("the other app does not get the keyboard: something else on this desktop holds it");
};

let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
interface Win {
  number: number;
  level: number;
  full: boolean;
  visible: boolean;
}
interface Item {
  title: string;
  on: boolean;
}
const title = "Keep on Top of All Windows";
let app = await start(bin, fx);
const windows = async () => (await app.drive("windows")) as unknown as { results: Win; video: Win; active: boolean };
/** Whether window `a` is on the screen now, in front of each of `b`. */
const over = (s: Other, a: number, ...b: number[]) => {
  const at = (n: number) => s.screen.findIndex((w) => w.number === n);
  return at(a) >= 0 && b.every((n) => at(n) > at(a));
};
const wait = async (f: () => Promise<boolean>, secs = 6) => {
  for (let i = 0; i < secs * 10; i++) {
    if (await f()) return true;
    await sleep(0.1);
  }
  return false;
};

await app.cli("play", join(clips, "wide.mp4"));
await wait(async () => (await app.cli("status")).state === "playing");
let w = await windows();
check("off by default", ((await app.cli("options")).options as Json).keep_on_top === false && w.video.level === 0, w);
let s: Other;
const listed = async () => {
  const m = (await app.drive("barmenu Window")) as unknown as { items: Item[] };
  return m.items.some((i) => i.title.startsWith("wide"));
};
check("off: it is in the Window menu", await listed(), await app.drive("barmenu Window"));
await app.drive("use video");
await app.drive("show");
await app.drive("key 53");
check("off: Esc does not close it", (await windows()).video?.visible === true, await windows());
s = await front();
check("off: it stays on the screen behind another app", (await windows()).video.visible, await windows());
check("off: another app's window covers it", !over(s, w.video.number, s.plain), s);

const on = await app.cli("options", "--keep-on-top", "on");
check("the command turns it on at once", (on.applied as Json).keep_on_top === "now" && on.saved === true, on.applied);
await sleep(0.3);
w = await windows();
s = await ask("state");
check("one level above windows kept on top", w.video.level === 4, w);
check("over the other app's windows, its floating one too", over(s, w.video.number, s.plain, s.floating), s);
check("the other app keeps the keyboard", s.active && s.key && s.typing, s);
check("the results stay an ordinary window", w.results.level === 0, w);
await ask("modal");
await sleep(0.2);
s = await ask("state");
check("an alert comes over it", over(s, s.modal, w.video.number), s);
await ask("modal");
check("the stream did not start again", Number((await app.cli("status")).position_s) > 0.5);
await app.cli("play", join(clips, "tall.mp4"));
await sleep(1);
s = await ask("state");
check("the next video takes no keyboard either", s.active && s.key && !(await windows()).active, s);
check("and is on top", over(s, w.video.number, s.plain, s.floating), s);

// ---- Over another app's full screen
await ask("full");
await wait(async () => (await ask("state")).full);
await sleep(1.5);
s = await ask("state");
check("over another app's full-screen window", over(s, w.video.number, s.plain), s);
check("which keeps the keyboard", s.active && s.key, s);
const spaces = (await ask(`spaces ${w.video.number}`)).spaces ?? [];
console.log(`     on ${spaces.length} of the desktops (Spaces) of this Mac`);
await ask("full");
await wait(async () => !(await ask("state")).full);
await sleep(1.2);
s = await ask("state");
check("and after it", over(s, w.video.number, s.plain, s.floating), s);

// ---- Its own full screen
await app.drive("use video");
await app.drive("show");
await app.drive("send toggleFullScreen:");
check("its own full screen works", await wait(async () => (await windows()).video.full), await windows());
await sleep(1.5);
check("there it is an ordinary window", (await windows()).video.level === 0, await windows());
await app.drive("send toggleFullScreen:");
await wait(async () => !(await windows()).video.full);
await sleep(1.5);
check("the option is back after it", (await windows()).video.level === 4, await windows());
s = await front();
check("on top again", over(s, w.video.number, s.plain, s.floating), s);

// ---- The menus and the shortcut
const marked = async () => {
  const m = (await app.drive("menu 200 100")) as unknown as { items: Item[] };
  return !!m.items.find((i) => i.title === title)?.on;
};
check("the right-click menu marks it", (await marked()) === true);
await app.drive(`choose ${title}`);
check("and turns it off", await wait(async () => (await windows()).video.level === 0), await windows());
check("without the mark", (await marked()) === false);
await app.drive(`mainmenu Playback|${title}`);
check("the menu bar turns it on", await wait(async () => (await windows()).video.level === 4), await windows());
await app.drive("key 17 ctrl,cmd");
check("the shortcut turns it off", await wait(async () => (await windows()).video.level === 0), await windows());
s = await front();
check("off again: another app's window covers it", !over(s, w.video.number, s.plain), s);

// ---- Remembered
await app.drive("key 17 ctrl,cmd");
await wait(async () => ((await app.cli("options")).options as Json).keep_on_top === true);
const home = app.scratch;
await app.quit(true);
app = await start(bin, fx, home);
await app.cli("play", join(clips, "wide.mp4"));
check("remembered for the next start", await wait(async () => (await windows()).video?.level === 4), await windows());
await app.quit();
other.stdin.end();
await other.exited;
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
