#!/usr/bin/env bun
// End-to-end test of the sound path on a local file (Big Buck Bunny has music), so YouTube is not asked. One app on its
// own socket and an empty settings folder:
//   1. play --mute: the audio sink takes buffers, status says muted and audio.silent = "muted" after 5 s of playback.
//   2. play again with no mute, the way a click on a result or the Dock plays: it must NOT be muted (a muted play once
//      left every later video silent), the audio sink must take buffers, the level must be above -60 dBFS and
//      audio.silent null. The app's volume is set to 0.05 first, so the check is barely audible; the level is measured
//      after the volume, so it still shows the signal.
//   bun packages/measure/src/sound.ts [--bin target/release/<command>] --file fixtures/bbb-1080p60-h264.mp4 [--start 60]
// Exit status 0 when both runs pass. Needs the window server (a desktop session).
// # PROCESS-STORM-OK: one app, one play command at a time, one status command a second, each awaited.
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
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
const start = opt("start", "60");
const brandToml = join(import.meta.dir, "../../../brand.toml");
const command = /^command\s*=\s*"([^"]+)"/m.exec(readFileSync(brandToml, "utf8"))?.[1] ?? "";
const bin = resolve(opt("bin", join(import.meta.dir, "../../../target/release", command)));

const dir = mkdtempSync(join(tmpdir(), "sound-test-"));

isolateState(dir);
const socket = join(dir, "app.sock");
const common = ["--socket", socket, "--config-dir", dir];

type Audio = {
  sink: string | null;
  buffers: number;
  level_db: number | null;
  muted: boolean;
  volume: number;
  silent: string | null;
};
type Status = { state?: string; muted?: boolean; audio?: Audio | null };

async function cli(args: string[]): Promise<Status> {
  const p = Bun.spawn([bin, ...args, ...common], { env: process.env, stdout: "pipe", stderr: "ignore" });
  const text = await new Response(p.stdout).text();
  await p.exited;
  return JSON.parse(text) as Status;
}

/** Status once audio.silent has been judged (after 5 s of playback), within 20 s. */
async function judged(): Promise<Status> {
  let s: Status = {};
  for (let i = 0; i < 20; i++) {
    await Bun.sleep(1000);
    s = await cli(["status"]);
    const a = s.audio;
    if (s.state === "playing" && a && (a.silent !== null || (a.level_db !== null && i >= 6))) return s;
  }
  return s;
}

const failures: string[] = [];
const check = (run: string, ok: boolean, what: string, s: Status) => {
  const line = `${ok ? "ok  " : "FAIL"} ${run}: ${what}`;
  console.log(`${line}  ${JSON.stringify(s.audio)}`);
  if (!ok) failures.push(line);
};

const app = Bun.spawn([bin, "app", ...common], { env: process.env, stdout: "ignore", stderr: "ignore" });
try {
  await Bun.sleep(1500);
  await cli(["play", file, "--mute", "--start", start, "--no-wait"]);
  let s = await judged();
  const a1 = s.audio;
  check("muted", !!a1 && a1.buffers > 0 && a1.muted && a1.silent === "muted", "buffers flow, muted, silent=muted", s);

  await cli(["volume", "0.05"]);
  await cli(["play", file, "--start", start, "--no-wait"]);
  await Bun.sleep(7000); // past the judgement after 5 s of playback
  s = await judged();
  const a2 = s.audio;
  check(
    "next play",
    !!a2 && !a2.muted && a2.buffers > 0 && (a2.level_db ?? -200) > -60 && a2.silent === null,
    "not muted, buffers flow, level above -60 dBFS, silent=null",
    s,
  );
} finally {
  await cli(["quit"]).catch((e: unknown) => console.error("quit failed:", e));
  await app.exited;
  rmSync(dir, { recursive: true, force: true });
}
if (failures.length) {
  console.error(`${failures.length} check(s) failed`);
  process.exit(1);
}
console.log("sound: all checks passed");
