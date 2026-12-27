#!/usr/bin/env bun
// End-to-end test of the search results table in the running app: real clicks, drags and keys (drive.m) on synthetic
// answers, checked against what the command line says. Needs a desktop session and a build with debug assertions
// (CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true for an optimised one); never asks YouTube and plays nothing.
//   bun packages/measure/src/table-gui.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// The clipboard is put back at the end.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.

import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { opt, sleep, start } from "./drive.ts";

const shots = opt("shots", join("measurements", "table-gui"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "table-fx-"));
const made = Bun.spawnSync(
  [
    process.execPath,
    join(import.meta.dir, "table-fixtures.ts"),
    ..."--rows 200 --varied --refuse 150 --out".split(" "),
    fx,
  ],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
const app = await start(opt("bin"), fx);
const { cli, drive } = app;

interface Views {
  controls: {
    class: string;
    title: string;
    value: string;
    enabled: boolean;
    x: number;
    y: number;
    w: number;
    h: number;
  }[];
  columns: { title: string; x: number; w: number; arrow: string }[];
  rows: number;
  selected: number;
  header_y: number;
  row0_y: number;
  row_h: number;
  focus: string;
  sheet: boolean;
  scroll_y: number;
  visible: boolean;
}
interface Table {
  columns: { field: string; width?: number }[];
  sort: { field: string; descending: boolean }[];
  filter: string;
  selected: string[];
  summary: { loaded: number; shown: number; out_of_order: number; text: string };
  window: {
    summary: string;
    details: string;
    details_stopped: boolean;
    paging: string;
    more: boolean;
    youtube_limits: string | null;
  };
}
const views = async () => (await drive("views")) as unknown as Views;
const table = async (...a: string[]) => (await cli("table", ...a)) as unknown as Table;
const ids = async () =>
  ((await cli("rows", "--fields", "id", "--limit", "500")).rows as { id: string }[]).map((r) => r.id);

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
const shot = (name: string) => drive(`shot ${join(shots, `${name}.png`)}`);
const button = async (title: string) => (await views()).controls.find((c) => c.title.includes(title));
const press = async (title: string) => {
  const b = await button(title);
  if (!b) return check(`a button ${title}`, false);
  await drive(`click ${b.x + b.w / 2} ${b.y + b.h / 2}`);
};
const header = async (title: string, flags = "-") => {
  const v = await views();
  const c = v.columns.find((c) => c.title.startsWith(title));
  if (!c) return check(`a column ${title}`, false);
  await drive(`click ${c.x + 14} ${v.header_y} ${flags}`);
};
const row = async (n: number, flags = "-", count = 1) => {
  const v = await views();
  await drive(`click 200 ${v.row0_y + n * v.row_h} ${flags} ${count}`);
};
const focusFilter = async () => {
  await drive("mainmenu Table|Filter…");
};
const info = async () => (await views()).controls.filter((c) => c.class === "NSTextField").map((c) => c.value);
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
const keys = (t: Table) => t.sort.map((k) => (k.descending ? "-" : "") + k.field).join();

// ---- A search: the default columns, cells still loading, then filled by themselves
await cli("search", "tokyo", "--show");
await app.front();
await until("20 rows", async () => (await views()).rows === 20);
await shot("01-loading");
let v = await views();
check(
  "default columns",
  same(
    v.columns.map((c) => c.title),
    ["#", "Title", "Channel", "Length", "Language", "Views", "Published", "Likes"],
  ),
  v.columns,
);
await until("details", async () => !(await table()).window.details);
const cells = (await cli("rows", "--cells", "--fields", "published,likes,duration_s")) as {
  rows: string[][];
  states: string[][];
};
check("a date to the minute", /^20\d\d-\d\d-\d\d \d\d:\d\d$/.test(cells.rows[1]?.[0] ?? ""), cells.rows[1]);
check("a private video's likes are not available", cells.states[7]?.[1] === "unavailable", cells.states[7]);
const languages = (await cli("rows", "--fields", "id,language,language_source,dubs")) as {
  rows: Record<string, unknown>[];
};
const told = languages.rows.map((r) => [r.language, r.language_source, r.dubs]);
check("an inferred language", same(told[1], ["ja", "automatic captions", 0]), told[1]);
check("a dubbed video's original", same(told[2], ["en-US", "original track", 2]), told[2]);
check("music: not known", same(told[3], [undefined, undefined, 0]), told[3]);
const spoken = (await cli("rows", "--cells", "--fields", "language")) as { rows: string[][]; states: string[][] };
check("as a name, or not known", (spoken.rows[1]?.[0]?.length ?? 0) > 2 && spoken.states[3]?.[0] === "unknown", spoken);
await cli("table", "--filter", "language:en");
check("the filter takes a code", same(await ids(), [languages.rows[2]?.id]), await ids());
await cli("table", "--filter", "language:japanese");
check("and a name", (await ids()).length > 10 && !(await ids()).includes(String(languages.rows[2]?.id)));
await cli("table", "--filter", "");
await shot("02-filled");

// ---- Scrolling in YouTube's order loads the next page
await row(0);
await drive("key 119");
await drive("scroll 0.5");
await until("the next page by scrolling", async () => (await table()).summary.loaded >= 40);
await until("details of 40", async () => !(await table()).window.details, 30);

// ---- Sorting by the header
await header("Views");
let t = await table();
check("a click sorts by views, most first", keys(t) === "-views", t.sort);
v = await views();
check("its arrow", v.columns[5]?.arrow === "NSDescendingSortIndicator", v.columns[5]);
await header("Views");
check("a second click turns it round", (await table()).sort[0]?.descending === false);
await header("Views");
check("a third goes back to YouTube's order", (await table()).sort.length === 0);
await header("Channel");
await header("Likes", "shift");
t = await table();
check("shift adds a key", keys(t) === "channel,-likes", t.sort);
await shot("03-two-keys");
const likes = (await cli("rows", "--cells", "--fields", "likes")) as { rows: string[][] };
await header("Likes");
const sorted = (await cli("rows", "--cells", "--fields", "likes")) as { rows: string[][] };
check("rows changed order", !same(likes.rows, sorted.rows));
const nums = sorted.rows.map((r) => r[0] ?? "");
check(
  "unknown likes are last",
  nums.lastIndexOf("") === nums.length - 1 && nums.indexOf("") > nums.findLastIndex((n) => n !== ""),
  nums,
);

// ---- The Load buttons, rows held in place, Re-sort
check("no paging by itself while sorted", (await table()).window.more && (await button("Load 20 More")) !== undefined);
const before = await ids();
await press("Load 20 More");
await until("20 more", async () => (await table()).summary.loaded === before.length + 20);
const loaded = before.length + 20;
check("the rows stayed where they were", same((await ids()).slice(0, before.length), before));
await until("details of 60", async () => !(await table()).window.details, 30);
t = await table();
check("rows are out of order now", t.summary.out_of_order > 0, t.summary);
await shot("04-out-of-order");
await press("out of order");
check("Re-sort puts them in order", (await table()).summary.out_of_order === 0);
check("and its button goes", (await button("out of order")) === undefined);

// ---- Opening a row by its own id, after sorting and filtering
await focusFilter();
await drive("text length>30m");
t = await table();
check(
  "typing filters at once",
  t.filter === "length>30m" && t.summary.shown < loaded && t.summary.shown > 0,
  t.summary,
);
await row(2, "-", 2);
const third = (await ids())[2] ?? "?";
await until("the row's video is opened", async () => app.asked().includes(third), 10);
check(
  "only that one",
  app
    .asked()
    .trim()
    .split("\n")
    .every((l) => l.includes(third)),
  app.asked(),
);
await cli("stop");
await app.front();

// ---- Copy, selection, keyboard
const utf8 = { ...process.env, LANG: "en_US.UTF-8" };
const clip = Bun.spawnSync(["pbpaste"], { env: utf8 }).stdout;
await row(0);
await row(3, "shift");
check("shift selects a range", (await views()).selected === 4);
await row(1, "cmd");
t = await table();
check("command takes one out", t.selected.length === 3, t.selected);
await drive("key 8 cmd");
const pasted = Bun.spawnSync(["pbpaste"], { env: utf8 }).stdout.toString();
check(
  "copy is what the command line copies",
  pasted === (await app.raw("copy", "--selected")).text && pasted.split("\n").length === 5,
  pasted,
);
check(
  "tab-separated with a header",
  pasted.startsWith("#\tTitle\tChannel\tLength\tLanguage\tViews\tPublished\tLikes\n"),
  pasted.slice(0, 80),
);
Bun.spawnSync(["pbcopy"], { env: utf8, stdin: clip });
await row(0);
await sleep(0.8); // a click inside a selection of several rows picks one only after the double-click time
await drive("key 125");
await drive("key 125");
const down = (await ids())[2];
check("the down arrow moves the selection", same((await table()).selected, [down]), (await table()).selected);
await drive("key 36");
await until(
  "Return opens it",
  async () =>
    app
      .asked()
      .trim()
      .split("\n")
      .at(-1)
      ?.includes(down ?? "?") === true,
  10,
);
await cli("stop");
await app.front();
await cli("table", "--filter", "", "--select", before[0] ?? "");
await sleep(0.2);
check("selected from the command line", (await views()).selected === 1);
await row(1);
await drive("key 0 cmd");
check("select all", (await views()).selected === loaded);

// ---- Filter errors
await focusFilter();
await drive("text views>lots");
const error = (await info()).find((s) => s.startsWith("▲"));
check("an error says what is wrong", error?.includes("views takes a count") === true, await info());
check("and the last filter that parsed stays", (await table()).filter === "views");
await shot("05-filter-error");
const at = (await views()).controls.find((c) => c.value.startsWith("▲"))?.x ?? 0;
const bar = await button("Filter the loaded results");
check("under the character it stopped at", at > (bar?.x ?? 0) + 40 && at < (bar?.x ?? 0) + 110, [at, bar]);
await drive("key 0 cmd");
await drive("text !live tokyo ");
t = await table();
check(
  "spaces stay while typing",
  (await button("Filter the loaded results"))?.value === "!live tokyo ",
  await button("Filter the loaded results"),
);
check("and the error goes", !(await info()).some((s) => s.startsWith("▲")));
check("wording", new RegExp(`among ${loaded} loaded results`).test(t.window.summary), t.window);

// ---- Columns: drag, resize, hide, show, default
await cli("table", "--filter", "", "--sort", "", "--columns", "default");
v = await views();
const col = (n: string) => v.columns.find((c) => c.title === n) ?? { x: 0, w: 0 };
await drive(`drag ${col("Views").x + 20} ${v.header_y} ${col("Channel").x + 10} ${v.header_y}`);
await sleep(0.5);
t = await table();
check(
  "dragging a header moves the column",
  t.columns.findIndex((c) => c.field === "views") < t.columns.findIndex((c) => c.field === "duration_s"),
  t.columns,
);
await shot("06-column-moved");
v = await views();
const edge = col("Title").x + col("Title").w - 1;
await drive(`drag ${edge} ${v.header_y} ${edge - 80} ${v.header_y}`);
await sleep(0.3);
t = await table();
check(
  "dragging an edge resizes it",
  Math.abs((t.columns.find((c) => c.field === "title")?.width ?? 0) - 150) <= 4,
  t.columns,
);
v = await views();
await drive(`menu ${col("Channel").x + 20} ${v.header_y}`);
await drive("choose Hide “Channel”");
check("the header's menu hides it", !(await table()).columns.some((c) => c.field === "channel"));
await drive(`menu ${col("Title").x + 20} ${v.header_y}`);
await drive("choose Columns|Title (as listed)");
await drive("choose Columns|Views/day");
await drive("choose Columns|Likes/100 views");
t = await table();
check(
  "and shows others",
  ["title_search", "views_per_day", "likes_per_100_views"].every((f) => t.columns.some((c) => c.field === f)),
  t.columns,
);
await drive("resize 1250 520");
await shot("07-more-columns");
await drive("mainmenu Table|Columns|Default Columns");
check("the default columns come back", (await table()).columns.length === 8);

// ---- Each header menu's terms
const chosen = (await ids())[1] ?? "";
let terms = 0;
const wrong: string[] = [];
for (const f of (await cli("table")).fields as { name: string }[]) {
  await cli("table", "--columns", `${f.name}:120,title`, "--filter", "zzz|tokyo", "--select", chosen);
  v = await views();
  const x = (v.columns[0]?.x ?? 0) + 30;
  const menu = (await drive(`menu ${x} ${v.header_y}`)) as unknown as { items: { title: string; tip?: string }[] };
  for (const i of menu.items.filter((i) => i.tip)) {
    await cli("table", "--filter", "zzz|tokyo", "--select", chosen);
    await drive(`choose ${i.title}`);
    terms++;
    const now = (await button("Filter the loaded results"))?.value;
    if (now !== `zzz|tokyo ${i.tip}` || (await info()).some((s) => s.startsWith("▲")))
      wrong.push(`${f.name}: ${i.title}: ${now}`);
  }
}
check(
  `each of ${terms} header-menu terms is written into the bar and applies`,
  wrong.length === 0 && terms > 90,
  wrong,
);
await drive(`menu 40 ${v.header_y}`);
await cli("table", "--columns", "default", "--filter", "", "--sort", "");

// ---- Saved views
await cli("table", "--sort", "-views", "--filter", "length>20m", "--columns", "title:200,views,likes");
await drive("mainmenu Table|Views|Save This View…");
await sleep(0.5);
await shot("08-save-view");
await drive("sheet Long ones|Save");
await until("the view is saved", async () => JSON.stringify(await cli("view", "list")).includes("Long ones"), 5);
await cli("table", "--columns", "default", "--filter", "", "--sort", "");
await drive("mainmenu Table|Views|Long ones");
await until("a view loads", async () => (await table()).filter === "length>20m", 5);
v = await views();
check(
  "with its columns",
  same(
    v.columns.map((c) => c.title),
    ["Title", "Views", "Likes"],
  ),
  v.columns,
);
check("and the bar says its filter", (await button("Filter the loaded results"))?.value === "length>20m");
await drive("mainmenu Table|Views|Delete|Long ones");
await sleep(0.5);
await drive("sheet |Delete");
await until("a view is deleted", async () => !JSON.stringify(await cli("view", "list")).includes("Long ones"), 5);

// ---- YouTube's own limits
await cli("table", "--filter", "tokyo published:7days length>20m views>5", "--sort", "-likes");
await press("Search YouTube with These Limits");
await until("what was sent and what was not", async () => (await table()).window.youtube_limits !== null, 5);
const said = (await table()).window.youtube_limits ?? "";
check(
  "says both",
  said.includes("uploaded this week, over 20 minutes") &&
    said.includes("Applied here only") &&
    (await info()).includes(said),
  said,
);
await shot("09-youtube-limits");
await cli("table", "--filter", "", "--sort", "-views");

// ---- Up to 100 more, then a refusal
await until("the list", async () => (await views()).rows === 20);
await press("Load up to 100 More");
await until("100 more", async () => (await table()).summary.loaded === 120, 10);
await press("Load up to 100 More");
await until("a refusal", async () => (await table()).window.details_stopped, 60);
t = await table();
check("says why", t.window.details.includes("Details stopped: YouTube asks to"), t.window);
await cli("table", "--sort", "", "--filter", "likes:unknown");
await sleep(0.3);
await shot("10-refused");
const states = (
  (await cli("rows", "--cells", "--fields", "likes", "--limit", "500")) as { states: string[][] }
).states.flat();
check(
  "not known and not available differ",
  states.includes("unknown") && states.includes("unavailable") && !states.includes("loading"),
  [...new Set(states)],
);
await press("Fetch Details Again");
await until("fetching starts again", async () => ((await cli("enrich")).state as string) !== "paused", 5);

// ---- Accessibility
await cli("table", "--columns", "default", "--filter", "", "--sort", "");
const ax = (await drive("ax")) as unknown as {
  table: string;
  rows: number;
  first: { role: string; cells: { role: string; label: string; value: string; help: string }[] }[];
};
const one = ax.first[1];
check("accessibility: a table of every row", ax.table === "AXTable" && ax.rows === (await views()).rows, ax);
check("each row has its cells", one?.cells.length === 8 && one.cells.every((c) => c.role === "AXCell"), one);
check(
  "with their column and text",
  one?.cells[1]?.label === "Title" && (one.cells[1]?.value.length ?? 0) > 5,
  one?.cells,
);
const language = (n: number) => ax.first[n]?.cells.find((c) => c.label === "Language");
check("a language says that it is inferred", language(1)?.help.startsWith("Inferred") === true, language(1));
check("or that the original track gives it", language(2)?.help.includes("original") === true, language(2));
check("a cell with nothing more to say has no help", one?.cells[1]?.help === "", one?.cells[1]);
v = await views();
const cell = v.columns.find((c) => c.title === "Language") ?? { x: 0, w: 0 };
const tipAt = async (c: { x: number }) => String((await drive(`tip ${c.x + 20} ${v.row0_y + v.row_h}`)).text);
const tip = await tipAt(cell);
check("the tooltip says it too", tip.startsWith("Inferred"), tip);
check("other cells have none", (await tipAt(v.columns[1] ?? { x: 0 })) === "");
await drive("ax");
await cli("search", "tokyo", "--show");
const old = await drive("axkept");
check("cells held from the list before answer with nothing", old.cells === 40 && old.with_text === 0, old);
await cli("table", "--columns", "title");
v = await views();
const alone = (await drive(`menu 40 ${v.header_y}`)) as unknown as { items: { title: string; enabled: boolean }[] };
check(
  "the last column cannot be hidden",
  alone.items.find((i) => i.title.startsWith("Hide"))?.enabled === false,
  alone,
);
await cli("table", "--columns", "default");
console.log(`     walking every cell: ${JSON.stringify(await drive("axwalk"))}`);

// ---- Closing the window keeps the table
await cli("table", "--sort", "-views");
const kept = await ids();
await drive("close");
await app.front();
check("the table is there again", same(await ids(), kept) && (await views()).rows === kept.length);
await drive("resize 560 360");
await shot("11-narrow");

// ---- The feed is still a plain list in its own order; the search's sort and filter wait for the next search
await drive("resize 862 485");
await cli("table", "--filter", "length>5m", "--sort", "-views");
await cli("feed", "--show");
await until("the feed", async () => (await views()).rows === 12, 5);
await sleep(0.3); // laid out on the next pass
v = await views();
const only = (c: { class: string; title: string }) => c.title.includes("Views ") || c.title.includes("Filter the");
check(
  "a plain list: one line per video, no filter bar",
  v.columns.length === 1 && v.header_y > 480 && !v.controls.some(only),
  v,
);
await shot("12-feed");
const feed = await ids();
check("in its own order", feed[0] === "f0000aaaaaa" && feed[11] === "f0011aaaaaa", feed);
await row(3, "-", 2);
await until("a row opens its own video", async () => app.asked().includes(feed[3] ?? "?"), 10);
await cli("stop");
await app.front();
await cli("search", "tokyo", "--show");
await until("a search again", async () => (await views()).columns.length === 8, 5);
t = await table();
check("with its sort and filter back", t.filter === "length>5m" && keys(t) === "-views", t);
await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
