#!/usr/bin/env bun
// Long playback and display-sleep tests (method: docs/memory.md, "Long playback and sleep"):
// one muted video played for --minutes (looped from the start when it ends), the physical footprint of the whole
// process tree (app, player, extractor, decoder service) read every second, and the app's status every 10 s. The result
// is the trend: a least-squares slope per process after the warm-up, and the first and last 10 minutes' medians, so
// steady growth (a leak) shows as a positive slope that the noise does not explain.
//   bun packages/measure/src/soak.ts --bin target/release/<command> --url <youtube url> [--codec vp9] [--minutes 60]
//     [--warmup 5] [--sleep-at <min> --sleep-for <min>] [--out measurements/<stamp>_soak] [--probe-every 10]
//     [--settings <dir>]
// --probe-every: seconds between status reads; each read records the freeze watchdog's state (a stall starting, its
// facts, and how it ended), the recoveries from a freeze (each one's record as last seen, with its gap), the frame
// counters and the app's memory. CPU of the whole tree is read with the footprint.
// --settings: a settings folder to use instead of an empty one (for example one whose extractor reuses a cached answer).
// --sleep-at puts the display to sleep (`pmset displaysleepnow`, an action that changes no setting) at that minute and
// wakes it (`caffeinate -u`, declared user activity) --sleep-for minutes later; whether the session locked is read
// from the console state. Playback must be running again within 30 s of the wake.
// # PROCESS-STORM-OK: the sampling loop reads kernel counters; the only processes spawned are one app, one play command,
// one status command every 10 s, and the two display commands, each awaited before the next.
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { allPids, cpuSeconds, isolateState, mem, tree } from "./proc.ts";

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
const minutes = Number(opt("minutes", "60"));
const warmupMin = Number(opt("warmup", "5"));
const sleepAt = argv.includes("--sleep-at") ? Number(opt("sleep-at")) : null;
const sleepFor = Number(opt("sleep-for", "5"));
const probeEvery = Number(opt("probe-every", "10"));
const stamp = new Date().toISOString().replace(/[:.]/g, "-");
const out = opt("out", join("measurements", `${stamp}_soak`));
mkdirSync(out, { recursive: true });
const scratch = mkdtempSync(join(tmpdir(), "soak-"));
isolateState(scratch);
const sock = join(scratch, "control.sock");
const cfg = argv.includes("--settings") ? opt("settings") : join(scratch, "settings");
mkdirSync(cfg, { recursive: true });

const MB = 1048576;
const now = () => performance.now() / 1000;
const sleep = (s: number) => Bun.sleep(s * 1000);
const t0 = now();
const events: Record<string, unknown>[] = [];
const log = (e: Record<string, unknown>) => {
  const row = { t: Number((now() - t0).toFixed(1)), ...e };
  events.push(row);
  console.error(JSON.stringify(row));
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

function consoleLocked(): boolean {
  const r = Bun.spawnSync(["ioreg", "-n", "Root", "-d1", "-a"], { stdout: "pipe" });
  return /<key>IOConsoleLocked<\/key>\s*<true\/>/.test(r.stdout.toString());
}

// Samples: t, tree, app, player, decoder service (MB), and the tree's CPU since the last sample (100 = one core).
interface Sample {
  t: number;
  tree: number;
  app: number;
  player: number;
  decoder: number;
  cpu: number;
}
const samples: Sample[] = [];
const rows = ["t_s,tree_mb,app_mb,player_mb,decoder_mb,tree_cpu_pct,others"];
const cpuLast = new Map<number, number>();
let cpuAt = 0;
let appPid = 0;
const preexisting = new Set(allPids());
function sample(): void {
  const s: Sample = { t: now() - t0, tree: 0, app: 0, player: 0, decoder: 0, cpu: 0 };
  const others: string[] = [];
  let cpuDelta = 0;
  for (const p of tree(appPid, preexisting)) {
    const m = mem(p.pid);
    if (!m) continue;
    const c = cpuSeconds(p.pid);
    if (c !== null) {
      const before = cpuLast.get(p.pid);
      if (before !== undefined) cpuDelta += Math.max(0, c - before);
      cpuLast.set(p.pid, c);
    }
    const v = m.footprint / MB;
    s.tree += v;
    if (p.pid === appPid) s.app = v;
    else if (p.name === "vanflick" || p.name.startsWith("vanflick")) s.player += v;
    else if (p.name.startsWith("VTDecoderXPC")) s.decoder += v;
    else others.push(`${p.name}:${v.toFixed(1)}`);
  }
  if (cpuAt > 0) s.cpu = (cpuDelta / (s.t - cpuAt)) * 100;
  cpuAt = s.t;
  samples.push(s);
  rows.push(
    [
      s.t.toFixed(1),
      s.tree.toFixed(2),
      s.app.toFixed(2),
      s.player.toFixed(2),
      s.decoder.toFixed(2),
      s.cpu.toFixed(1),
      others.join(" "),
    ].join(","),
  );
}

const med = (v: number[]) => {
  const s = v.toSorted((a, b) => a - b);
  return s[Math.floor(s.length / 2)] ?? Number.NaN;
};

/** Least-squares slope in MB per hour, its standard error, and the medians of the first and last 10 minutes. */
function trend(pick: (s: Sample) => number, from: number, to: number) {
  const pts = samples.filter((s) => s.t >= from && s.t <= to);
  const n = pts.length;
  if (n < 3) return null;
  const xs = pts.map((p) => p.t / 3600);
  const ys = pts.map(pick);
  const mx = xs.reduce((a, b) => a + b, 0) / n;
  const my = ys.reduce((a, b) => a + b, 0) / n;
  let sxy = 0;
  let sxx = 0;
  for (let i = 0; i < n; i++) {
    sxy += ((xs[i] ?? 0) - mx) * ((ys[i] ?? 0) - my);
    sxx += ((xs[i] ?? 0) - mx) ** 2;
  }
  const slope = sxy / sxx;
  let sse = 0;
  for (let i = 0; i < n; i++) sse += ((ys[i] ?? 0) - (my + slope * ((xs[i] ?? 0) - mx))) ** 2;
  const se = Math.sqrt(sse / (n - 2) / sxx);
  const first = pts.filter((p) => p.t < from + 600).map(pick);
  const last = pts.filter((p) => p.t > to - 600).map(pick);
  return {
    slope_mb_per_hour: +slope.toFixed(2),
    slope_se: +se.toFixed(2),
    first_10min_median_mb: +med(first).toFixed(1),
    last_10min_median_mb: +med(last).toFixed(1),
    min_mb: +Math.min(...ys).toFixed(1),
    max_mb: +Math.max(...ys).toFixed(1),
    n,
  };
}

// 1. Start the app and play, muted at the source.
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
const first = await cli("play", url, "--codec", codec, "--mute");
log({ ev: "first-frame", state: first.state, stream: first.stream, error: first.error });
if (first.state !== "playing") {
  await cli("quit");
  throw new Error(`did not play: ${JSON.stringify(first)}`);
}

// 2. Play for the whole run, sampling every second and reading status every 10 s.
const end = t0 + minutes * 60;
const probes: Record<string, unknown>[] = [];
let nextProbe = now();
let loops = 0;
let slept = false;
let wokeAt: number | null = null;
let resumedAt: number | null = null;
let lastPos = -1;
let stalls = 0;
// The freeze watchdog, as seen in status: one record per stall (its facts when first seen, and how it ended).
const watchdogStalls: Record<string, unknown>[] = [];
let inStall: Record<string, unknown> | null = null;
// Recoveries (the layer flushed or replaced, frames timed by the layer's clock), keyed by their own time and kind; the
// count in status restarts with each loop, so each record is kept as last seen (its gap is filled in after it).
const recoveries = new Map<string, Record<string, unknown>>();
const sleepLog: Record<string, unknown> = {};
while (now() < end) {
  sample();
  if (now() >= nextProbe) {
    nextProbe += probeEvery;
    const s = await cli("status");
    const stall = (s.stall ?? null) as Record<string, unknown> | null;
    if (stall && !inStall) {
      inStall = { t: +(now() - t0).toFixed(1), loop: loops, first_seen: stall };
      watchdogStalls.push(inStall);
      log({
        ev: "watchdog-stall",
        loop: loops,
        for_s: stall.for_s,
        position_s: stall.position_s,
        signal: stall.signal,
      });
    } else if (!stall && inStall) {
      inStall.ended = { t: +(now() - t0).toFixed(1), state: s.state, last_stall: s.last_stall };
      log({ ev: "watchdog-stall-ended", last: s.last_stall });
      inStall = null;
    }
    const rec = (s.last_recovery ?? null) as Record<string, unknown> | null;
    if (rec) {
      const key = `${loops}:${rec.unix_s}:${rec.kind}:${rec.position_s}`;
      if (!recoveries.has(key))
        log({ ev: "recovery", loop: loops, kind: rec.kind, trigger: rec.trigger, position_s: rec.position_s });
      recoveries.set(key, { t: +(now() - t0).toFixed(1), loop: loops, count_in_loop: s.recoveries, ...rec });
    }
    const pos = typeof s.position_s === "number" ? s.position_s : -1;
    probes.push({
      t: +(now() - t0).toFixed(1),
      state: s.state,
      position_s: s.position_s,
      on_screen: s.window_on_screen,
      frames: s.frames,
      stalls: s.stalls,
      recoveries: s.recoveries,
      memory: s.memory,
    });
    if (s.state === "ended") {
      loops++;
      log({ ev: "loop", n: loops });
      await cli("resume");
    } else if (
      (s.state === "playing" || s.state === "stalled") &&
      pos >= 0 &&
      pos === lastPos &&
      wokeAt === null &&
      !slept
    ) {
      stalls++;
      log({ ev: "position-stalled", position_s: pos });
    } else if (s.state !== "playing" && s.state !== "stalled" && s.state !== "ended")
      log({ ev: "not-playing", status: s.state, error: s.error });
    if (wokeAt !== null && resumedAt === null && s.state === "playing" && pos > lastPos && s.window_on_screen) {
      resumedAt = now();
      sleepLog.resumed_after_wake_s = +(resumedAt - wokeAt).toFixed(1);
      log({ ev: "resumed", after_s: sleepLog.resumed_after_wake_s });
    }
    lastPos = pos;
  }
  const tm = (now() - t0) / 60;
  if (sleepAt !== null && !slept && tm >= sleepAt) {
    slept = true;
    sleepLog.locked_before = consoleLocked();
    Bun.spawnSync(["pmset", "displaysleepnow"]);
    sleepLog.slept_at_s = +(now() - t0).toFixed(1);
    log({ ev: "display-sleep" });
  }
  if (sleepAt !== null && slept && wokeAt === null && tm >= sleepAt + sleepFor) {
    sleepLog.locked_during = consoleLocked();
    Bun.spawnSync(["caffeinate", "-u", "-t", "2"]);
    wokeAt = now();
    sleepLog.woke_at_s = +(wokeAt - t0).toFixed(1);
    await sleep(3);
    sleepLog.locked_after_wake = consoleLocked();
    log({ ev: "display-wake", locked: sleepLog.locked_after_wake });
  }
  await sleep(1);
}
const final = await cli("status");
await cli("stop");
await sleep(5);
const after: number[] = [];
for (let i = 0; i < 30; i++) {
  sample();
  after.push(samples[samples.length - 1]?.tree ?? 0);
  await sleep(1);
}
await cli("quit");
await app.exited;

const from = warmupMin * 60;
const to = minutes * 60;
const result = {
  method: "physical footprint of the app's process tree, 1 s samples; slope by least squares after the warm-up",
  url,
  codec,
  minutes,
  warmup_min: warmupMin,
  stream: first.stream,
  loops,
  position_stalls: stalls,
  watchdog_stalls: watchdogStalls,
  recoveries: [...recoveries.values()],
  tree_cpu_pct_median: +med(samples.filter((x) => x.t >= warmupMin * 60).map((x) => x.cpu)).toFixed(1),
  trend: {
    tree: trend((s) => s.tree, from, to),
    app: trend((s) => s.app, from, to),
    player: trend((s) => s.player, from, to),
    decoder_service: trend((s) => s.decoder, from, to),
  },
  sleep: sleepAt === null ? null : { at_min: sleepAt, for_min: sleepFor, ...sleepLog, resumed: resumedAt !== null },
  idle_after_stop_mb: +med(after).toFixed(1),
  final_status: { state: final.state, position_s: final.position_s, frames: final.frames, decoders: final.decoders },
  probes,
  machine: {
    chip: Bun.spawnSync(["sysctl", "-n", "machdep.cpu.brand_string"]).stdout.toString().trim(),
    macos: Bun.spawnSync(["sw_vers", "-productVersion"]).stdout.toString().trim(),
  },
};
writeFileSync(join(out, "samples.csv"), `${rows.join("\n")}\n`);
writeFileSync(join(out, "events.json"), JSON.stringify(events, null, 2));
writeFileSync(join(out, "result.json"), JSON.stringify(result, null, 2));
const { probes: _p, ...summary } = result;
console.log(JSON.stringify(summary, null, 2));
