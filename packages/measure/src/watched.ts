#!/usr/bin/env bun
// The watched list in the running app (docs/watched.md): what counts, where a video goes on, the list in the window, its
// menus, removing and clearing, the switch, and what is on disk. The clips of scripts/shape-clips.sh and a made-up
// extractor answer, muted; nothing goes to YouTube. Needs a desktop session and a build with debug assertions. About 90 s,
// most of it playing.
//   bun packages/measure/src/watched.ts --bin target/debug/<command> --clips fixtures/shapes [--shots <dir>] [--drive <library>]
//   ... --cost measures memory and processor instead: with the list off and on while playing, and the list in the window
// # PROCESS-STORM-OK: one app at a time; every command is awaited before the next.
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";
import { cpuSeconds } from "./proc.ts";
import { check, finish, same, tools, until } from "./window.ts";

const shots = resolve(opt("shots", join("measurements", "watched")));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "watched-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 20 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
const LENGTH = 120;
const info = (id: string, title: string, more: Json = {}) => {
  const url = `file://${resolve(opt("clips"), "wide.mp4")}`;
  const g = {
    format_id: "18",
    width: 1280,
    height: 720,
    url,
    vcodec: "avc1.42001E",
    acodec: "mp4a.40.2",
    protocol: "file",
  };
  const f = { ...g, tbr: 900, fps: 30 };
  const about = { channel: "Some Channel", channel_id: `UC${"f".repeat(22)}`, automatic_captions: { "en-orig": [{}] } };
  writeFileSync(
    join(fx, `${id}.json`),
    JSON.stringify({ id, title, duration: LENGTH, formats: [f], requested_formats: [f], ...about, ...more }),
  );
};
// The third one is a video of the made-up search too.
const first = (JSON.parse(readFileSync(join(fx, "search", "first.json"), "utf8").slice(0)) as Json) ?? {};
const listed = /"videoId":"([^"]{11})"/.exec(JSON.stringify(first))?.[1] ?? "";
info("watchedvid1", "The first video");
info("watchedvid2", "The second video");
info(listed, "One of the search");
info("livevideo01", "A live stream", { live_status: "is_live", duration: null });
const extractor = `for u; do :; done\ncat "${fx}/\${u#*v=}.json" 2>/dev/null || { echo "ERROR: Video unavailable" >&2; exit 1; }`;
const url = (id: string) => `https://www.youtube.com/watch?v=${id}`;

// The menus name Chrome when it is there: something in its place, which this test never opens.
const config = /^config_dir\s*=\s*"([^"]+)"/m.exec(readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8"));
process.env[`${(config?.[1] ?? "").toUpperCase().replaceAll("-", "_")}_CHROME_APP`] = fx;
let app = await start(resolve(opt("bin")), fx, undefined, extractor);
const { views, table, said, row, ids } = tools(() => app);
const shot = (name: string) => app.drive(`shot ${join(shots, `${name}.png`)}`);
interface Entry {
  id: string;
  title: string;
  channel?: string;
  stopped_at?: number;
  percent_watched?: number;
  finished?: boolean;
  times_watched: number;
  language?: string;
  duration_s?: number;
}
interface Answer {
  videos: Entry[];
  total: number;
  remembers: boolean;
}
const watched = async (...a: string[]) => (await app.cli("watched", ...a)) as unknown as Answer;
const entry = async (id: string) => (await watched()).videos.find((v) => v.id === id);
const status = async () =>
  (await app.cli("status")) as Json & { state: string; position_s: number; video_id: string; player_pid: number };
const playing = async (what: string) => until(what, async () => (await status()).state === "playing", 12);
const file = () => join(app.scratch, "data", "watched.sqlite");

if (argv.includes("--cost")) {
  const median = (x: number[]) => x.toSorted((a, b) => a - b)[x.length >> 1] ?? 0;
  const measure = async (what: string, secs: number) => {
    const before = cpuSeconds(app.pid) ?? 0;
    const t0 = performance.now();
    const mb: number[] = [];
    for (let i = 0; i < secs / 2; i++) {
      await sleep(2);
      mb.push(((await app.cli("status")).memory as { footprint_mb: number }).footprint_mb);
    }
    const cpu = (((cpuSeconds(app.pid) ?? 0) - before) / ((performance.now() - t0) / 1000)) * 100;
    console.log(`${what}: app ${median(mb).toFixed(1)} MB, processor ${cpu.toFixed(2)} %`);
  };
  await sleep(3);
  await measure("before the first video", 8);
  // A build from before the list has no such option: then both are without it.
  for (const on of ["off", "on"]) {
    await app.cli("options", "--remember-watched", on);
    await app.cli("play", url("watchedvid1"));
    await playing("it plays");
    await sleep(3);
    await measure(`playing, remembering ${on}`, 30);
    await app.cli("stop");
    await sleep(2);
  }
  if (existsSync(file())) {
    await app.cli("watched", "clear");
    await app.cli("search", "tokyo", "--show");
    await sleep(3);
    await measure("20 results, an empty list", 8);
    const { Database } = await import("bun:sqlite");
    await app.cli("play", url("watchedvid1"));
    await playing("it plays");
    await sleep(12);
    await app.cli("stop");
    const db = new Database(file());
    const put = db.prepare("INSERT INTO watched VALUES (?, ?, 'Some Channel', 'UCx', 600, 'en', 'captions', ?, ?, 1)");
    db.transaction(() => {
      for (let i = 0; i < 20_000; i++)
        put.run(
          `z${String(i).padStart(10, "0")}`,
          `A watched video with a title of the usual length, number ${i}`,
          1_700_000_000 + i,
          i % 600,
        );
    })();
    db.close();
    console.log(`the file with 20,000 entries: ${(statSync(file()).size / 1048576).toFixed(1)} MB`);
    await measure("20,000 entries, the list closed", 8);
    const t0 = performance.now();
    await app.cli("search", "tokyo", "--show");
    console.log(`a search of 20 results: ${Math.round(performance.now() - t0)} ms`);
    const t1 = performance.now();
    await app.cli("watched", "--show");
    console.log(`the list with its last 500: ${Math.round(performance.now() - t1)} ms`);
    await sleep(2);
    await measure("the list in the window, 500 rows", 8);
    await app.cli("search", "tokyo", "--show");
    await sleep(2);
    await measure("closed again, 20 results", 8);
  }
  await app.quit();
  rmSync(fx, { recursive: true, force: true });
  process.exit(0);
}

// ---- An empty list
check("no file before anything was watched", !existsSync(file()));
check("an empty list", same((await watched()).videos, []) && !existsSync(file()));
await app.cli("watched", "--show");
await app.front();
await until("the window says what the list is", () => said("Nothing watched yet"), 5);
check("said", await said("Nothing watched yet"));

// ---- What counts: 10 seconds of playing, not a look or a jump
await app.cli("play", url("watchedvid1"));
await playing("it plays");
await app.cli("seek", "60");
await sleep(4);
await app.cli("pause");
check("a few seconds are no watching", (await watched()).total === 0, await watched());
await app.cli("resume");
await sleep(8);
await app.cli("pause");
await sleep(0.3);
let at = (await status()).position_s;
let e = await entry("watchedvid1");
check("after 10 seconds it is in the list, with its place at the pause", Math.abs((e?.stopped_at ?? 0) - at) < 1.6, [
  e,
  at,
]);
check(
  "with title, channel, length and language",
  e?.title === "The first video" && e.channel === "Some Channel" && e.duration_s === LENGTH && e.language === "en",
  e,
);
check("once", e?.times_watched === 1 && e.finished === false, e);
await app.cli("stop");

// ---- The list in the window; a double-click goes on, the menu starts at the beginning
await app.cli("watched", "--show");
await app.front();
await until("listed", async () => (await table()).summary.loaded === 1, 5);
const titles = (await views()).columns.map((c) => c.title);
check(
  "its columns",
  same(titles, ["Title", "Channel", "Length", "Stopped at", "% Watched", "Last watched", "Language"]),
  titles,
);
check("the line under it", await said("Watched · 1 shown among 1 loaded video"), (await table()).window);
await row(0, 2);
await playing("a double-click plays");
await sleep(0.5);
let now = (await status()).position_s;
check("it goes on where it stopped", now >= at - 2 && now < at + 5, [now, at]);
await app.cli("stop");
await app.front();
const menuAt = async (n: number) => {
  const v = await views();
  const m = (await app.drive(`menu 200 ${v.row0_y + n * v.row_h}`)) as unknown as { items: { title: string }[] };
  return m.items.map((i) => i.title);
};
await row(0);
const menu = await menuAt(0);
check(
  "the row's menu",
  /^Play from 1:\d\d$/.test(menu[0] ?? "") &&
    same(menu.slice(1), ["Play from the Beginning", "Open in Chrome", "Copy", "Remove from Watched"]),
  menu,
);
await app.drive("choose Play from the Beginning");
await playing("it plays");
await sleep(0.3);
now = (await status()).position_s;
check("from the beginning", now < 5, now);

// ---- To the end: then it starts at the beginning
await app.cli("seek", "85");
await sleep(11.5);
await app.cli("stop");
e = await entry("watchedvid1");
check("the last 30 seconds are the end", e?.finished === true && e.percent_watched === 100, e);
check("a second time", e?.times_watched === 2, e);
await app.front();
await row(0, 2);
await playing("it plays");
await sleep(0.3);
now = (await status()).position_s;
check("a finished video starts at the beginning", now < 5, now);

// ---- Killed while it plays: at most ten seconds are lost
await sleep(12);
at = (await status()).position_s;
process.kill(app.pid, "SIGKILL");
await sleep(1);
e = (JSON.parse((await app.raw("watched")).text) as Answer).videos[0];
check("the list survives a crash, read without the app", e?.times_watched === 3 && at - (e.stopped_at ?? 0) < 11, [
  e,
  at,
]);
app = await start(resolve(opt("bin")), fx, app.scratch, extractor);

// ---- A search shows it in a column that is switched on, and plays go on from there too
await app.cli("play", url(listed));
await playing("a video of the search plays");
await sleep(11);
await app.cli("seek", "40");
await sleep(1.5);
await app.cli("stop");
await app.cli("play", url("livevideo01"));
await playing("a live stream plays");
await sleep(11);
await app.cli("stop");
e = await entry("livevideo01");
check(
  "a live stream has no place",
  e !== undefined && e.stopped_at === undefined && e.percent_watched === undefined,
  e,
);
await app.cli("search", "tokyo", "--show");
await app.front();
await app.drive("mainmenu Table|Columns|% Watched");
await app.drive("mainmenu Table|Columns|Stopped at");
await sleep(0.3);
const cells = (await app.cli("rows", "--fields", "id,percent_watched,stopped_at,watched")) as { rows: Json[] };
const mine = cells.rows.find((r) => r.id === listed);
check("search results show it", Number(mine?.percent_watched) >= 33 && mine?.watched === true, mine);
check("and nothing for the others", cells.rows.filter((r) => r.percent_watched !== undefined).length === 1, cells.rows);
await shot("61-search");
await app.cli("table", "--filter", "is:watched");
check("is:watched finds it", same(await ids(), [listed]), await ids());
await app.cli("table", "--filter", "");

// ---- The list again: newest first, sorted, filtered, and nothing asked about its videos
await app.cli("watched", "--show");
await app.front();
await until("listed", async () => (await table()).summary.loaded === 3, 5);
check("the last watched first", same(await ids(), ["livevideo01", listed, "watchedvid1"]), await ids());
const fetched = (await app.cli("enrich")) as { pending: Json; state: string };
check("no details are asked for", same(fetched.pending, { details: 0, social: 0, streams: 0 }), fetched);
await shot("60-watched");
await app.cli("table", "--sort", "percent_watched", "--filter", "stopped:>30s");
check("sorts and filters", same(await ids(), [listed]), await ids());
await app.cli("table", "--reset");

// ---- Removing: from the menu, several at once, and while one plays
await row(0);
await menuAt(0);
await app.drive("choose Remove from Watched");
await until("one fewer", async () => (await table()).summary.loaded === 2, 5);
check("removed", (await watched()).total === 2 && same(await ids(), [listed, "watchedvid1"]), await ids());
await app.drive("mainmenu Edit|Select All");
await app.cli("table", "--select", `${listed},watchedvid1`);
await sleep(0.3);
const both = await menuAt(0);
check("several at once", both.at(-1) === "Remove 2 from Watched", both);
await app.cli("play", url("watchedvid2"));
await playing("another one plays");
await sleep(11);
const gone = (await app.cli("watched", "remove", url("watchedvid2"))) as { removed: number };
await sleep(11);
await app.cli("stop");
check("a removed video does not come back while it plays", gone.removed === 1 && !(await entry("watchedvid2")), gone);

// ---- The switch, and clearing after a question
const TITLE = "Remember Watched Videos";
const brand = Bun.TOML.parse(readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8")) as Record<
  string,
  string
>;
const own = async () =>
  ((await app.drive(`barmenu ${brand.display_name}`)) as unknown as { items: { title: string; on: number }[] }).items;
check(
  "the menu says that it remembers",
  (await own()).some((i) => i.title === TITLE && i.on),
  await own(),
);
await app.front();
await app.drive(`mainmenu ${brand.display_name}|${TITLE}`);
await until("it is off", async () => !(await watched()).remembers, 3);
check(
  "the menu too",
  (await own()).some((i) => i.title === TITLE && !i.on),
  await own(),
);
await app.cli("play", url("watchedvid2"));
await playing("it plays");
await sleep(11.5);
await app.cli("stop");
check("nothing new is remembered", !(await entry("watchedvid2")) && (await watched()).total === 2);
await app.front();
await app.drive("key 16 cmd");
await until("the shortcut lists it", () => said("What you watch now is not remembered"), 5);
check("the window says so", await said("What you watch now is not remembered"), (await table()).window);
await app.drive(`mainmenu ${brand.display_name}|Clear Watched List…`);
await until("a question", async () => (await views()).sheet, 3);
await app.drive("sheet |Cancel");
await sleep(0.5);
check("Cancel keeps it", (await watched()).total === 2);
await app.drive(`mainmenu ${brand.display_name}|Clear Watched List…`);
await until("a question", async () => (await views()).sheet, 3);
await app.drive("sheet |Clear List");
await until("cleared", async () => (await watched()).total === 0, 5);
check("the file is gone and the window empty", !existsSync(file()) && (await views()).rows === 0);
await app.cli("options", "--remember-watched", "on");
await app.cli("play", url("watchedvid1"));
await playing("it plays");
await sleep(11);
await app.cli("watched", "clear");
await sleep(2);
await app.cli("stop");
check("cleared while one plays, no file comes back", !existsSync(file()));

// ---- No log names a video
const logs = join(homedir(), "Library", "Logs", brand.bundle_id ?? "");
const since = Date.now() - 300_000;
const named = (existsSync(logs) ? readdirSync(logs) : [])
  .map((f) => join(logs, f))
  .filter((f) => statSync(f).mtimeMs > since)
  .filter((f) => /watchedvid\d|The first video|watched list: /.test(readFileSync(f, "latin1").slice(-200_000)));
check("no log names a video of it", named.length === 0, named);
await app.quit();
rmSync(fx, { recursive: true, force: true });
finish();
