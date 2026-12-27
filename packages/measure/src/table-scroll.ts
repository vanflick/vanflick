#!/usr/bin/env bun

// What scrolling the window's list costs (docs/memory.md, "The table view"): lists 500 synthetic rows, waits until their
// details are filled, reads the idle CPU and threads, then scrolls 40 points per display refresh, down and up, and
// counts the app's CPU per frame and the refreshes its main thread missed (display-link callbacks that came late; what
// the window server dropped later is not visible to an app). Works on any build with debug assertions, so the build
// before a change is measured the same way.
//   bun packages/measure/src/table-scroll.ts --bin <binary> --fixtures <dir of table-fixtures.ts> [--runs 3]
//     [--secs 10] [--rows 500] [--columns <field,...>] [--size 1000x640] [--drive <library>]
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.

import { argv, opt, sleep, start } from "./drive.ts";
import { cpuSeconds, mem } from "./proc.ts";

const app = await start(opt("bin"), opt("fixtures"));
const want = Number(opt("rows", "500"));
const { cli, drive } = app;
let listed = 0;
const search = async (...a: string[]) => {
  const r = await cli("search", ...a);
  if (typeof r.listed === "number") listed = r.listed;
};
await search("tokyo", "--show");
await drive(`resize ${opt("size", "1000x640").replace("x", " ")}`);
await drive("show");
if (argv.includes("--columns")) await cli("table", "--columns", opt("columns"));
for (let i = 0; i < 10 && listed < want; i++) await search("--more", "--limit", String(Math.min(100, want - listed)));
while ((await cli("enrich")).state === "running") await sleep(1);
await sleep(3);
const mb = () => Math.round(((mem(app.pid)?.footprint ?? 0) / 1048576) * 10) / 10;
const filled = mb();
const c0 = cpuSeconds(app.pid) ?? 0;
await sleep(10);
const idle = ((cpuSeconds(app.pid) ?? 0) - c0) * 10;
const threads =
  Bun.spawnSync(["ps", "-M", "-p", String(app.pid)])
    .stdout.toString()
    .trim()
    .split("\n").length - 1;
const v = await drive("views");
const runs = [];
for (let i = 0; i < Number(opt("runs", "3")); i++) {
  runs.push(await drive(`scroll ${opt("secs", "10")}`));
  await sleep(1);
}
await sleep(3);
console.log(
  JSON.stringify({
    bin: opt("bin").split("/").at(-1),
    rows: v.rows,
    listed,
    scale: v.scale,
    filled_mb: filled,
    idle_cpu_percent: Math.round(idle * 100) / 100,
    threads,
    runs,
    after_mb: mb(),
    peak_mb: Math.round(((mem(app.pid)?.peak ?? 0) / 1048576) * 10) / 10,
  }),
);
await app.quit();
