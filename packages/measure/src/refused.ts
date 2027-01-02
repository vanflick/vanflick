#!/usr/bin/env bun
// End-to-end test of streams YouTube refuses (docs/watchdog.md), in the running app: the clips of
// scripts/language-clips.sh served from this process, which refuses addresses as YouTube was measured to, and a made-up
// extractor answer, so nothing goes to YouTube.
//   bun packages/measure/src/refused.ts --bin target/release/<command> --clips fixtures/language
// Needs a desktop session. The sound plays at 1 % volume. Exit status 0 when all checks pass.
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const clips = resolve(opt("clips"));
const bin = resolve(opt("bin"));

// ---- The server. An address says its client (c), its answer's number (run) and when it is served from (at).
let refuses: (file: string, client: string, run: number) => boolean = () => false;
let early = 0;
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  idleTimeout: 60,
  async fetch(req) {
    const u = new URL(req.url);
    const name = u.pathname.slice(1);
    const q = (k: string) => u.searchParams.get(k) ?? "";
    if (Date.now() / 1000 < Number(q("at"))) {
      early++;
      return new Response("no", { status: 403 });
    }
    if (refuses(name, q("c"), Number(q("run")))) return new Response("no", { status: 403 });
    const file = Bun.file(join(clips, name));
    if (!(await file.exists())) return new Response("no", { status: 404 });
    const from = Number(/bytes=(\d+)-/.exec(req.headers.get("range") ?? "")?.[1] ?? 0);
    const headers = {
      "accept-ranges": "bytes",
      "content-type": name.endsWith("webm") ? "video/webm" : "video/mp4",
      "content-range": `bytes ${from}-${file.size - 1}/${file.size}`,
    };
    return new Response(file.slice(from), { status: req.headers.has("range") ? 206 : 200, headers });
  },
});

// ---- The extractor's answer: the same picture and sound from two clients, and a dub. @AT@ and @RUN@ are filled in for
// each answer.
const TV = "TVHTML5";
const OTHER = "VISIONOS";
const url = (f: string, c: string) => `http://127.0.0.1:${server.port}/${f}?c=${c}&run=@RUN@&at=@AT@`;
const sound = (format_id: string, file: string, c: string, language: string, language_preference: number) => ({
  ...{ format_id, language, language_preference, acodec: "opus", vcodec: "none", tbr: 128 },
  ...{ url: url(file, c), protocol: "https", available_at: "@AT@" },
});
const picture = {
  ...{ format_id: "248", height: 1080, width: 1920, fps: 30, tbr: 2000, vcodec: "vp09.00.40.08", acodec: "none" },
  ...{ url: url("v1080.webm", TV), protocol: "https", available_at: "@AT@" },
};
const answers = mkdtempSync(join(tmpdir(), "refused-fx-"));
const formats = [
  sound("251-1", "it.webm", TV, "it", -1),
  sound("251-8", "en.webm", TV, "en-US", 10),
  sound("251-9", "en.webm", OTHER, "en-US", 10),
  picture,
];
const info = { title: "Test clip", duration: 90, formats, requested_formats: [picture, formats[2]] };
writeFileSync(join(answers, "answer.json"), JSON.stringify(info).replaceAll('"@AT@"', "@AT@"));
// A video whose id starts with "held" is served 4 s after the answer, as after an advertisement.
const app = await start(
  bin,
  answers,
  undefined,
  `for u; do :; done
id="\${u#*v=}"; at=0
case "$id" in held*) at=$(($(date +%s) + 4)) ;; esac
run=$(grep -c -- "$id" "$(dirname "$0")/asked.txt")
sed -e "s/@AT@/$at/g" -e "s/@RUN@/$run/g" -e "s/^{/{\\"id\\":\\"$id\\",/" "${answers}/answer.json"`,
);
const { cli } = app;

// ---- Checks
let failed = 0;
const check = (what: string, got: unknown, want: unknown) => {
  const ok = JSON.stringify(got) === JSON.stringify(want);
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}: ${JSON.stringify(got)}${ok ? "" : `, wanted ${JSON.stringify(want)}`}`);
};
type Status = Json & {
  state: string;
  error: string | null;
  position_s: number | null;
  sound: string | null;
  recoveries: number;
  last_recovery: (Json & { kind: string; went_on_with?: string; refused?: string }) | null;
  stream: (Json & { audio_language: string; video_format: string; audio_format: string }) | null;
  audio: { buffers: number } | null;
};
const status = async () => (await cli("status")) as Status;
const until = async (what: string, ok: (s: Status) => boolean, secs: number) => {
  const end = Date.now() + secs * 1000;
  let s = await status();
  while (!ok(s) && Date.now() < end) {
    await sleep(0.2);
    s = await status();
  }
  if (!ok(s)) check(`${what} within ${secs} s`, [s.state, s.position_s, s.audio?.buffers, s.error], "reached");
  return s;
};
const play = (id: string, ...more: string[]) => cli("play", `https://www.youtube.com/watch?v=${id}`, ...more);
const flows = async (what: string, from: number, secs = 25) => {
  const on = (s: Status) => s.state === "playing" && (s.audio?.buffers ?? 0) > 0 && (s.position_s ?? 0) > from;
  return until(what, on, secs);
};
const runs = (id: string) =>
  app
    .asked()
    .split("\n")
    .filter((l) => l.includes(id)).length;
const streams = (s: Status) => [s.stream?.audio_language, s.stream?.video_format, s.stream?.audio_format];
await cli("volume", "0.01", "--unmute");

await play("held_aaaaaa");
let s = await flows("a video held back for its advertisement", 1);
check("waited for, and never asked too early", [early, s.recoveries, ...streams(s)], [0, 0, "en-US", "248", "251-8"]);

refuses = (f, c) => f === "en.webm" && c === TV;
await play("other_aaaaa", "--start", "30");
s = await flows("the sound refused from one client", 30);
check(
  "the same language from the other client, at the same place",
  [
    s.last_recovery?.went_on_with,
    s.last_recovery?.refused,
    (s.position_s ?? 0) < 45,
    runs("other_aaaaa"),
    ...streams(s),
  ],
  ["another_stream", "sound", true, 1, "en-US", "248", "251-9"],
);

refuses = (f, _c, run) => f === "en.webm" && run < 2;
await play("fresh_aaaaa");
s = await flows("the sound refused from both clients", 1, 40);
check(
  "goes on with new addresses",
  [s.last_recovery?.went_on_with, runs("fresh_aaaaa"), s.sound, ...streams(s)],
  ["new_addresses", 2, "on", "en-US", "248", "251-8"],
);

refuses = (f) => f === "en.webm";
await play("never_aaaaa");
s = await until("giving up", (x) => x.state === "error", 75);
check(
  "says that the sound was refused, not that there is none",
  [(s.error ?? "").includes("refused the sound"), s.sound === "no_track", runs("never_aaaaa")],
  [true, false, 3],
);
const before = s.position_s;
await sleep(2);
s = await status();
check("the picture does not run on in silence", [s.state, s.position_s], ["error", before]);
refuses = () => false;
await play("never_aaaaa");
s = await flows("played again once it is served", 1);
check("with new addresses, not the refused ones", [runs("never_aaaaa"), ...streams(s)], [4, "en-US", "248", "251-8"]);

await app.quit();
server.stop(true);
rmSync(answers, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
