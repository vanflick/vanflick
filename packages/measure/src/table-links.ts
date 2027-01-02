#!/usr/bin/env bun
// End-to-end test of a video's link or ID in the search box, on synthetic answers and made-up IDs. Needs what
// table-gui.ts needs; never asks YouTube.
//   bun packages/measure/src/table-links.ts --bin target/debug/<command> [--shots <dir>] [--drive <library>] [--clip <mp4>]
// --clip: a file of more than five minutes with sound (scripts/fixtures.sh), to see a link's start time played.

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { argv, type Json, opt, start } from "./drive.ts";
import { check, finish, same, tools, until } from "./window.ts";

const shots = opt("shots", join("measurements", "table-links"));
mkdirSync(shots, { recursive: true });
const fx = mkdtempSync(join(tmpdir(), "links-fx-"));
const made = Bun.spawnSync(
  [process.execPath, join(import.meta.dir, "table-fixtures.ts"), ..."--rows 40 --varied --out".split(" "), fx],
  { stderr: "inherit" },
);
if (made.exitCode !== 0) throw new Error("no fixtures");

// ---- Made-up videos, by what YouTube answers about them
const [OPEN, PRIVATE, GONE, ABROAD, BOT] = ["Made-Up_001", "Made-Up_002", "Made-Up_003", "Made-Up_004", "Made-Up_005"];
const details = (id: string, status: string, reason: string, known = true) =>
  writeFileSync(
    join(fx, "enrich", `details-${id}.json`),
    JSON.stringify({
      playabilityStatus: { status, reason },
      ...(known && {
        videoDetails: {
          ...{ videoId: id, title: `The video ${id}`, lengthSeconds: "1800", viewCount: "1234" },
          ...{ author: "A Channel", channelId: `UC${"x".repeat(22)}` },
        },
        microformat: { playerMicroformatRenderer: { publishDate: "2011-01-02T03:04:05Z", likeCount: "56" } },
      }),
    }),
  );
details(OPEN, "UNPLAYABLE", "The page needs to be reloaded.");
details(PRIVATE, "LOGIN_REQUIRED", "This video is private", false);
details(GONE, "ERROR", "This video is unavailable", false);
details(ABROAD, "UNPLAYABLE", "The uploader has not made this video available in your country");
details(BOT, "LOGIN_REQUIRED", "Sign in to confirm you're not a bot", false);

// ---- The clip, served here, as the extractor would name it
const clip = argv.includes("--clip") ? opt("clip") : null;
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req) {
    const file = Bun.file(clip ?? "");
    const from = Number(/bytes=(\d+)-/.exec(req.headers.get("range") ?? "")?.[1] ?? 0);
    const headers = {
      "accept-ranges": "bytes",
      "content-type": "video/mp4",
      "content-range": `bytes ${from}-${file.size - 1}/${file.size}`,
    };
    return new Response(file.slice(from), { status: req.headers.has("range") ? 206 : 200, headers });
  },
});
const format = {
  ...{ format_id: "18", height: 1080, width: 1920, fps: 60, tbr: 4000, protocol: "https" },
  ...{ url: `http://127.0.0.1:${server.port}/clip.mp4`, vcodec: "avc1.64002A", acodec: "mp4a.40.2" },
};
const info = { id: OPEN, title: "The clip", duration: 600, formats: [format], requested_formats: [format] };
writeFileSync(join(fx, "clip.json"), JSON.stringify(info));

const app = await start(opt("bin"), fx, undefined, clip ? `cat "${fx}/clip.json"` : "exit 1");
const { cli, drive } = app;
const { views, table, said, ids } = tools(() => app);
const shot = (name: string) => drive(`shot ${join(shots, `${name}.png`)}`);
const asked = async () => (await cli("enrich")).requests_last_hour as number;
const controls = async () => (await views()).controls.map((c) => c.value).filter(Boolean);
/** Put a text into the search box and press Return, as a paste would. Works without the keyboard focus. */
const box = (text: string) => drive(`enter ${text}`);
const listed = (what: string, n: number) => until(what, async () => (await views()).rows === n, 10);

await cli("enrich", "stop"); // so the only requests are for the videos asked for
await cli("search", "tokyo", "--show");
await listed("a search", 20);
const normal = await ids();
check("words alone look nothing up", (await asked()) === 0);

// ---- A link, into a table sorted and filtered so that it would be neither first nor shown
await cli("table", "--sort", "-published", "--filter", "length<5m");
await box(`youtube.com/watch?app=desktop&t=5m&v=${OPEN}`);
await listed("the link's video alone", 1);
let t = await table();
check("its row, selected", same([await ids(), t.selected], [[OPEN], [OPEN]]), t.selected);
check("looked up with one request", (await asked()) === 1, await asked());
check("said where it starts", await said("1 video · Plays from 5:00"), await controls());
check("and not that results end", !(await said("End of results")), await controls());
const cells = (await cli("rows", "--cells", "--fields", "title,channel,duration_s,views,likes")) as {
  rows: string[][];
};
const want = [`The video ${OPEN}`, "A Channel", "30:00", "1234", "56"];
check("with its details", same(cells.rows[0], want), cells.rows[0]);
await shot("50-link");
await drive("key 36");
await until("Return plays it", async () => app.asked().includes(OPEN), 10);
check("from the link's start time", app.asked().includes(`v=${OPEN}&t=300`), app.asked());
if (clip) {
  const at = async () => (await cli("status")) as Json & { state: string; position_s: number };
  await until("the clip plays", async () => (await at()).state === "playing" && (await at()).position_s > 300, 30);
  const s = await at();
  check("at five minutes", s.position_s >= 300 && s.position_s < 330, [s.state, s.position_s]);
}
await cli("stop");

// ---- A bare ID: first, whatever the sort and the filter, with the results under it
await cli("table", "--filter", "");
await box(`  ${OPEN}  `);
await listed("the video and the results", 21);
t = await table();
check("the video first", same([(await ids())[0], t.selected], [OPEN, [OPEN]]), [await ids(), t.selected]);
check("the results below", same((await ids()).slice(1).sort(), [...normal].sort()), await ids());
check("one more request", (await asked()) === 2, await asked());
check("no start time from the link before", !(await said("Plays from")), await controls());
await shot("51-id");
await cli("table", "--sort", "");
await box(GONE);
await until("no such video: the results", async () => same(await ids(), normal), 10);
check("and nothing said", !(await said("YouTube does not show")), await controls());
await box(PRIVATE);
await until(
  "a private one is said",
  () => said("YouTube does not show the video with this ID: This video is private"),
  10,
);
check("above the results", same(await ids(), normal));
const before = await asked();
await box("programming");
await until(
  "a plain word",
  async () => (await cli("table")).list !== null && !(await said("This video is private")),
  10,
);
check("is not looked up", (await asked()) === before, await asked());

// ---- What cannot be listed: said, and the list stays
for (const [text, says] of [
  [`https://youtu.be/${PRIVATE}?si=x`, "YouTube does not show this video: This video is private"],
  [`https://www.youtube.com/shorts/${GONE}`, "YouTube does not show this video: This video is unavailable"],
  ["https://www.youtube.com/playlist?list=PLmadeup0001", "Playlist links are not supported"],
  ["https://www.youtube.com/@madeup/videos", "Channel links are not supported"],
  ["https://www.youtube.com/watch?v=cutoff", "no valid video ID"],
] as const) {
  await box(text);
  await until(`said: ${says}`, () => said(says), 10);
  check(`${text}: the list stays`, same(await ids(), normal), await ids());
}
await shot("52-not-supported");
await box(`https://m.youtube.com/live/${ABROAD}`);
await until("a blocked video is listed", async () => same(await ids(), [ABROAD]), 10);
check("with what YouTube says", await said("not made this video available in your country"), await controls());
await shot("53-blocked");

// ---- The command line, the socket and MCP
type Answer = { results: { id: string }[]; named: { url: string; start_s: number | null } | null; requests: number };
const cliLink = (await cli("search", `https://youtu.be/${OPEN}?t=1h2m3s`)) as unknown as Answer;
const url = `https://www.youtube.com/watch?v=${OPEN}`;
check(
  "the command line",
  same([cliLink.results.map((r) => r.id), cliLink.named?.url, cliLink.requests], [[OPEN], `${url}&t=3723`, 1]),
  cliLink,
);
const limited = (await cli("search", OPEN, "--limit", "5")) as unknown as Answer;
check(
  "counts the video in the limit",
  limited.results.length === 5 && limited.results[0]?.id === OPEN,
  limited.results,
);
const refused = await app.raw("search", "https://www.youtube.com/playlist?list=PLmadeup0001");
check("an error for a playlist", refused.code === 1 && (refused.text + refused.err).includes("Playlist"), refused);
const mcp = Bun.spawn([opt("bin"), "mcp", ...app.where], { stdin: "pipe", stdout: "pipe" });
const call = { name: "search", arguments: { query: `youtube.com/embed/${OPEN}?start=42` } };
mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: call })}\n`);
await mcp.stdin.end();
const told = JSON.parse(await new Response(mcp.stdout).text()) as { result: { structuredContent: Answer } };
check("MCP", told.result.structuredContent.named?.start_s === 42, told.result);

// ---- A bot check stops everything; nothing is searched for instead
await cli("enrich", "start");
const bot = await app.raw("search", BOT, "--show");
check("a bot check is an error", bot.code === 1 && (bot.text + bot.err).includes("not a bot"), bot);
check("and stops the table's requests", (await cli("enrich")).state === "stopped", await cli("enrich"));

await app.quit();
server.stop(true);
rmSync(fx, { recursive: true, force: true });
finish();
