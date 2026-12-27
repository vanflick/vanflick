#!/usr/bin/env bun
// Test of Shorts in the running app's results table, on synthetic answers: YouTube's search page gives no channel for
// them, so it has to come from their details, also for rows cached by versions that did not keep it, and without
// asking twice. Needs what table-gui.ts needs (a desktop session, a build with debug assertions); never asks YouTube.
//   bun packages/measure/src/table-shorts.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.

import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const shots = opt("shots", join("measurements", "table-shorts"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "shorts-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 20 --varied --shorts --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
const app = await start(opt("bin"), fx);
const { cli, drive } = app;

let failed = 0;
const check = (what: string, got: unknown, want: unknown) => {
  const ok = JSON.stringify(got) === JSON.stringify(want);
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`}`);
};
const SHORT = "v0005aaaaaa"; // its details name the channel of video 1
const NAMELESS = "v0006aaaaaa"; // its details name none
/** Cells and their states by video id. */
const cells = async (fields: string) => {
  const r = (await cli("rows", "--cells", "--fields", `id,${fields}`)) as { rows: string[][]; states: string[][] };
  const of = (id: string) => {
    const i = r.rows.findIndex((x) => x[0] === id);
    return (r.rows[i] ?? []).slice(1).map((text, n) => text || `(${r.states[i]?.[n + 1]})`);
  };
  return { short: of(SHORT), nameless: of(NAMELESS) };
};
const done = async () => (await cli("enrich")).done as { details: number; social: number };
const idle = async () => {
  for (let i = 0; i < 150; i++) {
    const e = await cli("enrich");
    const left = Object.values(e.pending as Record<string, number>).reduce((a, b) => a + b, 0);
    if (e.state === "idle" && left === 0) return;
    await sleep(0.2);
  }
  check("the fetcher finishes within 30 s", await cli("enrich"), "idle");
};
const shot = (name: string) => drive(`shot ${join(shots, `${name}.png`)}`);

// ---- Before the details
await cli("enrich", "stop");
await cli("search", "tokyo", "--show");
await drive("show");
await sleep(0.5);
const about = "channel,channel_id,handle,verified,duration_s,likes";
check("not known while nothing fetches", (await cells(about)).short, Array(6).fill("(unknown)"));
await shot("01-not-known");

// ---- With them
await cli("enrich", "start");
await idle();
await sleep(0.3);
const channel = { short: ["Channel 1", "@channel1"], nameless: ["(unavailable)", "(unavailable)"] };
check("the details give the channel", await cells("channel,handle"), channel);
await shot("02-channel");
const count = await done();
check("one request a row", count.details, 19); // video 7 is private
const ids = async () => ((await cli("rows", "--fields", "id")).rows as { id: string }[]).map((r) => r.id);
await cli("table", "--filter", 'channel="channel 1"', "--sort", "channel");
check("the filter finds both videos of the channel", await ids(), ["v0001aaaaaa", SHORT]);
await cli("table", "--filter", "", "--sort", "channel");
check("the sort puts it beside the other, the one without last", (await ids()).indexOf(SHORT), 2);
check("last", (await ids()).at(-1), NAMELESS);
const copied = (await app.raw("copy", "--ids", SHORT)).text;
check("a copy has it", copied.includes("\tChannel 1\t"), true);

// ---- Subscribers: once per channel; the verified badge comes with them
await cli("table", "--sort", "", "--columns", "title,channel,subscribers,verified");
await idle();
check("subscribers and the badge", (await cells("subscribers,verified")).short, ["1660000", "yes"]);
check("one request per channel, one for the Short without", (await done()).social, 19);

// ---- A cache written by a version that did not keep the channel
const file = (await cli("cache")).path as string;
const strip = "'$.channel', '$.channel_id', '$.handle', '$.channel_asked'";
const sql = `UPDATE video SET details = json_remove(details, ${strip})`;
const old = Bun.spawnSync(["/usr/bin/sqlite3", file, sql]);
if (old.exitCode !== 0) throw new Error(`sqlite3: ${old.stderr}`);
await cli("table", "--columns", "default");
const again = async (): Promise<Json> => {
  await cli("search", "tokyo", "--show");
  await idle();
  return { ...(await cells("channel,handle")) };
};
check("rows cached without a channel get it", await again(), channel);
check("asking for the two Shorts only", (await done()).details - count.details, 2);
check("and the next time", await again(), channel);
check("nothing is asked again, not even for the one without", (await done()).details - count.details, 2);
await shot("03-from-the-cache");

await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
