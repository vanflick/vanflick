#!/usr/bin/env bun
// End-to-end test of what the window says when New Videos, History or Watch Later cannot be loaded, on synthetic
// answers and failures. Needs what table-gui.ts needs; never asks YouTube, signs in nowhere and plays nothing.
//   bun packages/measure/src/table-failures.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app at a time; every command is awaited before the next.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { opt, start } from "./drive.ts";
import { check, finish, tools, until } from "./window.ts";

const shots = opt("shots", join("measurements", "table-failures"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "failures-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 20 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");
// The stand-in for the extractor answers with what the test last put here (the account's own saved lists are gone).
const says = join(fx, "extractor");
mkdirSync(says);
for (const f of ["history", "watch_later"]) rmSync(join(fx, "account", `${f}.json`));
const extractor = (out: string, err: string, code: number) => {
  writeFileSync(join(says, "out"), out);
  writeFileSync(join(says, "err"), err);
  writeFileSync(join(says, "code"), String(code));
};
const app = await start(
  opt("bin"),
  fx,
  undefined,
  `cat "${says}/err" >&2; cat "${says}/out"; exit $(cat "${says}/code")`,
);
const { views, table, said } = tools(() => app);
const shot = (name: string) => app.drive(`shot ${join(shots, `${name}.png`)}`);
const controls = async () => (await views()).controls.map((c) => c.value).filter(Boolean);
const says_ = async (what: string, text: string) => {
  await until(what, () => said(text), 10);
  check(what, await said(text), await controls());
};
const silent = async (what: string, text: string) => check(what, !(await said(text)), await controls());

// Three subscriptions: the one drive.ts makes, and two more.
const ids = ["f", "a", "b"].map((c) => `UC${c.repeat(22)}`);
for (const id of ids.slice(1))
  writeFileSync(join(app.scratch, "settings", "channels.d", `${id}.toml`), `title = "x"\nchannel_id = "${id}"\n`);
type Answer = "videos" | "empty" | "page" | "offline" | "gone";
const NONE = "<feed><title>Some Channel</title></feed>";
const feeds = (...answers: Answer[]) => {
  answers.forEach((a, i) => {
    const at = join(fx, "feed", ids[i] ?? "");
    for (const kind of ["xml", "fail"]) rmSync(`${at}.${kind}`, { force: true });
    if (a === "empty") writeFileSync(`${at}.xml`, NONE);
    if (a === "page") writeFileSync(`${at}.xml`, "<html><title>Before you continue</title></html>");
    if (a === "offline") writeFileSync(`${at}.fail`, "exit status: 6: (6) Could not resolve host: www.youtube.com");
    if (a === "gone") writeFileSync(`${at}.fail`, "exit status: 22: (22) The requested URL returned error: 404");
  });
};
const feed = () => app.cli("feed", "--show");
const loaded = async () => (await table()).summary.loaded;

// ---- New Videos in an empty window
feeds("offline", "offline", "offline");
const answer = (await feed()) as { channels: { error: string | null }[] };
await app.front();
await says_(
  "every channel failed: said in the empty window",
  "New videos could not be loaded: no connection to YouTube",
);
await silent("and not as no news", "No new videos");
check(
  "the command still has each error in full",
  answer.channels.every((c) => c.error?.includes("(6)")),
  answer,
);
await shot("40-all-failed-empty-window");
feeds("empty", "empty", "empty");
await feed();
await says_("every channel loaded without videos", "No new videos");
await silent("with nothing about failures", "could not be loaded");
feeds("empty", "offline", "gone");
await feed();
await says_("nothing new, but not every channel loaded", "2 of 3 channels could not be loaded");
await silent("never no news then", "No new videos");
await shot("41-some-failed-nothing-new");

// ---- With rows
feeds("videos", "offline", "gone");
await feed();
await until("rows listed", async () => (await loaded()) === 12, 10);
check("some failed: the rows that loaded are listed", (await loaded()) === 12 && (await views()).rows === 12);
await says_("the line under the table counts the channels", "· 2 of 3 channels could not be loaded");
await silent("and nothing covers the rows", "New videos could not");
await shot("42-some-failed");
feeds("videos", "page", "empty");
await feed();
await says_("a web page in place of a feed is a failure", "1 of 3 channels could not be loaded");
feeds("offline", "offline", "gone");
await app.front();
await app.drive("key 45 cmd");
await says_("every channel failed: said above the rows", "New videos could not be loaded: no connection to YouTube");
check("which stay", (await views()).rows === 12, (await views()).rows);
await shot("43-all-failed-above-rows");
feeds("videos", "empty", "empty");
await feed();
await until("the failure is gone", async () => !(await said("could not be loaded")), 10);
await silent("every channel loaded again: no word of failures", "could not be loaded");

// ---- History and Watch Later
const EXPIRED = "WARNING: [youtube:tab] x: The provided YouTube account cookies are no longer valid. They have likely";
const one = JSON.stringify({ entries: [{ id: "h0001aaaaaa", title: "Watched", channel: "Some Channel" }] });
for (const [cmd, title] of [
  ["history", "History"],
  ["watch-later", "Watch Later"],
] as const) {
  extractor('{"entries":[]}', EXPIRED, 0);
  await app.cli(cmd, "--show");
  await says_(
    `${cmd}: an expired sign-in is said`,
    `${title} could not be loaded: the stored YouTube sign-in is no longer`,
  );
  await silent("and not as an empty list", "Nothing here");
  extractor("", "ERROR: [youtube:tab] x: Unable to download API page: Could not resolve host", 1);
  await app.cli(cmd, "--show");
  await says_(`${cmd}: a failure is said`, `${title} could not be loaded: the extractor failed`);
  extractor("null", "", 0);
  await app.cli(cmd, "--show");
  await says_(`${cmd}: an answer without a list too`, "the extractor's answer has no list");
  await shot(`44-${cmd}-failed`);
  extractor(one, EXPIRED, 0);
  await app.cli(cmd, "--show");
  await says_(`${cmd}: a list with a warning says so`, "This list may be incomplete: the stored YouTube sign-in");
  check("with its row", (await views()).rows === 1);
  extractor('{"entries":[]}', "WARNING: Your yt-dlp version (2026.01.01) is older than 90 days!", 0);
  await app.cli(cmd, "--show");
  await says_(`${cmd}: a list that is empty says that`, "Nothing here");
  await silent("and nothing else", "could not be loaded");
}
await app.quit();
rmSync(fx, { recursive: true, force: true });
finish();
