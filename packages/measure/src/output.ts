#!/usr/bin/env bun
// End-to-end test of the sound following the system's default output, on a local file (no YouTube). One app on its own
// socket, settings folder and state file, muted at the source (the sound still flows to the device, as silence):
//   1. play, and wait until the audio sink takes buffers;
//   2. make another output the system default with Core Audio's own API (output.swift; a silent virtual device such as
//      BlackHole when there is one), and wait until status.audio says the sound moved there: the device, how (moved: the
//      sink alone; restarted: the stream), and the gap from the swap until the new device took its first buffer;
//   3. make the original output the default again (always, also on failure) and measure the move back.
// The position must keep going through both moves.
//   bun packages/measure/src/output.ts [--bin target/release/<command>] --file fixtures/bbb-1080p60-h264.mp4 [--to <name>]
// Exit status 0 when both moves followed the default. Needs a desktop session and a second output device.
// # PROCESS-STORM-OK: one app, one play, one status command every 100 ms and two swift runs, each awaited.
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
const toName = opt("to", "BlackHole");
const brandToml = join(import.meta.dir, "../../../brand.toml");
const command = /^command\s*=\s*"([^"]+)"/m.exec(readFileSync(brandToml, "utf8"))?.[1] ?? "";
const bin = resolve(opt("bin", join(import.meta.dir, "../../../target/release", command)));
const swift = join(import.meta.dir, "output.swift");

const dir = mkdtempSync(join(tmpdir(), "output-test-"));
isolateState(dir);
const socket = join(dir, "app.sock");
const common = ["--socket", socket, "--config-dir", dir];

type Device = { id: number; name: string; default: boolean; running: boolean };
type Change = { to: string; how: string; open_ms: number | null; gap_ms: number | null };
type Status = {
  state?: string;
  position_s?: number | null;
  audio?: {
    device: string | null;
    device_name: string | null;
    buffers: number;
    last_output_change: Change | null;
  } | null;
};

async function cli(args: string[]): Promise<Status> {
  const p = Bun.spawn([bin, ...args, ...common], { env: process.env, stdout: "pipe", stderr: "ignore" });
  const text = await new Response(p.stdout).text();
  await p.exited;
  return JSON.parse(text) as Status;
}

function outputs(): Device[] {
  const r = Bun.spawnSync(["swift", swift, "list"], { stdout: "pipe", stderr: "ignore" });
  return r.stdout
    .toString()
    .split("\n")
    .filter((l) => l.startsWith("{"))
    .map((l) => JSON.parse(l) as Device);
}

function setDefault(id: number): boolean {
  return Bun.spawnSync(["swift", swift, "set", String(id)], { stdout: "ignore", stderr: "ignore" }).exitCode === 0;
}

/** Make `to` the default and wait (up to 10 s) until the sound has moved there and the new device took a buffer. */
async function move(to: Device): Promise<Record<string, unknown>> {
  const before = await cli(["status"]);
  const t0 = performance.now();
  if (!setDefault(to.id)) return { to: to.name, ok: false, error: "could not set the default output" };
  const setMs = performance.now() - t0;
  let s: Status = before;
  while (performance.now() - t0 < 10_000) {
    await Bun.sleep(100);
    s = await cli(["status"]);
    const c = s.audio?.last_output_change;
    if (c && c.to === String(to.id) && c.gap_ms !== null && s.audio?.device === String(to.id)) break;
  }
  const c = s.audio?.last_output_change ?? null;
  const ok = c?.to === String(to.id) && s.audio?.device === String(to.id) && c?.gap_ms !== null;
  const kept = (s.position_s ?? 0) >= (before.position_s ?? 0);
  return {
    to: to.name,
    ok: ok && kept && s.state === "playing",
    device_after: s.audio?.device_name,
    how: c?.how,
    open_ms: c?.open_ms,
    gap_ms: c?.gap_ms,
    position_before_s: before.position_s,
    position_after_s: s.position_s,
    position_kept: kept,
    set_default_ms: Math.round(setMs),
  };
}

const app = Bun.spawn([bin, "app", ...common], { env: process.env, stdout: "ignore", stderr: "ignore" });
const result: Record<string, unknown> = {};
let original: Device | undefined;
try {
  for (let i = 0; i < 50 && !(await cli(["status"])).state; i++) await Bun.sleep(100);
  await cli(["options", "--mute"]); // silence at the source; the sink still takes buffers
  const devices = outputs();
  original = devices.find((d) => d.default);
  const target = devices.find((d) => !d.default && d.name.includes(toName)) ?? devices.find((d) => !d.default);
  if (!original || !target) throw new Error("needs a default output and a second output device");
  result.original = original.name;
  await cli(["play", file, "--start", "30"]);
  for (let i = 0; i < 50; i++) {
    const s = await cli(["status"]);
    if (s.state === "playing" && (s.audio?.buffers ?? 0) > 20) break;
    await Bun.sleep(100);
  }
  result.there = await move(target);
  await Bun.sleep(1500);
  result.back = await move(original);
} catch (e) {
  result.error = String(e);
} finally {
  // Whatever happened, the output the user had selected is selected again.
  if (original && !outputs().find((d) => d.default && d.id === original?.id)) setDefault(original.id);
  result.restored = outputs().find((d) => d.default)?.name === original?.name;
  await cli(["stop"]);
  await cli(["quit"]);
  await app.exited;
  rmSync(dir, { recursive: true, force: true });
}
const ok = (result.there as { ok?: boolean })?.ok && (result.back as { ok?: boolean })?.ok && result.restored;
console.log(JSON.stringify({ ok, ...result }, null, 2));
process.exit(ok ? 0 : 1);
