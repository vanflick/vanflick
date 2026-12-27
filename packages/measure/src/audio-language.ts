#!/usr/bin/env bun
// End-to-end test of the sound's language and of the sound sign over the picture, in the running app: synthetic clips
// (scripts/language-clips.sh) served from this process, and a made-up extractor answer, so nothing goes to YouTube. What
// plays is read from status and from which files the server was asked for. Clicks and menu items go through drive.m.
//   bun packages/measure/src/audio-language.ts --bin target/release/<command> --clips fixtures/language
//     [--shots <dir>] [--drive <library>]
// Needs a desktop session. The sound plays at 1 % volume where it is not muted. Exit status 0 when all checks pass.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const clips = resolve(opt("clips"));
const shots = resolve(opt("shots", join("measurements", "audio-language")));
mkdirSync(shots, { recursive: true });
const bin = resolve(opt("bin"));

// ---- The server: files with ranges; it can refuse the next requests, or break a connection off part way.
let asked: string[] = [];
let refuse = 0;
let cutAfter = 0;
let cuts = 0;
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  idleTimeout: 60,
  async fetch(req) {
    const name = new URL(req.url).pathname.slice(1);
    asked.push(name);
    if (refuse > 0) {
      refuse--;
      return new Response("no", { status: 403 });
    }
    const file = Bun.file(join(clips, name));
    if (!(await file.exists())) return new Response("no", { status: 404 });
    const from = Number(/bytes=(\d+)-/.exec(req.headers.get("range") ?? "")?.[1] ?? 0);
    const headers = {
      "accept-ranges": "bytes",
      "content-type": name.endsWith("webm") ? "video/webm" : "video/mp4",
      "content-range": `bytes ${from}-${file.size - 1}/${file.size}`,
    };
    const status = req.headers.has("range") ? 206 : 200;
    if (cutAfter > 0 && name.startsWith("v")) {
      const part = await file.slice(from, from + cutAfter).bytes();
      cutAfter = 0;
      cuts++;
      const body = new ReadableStream({
        async pull(c) {
          c.enqueue(part);
          await sleep(1);
          c.error(new Error("cut"));
        },
      });
      return new Response(body, { status, headers });
    }
    return new Response(file.slice(from), { status, headers });
  },
});

// ---- The extractor's answers, one per made-up video.
type Sound = [id: string, file: string, codec: string, language: string, mark: number, rate: number];
const url = (f: string) => `http://127.0.0.1:${server.port}/${f}`;
const sound = ([format_id, file, acodec, language, language_preference, tbr]: Sound) => ({
  ...{ format_id, acodec, language, language_preference, tbr },
  ...{ url: url(file), protocol: "https", vcodec: "none" },
});
const picture = (format_id: string, height: number) => ({
  ...{ format_id, height, width: (height * 16) / 9, fps: 30, tbr: height * 2 },
  ...{ url: url(`v${height}.webm`), protocol: "https", vcodec: "vp09.00.40.08", acodec: "none" },
});
const single = (language: string, language_preference: number) => ({
  ...{ format_id: "18", height: 360, width: 640, fps: 30, tbr: 500, language, language_preference },
  ...{ url: url("single.mp4"), protocol: "https", vcodec: "avc1.42001E", acodec: "mp4a.40.2" },
});
const dubs: Sound[] = [
  ["251-0", "ml.webm", "opus", "ml", -1, 134],
  ["251-1", "it.webm", "opus", "it", -1, 131],
];
const videos: Record<string, object[]> = {
  dubbed_aaaa: [...dubs, ["251-2", "en.webm", "opus", "en-US", 10, 128] as Sound].map(sound),
  lowres_aaaa: [...dubs.map(sound), single("en-US", 10)],
  aaconly_aaa: [...dubs, ["140-2", "en.m4a", "mp4a.40.2", "en-US", 10, 129] as Sound].map(sound),
  unmarked_aa: dubs.map(sound),
  onelang_aaa: [sound(["251", "en.webm", "opus", "en-US", -1, 128])],
  nosound_aaa: [],
};
const answers = mkdtempSync(join(tmpdir(), "language-fx-"));
for (const [id, sounds] of Object.entries(videos)) {
  const formats = [...sounds, picture("248", 1080), picture("247", 720)];
  const info = { id, title: `Test clip ${id}`, duration: 90, formats, requested_formats: [picture("248", 1080)] };
  writeFileSync(join(answers, `${id}.json`), JSON.stringify(info));
}
const app = await start(bin, answers, undefined, `for u; do :; done\ncat "${answers}/\${u#*v=}.json"`);
const { cli, drive } = app;

// ---- Checks
let failed = 0;
const check = (what: string, got: unknown, want: unknown) => {
  const ok = typeof want === "function" ? (want(got) as boolean) : JSON.stringify(got) === JSON.stringify(want);
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok && typeof want !== "function" ? "" : `: ${JSON.stringify(got)}`}`);
};
type Track = { language: string; name: string; kind: string | null; playing: boolean };
type Status = Json & {
  state: string;
  position_s: number;
  sound: string | null;
  sync?: { content_ms: number } | null;
  player_pid: number;
  recoveries: number;
  stream: Json & { audio_tracks: Track[]; notice: string | null };
  frames: { zero_copy: boolean; enqueued: number; copied: number; optimized: number; displayed: number };
  audio: { buffers: number; level_db: number | null; volume: number; muted: boolean };
};
const status = async () => (await cli("status")) as Status;
const until = async (what: string, ok: (s: Status) => boolean, secs = 15): Promise<Status> => {
  let s = await status();
  for (let i = 0; i < secs * 5 && !ok(s); i++) {
    await sleep(0.2);
    s = await status();
  }
  if (!ok(s)) check(`${what} within ${secs} s`, [s.state, s.position_s, s.audio?.buffers, s.error], () => false);
  return s;
};
/** Playing on, with sound at the sink. */
const flows = async (what: string) => {
  const a = await until(what, (s) => s.state === "playing" && s.position_s > 0 && s.audio?.buffers > 0);
  return until(what, (s) => s.state === "playing" && s.position_s > a.position_s + 0.3);
};
const plays = (s: Status) => [
  s.stream.audio_language,
  s.stream.audio_original,
  s.stream.video_format,
  s.stream.audio_format,
];
const play = async (id: string) => {
  asked = [];
  await cli("play", `https://www.youtube.com/watch?v=${id}`);
  return flows(id);
};
const runs = () => app.asked().trim().split("\n").filter(Boolean).length;
type Item = { title: string; on: boolean; items?: Item[] };
/** The Audio Language menu of the picture's context menu: titles, the ticked one in brackets; null when it is hidden. */
const menu = async () => {
  const m = (await drive("menu 300 200")) as { items: Item[] };
  const l = m.items.find((i) => i.title === "Audio Language");
  return l ? (l.items ?? []).map((i) => (i.on ? `[${i.title}]` : i.title)) : null;
};
type Control = { class: string; title: string; label: string; x: number; y: number; w: number; h: number };
const sign = async () => ((await drive("views")).controls as Control[]).find((c) => c.class === "VFSign") ?? null;
const shot = async (name: string) =>
  check(`shot ${name}`, await drive(`grab ${join(shots, `${name}.png`)}`), { ok: true });
/** The sound and the picture play the same moment of the clip (docs/sync.md). */
const inStep = async (when: string) => {
  const s = await until(`in step ${when}`, (x) => x.state === "playing" && x.sync !== null);
  check(`sound and picture in step ${when}, ms apart`, s.sync?.content_ms, near(0, 80));
};
const percent = (v: number) => Math.round(v * 100);
const near = (at: number, by: number) => (p: unknown) => Math.abs((p as number) - at) < by;

await cli("volume", "0.01", "--unmute");

// ---- The original first, and the menu
let s = await play("dubbed_aaaa");
await drive("use video");
check("the original plays", plays(s), ["en-US", true, "248", "251-2"]);
check(
  "only its sound was fetched",
  asked.filter((f) => !f.startsWith("v")).every((f) => f === "en.webm"),
  true,
);
check(
  "the tracks",
  s.stream.audio_tracks.map((t) => [t.language, t.kind, t.playing]),
  [
    ["en-US", "original", true],
    ["ml", "dubbed", false],
    ["it", "dubbed", false],
  ],
);
check("nothing to say", s.stream.notice, null);
const names = Object.fromEntries(s.stream.audio_tracks.map((t) => [t.language, t.name])) as Record<string, string>;
const [en, it, ml] = [`${names["en-US"]} (original)`, `${names.it} (dubbed)`, `${names.ml} (dubbed)`];
check("the menu", await menu(), [`[${en}]`, it, ml]);
check("no sign while sound is on", [s.sound, await sign()], ["on", null]);

// ---- A dub from the menu bar, at the same place, with speed and volume kept
await cli("options", "--speed", "1.25");
await flows("speed");
await cli("seek", "30");
await flows("seek");
let before = (await status()).position_s;
asked = [];
check("the menu bar's item", await drive(`mainmenu Playback|Audio Language|${it}`), { ok: true });
s = await until("the dub", (x) => x.stream.audio_language === "it" && x.state === "playing" && x.audio?.buffers > 0);
check("the dub plays", plays(s), ["it", false, "248", "251-1"]);
check("its sound was fetched", [asked.includes("it.webm"), asked.includes("en.webm")], [true, false]);
check(`it goes on from ${before} s`, s.position_s, near(before + 1, 2));
check("speed and volume stay", [(s.options as Json).speed, percent(s.audio.volume), s.audio.muted], [1.25, 1, false]);
await inStep("after the change of language");
check("the tick moved", await menu(), [en, `[${it}]`, ml]);
check("no notice about a chosen dub", s.stream.notice, null);

// ---- Paused: stays paused at the same place
await cli("pause");
before = (await status()).position_s;
await cli("audio-language", "ml");
await sleep(1.5);
s = await status();
check("paused stays paused", [s.state, s.stream.audio_language], ["paused", "ml"]);
check(`at ${before} s`, s.position_s, near(before, 0.3));
await cli("audio-language", "it");
await cli("audio-language", "ml");
await sleep(1.5);
check("two quick changes keep the place", (await status()).position_s, near(before, 0.5));
await cli("resume");
await flows("resume");
await inStep("after changes while paused");

// ---- It holds: quality, seek, sound only, a new player process, the end, a refused start, a broken connection
await cli("options", "--quality", "720", "--speed", "1");
s = await flows("quality");
check("another quality", plays(s), ["ml", false, "247", "251-0"]);
await cli("seek", "10");
check("a seek", plays(await flows("seek")), ["ml", false, "247", "251-0"]);
await cli("options", "--audio-only", "on");
s = await flows("audio only");
check("audio only", [s.stream.audio_language, s.stream.audio_format], ["ml", "251-0"]);
await cli("options", "--audio-only", "off", "--quality", "auto");
await flows("picture again");
await cli("options", "--hw-decode", "off");
const pid = (await flows("software decoding")).player_pid;
await cli("options", "--hw-decode", "on");
s = await flows("hardware decoding");
check("a new player process", [s.player_pid !== pid, ...plays(s)], [true, "ml", false, "248", "251-0"]);
await cli("seek", "88.5");
await until("the end", (x) => x.state === "ended");
await cli("toggle");
s = await flows("again from the start");
check("played again after its end", [s.position_s < 10, ...plays(s)], [true, "ml", false, "248", "251-0"]);
refuse = 2;
asked = [];
await cli("audio-language", "it");
s = await flows("a refused start");
check("a start refused by the server", [s.recoveries > 0, refuse, ...plays(s)], [true, 0, "it", false, "248", "251-1"]);
check(
  "asked again for the same sound",
  asked.filter((f) => !f.startsWith("v")).every((f) => f === "it.webm"),
  true,
);
await inStep("after a refused start");
cutAfter = 3_000_000;
await cli("seek", "40");
s = await until("past the break", (x) => x.position_s > 50, 25);
check("a connection broken off", [cuts, s.state, ...plays(s)], [1, "playing", "it", false, "248", "251-1"]);
await inStep("after a broken connection");
check("one extractor run so far", runs(), 1);

// ---- JSON-RPC through MCP, and what cannot be chosen
const mcp = Bun.spawn([bin, "mcp", ...app.where], { stdin: "pipe", stdout: "pipe" });
const call = { name: "audio_language", arguments: { language: "original" } };
mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: call })}\n`);
await mcp.stdin.end();
const told = JSON.parse(await new Response(mcp.stdout).text()) as { result: { structuredContent: Status } };
check("MCP", plays(told.result.structuredContent), ["en-US", true, "248", "251-2"]);
await flows("the original again");
check("an unknown language", (await cli("audio-language", "fr")).error, (e: unknown) =>
  String(e).includes("en-US, ml, it"),
);

// ---- The original only at 360p
await cli("audio-language", "it");
s = await play("lowres_aaaa");
check("the next video starts in its original", plays(s), ["en-US", true, "18", null]);
check("the window says what it costs", s.stream.notice, (n: unknown) => /360p.*1080p/.test(String(n)));
await sleep(1);
await shot("01-original-only-360p");
const strip = async () => ((await drive("strip")) as { text: string | null }).text;
check("in a line under the title", await strip(), (t: unknown) => /360p/.test(String(t)));
const shape = async () => {
  const { width, height } = ((await drive("picture")) as { width: number; height: number }) ?? {};
  return Math.round((width / height) * 100) / 100;
};
check("the picture keeps its shape beside the line", await shape(), 1.78);
await drive("strip Close");
check("and without it", await shape(), 1.78);
check("which can be closed", await strip(), null);
await play("dubbed_aaaa");
await play("lowres_aaaa");
check("and comes back for the next video", await strip(), (t: unknown) => /360p/.test(String(t)));
await cli("audio-language", "it");
s = await flows("the dub");
check("the dub has the higher resolution", [plays(s), s.stream.notice], [["it", false, "248", "251-1"], null]);
await sleep(1);
await shot("02-dub-1080p");
s = await play("unmarked_aa");
check("no original marked", [plays(s)[1], s.stream.notice], (x: unknown) =>
  /null,".*may be a dub/.test(JSON.stringify(x)),
);
s = await play("aaconly_aaa");
check("an original in AAC only", plays(s), ["en-US", true, "248", "140-2"]);
s = await until("its level", (x) => x.audio.level_db !== null);
check("it sounds (at 1 % volume)", s.audio.level_db, (l: unknown) => (l as number) > -75);
await play("onelang_aaa");
check("one language: no menu", await menu(), null);

// ---- The sign
const click = async () => {
  const c = await sign();
  if (!c) return check("a sign to click", c, () => false);
  await drive(`click ${c.x + c.w / 2} ${c.y + c.h / 2}`);
};
await cli("volume", "--mute");
await sleep(0.5);
check("muted: the sign", [(await status()).sound, (await sign())?.label], ["off", "Turn the sound on"]);
await shot("03-muted");
await click();
await sleep(0.5);
s = await status();
check("a click turns it on", [s.sound, s.muted, percent(s.volume as number), await sign()], ["on", false, 1, null]);
await cli("options", "--mute");
await click();
await sleep(0.3);
await cli("options", "--mute");
s = await status();
check("options mute again after a click", [s.sound, s.muted], ["off", true]);
await cli("volume", "0", "--unmute");
await sleep(0.5);
check("volume 0: the sign", [(await status()).sound, (await sign())?.label], ["off", "Turn the sound on"]);
await click();
await sleep(0.5);
s = await status();
check("a click brings the volume back", [s.sound, percent(s.volume as number), await sign()], ["on", 1, null]);
await cli("play", "https://www.youtube.com/watch?v=dubbed_aaaa", "--mute");
s = await flows("a play with --mute");
check("a video muted by its play request", [s.sound, s.stream.audio_language], ["off", "en-US"]);
await click();
await sleep(0.5);
check("a click turns that on too", (await status()).sound, "on");
await cli("volume", "--mute");
s = await flows("muted");
check("still no copies with the sign", [s.frames.zero_copy, s.frames.copied], [true, 0]);
await cli("volume", "--unmute");
await cli("play", "https://www.youtube.com/watch?v=dubbed_aaaa", "--no-wait");
await cli("volume", "--mute");
s = await flows("muted while it starts");
check("a mute while the video is found holds", [s.sound, s.audio.muted], ["off", true]);
await cli("play", "https://www.youtube.com/watch?v=nosound_aaa");
s = await until("a video without sound", (x) => x.state === "playing" && x.position_s > 1);
check("no sound track, though muted", [s.sound, (await sign())?.label], ["no_track", "No sound track"]);
await shot("04-no-sound-track");
await click();
await sleep(0.3);
check("nothing to click on", (await status()).muted, true);
await cli("play", join(clips, "v720.webm"));
s = await until("a file without sound", (x) => x.state === "playing" && x.sound !== null);
check("a file without sound", s.sound, "no_track");
await cli("play", join(clips, "single.mp4"));
s = await until("a file with sound", (x) => x.state === "playing" && x.sound !== null);
check("a muted file with sound", s.sound, "off");
await cli("stop");
await cli("play", join(clips, "single.mp4"));
s = await until("a video after a stop", (x) => x.state === "playing" && x.sound !== null);
await sleep(0.3);
check("the new window has the sign too", (await sign())?.label, "Turn the sound on");
await cli("stop");
await sleep(0.5);
check("nothing after stop", [(await status()).sound, await sign()], [null, null]);
check("one extractor run per video", runs(), Object.keys(videos).length);

await app.quit();
server.stop(true);
rmSync(answers, { recursive: true, force: true });
console.log(failed ? `${failed} check(s) failed` : "audio language: all checks passed");
process.exit(failed ? 1 : 0);
