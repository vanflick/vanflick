#!/usr/bin/env bun
// End-to-end test of the other three lists in the table: New Videos, History and Watch Later, with real clicks and keys
// (drive.m) on synthetic answers and a made-up account. Needs what table-gui.ts needs; never asks YouTube, signs in
// nowhere and plays nothing.
//   bun packages/measure/src/table-lists.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app at a time; every command is awaited before the next.
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { opt, sleep, start } from "./drive.ts";
import { check, finish, same, type Table, tools, until } from "./window.ts";

const shots = opt("shots", join("measurements", "table-lists"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "lists-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 60 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
let app = await start(opt("bin"), fx);
const { views, table, button, said, header, row, ids } = tools(() => app);
const shot = (name: string) => app.drive(`shot ${join(shots, `${name}.png`)}`);
const setup = (t: Table) => ({ columns: t.columns.map((c) => [c.field, c.width]), sort: t.sort, filter: t.filter });
const titles = async () => (await views()).columns.map((c) => c.title);
const id = (kind: string, i: number) => `${kind}${String(i).padStart(4, "0")}aaaaaa`;
const open = async (list: string, rows: number, ...args: string[]) => {
  await app.cli(list, "--show", ...args);
  await app.front();
  await until(`${list} listed`, async () => (await table()).summary.loaded === rows, 8);
  await until(`${list}'s details`, async () => !(await table()).window.details, 30);
};
const last = () => app.asked().trim().split("\n").at(-1) ?? "";
const plays = async (what: string, n: number) => {
  const want = (await ids())[n] ?? "?";
  await row(n, 2);
  await until(what, async () => last().includes(want), 10);
  check(what, last().includes(want), [want, last()]);
  await app.cli("stop");
  await app.front();
};

// ---- History: watch order, its own columns, details, no search button and nothing more to load
await open("history", 30, "--limit", "50");
check(
  "history: its columns",
  same(await titles(), ["#", "Title", "Channel", "Length", "Language", "Published", "Views"]),
);
check(
  "watch order, a video watched twice once",
  same(
    await ids(),
    Array.from({ length: 30 }, (_, i) => id("h", i)),
  ),
  await ids(),
);
check("the footer names the list", await said("History · 30 shown among 30 loaded videos"), (await table()).window);
const cells = (await app.cli("rows", "--cells", "--fields", "published,likes")) as { rows: string[][] };
check("details were fetched", /^20\d\d-/.test(cells.rows[0]?.[0] ?? "") && cells.rows[0]?.[1] !== "", cells.rows[0]);
const spoken = (await app.cli("rows", "--fields", "language")) as { rows: { language?: string }[] };
check(
  "the language too",
  spoken.rows.every((r) => r.language === "ja"),
  spoken.rows.slice(0, 3),
);
await shot("30-history");
const only = ["Search YouTube with These Limits", "Load 20 More", "Load up to 100 More"];
for (const b of only) {
  check(`no button ${b}`, (await button(b)) === undefined);
  check("nor its menu item", (await app.drive(`mainmenu Table|${b}`)).error === "disabled");
}
await header("Length");
check(
  "a header sorts",
  (await table()).sort[0]?.field === "duration_s" && (await ids())[0] !== id("h", 0),
  await ids(),
);
await app.drive("mainmenu Table|Filter…");
await app.drive("text length>10m title:5");
const history = await table();
check("the filter bar filters", history.summary.shown > 1 && history.summary.shown < 30, history.summary);
await plays("a row opens its own video", 1);
await row(0);
await sleep(0.8);
await app.drive("key 125");
const second = (await ids())[1];
check("the keyboard moves the selection", same((await table()).selected, [second]), (await table()).selected);
const copied = (await app.raw("copy", "--selected")).text;
check(
  "copy",
  copied.startsWith("#\tTitle\tChannel\tLength\tLanguage\tPublished\tViews\n") && copied.split("\n").length === 3,
);
const v = await views();
const menu = (await app.drive(`menu ${(v.columns[2]?.x ?? 0) + 20} ${v.header_y}`)) as unknown as {
  items: { title: string }[];
};
check(
  "a header's menu",
  ["Sort Ascending", "YouTube's Order", "Hide “Channel”"].every((x) => menu.items.some((i) => i.title === x)),
  menu,
);
await shot("31-history-sorted-filtered");

// ---- A filter typed for the history is never sent to YouTube
const limits = await app.cli("search", "tokyo", "--youtube-filter", "--limit", "1");
check(
  "a search with limits takes the search's filter only",
  same((limits.youtube_filter as { sent: unknown[]; local_only: unknown[] }).sent, []) &&
    same((limits.youtube_filter as { local_only: unknown[] }).local_only, []),
  limits.youtube_filter,
);

// ---- Watch Later: the playlist's order, not the history's sort and filter
await open("watch-later", 8);
check(
  "watch later: whole and in the playlist's order",
  same(
    await ids(),
    Array.from({ length: 8 }, (_, i) => id("w", i)),
  ),
);
check(
  "with an empty filter bar",
  !(await views()).controls.some((c) => c.value.includes("length>10m")) && (await table()).filter === "",
);
await plays("after switching lists a row opens its own video", 3);
const ax = (await app.drive("ax")) as unknown as {
  rows: number;
  first: { cells: { label: string; value: string }[] }[];
};
check(
  "VoiceOver reads its cells",
  ax.rows === 8 && ax.first[0]?.cells[1]?.label === "Title" && (ax.first[0]?.cells[1]?.value.length ?? 0) > 3,
  ax.first[0],
);
await app.cli("table", "--columns", "title:300,likes", "--sort", "-likes");
await shot("32-watch-later");

// ---- New Videos: newest first
await open("feed", 12);
check(
  "new videos: their columns",
  same(await titles(), ["Title", "Channel", "Published", "Length", "Language", "Views", "Likes"]),
);
check("newest first", (await ids())[0] === id("f", 0) && (await ids())[11] === id("f", 11));
check("the footer names them", await said("New Videos · 12 shown among 12 loaded videos"), (await table()).window);
await plays("a row opens its own video", 2);
await shot("33-new-videos");
await app.cli("feed", "--show", "--limit", "5");
check("a list cut short says so", await said("The first 5 are listed"), (await table()).window);
await app.cli("table", "--columns", "published,title:250", "--filter", "title:new");

// ---- A saved view from one list serves another
await app.cli("view", "save", "from feed");
await open("watch-later", 8);
const later = await table();
check("watch later's layout is back", later.sort[0]?.field === "likes" && later.columns.length === 2, setup(later));
await app.cli("view", "load", "from feed");
check("a saved view loads into another list", (await table()).columns[0]?.field === "published");
await app.cli("table", "--reset");
check("reset gives this list its own columns", (await table()).columns.length === 7);

// ---- Back to the history: its sort and filter are there, and it says that rows are hidden
await open("history", 30, "--limit", "50");
const back = await table();
check("the history's layout is back", same(setup(back), setup(history)), setup(back));
check("and says what its filter hides", await said("Your earlier filter is still on and hides"), back.window);
await shot("34-history-earlier-filter");
await open("search", 20, "tokyo");
const search = await table();
check("a search has its own", search.columns.length === 8 && search.filter === "" && search.sort.length === 0);
check("and its button", (await button("Search YouTube with These Limits")) !== undefined);

// ---- After quitting and opening again every list has its layout
await app.quit(true);
app = await start(opt("bin"), fx, app.scratch);
await open("history", 30, "--limit", "50");
check("the history's layout after a restart", same(setup(await table()), setup(history)), setup(await table()));
await open("feed", 12);
check("the new videos' too", (await table()).filter === "title:new" && (await table()).columns[1]?.width === 250);

// ---- What is on disk says nothing about the account
const data = join(app.scratch, "data");
const cache = readFileSync(join(data, "table-cache.sqlite"), "latin1").toLowerCase();
check("the history's details are cached by id", cache.includes(id("h", 0)));
check(
  "with no word of where they came from",
  !["history", "watched", "watch_later", "cookie"].some((w) => cache.includes(w)),
);
const layout = readFileSync(join(data, "layout.json"), "utf8");
check("the layout file has no video", !/[hwf]\d{4}a{6}/.test(layout) && !layout.includes("tokyo"), layout);
await app.quit();
rmSync(fx, { recursive: true, force: true });
finish();
