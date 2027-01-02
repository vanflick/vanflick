#!/usr/bin/env bun
// End-to-end test of playing with the account, in the running app (docs/signin.md): what YouTube changed in the cookie is
// kept, a stream refused to the account plays on without it, and an expired sign-in is told in words with a Sign In
// button that works. The Keychain, the extractor's answers, the server and the sign-in pages are made up, so nothing goes
// to YouTube or Google and no keychain is read. Needs a desktop session, a build with debug assertions, the clips of
// scripts/language-clips.sh, and a Chrome for the button, which runs without a window.
//   bun packages/measure/src/signin-play.ts --bin target/debug/<command> --clips fixtures/language [--chrome <program>] [--shots <dir>]
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const clips = resolve(opt("clips"));
const fx = mkdtempSync(join(tmpdir(), "signin-fx-"));
const home = mkdtempSync(join(tmpdir(), "signin-"));
mkdirSync(join(home, "settings"));
writeFileSync(join(home, "settings", "settings.local.toml"), "[signin]\nenabled = true\n");
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
process.env[`${prefix}_KEYCHAIN_REPLAY`] = fx;
process.env[`${prefix}_SIGNIN_STUB`] = "ok";
// The app is started with this path; the Chrome moves there after the press that is to find none.
const chrome = join(fx, "chrome");
process.env[`${prefix}_CHROME`] = chrome;

// ---- The server refuses the account's streams when told to, from the start or after the first bytes.
let refuse = false;
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  idleTimeout: 60,
  async fetch(req) {
    const u = new URL(req.url);
    if (refuse && u.searchParams.get("who") === "account") return new Response("no", { status: 403 });
    const file = Bun.file(join(clips, u.pathname.slice(1)));
    const from = Number(/bytes=(\d+)-/.exec(req.headers.get("range") ?? "")?.[1] ?? 0);
    return new Response(file.slice(from), {
      status: req.headers.has("range") ? 206 : 200,
      headers: {
        "accept-ranges": "bytes",
        "content-type": "video/webm",
        "content-range": `bytes ${from}-${file.size - 1}/${file.size}`,
      },
    });
  },
});

// ---- The extractor: with cookies it reads them, sends them back changed, and answers with the account's addresses. A
// video's id says what else happens.
const url = (f: string) => `http://127.0.0.1:${server.port}/${f}?who=@WHO@`;
const sound = { format_id: "251", acodec: "opus", vcodec: "none", tbr: 128, language: "en", protocol: "https" };
const picture = { format_id: "248", height: 1080, width: 1920, fps: 30, tbr: 2000, vcodec: "vp09.00.40.08" };
const formats = [
  { ...sound, url: url("en.webm") },
  { ...picture, acodec: "none", protocol: "https", url: url("v1080.webm") },
];
writeFileSync(
  join(fx, "info.json"),
  JSON.stringify({ id: "x", title: "Clip", duration: 90, formats, requested_formats: [formats[1], formats[0]] }),
);
const app = await start(
  resolve(opt("bin")),
  fx,
  home,
  `who=nobody
case "$*" in *--cookies*)
  who=account; jar=$(cat <&3)
  case "$*" in
    *expired*) echo "WARNING: [youtube] x: The provided YouTube account cookies are no longer valid. They have" >&2; who=nobody; jar=$(echo "$jar" | grep -v LOGIN_INFO) ;;
    *unmarked*) echo "WARNING: [youtube] x: Unable to mark watched: HTTP Error 403" >&2 ;;
    *nostream*) echo "ERROR: [youtube] x: Requested format is not available. Use --list-formats" >&2; exit 1 ;;
    *robot*) echo "ERROR: [youtube] x: Sign in to confirm you are not a bot." >&2; exit 1 ;;
  esac
  echo "$jar" | sed 's/SIDCC.old/SIDCC	new/' >&3 ;;
esac
sed "s/@WHO@/$who/g" "${fx}/info.json"`,
);
const { cli, drive } = app;

// ---- Checks
let failed = 0;
const check = (what: string, got: unknown, want: unknown) => {
  const ok = JSON.stringify(got) === JSON.stringify(want);
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}, wanted ${JSON.stringify(want)}`}`);
};
type Status = Json & { state: string; error: string | null; position_s: number | null; no_account: string | null };
const status = async () => (await cli("status")) as Status;
const until = async <T>(read: () => Promise<T>, ok: (s: T) => boolean, secs = 20): Promise<T> => {
  const end = Date.now() + secs * 1000;
  let s = await read();
  while (!ok(s) && Date.now() < end) {
    await sleep(0.2);
    s = await read();
  }
  return s;
};
const play = (id: string, ...more: string[]) =>
  cli("play", `https://www.youtube.com/watch?v=${id.padEnd(11, "a")}`, ...more);
const playing = (from = 0.3) => until(status, (s) => s.state === "playing" && (s.position_s ?? 0) > from);
const runs = (id: string) =>
  app
    .asked()
    .split("\n")
    .filter((l) => l.includes(id))
    .map((l) => [l.includes("--cookies"), l.includes("--mark-watched")]);
const line = async () => {
  await drive("use video");
  const l = (await drive("strip")) as { text: string | null; buttons: string[] };
  return [l.text, ...l.buttons].join(" | ");
};
const jar = () => readFileSync(join(fx, "answer"), "utf8");
const row = (n: string, v: string) => `.youtube.com\tTRUE\t/\tTRUE\t0\t${n}\t${v}\n`;
const signIn = () =>
  writeFileSync(
    join(fx, "answer"),
    `# Netscape HTTP Cookie File\n${row("SAPISID", "dummy")}${row("LOGIN_INFO", "dummy")}${row("SIDCC", "old")}`,
  );
const shots = opt("shots", "");
if (shots) mkdirSync(resolve(shots), { recursive: true });
const shot = async (name: string) => {
  await drive("use video");
  if (shots) await drive(`grab ${join(resolve(shots), `${name}.png`)}`);
};

signIn();
await play("good");
let s = await playing();
check(
  "plays with the account, into the history",
  [s.state, s.no_account, runs("good")],
  ["playing", null, [[true, true]]],
);
check(
  "what YouTube changed in the cookie is kept",
  [jar().includes("SIDCC\tnew"), jar().includes("SIDCC\told")],
  [true, false],
);

refuse = true;
await play("refused", "--start", "30");
s = await playing(30);
check(
  "refused to the account: plays on without it, at the same place",
  [s.state, (s.position_s ?? 0) < 45],
  ["playing", true],
);
check("asked once more, without the account", runs("refused"), [
  [true, true],
  [false, false],
]);
check("and says so, truly", s.no_account?.includes("plays on without it; your history has it already"), true);
check("under the title too", (await line()).includes("YouTube refused this video to your account"), true);
refuse = false;

await play("unmarked");
s = await playing();
check("a view YouTube did not take is told", s.no_account, "YouTube did not add this video to your history.");

await play("nostream");
s = await playing();
check(
  "no stream for the account: plays without it",
  [s.state, runs("nostream")],
  [
    "playing",
    [
      [true, true],
      [false, false],
    ],
  ],
);
check("and says that it may not be in the history", s.no_account?.includes("may not be in your history"), true);

await play("robot");
s = await until(status, (x) => x.state === "error");
check("a bot check ends it: no second request", [s.state, runs("robot")], ["error", [[true, true]]]);

await play("expired");
s = await playing();
const words = await line();
check("expired: said in words", s.no_account?.startsWith("Your YouTube sign-in has expired."), true);
check("with a button, and no command to type", [words.includes("Sign In…"), words.includes("signin")], [true, false]);
check("a sign-out is not kept over the cookie", jar().includes("LOGIN_INFO"), true);
await shot("expired");

const press = () => drive("strip Sign In…");
await press();
let after = await until(line, (t) => t.includes("needs Google Chrome"), 15);
check(
  "without Chrome it says so, and the button stays",
  after.includes("needs Google Chrome") && after.includes("| Sign In…"),
  true,
);
const real = opt("chrome", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
writeFileSync(chrome, `#!/bin/sh\nexec "${real}" "$@"\n`, { mode: 0o755 });
await press();
after = await until(line, (t) => t.includes("Signed in."), 30);
check(
  "Sign In stores a new cookie",
  [after.includes("The next video plays with your account"), jar().includes("SIDCC")],
  [true, false],
);
await shot("after");
check("nothing is left of the window", existsSync(join(home, "data", "signin-window")), false);
await play("good");
s = await playing();
check(
  "the next video has the account again, with no restart",
  [s.no_account, await line()].join(" ").includes("expired"),
  false,
);

writeFileSync(join(fx, "answer"), "none");
await play("nobody");
s = await playing();
check(
  "not signed in: said, with the button",
  [s.no_account?.startsWith("You are not signed in"), (await line()).includes("| Sign In…")],
  [true, true],
);

await app.quit();
server.stop(true);
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
