#!/usr/bin/env bun
// End-to-end test of the video's own window in the running app: real clicks and keys (drive.m), synthetic search
// answers and clips (scripts/shape-clips.sh), and a made-up extractor, so nothing goes to YouTube. Needs a desktop
// session, a build with debug assertions, and to be the only copy running. Muted throughout.
//   bun packages/measure/src/video-window.ts --bin target/debug/<command> --clips fixtures/shapes
//     [--shots <dir>] [--drive <library>]
// The clipboard is put back at the end.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const clips = resolve(opt("clips"));
const shots = resolve(opt("shots", join("measurements", "video-window")));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "window-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 200 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");

// In an app bundle, as the Dock starts it: only then does a click on its icon do anything.
const inside = join(fx, "Test.app", "Contents", "MacOS");
mkdirSync(inside, { recursive: true });
const bin = join(inside, "app");
copyFileSync(resolve(opt("bin")), bin);

// The extractor answers a second after it is asked, from a file named after the video; without one it fails.
const app = await start(
  bin,
  fx,
  undefined,
  `for u; do :; done\nsleep 1\ncat "${fx}/\${u#*v=}.json" 2>/dev/null || { echo "ERROR: Video unavailable" >&2; exit 1; }`,
);
const { cli, drive } = app;
const answer = (id: string, clip: string, width: number, height: number) => {
  const codecs = { vcodec: "avc1.42001E", acodec: "mp4a.40.2", protocol: "file", tbr: 900, fps: 30 };
  const f = { format_id: "18", width, height, url: `file://${join(clips, clip)}.mp4`, ...codecs };
  writeFileSync(
    join(fx, `${id}.json`),
    JSON.stringify({ id, title: `Clip ${id}`, duration: 120, formats: [f], requested_formats: [f] }),
  );
};

let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
interface Win {
  x: number;
  y: number;
  w: number;
  h: number;
  content_w: number;
  content_h: number;
  visible: boolean;
  key: boolean;
  minimised: boolean;
  full: boolean;
  title: string;
}
interface Views {
  controls: { class: string; title: string; value: string; x: number; y: number; w: number; h: number }[];
  rows: number;
  row0_y: number;
  row_h: number;
  scroll_y: number;
  selected: number;
  focus: string;
}
const windows = async () =>
  (await drive("windows")) as unknown as {
    results: Win;
    video: Win | null;
    active: boolean;
    screens: { visible: string }[];
  };
const video = async () => (await windows()).video;
const status = async () =>
  (await cli("status")) as Json & { state: string; position_s: number; muted: boolean; player_pid?: number };
const views = async (which = "app") => {
  await drive(`use ${which}`);
  return (await drive("views")) as unknown as Views;
};
const until = async (what: string, f: () => Promise<boolean>, secs = 15) => {
  for (let i = 0; i < secs * 10; i++) {
    if (await f()) return true;
    await sleep(0.1);
  }
  const { state, position_s, error } = await status();
  check(`${what} (waited ${secs} s)`, false, [await windows(), { state, position_s, error }]);
  return false;
};
const playing = (what: string) => until(what, async () => (await status()).state === "playing");
const said = async () => (await views("video")).controls.map((c) => c.value).join(" ");
const row = async (n: number, count = 2) => {
  const v = await views();
  await drive(`click 200 ${v.row0_y + n * v.row_h} - ${count}`);
};
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const place = (w: Win | null) => w && [w.x, w.y, w.w, w.h];
const covers = (a: Win, b: Win) =>
  Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x) > 0 && Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y) > 0;
const shape = (w: Win | null) => (w ? w.content_w / w.content_h : 0);
const near = (a: number, b: number, by = 0.01) => Math.abs(a / b - 1) < by;
const shot = async (which: string, name: string) => {
  await drive(`use ${which}`);
  await drive(`grab ${join(shots, `${name}.png`)}`);
};
const rowsOf = async () =>
  ((await cli("rows", "--fields", "id", "--limit", "200")).rows as { id: string }[]).map((r) => r.id);
const marked = async () => {
  const a = (await drive("ax")) as unknown as { first: { cells: { value: string }[] }[] };
  return a.first.map((r) => r.cells[0]?.value.startsWith("playing, ") ?? false);
};
const utf8 = { ...process.env, LANG: "en_US.UTF-8" };
const clip = Bun.spawnSync(["pbpaste"], { env: utf8 }).stdout;
const copy = (text: string | Uint8Array) =>
  Bun.spawnSync(["pbcopy"], { env: utf8, stdin: typeof text === "string" ? new TextEncoder().encode(text) : text });

// ---- A search, sorted, filtered, scrolled, with a row picked
await cli("search", "tokyo", "--show");
await until("20 rows", async () => (await views()).rows === 20);
check(
  "the search field does not take the keyboard by itself",
  (await views()).focus === "VFContent",
  (await views()).focus,
);
await app.front(); // the keys need it
await cli("search", "--more", "--limit", "40");
await cli("table", "--sort", "-views", "--filter", "length>5m");
await until("details", async () => !((await cli("table")).window as Json).details, 90);
await cli("table", "--resort");
const ids = await rowsOf();
const id = (n: number) => ids[n] ?? "?";
answer(id(0), "wide", 1280, 720);
answer(id(1), "tall", 608, 1080);
answer(id(2), "low", 854, 480);
await drive("use app");
await drive("scroll 0.4");
await cli("table", "--select", id(3));
await drive("draws");
const left = async () => {
  const v = await views();
  const t = await cli("table");
  return [v.rows, v.scroll_y, v.selected, v.focus, t.sort, t.filter, t.selected];
};

// ---- Playing opens a window beside the results, which stay as they are
const before = { w: place((await windows()).results), l: await left() };
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`, "--no-wait");
let w = await windows();
check("the video's window opens at once and says it is loading", (await said()).includes("Loading…"), await said());
check("with the row's title", w.video?.title.includes("Result") === true || (w.video?.title.length ?? 0) > 12, w.video);
check("beside the results, not over them", !!w.video && !covers(w.video, w.results), w);
await playing("the first video");
w = await windows();
check("the results stay on screen where they were", w.results.visible && same(place(w.results), before.w), w.results);
check("with their scroll position, sort, filter, selection and keyboard focus", same(await left(), before.l), [
  before.l,
  await left(),
]);
check("the video has its own shape", near(shape(w.video), 1280 / 720), w.video);
check("and the keyboard", w.video?.key === true && !w.results.key, w);
check("the menu bar is the app's while the video is in front", w.active, w);
await sleep(1);
await shot("video", "01-video");
await shot("app", "02-results");
check("the first cell of the playing row says so", (await marked())[0] === true && (await marked())[1] === false);
check("status names the video's window", typeof (await status()).window_id === "number", await status());

// ---- The results are not drawn again while the video plays
await drive("draws");
await sleep(3);
const drawn = (await drive("draws")).draws;
check("no row is drawn while the video plays", drawn === 0, drawn);

// ---- Keys act on the video in its window, and on the table in the results
await drive("use video");
await drive("key 49");
await until("space pauses", async () => (await status()).state === "paused", 3);
const at = (await status()).position_s;
await drive("key 124");
await until("the right arrow seeks", async () => (await status()).position_s > at + 8, 3);
await drive("key 46");
await until("M changes the mute", async () => (await status()).muted === false, 3);
await drive("key 46");
await until("and back", async () => (await status()).muted === true, 3);
await drive("key 49");
await playing("space plays");
await drive("use app");
await drive("show");
await drive("top");
await row(5, 1); // the keyboard goes to the table
const there = (await status()).position_s;
for (const k of [49, 124, 123, 46, 12]) await drive(`key ${k}`);
let s = await status();
check("the same keys in the results leave the video alone", s.state === "playing" && s.muted, s);
check("and do not seek", s.position_s - there < 5 && s.position_s > there, [there, s.position_s]);
await drive("mainmenu Playback|Play/Pause");
await until("the Playback menu works from the results", async () => (await status()).state === "paused", 3);
await drive("mainmenu Playback|Play/Pause");
await playing("and plays again");
const items = async () => {
  await drive("use video");
  const m = (await drive("menu 200 150")) as { items: { title: string }[] };
  return m.items.map((i) => i.title);
};
check("a right-click on the video has the Playback menu", (await items()).includes("Quality"));

// ---- Another row plays in the same window
await drive("use video");
const bar = ((await video())?.h ?? 0) - ((await video())?.content_h ?? 0);
await drive(`frame 300 120 640 ${360 + bar}`); // by hand
await sleep(0.3);
const put = await video();
await cli("table", "--filter", "", "--sort", "");
await cli("table", "--sort", "-views", "--filter", "length>5m");
await drive("use app");
await drive("show");
await drive("top");
await sleep(0.3);
await row(2);
await until(
  "a double-click plays another row",
  async () => (await status()).video_id === id(2) && (await status()).state === "playing",
);
w = await windows();
const pid = (await status()).player_pid;
check("in the same place and size", same(place(w.video), place(put)), [put, w.video]);
check("its row is marked now", same(await marked(), [false, false, true, false, false]), await marked());
check("the results are still there", w.results.visible, w.results);
await shot("app", "05-playing-row");

// ---- A tall Short, and back
await row(1);
await until("a Short plays", async () => (await status()).video_id === id(1) && (await status()).state === "playing");
const tall = await video();
check("a Short's window is tall", near(shape(tall), 608 / 1080, 0.02), tall);
await shot("video", "03-short");
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`);
check("back to the wide one: the place given by hand", same(place(await video()), place(put)), [put, await video()]);
await cli("play", join(clips, "tall.mp4"));
await until(
  "a local file's shape comes with its first frame",
  async () => near(shape(await video()), 608 / 1080, 0.02),
  5,
);
check("a local file marks no row", !(await marked()).includes(true));
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`);
check("one player process served them all", (await status()).player_pid === pid, [pid, (await status()).player_pid]);

// ---- A video that fails says so in its own window
await drive("use app");
await drive("show");
await drive("top");
await row(4, 1);
await drive("key 36");
await until("a failure is said in the video's window", async () => (await said()).includes("could not be played"));
w = await windows();
check("and the results stay", w.results.visible && (await views()).rows > 5, w.results);
check("no row is marked", !(await marked()).includes(true), await marked());
check(
  "the results say nothing about it",
  !(await views()).controls.some((c) => c.value.includes("could not be played")),
);

// ---- Full screen and the window's buttons
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`);
const small = place(await video());
await drive("use video");
await drive("send toggleFullScreen:");
await until("full screen", async () => (await video())?.full === true, 5);
await sleep(1.5);
const full = await video();
const scr = (await windows()).screens.map((x) => x.visible.match(/[\d.]+/g)?.map(Number) ?? []);
check(
  "fills the display",
  scr.some((r) => (full?.content_w ?? 0) >= (r[2] ?? 1e9) - 1),
  [full, scr],
);
await shot("video", "04-full-screen");
await cli("play", `https://www.youtube.com/watch?v=${id(1)}`);
check("another shape stays in full screen", (await video())?.full === true, await video());
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`);
await drive("send toggleFullScreen:");
await until("and leaves it", async () => (await video())?.full === false, 5);
await sleep(1.5);
check("at the place it had", same(place(await video()), small), [small, await video()]);
await drive("send performMiniaturize:");
await until("minimises", async () => (await video())?.minimised === true, 5);
check("and plays on", (await status()).state === "playing");
await cli("play", `https://www.youtube.com/watch?v=${id(2)}`);
await until("the next video brings it back", async () => (await video())?.minimised === false, 5);

// ---- Closing one leaves the other
await drive("use app");
await drive("show");
await drive("top");
await row(5, 1);
await drive("send performClose:");
await sleep(0.3);
w = await windows();
s = await status();
check(
  "closing the results leaves the video playing",
  !w.results.visible && w.video?.visible === true && s.state === "playing",
  [w, s],
);
const list = await left();
await drive("use video");
await drive("key 3 cmd");
w = await windows();
check("Command-F brings the results back", w.results.visible && w.results.key, w);
check("with the keyboard in the search field", list[3] === "VFGridTable" && (await views()).focus === "NSTextView", [
  list[3],
  (await views()).focus,
]);
await drive("send performClose:");
await drive("mainmenu Window|Search Results");
w = await windows();
check("so does the Window menu", w.results.visible && w.results.key, w);
check("as they were left", same((await left()).slice(0, 3), list.slice(0, 3)), [list, await left()]);
copy("no link");
await drive("send performClose:");
await drive("reopen");
await until("and the Dock icon", async () => (await windows()).results.visible, 5);
copy(`https://youtu.be/${id(2)}`);
await drive("send performClose:");
const on = (await status()).position_s;
await drive("reopen");
await until("also with the playing video's link copied", async () => (await windows()).results.visible, 5);
check("which does not start it again", (await status()).position_s >= on, [on, (await status()).position_s]);
check("the video is still playing", (await status()).state === "playing" && (await video())?.visible === true);
const old = (await status()).player_pid ?? 0;
await drive("use video");
await drive("send performClose:");
await until("closing the video stops it", async () => (await status()).state === "idle", 5);
w = await windows();
check("its window is gone, not hidden", w.video === null, w.video);
check(
  "its player process too",
  Bun.spawnSync(["/bin/kill", "-0", String(old)], { stderr: "ignore" }).exitCode !== 0,
  old,
);
check("the results stay, with the keyboard", w.results.visible && w.results.key, w.results);
check("and no row is marked", !(await marked()).includes(true), await marked());

// ---- Stopped in full screen; both closed; the place is kept
await cli("play", `https://www.youtube.com/watch?v=${id(0)}`);
check("the next video opens at the remembered place", same(place(await video()), small), [small, await video()]);
await drive("use video");
await drive("send toggleFullScreen:");
await until("full screen again", async () => (await video())?.full === true, 5);
await sleep(1.5);
await cli("stop");
await until("stop leaves full screen and closes the window", async () => (await video()) === null, 5);
await drive("use app");
await drive("send performClose:");
await cli("play", join(clips, "wide.mp4"));
w = await windows();
check("a video plays without the results", !w.results.visible && w.video?.visible === true, w);
await cli("options", "--audio-only", "on");
await until("audio only says so in the same window", async () => (await said()).includes("Audio only"), 5);
check("which keeps its place", same(place(await video()), small), await video());
await cli("options", "--reset");
await playing("the picture again");

// ---- The player process dies: the app says so, and Space goes on from the same place
await cli("seek", "5");
await sleep(2.5);
const was = Number((await status()).position_s);
Bun.spawnSync(["/bin/kill", "-9", String((await status()).player_pid)]);
await until("a player that dies says so in its window", async () => (await said()).includes("stopped unexpectedly"), 5);
const kept = Number((await status()).resume_s);
check("and the place is kept", Math.abs(kept - was) < 1.6, { was, kept });
await drive("use video");
await drive("key 49");
await playing("Space plays it again");
check("from that place", Number((await status()).position_s) >= kept - 0.1, { kept, now: (await status()).position_s });
Bun.spawnSync(["/bin/kill", "-9", String((await status()).player_pid)]);
await until("a second death says so too", async () => (await said()).includes("stopped unexpectedly"), 5);
await cli("stop");
check("stop closes it", (await video()) === null);
const file = join(app.scratch, "video-window.json");
check("the place is in its file", existsSync(file) && JSON.parse(readFileSync(file, "utf8")).by_hand === true);
copy(clip);
await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
