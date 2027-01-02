#!/usr/bin/env bun
// New Videos while YouTube answers with errors (docs/feed.md), and the menus without an account: in the running app, on
// synthetic answers for 62 channels. Needs what table-gui.ts needs; never asks YouTube and plays nothing. About 30 s.
//   bun packages/measure/src/feed-outage.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app at a time; every command is awaited before the next.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";
import { check, finish, same, tools, until } from "./window.ts";

const shots = opt("shots", join("measurements", "feed-outage"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "outage-fx-"));
const feed = join(fx, "feed");
mkdirSync(feed);
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
process.env[`${prefix}_FEED_PAUSES`] = "3,5,7";
process.env[`${prefix}_KEYCHAIN_REPLAY`] = "none"; // or drive.ts's made-up account answers the history

const channels = Array.from({ length: 62 }, (_, i) => `UC${String(i).padStart(22, "0")}`);
/** Each channel has one video, `age` minutes old and one minute more per channel. */
const answer = (age: number, add = "") => {
  channels.forEach((c, i) => {
    const entry = (id: string, minutes: number) =>
      `<entry><yt:videoId>${id}</yt:videoId><title>Video ${id}</title><author><name>Channel ${i}</name></author>` +
      `<published>${new Date(Date.now() - minutes * 60_000).toISOString().slice(0, 19)}+00:00</published></entry>`;
    const more = add && i === 0 ? entry(add, 1) : "";
    rmSync(join(feed, `${c}.fail`), { force: true });
    writeFileSync(
      join(feed, `${c}.xml`),
      `<feed><title>Channel ${i}</title>${more}${entry(`v${String(i).padStart(10, "0")}`, age + i)}</feed>`,
    );
  });
};
const outage = (which = channels) => {
  for (const c of which)
    writeFileSync(join(feed, `${c}.fail`), "exit status: 22: (22) The requested URL returned error: 503");
};
const asked = () => {
  const at = join(feed, "asked.txt");
  const n = readFileSync(at, "utf8").trim().split("\n").filter(Boolean).length;
  writeFileSync(at, "");
  return n;
};

let app = await start(opt("bin"), fx);
const subscribe = () => {
  const at = join(app.scratch, "settings", "channels.d");
  rmSync(join(at, "one.toml"), { force: true });
  for (const c of channels) writeFileSync(join(at, `${c}.toml`), `title = "x"\nchannel_id = "${c}"\n`);
};
subscribe();
const { views, table, said, ids } = tools(() => app);
const words = async () => (await views()).controls.map((c) => c.value).filter(Boolean);
const shot = (name: string) => app.drive(`shot ${join(shots, `${name}.png`)}`);
const show = async () => {
  await app.cli("feed", "--show", "--limit", "100");
};
const saysSoon = async (what: string, text: string, secs = 10) => {
  await until(what, () => said(text), secs);
  check(what, await said(text), await words());
};
const WHY = "New videos could not be loaded: YouTube answered with error 503.";

// ---- The menus without an account
await app.cli("search", "x", "--show"); // no such answer: only opens the window
const menu = async () => {
  const bar = Bun.TOML.parse(brand) as Record<string, string>;
  const m = (await app.drive(`barmenu ${bar.display_name}`)) as unknown as { items: { title: string }[] };
  return m.items.map((i) => i.title);
};
const account = (m: string[]) => m.filter((t) => /sign|history|watch later/i.test(t));
check("without sign-in the menu has nothing that needs it", same(account(await menu()), []), await menu());
check("but New Videos", (await menu()).includes("New Videos"), await menu());
const off = (await app.raw("history")).text;
check("the command says that sign-in is off", off.includes("sign-in is off") && !off.includes("expired"), off);

// ---- An outage before anything was ever listed
answer(60);
outage();
await show();
await saysSoon("nothing to show: it says why, and when it asks again", WHY);
check("with the time of the next try", await said("Next try at "), await words());
check("four channels were asked, not 62", asked() === 4);
await shot("50-outage-nothing-kept");

// ---- It asks again by itself, with growing pauses, and lists them once YouTube answers
await sleep(1.5);
check("nothing is asked before the pause is over", asked() === 0);
await until("the first try by itself", async () => readFileSync(join(feed, "asked.txt"), "utf8") !== "", 5);
await sleep(0.3);
check("again four", asked() === 4);
await sleep(3);
check("the second pause is longer", asked() === 0);
answer(60);
await until("the videos come by themselves", async () => (await table()).summary.loaded === 62, 8);
check("all channels then", asked() === 62);
check("and the line is gone", !(await said("could not be loaded")), await words());
const good = await ids();

// ---- An outage with a good list on show
outage();
await app.drive("click 200 150");
const before = (await table()).selected;
await show();
await saysSoon("the good list stays, with the reason above it", WHY);
check("and says from when it is", await said("Listed are those from "), await words());
check("the rows are the same", same(await ids(), good));
check("so is the selection", same((await table()).selected, before), (await table()).selected);
check("four again", asked() === 4);
await shot("51-outage-list-stays");

// ---- The same after quitting and opening the app again
await app.quit(true);
app = await start(opt("bin"), fx, app.scratch);
subscribe();
await show();
await saysSoon("after opening again the last good list is there", WHY);
check("whole", same(await ids(), good), (await ids()).length);
await shot("52-outage-after-restart");

// ---- A new video in the meantime: it comes with the next try, and the selection stays with its row
answer(61, "newnewnew01");
await app.cli("table", "--select", good[3] ?? "");
await until("the next try brings it", async () => (await ids())[0] === "newnewnew01", 8);
check("the selected row is still selected", same((await table()).selected, [good[3]]), (await table()).selected);

// ---- Two channels in trouble: theirs are kept, and only those two are asked again
asked();
outage(channels.slice(20, 22));
await show();
await saysSoon(
  "the line under the table counts them",
  "2 of 62 channels could not be loaded (what they had before is listed)",
);
check("nothing is missing from the list", (await table()).summary.loaded === 63, (await table()).summary);
asked();
answer(61, "newnewnew01");
await until("asked again", async () => readFileSync(join(feed, "asked.txt"), "utf8") !== "", 6);
await until("the line is gone", async () => !(await said("could not be loaded")), 5);
check("only the two", asked() === 2);

// ---- A search takes the list's place: nothing is asked for New Videos any more
outage();
await show();
asked();
const replay = join(fx, "search");
if (!argv.includes("--no-search")) {
  mkdirSync(replay, { recursive: true });
  const made = Bun.spawnSync(
    [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 20 --out".split(" "), fx],
    { stderr: "inherit" },
  );
  if (made.exitCode !== 0) throw new Error("no fixtures");
  await app.cli("search", "tokyo", "--show");
  check("a search is listed", ((await table()).list as Json | null)?.list === "search");
  await sleep(4);
  check("its waiting try was dropped", asked() === 0);
}

// ---- With sign-in on, the menus have the account's items
await app.quit(true);
writeFileSync(join(app.scratch, "settings", "settings.local.toml"), "[signin]\nenabled = true\n");
app = await start(opt("bin"), fx, app.scratch);
await app.cli("feed", "--show");
check("with sign-in on they are there", account(await menu()).length === 3, await menu());
await app.quit();
rmSync(fx, { recursive: true, force: true });
finish();
