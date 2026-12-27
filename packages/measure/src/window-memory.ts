#!/usr/bin/env bun
// The memory of the two windows (docs/memory.md, "The video in its own window"): the app, the player and the decoder
// service with no window, with 20 and 500 results listed, while a local video plays beside them, and after it stops
// (twice, to see that nothing adds up); and the frames the video dropped. A build with debug assertions answers the
// search from saved files, never YouTube:
//   bun packages/measure/src/table-fixtures.ts --out /tmp/table-fx
//   bun packages/measure/src/window-memory.ts --bin target/release/<command> --fixtures /tmp/table-fx
//     --video <local file> [--settle 10] [--play 25] [--out measurements/window.json]
// Medians of one-second samples, in MB of physical footprint. About two minutes; run it alone.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { type Json, opt, sleep } from "./drive.ts";
import { allPids, cpuSeconds, isolateState, mem, tree } from "./proc.ts";

const bin = opt("bin");
const fx = opt("fixtures");
const settle = Number(opt("settle", "10"));
const out = opt("out", join("measurements", "window.json"));
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
const scratch = mkdtempSync(join(tmpdir(), "window-"));
isolateState(scratch);
writeFileSync(join(scratch, "settings.toml"), '[player]\nmute = true\n[extractor]\nupdate = "off"\n');
const where = ["--socket", join(scratch, "c.sock"), "--config-dir", scratch];
const env = {
  ...process.env,
  [`${prefix}_DATA_DIR`]: join(scratch, "data"),
  [`${prefix}_SEARCH_REPLAY`]: join(fx, "search"),
  [`${prefix}_ENRICH_REPLAY`]: join(fx, "enrich"),
};
const cli = async (...args: string[]): Promise<Json> => {
  const p = Bun.spawn([bin, ...args, ...where], { env, stdout: "pipe", stderr: "ignore" });
  const text = await new Response(p.stdout).text();
  await p.exited;
  return text ? (JSON.parse(text) as Json) : {};
};

const before = new Set(allPids());
const app = Bun.spawn([bin, "app", ...where], { env, stdout: "ignore", stderr: "ignore" });
for (let i = 0; i < 100 && !(await cli("status")).pid; i++) await sleep(0.1);

const median = (a: number[]) => Math.round((a.toSorted((x, y) => x - y)[a.length >> 1] ?? 0) * 10) / 10;
const results: Json[] = [];
async function phase(name: string, secs: number, more: () => Promise<Json> = async () => ({})) {
  const at: Record<string, number[]> = { app: [], player: [], decoder: [] };
  const cpu = cpuSeconds(app.pid) ?? 0;
  const t0 = performance.now();
  for (let i = 0; i < secs; i++) {
    const sum: Record<string, number> = { app: 0, player: 0, decoder: 0 };
    for (const p of tree(app.pid, before)) {
      const kind = p.pid === app.pid ? "app" : p.name.startsWith("VTDecoder") ? "decoder" : "player";
      sum[kind] = (sum[kind] ?? 0) + (mem(p.pid)?.footprint ?? 0) / 1048576;
    }
    for (const [k, v] of Object.entries(sum)) at[k]?.push(v);
    await sleep(1);
  }
  const app_cpu_pct = (((cpuSeconds(app.pid) ?? 0) - cpu) / ((performance.now() - t0) / 1000)) * 100;
  const mb = Object.fromEntries(Object.entries(at).map(([k, v]) => [`${k}_mb`, median(v)]));
  const r = { phase: name, ...mb, app_cpu_pct: Math.round(app_cpu_pct * 100) / 100, ...(await more()) };
  results.push(r);
  console.log(JSON.stringify(r));
}
const filled = async () => {
  for (let i = 0; i < 300 && (await cli("enrich")).state === "running"; i++) await sleep(1);
  await sleep(2);
};

await sleep(4);
await phase("idle, no window", settle);
await cli("search", "tokyo", "--show");
await filled();
await phase("20 results", settle);
for (let n = 20; n < 500; n += 100) await cli("search", "--more", "--limit", "100");
await filled();
await phase("500 results", settle);
for (const round of [1, 2]) {
  await cli("play", opt("video"), "--mute");
  await sleep(8);
  await phase(`playing, round ${round}`, Number(opt("play", "25")), async () => {
    const s = await cli("status");
    return { frames: s.frames, on_screen: s.window_on_screen, decoder: s.decoders };
  });
  await cli("stop");
  await sleep(4);
  await phase(`stopped, round ${round}`, settle);
}
await cli("quit");
await app.exited;
rmSync(scratch, { recursive: true, force: true });
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, `${JSON.stringify(results, null, 2)}\n`);
