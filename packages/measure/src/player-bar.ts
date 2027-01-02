#!/usr/bin/env bun
// The bar over the picture in the running app (docs/player-bar.md): what it shows and when, and what a click, a drag and
// VoiceOver do with it. Clips of scripts/shape-clips.sh from a server of this process and a made-up extractor answer with
// chapters, muted; nothing goes to YouTube. Needs a desktop session and a build with debug assertions. About 60 s.
//   bun packages/measure/src/player-bar.ts --bin target/debug/<command> --clips fixtures/shapes
//     [--drive <library>] [--shots <dir>]
//   ... --cost <local file> only measures the memory and the processor with the bar hidden and shown (40 s; also works
//   with builds without the bar, which then measure as hidden)
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";
import { cpuSeconds } from "./proc.ts";

const shots = resolve(opt("shots", join("measurements", "player-bar")));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "bar-"));
const app = await start(
  resolve(opt("bin")),
  fx,
  undefined,
  `for u; do :; done\n[ -e "${fx}/\${u#*v=}.slow" ] && sleep 2\ncat "${fx}/\${u#*v=}.json" 2>/dev/null || { echo "ERROR: Video unavailable" >&2; exit 1; }`,
);
const { cli, drive } = app;
interface Layer {
  x: number;
  y: number;
  w: number;
  h: number;
  on: boolean;
  text?: string;
}
interface Bar {
  there: boolean;
  shown: boolean;
  in_tree: boolean;
  layers: Record<string, Layer>;
  ax: { role: string; label: string; value: string; enabled: boolean }[];
  pieces: number;
  first: string;
  timers: number;
}
interface Status extends Json {
  state: string;
  position_s: number;
  muted: boolean;
  volume: number;
  player_pid: number;
  last_seek: { to_s: number; count: number; picture_ms: number | null } | null;
}
/** Objective-C says 1 and 0. */
const bar = async () => {
  const b = (await drive("bar")) as unknown as Bar;
  for (const l of Object.values(b.layers)) l.on = !!l.on;
  return b;
};
const status = async () => (await cli("status")) as Status;
const layer = (b: Bar, n: string): Layer => b.layers[n] ?? { x: -1, y: -1, w: 0, h: 0, on: false };
const size = async () => (await drive("picture")) as unknown as { width: number; height: number };
const until = async (f: () => Promise<boolean>, secs = 8) => {
  for (let i = 0; i < secs * 10; i++) {
    if (await f()) return true;
    await sleep(0.1);
  }
  return false;
};
let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
const shot = (name: string) => drive(`grab ${join(shots, `bar-${name}.png`)}`);

if (argv.includes("--cost")) {
  await cli("play", resolve(opt("cost")));
  await drive("use video");
  await drive("show");
  await until(async () => (await status()).state === "playing");
  await sleep(6);
  const server = Bun.spawnSync(["/usr/bin/pgrep", "-x", "WindowServer"]).stdout.toString().trim();
  const drawn = () => {
    const t = Bun.spawnSync(["/bin/ps", "-o", "time=", "-p", server]).stdout.toString().trim();
    return t.split(":").reduce((n, x) => n * 60 + Number(x), 0);
  };
  const measure = async (what: string, each: () => Promise<unknown>) => {
    const s = await status();
    const now = () => [cpuSeconds(app.pid) ?? 0, cpuSeconds(s.player_pid) ?? 0, drawn()];
    const before = now();
    const t0 = performance.now();
    const mb: number[] = [];
    const own: number[] = [];
    for (let i = 0; i < 7; i++) {
      await each();
      await sleep(2);
      if (i < 4) continue;
      const m = (await status()).memory as { footprint_mb: number; player: { footprint_mb: number } };
      mb.push(m.footprint_mb);
      own.push(m.player.footprint_mb);
    }
    const secs = (performance.now() - t0) / 1000;
    const [a, p, d] = now().map((x, i) => (((x - (before[i] ?? 0)) / secs) * 100).toFixed(1));
    const mid = (x: number[]) => x.sort((i, j) => i - j)[1];
    console.log(
      `${what}: app ${mid(mb)} MB, player ${mid(own)} MB, processor app ${a} %, player ${p} %, WindowServer ${d} %`,
    );
  };
  const none = async () => {};
  await measure("hidden", none);
  if ((await bar()).there) {
    let x = 300;
    const H0 = (await size()).height;
    await measure("shown, the pointer still on a button", () => drive(`hover 24 ${H0 - 26}`).then(none));
    await measure("shown, the pointer moving", async () => {
      for (let i = 0; i < 20; i++) {
        x += 7;
        await drive(`hover ${x % 800} ${H0 - 54}`);
      }
    });
    await drive("leave");
    await sleep(0.5);
    await measure("hidden again", none);
  }
  await app.quit();
  process.exit(0);
}

const clips = resolve(opt("clips"));
const answer = (id: string, clip: string, more: Json) => {
  const f = {
    format_id: "18",
    width: 1280,
    height: 720,
    url: `file://${join(clips, clip)}.mp4`,
    vcodec: "avc1.42001E",
  };
  const g = { ...f, acodec: "mp4a.40.2", protocol: "file", tbr: 900, fps: 30 };
  writeFileSync(
    join(fx, `${id}.json`),
    JSON.stringify({ id, title: id, duration: 120, formats: [g], requested_formats: [g], ...more }),
  );
};
const chapters = [
  { start_time: 0, end_time: 30, title: "Opening" },
  { start_time: 30, end_time: 90, title: "The long middle" },
  { start_time: 90, end_time: 120, title: "End" },
];
answer("chapters001", "wide", { chapters });
answer("plainvideo1", "wide", {});
answer("tallvideo01", "tall", { width: 608, height: 1080 });
answer("livevideo01", "wide", { live_status: "is_live", duration: null });
const play = async (id: string) => {
  await cli("play", `https://www.youtube.com/watch?v=${id}`);
  await until(async () => (await status()).state === "playing");
};

await play("chapters001");
await drive("use video");
await app.front().catch(() => console.log("     (something else holds the keyboard of this desktop)"));
const { width: W, height: H } = await size();
const lineY = H - 54;
const at = (s: number, w = W) => 12 + (s / 120) * (w - 24);

// ---- Hidden until the pointer moves
await drive("leave");
await sleep(0.5);
let b = await bar();
check("hidden while the video plays by itself", b.there && !b.shown && !b.in_tree && b.timers === 0, b);
await shot("hidden");
const before = await size();
await drive(`hover ${W / 2} ${H / 2}`);
await sleep(0.4);
b = await bar();
check("the pointer over the picture shows it", b.shown && b.layers.time?.on === true, b);
check("the picture keeps its size", JSON.stringify(await size()) === JSON.stringify(before));
check(
  "the line goes from side to side",
  layer(b, "line").x === 12 && Math.abs(layer(b, "line").w - (W - 24)) < 1,
  b.layers.line,
);
check("the time and the length", /^0:\d\d \/ 2:00$/.test(layer(b, "time").text ?? ""), b.layers.time);
check("no dot until the pointer is on the line", !layer(b, "dot").on && !layer(b, "tip").on, b.layers);
check("a gap between chapters", b.pieces === 3, b.pieces);
check(
  "a local file is loaded to the end",
  layer(b, "loaded").on && Math.abs(layer(b, "loaded").w - (W - 24)) < 2,
  b.layers.loaded,
);
await shot("shown");

// ---- The pointer on the line
await drive(`hover ${at(60)} ${lineY}`);
await sleep(0.3);
b = await bar();
const mid = (l: Layer) => l.x + l.w / 2;
check("the dot and the label come", layer(b, "dot").on && layer(b, "tip").on, b.layers);
check(
  "the label says the chapter and the time",
  layer(b, "tip text").text === "The long middle  ·  1:00",
  b.layers["tip text"],
);
check("over the pointer", Math.abs(mid(layer(b, "tip")) - at(60)) < 2, b.layers.tip);
await shot("hovered");
await drive(`hover 13 ${lineY}`);
b = await bar();
check("inside the picture at the edge", layer(b, "tip").x >= 12, b.layers.tip);

// ---- A click jumps, and is not one on the picture
let s = await status();
await drive(`click ${at(60)} ${lineY}`);
await sleep(0.8);
s = await status();
check("a click jumps there", Math.abs(s.position_s - 60.5) < 1.5 && s.state === "playing", s.position_s);
b = await bar();
check("the dot is there", Math.abs(mid(layer(b, "dot")) - at(s.position_s)) < 6, [b.layers.dot, at(s.position_s)]);
check("the keyboard stays with the picture", b.first === "VFView", b.first);

// ---- A drag is one seek, on release
let count = s.last_seek?.count ?? 0;
await drive(`down ${at(60)} ${lineY}`);
for (const t of [50, 40, 30, 20]) await drive(`move ${at(t)} ${lineY + 30}`);
s = await status();
check("no seek while dragging", s.last_seek?.count === count, [count, s.last_seek]);
b = await bar();
check(
  "the dot follows, also beside the line",
  Math.abs(mid(layer(b, "dot")) - at(20)) < 2 && layer(b, "tip").on,
  b.layers.dot,
);
check(
  "with the time there",
  layer(b, "tip text").text === "Opening  ·  0:20" && layer(b, "time").text === "0:20 / 2:00",
  b.layers.time,
);
await sleep(3.4);
check("it stays as long as it is held", (await bar()).shown);
await drive(`up ${at(20)} ${lineY + 30}`);
await sleep(0.7);
s = await status();
check(
  "one seek on release",
  s.last_seek?.count === count + 1 && Math.abs((s.last_seek?.to_s ?? 0) - 20) < 0.3,
  s.last_seek,
);
count = s.last_seek?.count ?? 0;

// ---- The buttons
await drive(`hover 24 ${H - 26}`);
await drive(`click 24 ${H - 26}`);
check("the play button pauses", await until(async () => (await status()).state === "paused", 2));
await drive("leave");
await sleep(3.5);
b = await bar();
check("paused, it stays, without a timer", b.shown && b.timers === 0, b.timers);
await shot("paused");
await drive(`click ${W / 2} ${H / 2}`);
check("a click on the picture does nothing", (await status()).state === "paused");
await drive(`click ${at(100)} ${lineY}`);
await sleep(0.6);
s = await status();
check("a click while paused jumps and stays paused", s.state === "paused" && Math.abs(s.position_s - 100) < 0.5, [
  s.state,
  s.position_s,
]);
check("with its picture", s.last_seek?.picture_ms != null, s.last_seek);
await drive("appearance light");
await sleep(0.4);
const light = (await shot("light")).bottom;
await drive("appearance dark");
await sleep(0.4);
check("the same in light and dark mode", light != null && (await shot("dark")).bottom === light);
await shot("paused-jump");
await drive(`click 24 ${H - 26} - 2`);
await sleep(0.5);
check(
  "a double-click on it is two presses, nothing else",
  (await status()).state === "paused" && ((await drive("windows")).video as Json).full === false,
);
await drive(`hover 64 ${H - 26}`);
await drive(`click 64 ${H - 26}`);
check("the sound button turns it on", await until(async () => !(await status()).muted, 2));
b = await bar();
check("its slider opens beside it", layer(b, "volume").on, b.layers.volume);
await drive(`click ${86 + 28} ${H - 26}`);
check(
  "and sets the volume",
  await until(async () => Math.abs((await status()).volume - 0.5) < 0.03, 2),
  (await status()).volume,
);
await shot("volume");
await drive(`click 64 ${H - 26}`);
check("the sound button mutes", await until(async () => (await status()).muted, 2));

// ---- Fading
await cli("resume");
await drive(`hover ${W / 2} ${H / 2}`);
await sleep(2);
await drive(`hover ${W / 2 + 5} ${H / 2}`);
await sleep(2);
check("still there 2 s after the last movement", (await bar()).shown);
await sleep(1.8);
b = await bar();
check("gone after 3 s", !b.shown && !b.in_tree && b.timers === 0, b);
await drive(`hover ${W / 2} ${H / 2}`);
await drive("leave");
await sleep(0.4);
check("gone when the pointer leaves the picture", !(await bar()).in_tree);
await drive(`click ${at(10)} ${lineY}`);
await sleep(0.4);
check(
  "hidden, a click there is on the picture",
  (await status()).last_seek?.to_s !== 10 && (await status()).position_s > 90,
);

// ---- The same menu, VoiceOver, the keys
await drive(`hover ${W / 2} ${H / 2}`);
const titles = ((await drive(`menu 24 ${H - 26}`)).items as { title: string }[]).map((i) => i.title);
check("a right-click on it has the Playback menu", titles.includes("Jump Step"), titles);
await drive("leave");
await sleep(0.4);
b = await bar();
check(
  "VoiceOver: a slider with a value",
  b.ax[0]?.role === "AXSlider" && /^1 minute, \d+ seconds of 2 minutes, End$/.test(b.ax[0]?.value ?? ""),
  b.ax[0],
);
check("and the buttons", b.ax[1]?.label === "Pause" && b.ax[2]?.label === "Turn the sound on", b.ax);
await cli("seek", "50");
await sleep(1.2);
await drive("axstep 0 1");
await sleep(0.6);
s = await status();
check("its step is 5 s", Math.abs((s.last_seek?.to_s ?? 0) - 56.3) < 1, s.last_seek);
await drive("key 124");
await sleep(0.6);
check(
  "the arrow keys work as before",
  Math.abs(((await status()).last_seek?.to_s ?? 0) - (s.last_seek?.to_s ?? 0) - 10.6) < 1,
  (await status()).last_seek,
);

// ---- Small, full screen, no chapters, live
await drive("resize 320 180");
await sleep(0.3);
let z = await size();
await drive(`hover ${at(60, z.width)} ${z.height - 54}`);
await sleep(0.3);
b = await bar();
check(
  "fits a small window",
  layer(b, "time").x + layer(b, "time").w <= z.width && layer(b, "tip").x >= 0 && layer(b, "tip").y >= 0,
  b.layers,
);
await shot("small");
await drive("resize 862 485");
await drive("leave");
await drive("send toggleFullScreen:");
await until(async () => ((await drive("windows")).video as Json).full === true);
await sleep(1.5);
z = await size();
await drive(`hover ${at(60, z.width)} ${z.height - 54}`);
await sleep(0.3);
b = await bar();
check("full screen: from side to side", Math.abs(layer(b, "line").w - (z.width - 24)) < 1 && b.shown, [
  z,
  b.layers.line,
]);
await drive(`click ${at(60, z.width)} ${z.height - 54}`);
await sleep(0.7);
check("and a click jumps", Math.abs((await status()).position_s - 60.5) < 1.5, (await status()).position_s);
await shot("full-screen");
await play("tallvideo01");
await sleep(0.5);
await drive(`hover ${at(60, z.width)} ${z.height - 54}`);
await sleep(0.3);
b = await bar();
check("beside black bars too", Math.abs(layer(b, "line").w - (z.width - 24)) < 1 && b.shown, [z, b.layers.line]);
await shot("black-bars");
await drive("leave");
await drive("send toggleFullScreen:");
await until(async () => ((await drive("windows")).video as Json).full === false);
await sleep(1.2);
await play("plainvideo1");
await drive(`hover ${at(60)} ${lineY}`);
await sleep(0.3);
b = await bar();
check("without chapters: one piece, the time alone", b.pieces === 1 && layer(b, "tip text").text === "1:00", [
  b.pieces,
  b.layers["tip text"],
]);
await drive("leave");
answer("slowvideo01", "wide", {});
writeFileSync(join(fx, "slowvideo01.slow"), "");
const slow = play("slowvideo01");
await sleep(1);
await drive(`hover ${at(60)} ${lineY}`);
await sleep(0.3);
check("not there while the next video loads", !(await bar()).shown);
await slow;
await drive(`hover ${at(60)} ${lineY}`);
await sleep(0.3);
b = await bar();
check("and then with that video's time", b.shown && /^0:0\d \/ 2:00$/.test(layer(b, "time").text ?? ""), b.layers.time);
await drive("leave");
await play("livevideo01");
await drive(`hover ${at(60)} ${lineY}`);
await sleep(0.3);
b = await bar();
check("live: it says so, with no length", layer(b, "time").text === "●  Live" && !layer(b, "tip").on, b.layers);
count = (await status()).last_seek?.count ?? 0;
await drive(`click ${at(60)} ${lineY}`);
await sleep(0.4);
check("and a click does not jump", ((await status()).last_seek?.count ?? 0) === count);
await shot("live");
await cli("play", "https://www.youtube.com/watch?v=missing0001");
await sleep(1.5);
await drive(`hover ${W / 2} ${H / 2}`);
check("no bar for a video that cannot be played", !(await bar()).shown);
await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
