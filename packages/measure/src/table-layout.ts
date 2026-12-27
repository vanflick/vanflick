#!/usr/bin/env bun
// End-to-end test of the remembered table layout (docs/table.md, "The layout is remembered"): the app is quit and opened
// again on the same data folder, with real clicks and keys (drive.m) on synthetic answers. Needs what table-gui.ts needs;
// never asks YouTube and plays nothing.
//   bun packages/measure/src/table-layout.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app at a time; every command is awaited before the next.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { opt, sleep, start } from "./drive.ts";

const shots = opt("shots", join("measurements", "table-layout"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "layout-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 60 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");

interface Views {
  controls: { class: string; title: string; value: string; x: number; y: number; w: number; h: number }[];
  columns: { title: string; x: number; w: number; arrow: string }[];
  rows: number;
  header_y: number;
  sheet: boolean;
}
interface Table {
  columns: { field: string; width?: number }[];
  sort: { field: string; descending: boolean }[];
  filter: string;
  summary: { loaded: number; shown: number };
  window: { filter_notice: string; details: string };
}
let app = await start(opt("bin"), fx);
const file = join(app.scratch, "data", "layout.json");
const views = async () => (await app.drive("views")) as unknown as Views;
const table = async (...a: string[]) => (await app.cli("table", ...a)) as unknown as Table;
const again = async (between = () => {}) => {
  await app.quit(true);
  between();
  app = await start(opt("bin"), fx, app.scratch);
};
let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
const until = async (what: string, f: () => Promise<boolean>, secs = 15) => {
  for (let i = 0; i < secs * 5; i++) {
    if (await f()) return;
    await sleep(0.2);
  }
  check(`${what} (waited ${secs} s)`, false);
};
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const shot = (name: string) => app.drive(`shot ${join(shots, `${name}.png`)}`);
const button = async (title: string) => (await views()).controls.find((c) => c.title === title);
const said = async (text: string) => (await views()).controls.some((c) => c.value.includes(text));
const search = async () => {
  await app.cli("search", "secretquery", "--show");
  await app.front();
  await until("a list", async () => (await table()).summary.loaded === 20);
  await until("its details", async () => !(await table()).window.details);
};
const setup = (t: Table) => ({ columns: t.columns.map((c) => [c.field, c.width]), sort: t.sort, filter: t.filter });

// ---- Set up by hand, then quit at once
await search();
check("nothing is written before a change", !(await Bun.file(file).exists()));
let v = await views();
const col = (n: string) => v.columns.find((c) => c.title.startsWith(n)) ?? { x: 0, w: 0 };
await app.drive(`drag ${col("Views").x + 20} ${v.header_y} ${col("Channel").x + 10} ${v.header_y}`);
await sleep(0.5);
v = await views();
const edge = col("Title").x + col("Title").w - 1;
await app.drive(`drag ${edge} ${v.header_y} ${edge - 80} ${v.header_y}`);
v = await views();
await app.drive(`click ${col("Published").x + 14} ${v.header_y}`);
const byHand = await table();
check(
  "a column moved, one resized and a sort, by hand",
  byHand.columns[2]?.field === "views" && byHand.columns.some((c) => c.width) && byHand.sort[0]?.field === "published",
  setup(byHand),
);
await sleep(1.6);
check("the change is written by itself", await Bun.file(file).exists());
const wrote = statSync(file, { throwIfNoEntry: false })?.mtimeMs;
await sleep(2.5);
check("and not again while nothing changes", statSync(file, { throwIfNoEntry: false })?.mtimeMs === wrote);
await app.drive("mainmenu Table|Filter…");
await app.drive("text length>20m");
const before = await table();
check("a filter typed for this list needs no notice", before.window.filter_notice === "", before.window);
await again();
const text = readFileSync(file, "utf8");
check("quitting writes the last change at once", text.includes("length>20m"), text);
check("no search words are written", !text.includes("secretquery"), text);

// ---- Open again: columns, order, widths, sort and filter, and the filter says that it hides rows
await search();
const after = await table();
check("the layout is back", same(setup(after), setup(before)), [setup(before), setup(after)]);
v = await views();
check(
  "and the window shows it",
  same(
    v.columns.map((c) => c.title),
    ["#", "Title", "Views", "Channel", "Length", "Language", "Published", "Likes"],
  ) &&
    v.columns.some((c) => c.arrow.length > 0) &&
    Math.abs(col("Title").w - 150) <= 4,
  v.columns,
);
const hidden = after.summary.loaded - after.summary.shown;
check("some rows are hidden", hidden > 0 && hidden < 20, after.summary);
const notice = `Your earlier filter is still on and hides ${hidden} of 20 loaded results`;
check("which the window says", (await said(notice)) && after.window.filter_notice === notice, after.window);
await shot("20-earlier-filter");
const b = await button("Clear Filter");
await app.drive(`click ${(b?.x ?? 0) + (b?.w ?? 0) / 2} ${(b?.y ?? 0) + (b?.h ?? 0) / 2}`);
const cleared = await table();
check(
  "one click shows every row",
  cleared.filter === "" && cleared.summary.shown === 20 && !(await button("Clear Filter")) && !(await said(notice)),
  cleared,
);
check("and keeps the rest", same(cleared.sort, before.sort) && same(cleared.columns, after.columns));

// ---- A filter that hides everything
await table("--filter", "nothingmatchesthis");
await search();
check("a filter that hides every row says so", await said("hides all 20 loaded results"), (await table()).window);
await shot("21-all-hidden");

// ---- The playback options' file and the layout's do not touch each other
await app.cli("options", "--volume", "0.4");
check("saving the playback options loses nothing", readFileSync(file, "utf8").includes('"columns"'));

// ---- Reset, from the menu and from the command line
await app.drive("mainmenu Table|Reset Table Layout");
const plain = { columns: 8, sort: [], filter: "" };
const short = (t: Table) => ({
  columns: t.columns.length,
  sort: t.sort,
  filter: t.filter,
  ...(t.columns.some((c) => c.width) ? { widths: true } : {}),
});
check("Reset Table Layout", same(short(await table()), plain), short(await table()));
await table("--columns", "title:99,views", "--sort", "views", "--filter", "views>1");
check("table --reset", same(short(await table("--reset")), plain));
await table("--sort", "-likes");
await again();
check("a change from the command line is kept too", (await table()).sort[0]?.field === "likes");

// ---- Files that make no sense
for (const [what, bad] of [
  ["a broken file", '{"version": 1, "lists": {'],
  ["another version's", '{"version": 99, "lists": {"search": {"filter": "views>1"}}}'],
  [
    "a column that is gone",
    '{"version": 1, "lists": {"search": {"columns": [{"field": "gone"}], "filter": "views>1"}}}',
  ],
] as const) {
  await again(() => writeFileSync(file, bad));
  await search();
  check(
    `${what} gives the default layout, and no error window`,
    same(short(await table()), plain) && !(await views()).sheet,
  );
}
await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
