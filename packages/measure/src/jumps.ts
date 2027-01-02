#!/usr/bin/env bun
// Jumps with ] and [ in the running app (docs/jumps.md): sound and picture from two addresses on a server of this
// process, which limits the speed as YouTube does, counts the requests and can refuse; nothing goes to YouTube. Needs a
// desktop session and a build with debug assertions. Muted.
//   bun packages/measure/src/jumps.ts --bin target/debug/<command> --clips fixtures/yt [--kind webm|mp4|4k]
//     [--drive <library>] [--shots <dir>]                                     about 50 s for each kind
//   ... --times [--line <bytes a second>] [--buffer small] only prints how soon how much is loaded, how long jumps take,
//   and the memory: also works with builds without jumps
// The clips (v.webm and a.webm, v.mp4 and a.m4a; fragmented with their index in front, as YouTube's) are made by
// scripts/jump-clips.sh.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";
import { cpuSeconds } from "./proc.ts";
import { serve } from "./stream-server.ts";

const kind = opt("kind", "webm");
const [picture, sound] =
  kind === "webm" ? ["v.webm", "a.webm"] : kind === "4k" ? ["v4k.mp4", "a4k.m4a"] : ["v.mp4", "a.m4a"];
const length = kind === "4k" ? 200 : 634;
const clips = resolve(opt("clips"));
const times = argv.includes("--times");
const shots = resolve(opt("shots", join("measurements", "jumps")));
mkdirSync(shots, { recursive: true });
let refuse = false;
let refuseNext = 0;
let speed = Number(opt("line", kind === "4k" ? "9e6" : "3e6")); // 24 Mbit/s for each address, 72 for 4K
let slowSound = Number.POSITIVE_INFINITY;
const pace = (file: string) => statSync(join(clips, file)).size / length;
const server = await serve(
  clips,
  (file) => (file === sound ? Math.min(speed, slowSound) : speed),
  80,
  () => refuse || refuseNext-- > 0,
  () => 0,
  pace,
);
const fx = mkdtempSync(join(tmpdir(), "jumps-"));
const base = `http://127.0.0.1:${server.port}`;
const kbps = (file: string) => (statSync(join(clips, file)).size * 8) / length / 1000;
const v = { format_id: "1", url: `${base}/${picture}`, protocol: "https", acodec: "none", tbr: kbps(picture) };
const a = { format_id: "2", url: `${base}/${sound}`, protocol: "https", vcodec: "none", tbr: kbps(sound) };
// As yt-dlp's answers say for YouTube: more than this in one request comes slowly.
const downloader_options = { http_chunk_size: 10 << 20 };
const formats = [
  {
    ...v,
    downloader_options,
    vcodec: kind !== "webm" ? "avc1.640028" : "vp09.00.40.08",
    width: kind === "4k" ? 3840 : 1920,
    height: kind === "4k" ? 2160 : 1080,
    fps: 60,
  },
  { ...a, downloader_options, acodec: kind !== "webm" ? "mp4a.40.2" : "opus", language: "en", language_preference: -1 },
];
writeFileSync(
  join(fx, "answer.json"),
  JSON.stringify({ id: "jumps000001", title: "Jumps", duration: length, formats, requested_formats: formats }),
);
const app = await start(resolve(opt("bin")), fx, undefined, `cat "${fx}/answer.json"`);
const { cli, drive } = app;

interface Status extends Json {
  state: string;
  position_s: number;
  frames: { enqueued: number };
  stream: { audio_language: string };
  sync: { sound_late_ms: number } | null;
  loaded: { from_s: number; to_s: number; files_mb: number } | null;
  last_seek: { to_s: number; picture_ms: number | null; count: number } | null;
}
// One connection to the app's socket: quicker than the command line.
let take: (line: string) => void = () => {};
let text = "";
const link = await Bun.connect({
  unix: app.where[1] as string,
  socket: {
    data(_, d) {
      text += d.toString();
      const end = text.indexOf("\n");
      if (end < 0) return;
      take(text.slice(0, end));
      text = text.slice(end + 1);
    },
  },
});
const rpc = (method: string, params: Json = {}): Promise<Status> =>
  new Promise((ok, bad) => {
    take = (line) => {
      const r = JSON.parse(line) as { result?: Status; error?: { message: string } };
      if (r.result) ok(r.result);
      else bad(new Error(`${method}: ${r.error?.message}`));
    };
    link.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method, params })}\n`);
  });
const status = () => rpc("status");
const until = async (f: (s: Status) => boolean, secs = 10) => {
  const end = Date.now() + secs * 1000;
  for (;;) {
    const s = await status();
    if (f(s)) return s;
    if (Date.now() > end) return null;
    await sleep(0.005);
  }
};
let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
/** Requests for a new place: those that go on where the one before ended, or repeat it, are not counted. */
const requests = () =>
  server.asked.filter((x, i) => {
    const before = server.asked.slice(0, i).findLast((y) => y.file === x.file);
    return !before || (before.to !== x.from && before.from !== x.from);
  }).length;
/** The player's temporary files: they have no name, so only the process that has them open can be asked. */
const files = async () => {
  const pid = String((await status()).player_pid ?? "");
  if (!pid) return 0;
  const l = Bun.spawnSync(["/usr/sbin/lsof", "-p", pid, "-Fn"]).stdout.toString();
  return l.split("\n").filter((n) => n.includes("com.vanjobber.player.") && !n.endsWith(".sock")).length;
};
const named = () => readdirSync(tmpdir()).filter((f) => /^com\.vanjobber\.player\.\d+\.\d+$/.test(f));
/** The time until pictures come from the new place: the position is there and frames are handed over again. */
const timed = async (to: { delta_s: number } | { position_s: number }) => {
  const before = await status();
  const n = requests();
  const t0 = performance.now();
  const after = await rpc("seek", to).catch((e: Error) => e.message);
  if (typeof after === "string") return { ms: null, requests: 0, from: before.position_s, at: 0, first: after };
  const aim = "delta_s" in to ? before.position_s + to.delta_s : to.position_s;
  const near = (s: Status) => Math.abs(s.position_s - aim) < 6;
  const there = await until((s) => near(s) && s.frames.enqueued > after.frames.enqueued + 1, 15);
  const ms = Math.round(performance.now() - t0);
  await sleep(0.5);
  const s = await status();
  return {
    ms: there ? ms : null,
    requests: requests() - n,
    from: before.position_s,
    at: s.position_s,
    first: s.last_seek?.picture_ms ?? "?",
  };
};
await cli("play", "https://www.youtube.com/watch?v=jumps000001", "--no-wait");
if (argv.includes("--buffer")) await cli("options", "--buffer", opt("buffer"));
const began = await until((s) => s.state === "playing", 15);
if (!began) throw new Error(`does not play: ${JSON.stringify(await status())}`);
const started = performance.now();
if (times) {
  for (const t of [2, 4, 8]) {
    await sleep(Math.max(0, t - (performance.now() - started) / 1000));
    const s = await status();
    console.log(`${t} s: loaded ${((s.loaded?.to_s ?? s.position_s) - s.position_s).toFixed(1)} s ahead`);
  }
  for (const d of [10, 30]) {
    const r = await timed({ delta_s: d });
    console.log(`early +${d} s: ${r.ms} ms, ${r.requests} requests`);
  }
  await sleep(4);
} else await sleep(8);

if (times) {
  const s = await status();
  const m = s.memory as { footprint_mb: number; player: { footprint_mb: number; peak_mb: number } };
  console.log(`${kind}: ${server.asked.length} requests so far; loaded ${JSON.stringify(s.loaded)}`);
  console.log(`memory: app ${m.footprint_mb} MB, player ${m.player.footprint_mb} MB (peak ${m.player.peak_mb})`);
  const pid = Number(s.player_pid);
  const [cpu, t0] = [cpuSeconds(pid) ?? 0, performance.now()];
  await sleep(10);
  const used = (((cpuSeconds(pid) ?? 0) - cpu) / (performance.now() - t0)) * 1e5;
  console.log(`processor: player ${used.toFixed(1)} % of one core over 10 s`);
  // The build before shows no new picture while paused, so these jumps are made while it plays.
  for (const d of [5, 10, 30, -30, -10, -5, 60, -60]) {
    const r = await timed({ delta_s: d });
    console.log(
      `${d > 0 ? "+" : ""}${d} s: ${r.ms} ms (first picture ${r.first} ms), ${r.requests} requests, ${r.from} -> ${r.at}`,
    );
  }
  for (const p of kind === "4k" ? [180, 140] : [400, 200]) {
    const r = await timed({ position_s: p });
    console.log(`to ${p} s: ${r.ms} ms, ${r.requests} requests, -> ${r.at}`);
  }
  console.log(`${server.asked.length} requests in all, on ${server.connections()} connections`);
  console.log(JSON.stringify(server.asked.map((x) => [x.file, x.from, x.to - x.from, x.sent])));
  const e = (await status()).memory as { player: { footprint_mb: number; peak_mb: number } };
  console.log(`memory after: player ${e.player.footprint_mb} MB (peak ${e.player.peak_mb})`);
  link.end();
  await app.quit();
  server.close();
  process.exit(0);
}

// ---- Loading ahead: one request for each address
check("two places asked for, one in each address", requests() === 2, server.asked);
const parts = server.asked.filter((x) => x.file === picture);
check(
  `in parts the server sends fast (${parts.length} of the picture)`,
  parts.length > 1 && server.asked.every((x) => x.to - x.from <= 10 << 20),
  server.asked,
);
let s = await status();
check("much more than the usual 5 s is loaded", (s.loaded?.to_s ?? 0) > s.position_s + 20, s.loaded);
check("from the start", s.loaded?.from_s === 0, s.loaded);
check("in two temporary files", (await files()) === 2 && (s.loaded?.files_mb ?? 0) > 5, [await files(), s.loaded]);
check("that have no name", named().length === 0, named());

// ---- Jumps inside what is loaded
const jump = async (direction: string, by_s: number) => {
  const b = await status();
  const n = requests();
  await rpc("jump", { direction, by_s });
  const e = await until((x) => x.last_seek?.picture_ms != null && x.last_seek.count > (b.last_seek?.count ?? 0));
  await sleep(1.1);
  return { b, e, n: requests() - n, want: b.position_s + (direction === "back" ? -by_s : by_s) };
};
for (const [d, by] of [
  ["forward", 5],
  ["forward", 10],
  ["back", 10],
  ["forward", 2],
  ["back", 5],
] as const) {
  const r = await jump(d, by);
  const to = r.e?.last_seek?.to_s ?? -1;
  check(`${d} ${by} s goes exactly there`, Math.abs(to - r.want) < 0.2, [to, r.want]);
  check(
    `  without a request, in ${r.e?.last_seek?.picture_ms} ms`,
    r.n === 0 && (r.e?.last_seek?.picture_ms ?? 1e4) < 900,
    r,
  );
}
s = await status();
check("sound and picture are in step", Math.abs(s.sync?.sound_late_ms ?? 1e4) < 45, s.sync);
check("the sound's language stays", s.stream.audio_language === "en", s.stream);

// ---- The keys
await drive("use video");
await app.front();
const words = async () =>
  ((await drive("views")).controls as { value: string }[])
    .map((c) => c.value.trim())
    .filter((t) => /\d (s|min)$|^(Start|End)$/.test(t));
const press = (code: number, chars: string, plain = chars, flags = "-") =>
  drive(`typed ${code} ${chars} ${plain} ${flags}`);
const went = async (what: string, by: number, keys: () => Promise<unknown>, label: string) => {
  await sleep(1.1);
  const b = await status();
  const n = requests();
  await keys();
  await sleep(0.15);
  const seen = await words();
  await sleep(0.6);
  const e = await status();
  const d = (e.last_seek?.to_s ?? -1) - b.position_s;
  check(what, Math.abs(d - by) < 0.6, [b.position_s, e.last_seek]);
  check(`  the picture says ${label}`, seen.includes(label), seen);
  const seeks = (e.last_seek?.count ?? 0) - (b.last_seek?.count ?? 0);
  check(`  ${seeks} seeks, no request`, seeks >= 1 && seeks <= 2 && requests() === n, [seeks, requests() - n]);
};
await went("] jumps 10 s forward", 10, () => press(30, "]"), "+10 s");
await app.drive(`grab ${join(shots, `jump-${kind}.png`)}`);
await went("[ jumps back", -10, () => press(33, "["), "−10 s");
await went(
  "three presses are 30 s",
  30,
  async () => {
    for (let i = 0; i < 3; i++) await press(30, "]").then(() => sleep(0.1));
  },
  "+30 s",
);
await went("the arrows still go 10 s", -10, () => drive("key 123"), "−10 s");
await went("Option-5 on a German keyboard types [", -10, () => press(23, "[", "5", "alt"), "−10 s");
await went("the key right of P jumps there too", -10, () => press(33, "ü"), "−10 s");
await cli("options", "--jump-step", "5");
await went(
  "held for a second: a few presses, not thirty",
  30,
  async () => {
    for (let i = 0; i < 27; i++) await press(30, "]", "]", i ? "held" : "-").then(() => sleep(0.033));
  },
  "+30 s",
);
const menu = (await drive("menu 200 100")) as { items: { title: string; items?: { title: string; on: boolean }[] }[] };
check(
  "the menu says the step",
  menu.items.some((i) => i.title === "Jump Forward 5 Seconds") &&
    !!menu.items.find((i) => i.title === "Jump Step")?.items?.find((i) => i.title === "5 Seconds")?.on,
  menu.items,
);
await drive("choose Jump Step|10 Seconds");
await sleep(0.3);
check("and changes it", ((await status()).options as Json).jump_step_s === 10);

// ---- Paused stays paused; the start; a text field
await rpc("pause");
await went("paused, a jump works", 10, () => press(30, "]"), "+10 s");
s = await status();
check("and stays paused", s.state === "paused", s.state);
check(`with the new picture, in ${s.last_seek?.picture_ms} ms`, s.last_seek?.picture_ms != null, s.last_seek);
await rpc("seek", { position_s: 3 });
await until((x) => x.last_seek?.picture_ms != null);
await sleep(0.3);
await press(33, "[");
await sleep(0.3);
s = await status();
check("stops at the start", s.last_seek?.to_s === 0 && s.state === "paused", s.last_seek);
await rpc("resume");
await drive("use app");
await drive("show");
await drive("key 3 cmd");
const count = (await status()).last_seek?.count;
await drive("text [a]");
const field = ((await drive("views")).controls as { value: string; class: string }[]).map((c) => c.value);
check("in the search field [ and ] are text", field.includes("[a]"), field);
check("and the video does not jump", (await status()).last_seek?.count === count);

// ---- Outside what is loaded, at a slow server, and one that refuses
speed = 1_000_000;
let n = requests();
await rpc("seek", { position_s: 300 });
const far = await until((x) => x.last_seek?.picture_ms != null, 15);
check(
  `a place not loaded asks once for each address (${far?.last_seek?.picture_ms} ms)`,
  !!far && requests() - n <= 2,
  server.asked.slice(n),
);
check("it plays on there", !!(await until((x) => x.state === "playing" && x.position_s > 301, 15)), await status());
speed = 3_000_000;
await sleep(3);
n = requests();
await rpc("jump", { direction: "back", by_s: 2 });
await sleep(0.5);
check("back after that needs no request", requests() === n, server.asked.slice(n));
// (Once the ring is full: the next part is asked for about every 25 s.)
await until((x) => (x.loaded?.to_s ?? 0) > x.position_s + 60, 20);
refuse = true;
n = requests();
await rpc("jump", { direction: "forward", by_s: 2 });
await sleep(1);
s = await status();
check("a server that refuses does not matter inside it", s.state === "playing" && requests() === n, [s.state, s.error]);
refuse = false;
// One part is refused while it plays: it is asked for again and nobody notices.
const next = async (times: number, by_s: number) => {
  refuseNext = times;
  n = server.asked.length;
  await rpc("jump", { direction: "forward", by_s });
  await until(() => refuseNext < 0, 20);
};
await next(1, 30);
const states = new Set<string>();
for (let i = 0; i < 20; i++) {
  states.add((await status()).state);
  await sleep(0.1);
}
check("a part that is refused once is not noticed", [...states].join() === "playing", [...states]);
check("and is asked for again", server.asked.slice(n).filter((x) => x.from === server.asked[n]?.from).length === 2, [
  server.asked.slice(n),
]);
// Refused for good: a new answer, as for any refused stream, and on from there.
await until((x) => (x.loaded?.to_s ?? 0) > x.position_s + 65, 20);
const aim = (await status()).position_s + 50;
await next(4, 50);
const on = await until((x) => x.state === "playing" && x.position_s > aim + 1, 20);
check("refused for good: a new answer, and on from there", !!on && on.position_s < aim + 15, [aim, await status()]);
// A jump to a place that is refused.
refuseNext = 1;
await rpc("seek", { position_s: 200 });
const there = await until((x) => x.state === "playing" && x.position_s > 200.5, 20);
check("a jump that is refused gets there with a new answer", !!there && there.position_s < 210, await status());

// ---- The end, and the files
await rpc("seek", { position_s: 625 });
await until((x) => x.last_seek?.picture_ms != null, 15);
await sleep(0.5);
await rpc("jump", { direction: "forward", by_s: 300 });
const ended = await until((x) => x.state === "ended", 8);
check("past the end it stops at the end", ended?.video_id === "jumps000001", await status());
await rpc("jump", { direction: "back", by_s: 30 });
check(
  "and [ goes back from there",
  !!(await until((x) => x.state === "playing" && x.position_s > 600 && x.position_s < 608, 10)),
  await status(),
);
const pid = String((await status()).player_pid);
Bun.spawnSync(["/bin/kill", "-9", pid]);
await sleep(0.6);
check("a player that is killed leaves no file", named().length === 0, named());
await drive("use video");
await drive("show");
await drive("key 49");
await until((x) => x.state === "playing", 10);
check("the next one has its own", (await files()) === 2, await files());
await rpc("stop");
await sleep(0.3);
check("nothing is left after a stop", named().length === 0, named());

// ---- A start at a position, with a sound that takes longer than the picture waits for it
slowSound = 2 * pace(sound) * 0.6;
await cli("play", "https://www.youtube.com/watch?v=jumps000001", "--start", "400", "--no-wait");
const late = await until((x) => x.sync != null, 20);
check("a sound that comes late plays the picture's place", Math.abs(late?.sync?.sound_late_ms ?? 1e9) < 45, late?.sync);
check("which is the start position", Math.abs((late?.position_s ?? 0) - 400) < 15, late?.position_s);
link.end();
await app.quit();
server.close();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
