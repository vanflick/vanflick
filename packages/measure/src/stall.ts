#!/usr/bin/env bun
// End-to-end test of the freeze watchdog (crates/player/src/watchdog.rs) on a local file, so YouTube is not asked.
// Two runs of the app on its own socket and an empty settings folder, muted at the source, status read every 0.5 s:
//   1. control: --secs of normal playback; the watchdog must report nothing.
//   2. freeze: the player discards the frames between running time --freeze-at and --freeze-at + --freeze-for
//      (<PREFIX>_TEST_FREEZE, test only), while audio and the position go on. The status must say "stalled" within
//      stall_after_s + 1.5 s of the freeze, with the position and audio advancing and no frame handed to the layer, and
//      must be back to "playing" within 2 s after it, with stalls = 1 and last_stall.resumed = true.
//   bun packages/measure/src/stall.ts [--bin target/release/<command>] --file fixtures/bbb-1080p60-vp9.webm
//     [--secs 40] [--freeze-at 15] [--freeze-for 8] [--brand brand.toml]
// Exit status 0 when both runs pass. Needs the window server (run it in a desktop session, one at a time).
// # PROCESS-STORM-OK: one app at a time, one play command, one status command every 0.5 s, each awaited.
import { mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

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
const freezeVar = `${configDir.toUpperCase().replaceAll("-", "_")}_TEST_FREEZE`;

type Status = Record<string, unknown> & {
  state?: string;
  position_s?: number | null;
  stall?: Record<string, unknown> | null;
  stalls?: number;
  last_stall?: Record<string, unknown> | null;
};

async function run(name: string, freeze: boolean): Promise<string[]> {
  const scratch = mkdtempSync(join(tmpdir(), "stall-"));
  const sock = join(scratch, "control.sock");
  const cfg = join(scratch, "settings");
  mkdirSync(cfg);
  const env = { ...process.env };
  if (freeze) env[freezeVar] = `${freezeAt},${freezeFor}`;
  else delete env[freezeVar];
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
  const fails: string[] = [];
  try {
    for (let i = 0; i < 50 && !(await cli("status")).state; i++) await Bun.sleep(100);
    await cli("play", file, "--mute");
    const seen: { t: number; s: Status }[] = [];
    const t0 = performance.now() / 1000;
    while (performance.now() / 1000 - t0 < secs) {
      const s = await cli("status");
      seen.push({ t: performance.now() / 1000 - t0, s });
      await Bun.sleep(500);
    }
    const states = seen.map((x) => x.s.state);
    const pos = (x: { s: Status }) => x.s.position_s ?? -1;
    console.error(JSON.stringify({ run: name, states: [...new Set(states)], last: seen.at(-1)?.s.position_s }));
    if (!states.includes("playing")) fails.push(`${name}: never playing`);
    const stalled = seen.filter((x) => x.s.state === "stalled");
    if (!freeze) {
      if (stalled.length || (seen.at(-1)?.s.stalls ?? 0) > 0)
        fails.push(`${name}: a stall was reported without a freeze`);
      return fails;
    }
    const first = stalled[0];
    if (!first) return [...fails, `${name}: no stall reported`];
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
    console.error(JSON.stringify({ run: name, last_stall: end?.last_stall }));
    return fails;
  } finally {
    await cli("quit");
    await Promise.race([app.exited, Bun.sleep(5000)]);
    app.kill();
  }
}

const fails = [...(await run("control", false)), ...(await run("freeze", true))];
for (const f of fails) console.error(`FAIL ${f}`);
console.log(fails.length ? "stall test: FAILED" : "stall test: passed");
process.exit(fails.length ? 1 : 0);
