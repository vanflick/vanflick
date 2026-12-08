#!/usr/bin/env bun
// End-to-end test of the freeze watchdog (crates/player/src/watchdog.rs) and the two freeze recoveries
// (recovery.rs, timing.rs) on a local file, so YouTube is not asked. Each run starts the app on its own socket and an
// empty settings folder, muted at the source, and reads status every 0.5 s:
//   1. control: --secs of normal playback; nothing reported, nothing recovered.
//   2. freeze: the player discards the frames between running time --freeze-at and --freeze-at + --freeze-for
//      (<PREFIX>_TEST_FREEZE, test only), while audio and the position go on. The status must say "stalled" within
//      stall_after_s + 1.5 s of the freeze, with the position and audio advancing and no frame handed to the layer, and
//      must be back to "playing" within 2 s after it, with stalls = 1 and last_stall.resumed = true.
//   3. wedge: the display layer refuses frames from --freeze-at on while its queue drains, until it is flushed
//      (<PREFIX>_TEST_WEDGE, the soak's first freeze). Before the fix the picture stayed frozen to the end. It must be
//      flushed once, the picture stand still under 1.5 s, and no stall be reported.
//   4. wedge-replace: the same, but only a new layer helps (<PREFIX>_TEST_WEDGE=<s>,replace): a flush, then a new
//      layer, the picture standing still under 2.5 s, no stall, and the layer's frame counters going on.
//   5. clock: the pull thread reads the pipeline clock as stopped at 0.1 s (<PREFIX>_TEST_CLOCK_STOP, the soak's second
//      freeze, where seven frames were shown and then none). Frames must keep coming, timed by the layer's clock, with
//      one recovery of kind clock and no stall.
//   6. clock-lost: the audio sink reports the pipeline clock lost at 10 s (<PREFIX>_TEST_CLOCK_LOST), as an element that
//      provides the clock does when it loses it (the likely cause of the soak's second freeze). The player must record a
//      recovery of kind clock_lost, select a new clock (pause and play) and play on with no stall.
//   bun packages/measure/src/stall.ts [--bin target/release/<command>] --file fixtures/bbb-1080p60-vp9.webm
//     [--secs 40] [--freeze-at 15] [--freeze-for 8] [--brand brand.toml] [--only <run,...>]
// Exit status 0 when every run passes. Needs the window server (run it in a desktop session, one at a time).
// # PROCESS-STORM-OK: one app at a time, one play command, one status command every 0.5 s, each awaited.
import { mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { isolateState } from "./proc.ts";

const argv = process.argv.slice(2);
const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
const file = resolve(opt("file"));
const secs = Number(opt("secs", "40"));
const freezeAt = Number(opt("freeze-at", "15"));
const freezeFor = Number(opt("freeze-for", "8"));
const stallAfter = 3; // the built-in default of player.stall_after_s

// The environment variable prefix comes from brand.toml's neutral config folder name (brand.rs, env_var).
const brandToml = opt("brand", join(import.meta.dir, "../../../brand.toml"));
const configDir = /config_dir\s*=\s*"([^"]+)"/.exec(readFileSync(brandToml, "utf8"))?.[1];
if (!configDir) throw new Error("brand.toml has no config_dir");
// Default binary: the release build of the command named in brand.toml.
const command = /^command\s*=\s*"([^"]+)"/m.exec(readFileSync(brandToml, "utf8"))?.[1] ?? "";
const bin = resolve(opt("bin", join(import.meta.dir, "../../../target/release", command)));
const prefix = configDir.toUpperCase().replaceAll("-", "_");
const only = argv.includes("--only") ? opt("only").split(",") : null;

type Status = Record<string, unknown> & {
  state?: string;
  position_s?: number | null;
  stall?: Record<string, unknown> | null;
  stalls?: number;
  last_stall?: Record<string, unknown> | null;
  recoveries?: number;
  last_recovery?: Record<string, unknown> | null;
  frames?: Record<string, number | boolean | null> | null;
};
type Seen = { t: number; s: Status }[];

/** Play the fixture with these test variables for `length` seconds; returns every status read. */
async function play(name: string, vars: Record<string, string>, length: number): Promise<Seen> {
  const scratch = mkdtempSync(join(tmpdir(), "stall-"));
  isolateState(scratch);
  const sock = join(scratch, "control.sock");
  const cfg = join(scratch, "settings");
  mkdirSync(cfg);
  const env: Record<string, string | undefined> = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith(`${prefix}_TEST_`)) delete env[k];
  for (const [k, v] of Object.entries(vars)) env[`${prefix}_TEST_${k}`] = v;
  const cli = async (...a: string[]): Promise<Status> => {
    const p = Bun.spawn([bin, ...a, "--socket", sock, "--config-dir", cfg], { stdout: "pipe", stderr: "pipe", env });
    const [o] = await Promise.all([new Response(p.stdout).text(), p.exited]);
    try {
      return JSON.parse(o) as Status;
    } catch {
      return { raw: o };
    }
  };
  const app = Bun.spawn([bin, "app", "--socket", sock, "--config-dir", cfg], {
    stdout: "ignore",
    stderr: "ignore",
    env,
  });
  try {
    for (let i = 0; i < 50 && !(await cli("status")).state; i++) await Bun.sleep(100);
    await cli("play", file, "--mute");
    const seen: Seen = [];
    const t0 = performance.now() / 1000;
    while (performance.now() / 1000 - t0 < length) {
      const s = await cli("status");
      seen.push({ t: performance.now() / 1000 - t0, s });
      await Bun.sleep(500);
    }
    const states = seen.map((x) => x.s.state);
    console.error(
      JSON.stringify({
        run: name,
        states: [...new Set(states)],
        last_position: seen.at(-1)?.s.position_s,
        stalls: seen.at(-1)?.s.stalls,
        recoveries: seen.at(-1)?.s.recoveries,
        last_recovery: seen.at(-1)?.s.last_recovery,
      }),
    );
    return seen;
  } finally {
    await cli("quit");
    await Promise.race([app.exited, Bun.sleep(5000)]);
    app.kill();
  }
}

const pos = (x: { s: Status }) => x.s.position_s ?? -1;
const enqueued = (x: { s: Status } | undefined) => Number(x?.s.frames?.enqueued ?? 0);

/** Common to every run that must not stall: playing throughout after the start, and frames still reaching the layer. */
function smooth(name: string, seen: Seen): string[] {
  const fails: string[] = [];
  const states = seen.map((x) => x.s.state);
  if (!states.includes("playing")) fails.push(`${name}: never playing`);
  if (states.includes("stalled") || (seen.at(-1)?.s.stalls ?? 0) > 0) fails.push(`${name}: a stall was reported`);
  const end = seen.at(-1);
  const before = seen.findLast((x) => x.t <= (end?.t ?? 0) - 5);
  // At least 3 of every 5 seconds' worth of frames in the last 5 s (60 fps fixture).
  if (enqueued(end) - enqueued(before) < 180)
    fails.push(`${name}: only ${enqueued(end) - enqueued(before)} frames reached the layer in the last 5 s`);
  if (end?.s.state !== "playing") fails.push(`${name}: not playing at the end (${end?.s.state})`);
  return fails;
}

async function control(): Promise<string[]> {
  const seen = await play("control", {}, secs);
  const fails = smooth("control", seen);
  if ((seen.at(-1)?.s.recoveries ?? 0) !== 0) fails.push("control: a recovery without a freeze");
  return fails;
}

async function freeze(): Promise<string[]> {
  const name = "freeze";
  const seen = await play(name, { FREEZE: `${freezeAt},${freezeFor}` }, secs);
  const fails: string[] = [];
  const stalled = seen.filter((x) => x.s.state === "stalled");
  const first = stalled[0];
  if (!first) return [`${name}: no stall reported`];
  const st = first.s.stall ?? {};
  console.error(JSON.stringify({ run: name, first_stalled_at_position: pos(first), stall: st }));
  // Detected between threshold and threshold + 1 s after the freeze (the watchdog reads every 0.5 s), by the running
  // time the player recorded when it began, and seen in status within 1.5 s after that.
  const began = Number((st.diagnostics as Record<string, unknown> | undefined)?.running_time_s ?? -1);
  if (began < freezeAt + stallAfter - 0.1 || began > freezeAt + stallAfter + 1)
    fails.push(
      `${name}: stall detected at running time ${began}, expected ${freezeAt + stallAfter} to ${freezeAt + stallAfter + 1}`,
    );
  if (pos(first) > freezeAt + stallAfter + 2.5)
    fails.push(`${name}: status said stalled only at position ${pos(first)}`);
  if (st.signal !== "enqueued") fails.push(`${name}: signal is ${st.signal}, expected enqueued`);
  if (st.position_advancing !== true) fails.push(`${name}: position_advancing is not true`);
  if (st.audio_advancing !== true) fails.push(`${name}: audio_advancing is not true`);
  if (st.enqueued_advancing !== false) fails.push(`${name}: enqueued_advancing is not false`);
  if (!st.diagnostics) fails.push(`${name}: no diagnostics`);
  const last = stalled.at(-1);
  if (last && pos(last) > freezeAt + freezeFor + 2) fails.push(`${name}: still stalled at position ${pos(last)}`);
  const end = seen.at(-1)?.s;
  if (end?.state !== "playing") fails.push(`${name}: not playing at the end (${end?.state})`);
  if (end?.stalls !== 1) fails.push(`${name}: stalls = ${end?.stalls}, expected 1`);
  if (end?.last_stall?.resumed !== true) fails.push(`${name}: last_stall.resumed is not true`);
  // The layer took every frame it was given: nothing to recover.
  if ((end?.recoveries ?? 0) !== 0) fails.push(`${name}: recoveries = ${end?.recoveries}, expected 0`);
  console.error(JSON.stringify({ run: name, last_stall: end?.last_stall }));
  return fails;
}

async function wedge(replace: boolean): Promise<string[]> {
  const name = replace ? "wedge-replace" : "wedge";
  const seen = await play(name, { WEDGE: replace ? `${freezeAt},replace` : `${freezeAt}` }, freezeAt + 15);
  const fails = smooth(name, seen);
  const end = seen.at(-1)?.s;
  const r = end?.last_recovery ?? {};
  const want = replace ? 2 : 1;
  if (end?.recoveries !== want) fails.push(`${name}: recoveries = ${end?.recoveries}, expected ${want}`);
  if (r.kind !== (replace ? "layer_replace" : "layer_flush")) fails.push(`${name}: last recovery kind ${r.kind}`);
  if (r.trigger !== "pull_thread") fails.push(`${name}: trigger ${r.trigger}, expected pull_thread`);
  const gap = Number(r.gap_s ?? Number.NaN);
  const maxGap = replace ? 2.5 : 1.5;
  if (!(gap > 0 && gap <= maxGap))
    fails.push(`${name}: the picture stood still ${r.gap_s} s, expected at most ${maxGap}`);
  const lastFrame = Number(r.last_frame_s ?? -1);
  if (lastFrame < freezeAt - 0.2 || lastFrame > freezeAt + 0.2)
    fails.push(`${name}: the last frame before the recovery was at ${lastFrame} s, expected about ${freezeAt}`);
  if (replace) {
    // The frame counters of the new layer go on from the old one's.
    const shownAt = (t: number) => Number(seen.findLast((x) => x.t <= t)?.s.frames?.displayed ?? -1);
    if (!(shownAt(seen.at(-1)?.t ?? 0) > shownAt(freezeAt - 2)))
      fails.push(`${name}: frames displayed went from ${shownAt(freezeAt - 2)} to ${shownAt(seen.at(-1)?.t ?? 0)}`);
  }
  return fails;
}

async function clock(): Promise<string[]> {
  const name = "clock";
  const seen = await play(name, { CLOCK_STOP: "0.1" }, 25);
  const fails = smooth(name, seen);
  const end = seen.at(-1)?.s;
  if (end?.recoveries !== 1) fails.push(`${name}: recoveries = ${end?.recoveries}, expected 1`);
  if (end?.last_recovery?.kind !== "clock") fails.push(`${name}: last recovery kind ${end?.last_recovery?.kind}`);
  // Frames from the start: at least 3 of every 5 seconds' worth after the first 2 s.
  const n = enqueued(seen.at(-1));
  if (n < (25 - 2) * 60 * 0.6) fails.push(`${name}: only ${n} frames reached the layer in 25 s`);
  return fails;
}

async function clockLost(): Promise<string[]> {
  const name = "clock-lost";
  const seen = await play(name, { CLOCK_LOST: "10" }, 25);
  const fails = smooth(name, seen);
  const end = seen.at(-1)?.s;
  const r = end?.last_recovery ?? {};
  if (end?.recoveries !== 1) fails.push(`${name}: recoveries = ${end?.recoveries}, expected 1`);
  if (r.kind !== "clock_lost") fails.push(`${name}: last recovery kind ${r.kind}`);
  if (r.restarted_clock !== true) fails.push(`${name}: the clock was not restarted`);
  const p = Number(r.position_s ?? -1);
  if (p < 9.5 || p > 11.5) fails.push(`${name}: lost at position ${p}, expected about 10`);
  if (pos(seen.at(-1) ?? { s: {} }) < 23) fails.push(`${name}: position ${pos(seen.at(-1) ?? { s: {} })} after 25 s`);
  return fails;
}

const runs: [string, () => Promise<string[]>][] = [
  ["control", control],
  ["freeze", freeze],
  ["wedge", () => wedge(false)],
  ["wedge-replace", () => wedge(true)],
  ["clock", clock],
  ["clock-lost", clockLost],
];
const fails: string[] = [];
for (const [name, f] of runs) if (!only || only.includes(name)) fails.push(...(await f()));
for (const f of fails) console.error(`FAIL ${f}`);
console.log(fails.length ? "stall test: FAILED" : "stall test: passed");
process.exit(fails.length ? 1 : 0);
