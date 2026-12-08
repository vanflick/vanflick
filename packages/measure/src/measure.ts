#!/usr/bin/env bun
// Measures the app's idle and playing memory (method: docs/memory.md):
// physical footprint of the whole process tree every second (every 100 ms until the first frame), a 30 s warm-up after
// the first frame, then a 300 s window; median and p95 per phase; the lifetime peak; `footprint` once mid-window.
//   bun packages/measure/src/measure.ts --bin target/release/<command> --url <youtube url> [--codec vp9] [--warmup 30]
//     [--window 300] [--idle 60] [--options "<options flags>"] [--out measurements/<stamp>]
// --options sets playback options before the video, e.g. --options "--audio-only on" or "--hw-decode off --buffer small".
// The app runs on its own socket and an empty settings folder (built-in defaults apply), muted at the source.
// # PROCESS-STORM-OK: the sampling loops read kernel counters; the only processes spawned are one app, one play
// command, and one status command every 10 s, each awaited before the next.
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { allPids, isolateState, mem, tree } from "./proc.ts";

const argv = process.argv.slice(2);
const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
const bin = opt("bin");
const url = opt("url");
const codec = opt("codec", "auto");
const warmupSecs = Number(opt("warmup", "30"));
const windowSecs = Number(opt("window", "300"));
const idleSecs = Number(opt("idle", "60"));
const options = opt("options", "").split(" ").filter(Boolean);
const stamp = new Date().toISOString().replace(/[:.]/g, "-");
const out = opt("out", join("measurements", `${stamp}_${codec}`));
mkdirSync(out, { recursive: true });
const scratch = mkdtempSync(join(tmpdir(), "measure-"));
isolateState(scratch);
const sock = join(scratch, "control.sock");
const cfg = join(scratch, "settings");
mkdirSync(cfg);

const MB = 1048576;
const now = () => performance.now() / 1000;
const sleep = (s: number) => Bun.sleep(s * 1000);
const rows: string[] = ["t_s,phase,tree_footprint_mb,app_footprint_mb,app_rss_mb,helpers"];
const events: Record<string, unknown>[] = [];
const t0 = now();
const log = (e: Record<string, unknown>) => {
  events.push({ t: Number((now() - t0).toFixed(3)), ...e });
  console.error(JSON.stringify(e));
};

async function cli(...a: string[]): Promise<Record<string, unknown>> {
  const p = Bun.spawn([bin, ...a, "--socket", sock, "--config-dir", cfg], {
    env: process.env,
    stdout: "pipe",
    stderr: "pipe",
  });
  const [o] = await Promise.all([new Response(p.stdout).text(), p.exited]);
  try {
    return JSON.parse(o) as Record<string, unknown>;
  } catch {
    return { raw: o };
  }
}

let appPid = 0;
// Processes that existed before the app started never count as its helpers.
const preexisting = new Set(allPids());
function sample(label: string): number {
  let total = 0;
  let app = 0;
  let rss = 0;
  const helpers: string[] = [];
  for (const p of tree(appPid, preexisting)) {
    const m = mem(p.pid);
    if (!m) continue;
    total += m.footprint;
    if (p.pid === appPid) {
      app = m.footprint;
      rss = m.rss;
    } else helpers.push(`${p.name}:${(m.footprint / MB).toFixed(1)}`);
  }
  const cols = [(now() - t0).toFixed(2), label, (total / MB).toFixed(2), (app / MB).toFixed(2), (rss / MB).toFixed(2)];
  rows.push([...cols, helpers.join(" ")].join(","));
  return total;
}

async function phase(name: string, secs: number): Promise<number[]> {
  const vals: number[] = [];
  const end = now() + secs;
  while (now() < end) {
    vals.push(sample(name));
    await sleep(1);
  }
  return vals;
}

const q = (v: number[], p: number) => {
  const s = v.toSorted((a, b) => a - b);
  return s.length ? (s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))] ?? 0) / MB : Number.NaN;
};
const stats = (v: number[]) => ({
  median_mb: +q(v, 0.5).toFixed(1),
  p95_mb: +q(v, 0.95).toFixed(1),
  max_mb: +q(v, 1).toFixed(1),
  n: v.length,
});

// 1. Start the app (its window stays hidden until a video plays) and measure idle.
const app = Bun.spawn([bin, "app", "--socket", sock, "--config-dir", cfg], {
  env: process.env,
  stdout: "ignore",
  stderr: "ignore",
});
appPid = app.pid;
for (let i = 0; i < 100; i++) {
  await sleep(0.1);
  if ((await cli("status")).state) break;
}
log({ ev: "app-started", pid: appPid });
if (options.length) log({ ev: "options", status: (await cli("options", ...options)).options });
await sleep(5);
const idleBefore = await phase("idle", idleSecs);

// 2. Play (muted at the source), sampling every 100 ms until the first frame is on the layer.
const playT = now();
const play = Bun.spawn([bin, "play", url, "--codec", codec, "--mute", "--socket", sock, "--config-dir", cfg], {
  env: process.env,
  stdout: "pipe",
});
const playOut = new Response(play.stdout).text();
const startup: number[] = [];
while (play.exitCode === null) {
  startup.push(sample("startup"));
  await sleep(0.1);
}
const first = JSON.parse(await playOut) as Record<string, unknown>;
const firstFrameS = +(now() - playT).toFixed(2);
log({ ev: "first-frame", secs: firstFrameS, state: first.state, stream: first.stream, error: first.error });
if (first.state !== "playing") {
  await cli("quit");
  throw new Error(`did not play: ${JSON.stringify(first)}`);
}
const warm = await phase("warmup", warmupSecs);
const win: number[] = [];
const probes: Record<string, unknown>[] = [];
let footprintMid = "";
const winEnd = now() + windowSecs;
let nextProbe = now();
let midDone = false;
while (now() < winEnd) {
  win.push(sample("window"));
  if (now() >= nextProbe) {
    const s = await cli("status");
    probes.push({
      t: +(now() - t0).toFixed(1),
      on_screen: s.window_on_screen,
      state: s.state,
      position_s: s.position_s,
      frames: s.frames,
      memory: s.memory,
    });
    nextProbe += 10;
    if (s.state !== "playing") log({ ev: "not-playing", status: s });
  }
  if (!midDone && now() > winEnd - windowSecs / 2) {
    midDone = true;
    const f = Bun.spawnSync(["footprint", "-p", String(appPid)], { stdout: "pipe", stderr: "pipe" });
    writeFileSync(join(out, "footprint-mid.txt"), f.stdout);
    footprintMid = f.exitCode === 0 ? "footprint-mid.txt" : `footprint failed: ${f.stderr.toString().slice(0, 200)}`;
  }
  await sleep(1);
}
const final = await cli("status");
// A covered window is cheaper to draw, so such a run is kept but marked and left out of the medians.
const covered = probes.filter((p) => p.on_screen === false).length;
const stalled = probes.filter((p) => p.state !== "playing").length;
const runStatus = stalled > 0 ? "stopped-playing" : covered > 0 ? "occluded" : "ok";

// 3. Stop (the stream and decoder are released, the window stays) and measure idle again.
await cli("stop");
await sleep(5);
const idleAfter = await phase("idle-after-stop", idleSecs);
const lifetime = mem(appPid)?.peak ?? 0;
await cli("quit");
await app.exited;

const result = {
  method: "physical footprint of the app's process tree (app, descendants, helpers it is responsible for), 1 s samples",
  status: runStatus,
  covered_probes: covered,
  url,
  codec,
  options,
  warmup_s: warmupSecs,
  window_s: windowSecs,
  stream: first.stream,
  first_frame_s: firstFrameS,
  idle_before_play: stats(idleBefore),
  startup: stats(startup),
  warmup: stats(warm),
  playing_window: stats(win),
  idle_after_stop: stats(idleAfter),
  app_lifetime_peak_mb: +(lifetime / MB).toFixed(1),
  final_status: {
    state: final.state,
    position_s: final.position_s,
    frames: final.frames,
    hardware_decoder: final.hardware_decoder,
    decoders: final.decoders,
  },
  probes,
  footprint_mid: footprintMid,
  machine: {
    chip: Bun.spawnSync(["sysctl", "-n", "machdep.cpu.brand_string"]).stdout.toString().trim(),
    macos: Bun.spawnSync(["sw_vers", "-productVersion"]).stdout.toString().trim(),
  },
};
writeFileSync(join(out, "samples.csv"), `${rows.join("\n")}\n`);
writeFileSync(join(out, "events.json"), JSON.stringify(events, null, 2));
writeFileSync(join(out, "result.json"), JSON.stringify(result, null, 2));
console.log(JSON.stringify(result, null, 2));
