#!/usr/bin/env bun
// Open in Chrome in the running app (docs/open-in-chrome.md), with a stand-in for Chrome (stand-in-browser.m) and a
// made-up "Local State": never a real browser and nothing of its data. Local clips, muted; nothing goes to YouTube. Needs
// a desktop session and a build with debug assertions. About 45 s.
//   bun packages/measure/src/open-in-chrome.ts --bin target/debug/<command> --clips fixtures/shapes [--browser <program>]
//     [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app and one stand-in at a time; every command is awaited before the next.
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { argv, type Json, opt, sleep, start } from "./drive.ts";
import { check, finish, same, tools, until } from "./window.ts";

const shots = resolve(opt("shots", join("measurements", "open-in-chrome")));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "chrome-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 20 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
const text = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const brand = Bun.TOML.parse(text) as Record<string, string>;
const prefix = (brand.config_dir ?? "").toUpperCase().replaceAll("-", "_");

// ---- The stand-in, and Chrome's list of profiles with made-up addresses
const bundle = join(fx, "Google Chrome.app");
const exe = join(bundle, "Contents", "MacOS", "browser");
mkdirSync(join(bundle, "Contents", "MacOS"), { recursive: true });
const ID = `${brand.bundle_id}.test-browser`;
const schemes = "<array><dict><key>CFBundleURLSchemes</key><array><string>https</string></array></dict></array>";
writeFileSync(
  join(bundle, "Contents", "Info.plist"),
  `<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>${ID}</string>` +
    "<key>CFBundleName</key><string>Stand-in</string><key>CFBundleExecutable</key><string>browser</string>" +
    `<key>LSUIElement</key><true/><key>CFBundleURLTypes</key>${schemes}</dict></plist>`,
);
if (argv.includes("--browser")) copyFileSync(opt("browser"), exe);
else {
  const source = join(import.meta.dir, "stand-in-browser.m");
  const r = Bun.spawnSync(["/usr/bin/xcrun", "clang", "-fobjc-arc", "-framework", "Cocoa", "-o", exe, source]);
  if (r.exitCode !== 0) throw new Error(`stand-in-browser.m: ${r.stderr}`);
}
Bun.spawnSync(["/usr/bin/codesign", "-f", "-s", "-", bundle]);
const data = join(fx, "chrome-data");
mkdirSync(data);
const LOCAL_STATE = JSON.stringify({
  profile: {
    last_used: "Default",
    info_cache: {
      Default: { user_name: "other@example.com", active_time: 9 },
      "Profile 2": { user_name: "Viewer@example.com", active_time: 1 },
    },
  },
});
writeFileSync(join(data, "Local State"), LOCAL_STATE);
process.env[`${prefix}_CHROME_APP`] = bundle;
process.env[`${prefix}_CHROME_DATA`] = data;
const opened = () => {
  const at = join(fx, "opened.txt");
  try {
    const l = readFileSync(at, "utf8").trim().split("\n");
    rmSync(at);
    return l;
  } catch {
    return [];
  }
};
/** What the stand-in heard, once it has. */
const soon = async (secs = 6) => {
  let l: string[] = [];
  for (let i = 0; i < secs * 10 && !l.some((x) => x.includes("youtube.com")); i++) {
    await sleep(0.1);
    l = l.concat(opened());
  }
  return l;
};

const LENGTH = 120;
const info = (id: string, more: Json = {}) => {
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
  writeFileSync(
    join(fx, `${id}.json`),
    JSON.stringify({ id, title: id, duration: LENGTH, formats: [f], requested_formats: [f], ...more }),
  );
};
info("chromevid01");
info("chromevid02");
info("livevideo01", { live_status: "is_live", duration: null });
info("slowvideo01");
writeFileSync(join(fx, "slowvideo01.slow"), "");
const extractor = `for u; do :; done\n[ -e "${fx}/\${u#*v=}.slow" ] && sleep 4\ncat "${fx}/\${u#*v=}.json" 2>/dev/null || { echo "ERROR: Video unavailable" >&2; exit 1; }`;
const page = (id: string) => `https://www.youtube.com/watch?v=${id}`;
const home = mkdtempSync(join(tmpdir(), "chrome-"));
mkdirSync(join(home, "settings"));
const settings = (email: string) =>
  writeFileSync(
    join(home, "settings", "settings.local.toml"),
    email ? `[browser]\nchrome_profile_email = "${email}"\n` : "",
  );
settings("viewer@example.com");
const open = () => start(resolve(opt("bin")), fx, home, extractor);
let app = await open();
const { views, said } = tools(() => app);
interface Status extends Json {
  state: string;
  position_s: number;
}
const status = async () => (await app.cli("status")) as Status;
const play = async (id: string) => {
  await app.cli("play", id.startsWith("/") ? id : page(id));
  await until(`${id} plays`, async () => (await status()).state === "playing", 12);
};
interface Layer {
  x: number;
  y: number;
  w: number;
  h: number;
  on: number;
  text?: string;
}
const bar = async () =>
  (await app.drive("bar")) as unknown as { layers: Record<string, Layer>; ax: { label: string; enabled: number }[] };
const seconds = (line: string) => Number(/[&?]t=(\d+)s/.exec(line)?.[1] ?? -1);

// ---- The button on the bar: the right profile, the right place, and the video paused
await play("chromevid01");
await app.cli("seek", "60");
await sleep(1);
await app.drive("use video");
const size = (await app.drive("picture")) as unknown as { width: number; height: number };
const [x, y] = [size.width - 24, size.height - 26];
await app.drive(`hover ${x} ${y}`);
await sleep(0.4);
let b = await bar();
check(
  "the bar has the button, and says what it does",
  !!b.layers.open?.on && b.layers["tip text"]?.text === "Open in Chrome",
  b,
);
check(
  "VoiceOver has it too",
  b.ax.some((p) => p.label === "Open in Chrome" && p.enabled),
  b.ax,
);
await app.drive(`grab ${join(shots, "70-button.png")}`);
await app.drive(`click ${x} ${y}`);
let l = await soon();
const s = await status();
check(
  "it opened in the profile with that address",
  (l[0] ?? "").startsWith("start --profile-directory=Profile 2 https://"),
  l,
);
check("the video's page", !!l[0]?.includes(page("chromevid01")), l);
check("at the place of the video", Math.abs(seconds(l[0] ?? "") - s.position_s) <= 1.5 && seconds(l[0] ?? "") >= 60, [
  l,
  s.position_s,
]);
check("the video here is paused", s.state === "paused", s.state);

// ---- The shortcut and the menus, with the browser running already
await app.cli("resume");
await app.front();
await app.drive("key 31 cmd");
l = await soon();
check(
  "the shortcut, while the browser runs: the profile again",
  (l[0] ?? "").startsWith("start --profile-directory=Profile 2"),
  l,
);
check("paused again", (await status()).state === "paused");
await app.drive("mainmenu Playback|Open in Chrome");
l = await soon();
check("the menu, while paused", seconds(l[0] ?? "") >= 60 && (await status()).state === "paused", l);
const right = (await app.drive("menu 300 200")) as unknown as { items: { title: string; enabled: number }[] };
check(
  "a right-click on the picture has it",
  right.items.some((i) => i.title === "Open in Chrome" && i.enabled),
  right.items.length,
);
await app.drive("axstep 4 0");
l = await soon();
check("VoiceOver's press", l.length === 1, l);

// ---- From the table: another video, while this one plays
await app.cli("resume");
await app.cli("watched", "--show");
await app.cli("search", "tokyo", "--show");
await app.drive("use app");
await app.front();
const v = await views();
await app.drive(`click 200 ${v.row0_y + v.row_h}`);
const id = ((await app.cli("rows", "--fields", "id")).rows as { id: string }[])[1]?.id ?? "?";
const menu = (await app.drive(`menu 200 ${v.row0_y + v.row_h}`)) as unknown as { items: { title: string }[] };
check(
  "a row's menu has it",
  same(
    menu.items.map((i) => i.title),
    ["Play", "Open in Chrome", "Copy"],
  ),
  menu.items,
);
await app.drive("choose Open in Chrome");
l = await soon();
check("the row's video, from its beginning", (l[0] ?? "").endsWith(page(id)), [l, id]);
check("what plays here is paused", (await status()).state === "paused");

// ---- From the command line: a link with a start of its own
const r = await app.cli("open-in-browser", `https://youtu.be/chromevid02?t=33`);
l = await soon();
check("a link keeps its start", !!l[0]?.endsWith(`${page("chromevid02")}&t=33s`), l);
check("the answer says it", r.profile === "Profile 2" && r.browser === "Google Chrome" && r.paused === false, r);
check("nonsense is refused", String((await app.cli("open-in-browser", "nonsense")).error).includes("not a YouTube"));

// ---- A live stream has no place; a file on this Mac has no page; one that is still loading never starts to play
await play("livevideo01");
await app.cli("open-in-browser");
l = await soon();
check("a live stream opens without a place", !!l[0]?.endsWith(page("livevideo01")), l);
await play(resolve(opt("clips"), "wide.mp4"));
check("a file has no page", String((await app.cli("open-in-browser")).error).includes("No YouTube video is open"));
await app.drive("use video");
await app.drive("hover 300 200");
await sleep(0.3);
b = await bar();
check("nor the button", !b.layers.open?.on && !b.ax.at(-1)?.enabled, b.layers.open);
const item = await app.drive("mainmenu Playback|Open in Chrome");
check("nor the menu item", item.error === "disabled", item);
check("nothing was opened", same(opened(), []) && (await status()).state === "playing");
await app.cli("stop");
await app.cli("play", "--no-wait", page("slowvideo01"));
await sleep(1);
await app.cli("open-in-browser");
l = await soon();
check("a video that is still loading opens", !!l[0]?.endsWith(page("slowvideo01")), l);
await sleep(4.5);
check("and does not start to play here", (await status()).state === "idle", (await status()).state);
check("Chrome's file is as it was", readFileSync(join(data, "Local State"), "utf8") === LOCAL_STATE);

// ---- An address that no profile has: nothing is opened, the video plays on, and the window says why
await app.quit(true);
settings("nobody@example.com");
app = await open();
await play("chromevid01");
await app.drive("use video");
await app.front();
await app.drive("key 31 cmd");
await sleep(1);
const strip = JSON.stringify(await app.drive("strip"));
check(
  "an unknown address is said under the title",
  strip.includes("Nothing was opened: no Chrome profile has the address"),
  strip,
);
check("nothing is opened", same(opened(), []));
check("and the video plays on", (await status()).state === "playing");
await app.drive(`grab ${join(shots, "71-unknown-address.png")}`);
await app.drive("use app");
await app.cli("search", "tokyo", "--show");
await app.front();
const w = await views();
await app.drive(`menu 200 ${w.row0_y}`);
await app.drive("choose Open in Chrome");
await until("said above the table", () => said("Nothing was opened: no Chrome profile has"), 4);
check("from a row it is said above the table", await said("Nothing was opened: no Chrome profile has"));
await app.drive(`shot ${join(shots, "72-unknown-address-table.png")}`);

// ---- Without an address: Chrome chooses, by an ordinary link
await app.quit(true);
settings("");
app = await open();
await play("chromevid01");
await app.cli("open-in-browser");
l = await soon();
check(
  "without an address the link alone goes to Chrome",
  l.length === 1 && !!l[0]?.startsWith(`link ${page("chromevid01")}`),
  l,
);
check("paused", (await status()).state === "paused");
await app.quit();

// The stand-in goes, and macOS forgets it.
Bun.spawnSync(["/usr/bin/pkill", "-f", exe]);
const ls = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
Bun.spawnSync([ls, "-u", bundle]);
rmSync(fx, { recursive: true, force: true });
finish();
