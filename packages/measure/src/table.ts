#!/usr/bin/env bun
// The table's memory (docs/memory.md, "The search results table"): the app's physical footprint idle, with 20, 160 and
// 500 rows listed (and, on a build that fetches details, every row's details, comments, subscribers, captions and
// formats filled), and during playback while those are fetched. A debug build answers from saved files, never YouTube:
//   bun packages/measure/src/table-fixtures.ts --out /tmp/table-fx
//   bun packages/measure/src/table.ts --bin target/debug/<command> --fixtures /tmp/table-fx --video <local file>
//     [--out measurements/table-<stamp>.json] [--settle 10]
// --list feed measures New Videos instead of a search (fixtures made with --feed 500), with its usual columns and without the
// playback phase.
// Each phase waits until the fetcher is idle (when the build has one), then takes the median of --settle one-second
// samples. The app runs on its own socket, settings folder, data folder and state file.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { isolateState, mem } from "./proc.ts";

const argv = process.argv.slice(2);
const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
const bin = opt("bin");
const fx = opt("fixtures");
const feed = opt("list", "search") === "feed";
const video = feed ? "" : opt("video");
const settle = Number(opt("settle", "10"));
const out = opt("out", join("measurements", `table-${new Date().toISOString().replace(/[:.]/g, "-")}.json`));
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
const scratch = mkdtempSync(join(tmpdir(), "table-"));
isolateState(scratch);
const sock = join(scratch, "c.sock");
const cfg = join(scratch, "settings");
mkdirSync(cfg);
writeFileSync(join(cfg, "settings.toml"), '[player]\nmute = true\n[extractor]\nupdate = "off"\n');
if (feed) {
  mkdirSync(join(cfg, "channels.d"));
  writeFileSync(join(cfg, "channels.d", "one.toml"), `title = "Some Channel"\nchannel_id = "UC${"f".repeat(22)}"\n`);
}
const env = {
  ...process.env,
  [`${prefix}_DATA_DIR`]: join(scratch, "data"),
  [`${prefix}_SEARCH_REPLAY`]: join(fx, "search"),
  [`${prefix}_ENRICH_REPLAY`]: join(fx, "enrich"),
  [`${prefix}_FEED_REPLAY`]: join(fx, "feed"),
};
const MB = 1048576;
const sleep = (s: number) => new Promise((r) => setTimeout(r, s * 1000));

async function cli(...args: string[]): Promise<Record<string, unknown>> {
  const p = Bun.spawn([bin, ...args, "--socket", sock, "--config-dir", cfg], { env, stdout: "pipe", stderr: "pipe" });
  const text = await new Response(p.stdout).text();
  await p.exited;
  try {
    return JSON.parse(text);
  } catch {
    return { raw: text };
  }
}

const app = Bun.spawn([bin, "app", "--socket", sock, "--config-dir", cfg], { env, stdout: "ignore", stderr: "ignore" });
for (let i = 0; i < 100 && !(await cli("status")).pid; i++) await sleep(0.1);
const fetches = typeof (await cli("enrich")).state === "string";

async function idle(max = 900): Promise<number> {
  const t0 = performance.now();
  if (!fetches) return 0;
  for (let i = 0; i < max; i++) {
    const s = await cli("enrich");
    if (s.state !== "running") return (performance.now() - t0) / 1000;
    await sleep(1);
  }
  return -1;
}

/** The median, to a tenth. */
const median = (a: number[]): number | null => {
  const s = a.toSorted((x, y) => x - y);
  const m = s[Math.floor(s.length / 2)];
  return m === undefined ? null : Math.round(m * 10) / 10;
};

async function sample(name: string, extra: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
  const appMb: number[] = [];
  const player: number[] = [];
  for (let i = 0; i < settle; i++) {
    const m = mem(app.pid);
    if (m) appMb.push(m.footprint / MB);
    const st = await cli("status");
    const pp = st.player_pid as number | undefined;
    const pm = pp ? mem(pp) : null;
    if (pm) player.push(pm.footprint / MB);
    await sleep(1);
  }
  const r = {
    phase: name,
    app_mb: median(appMb),
    player_mb: median(player),
    peak_mb: Math.round(((mem(app.pid)?.peak ?? 0) / MB) * 10) / 10,
    ...extra,
  };
  console.log(JSON.stringify(r));
  return r;
}

// Rows listed, from the search answers (a build without the table has no table method).
let listed = 0;
const search = async (...args: string[]) => {
  const r = await cli("search", ...args);
  if (typeof r.listed === "number") listed = r.listed;
  return r;
};
const rows = async (n: number) => {
  if (feed) {
    const r = await cli("feed", "--days", "365", "--limit", String(n), "--show");
    listed = (r.videos as unknown[]).length;
    return;
  }
  for (let i = 0; i < 20 && listed < n; i++) {
    const before = listed;
    await search("--more", "--limit", String(Math.min(100, n - listed)));
    if (listed === before) break; // the end of the saved pages
  }
};
const results: Record<string, unknown>[] = [];
await sleep(5);
results.push(await sample("idle, no window"));
await (feed ? rows(20) : search("tokyo", "--show"));
if (fetches && !feed)
  await cli(
    "table",
    "--columns",
    "title,channel,duration_s,views,published,likes,comments,subscribers,captions,resolution,fps,codecs",
  );
for (const n of [20, 160, 500]) {
  await rows(n);
  const waited = await idle();
  const e = fetches ? await cli("enrich") : {};
  results.push(await sample(`${n} rows`, { loaded: listed, fetch_s: Math.round(waited), done: e.done ?? null }));
}
// Playback with fetching running: a fresh cache and a new list, fetched while the local video plays.
if (!feed) {
  await cli("play", video, "--mute");
  await sleep(5);
  if (fetches) await cli("cache", "clear");
  await search("tokyo night", "--show");
  await rows(500);
  results.push(
    await sample("playing, fetching 500 rows", { enrich: fetches ? ((await cli("enrich")).state ?? null) : null }),
  );
  await cli("stop");
}
await cli("quit");
await app.exited;
mkdirSync(dirname(out), { recursive: true });
writeFileSync(out, `${JSON.stringify({ bin, fetches, settle, results }, null, 2)}\n`);
