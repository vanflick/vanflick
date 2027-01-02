#!/usr/bin/env bun
// What the running app says while macOS asks whether it may use the sign-in cookie, after Deny and after Allow. The
// Keychain is made up (<PREFIX>_KEYCHAIN_REPLAY, debug builds only), so no window of macOS's opens and no keychain is
// read; the extractor is made up too, so nothing goes to YouTube. Needs a desktop session and a build with debug
// assertions. Muted throughout.
//   bun packages/measure/src/signin-ask.ts --bin target/debug/<command> --clip <file.mp4> [--shots <dir>] [--drive <library>]
// # PROCESS-STORM-OK: one app; every command is awaited before the next, one at a time.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Json, opt, sleep, start } from "./drive.ts";

const fx = mkdtempSync(join(tmpdir(), "ask-fx-"));
const home = mkdtempSync(join(tmpdir(), "ask-"));
mkdirSync(join(home, "settings"));
writeFileSync(join(home, "settings", "settings.local.toml"), "[signin]\nenabled = true\n");
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
process.env[`${prefix}_KEYCHAIN_REPLAY`] = fx;
const answer = (text: string) => writeFileSync(join(fx, "answer"), text);

const codecs = { vcodec: "avc1.42001E", acodec: "mp4a.40.2", protocol: "file", tbr: 900, fps: 30 };
const f = { format_id: "18", width: 1280, height: 720, url: `file://${resolve(opt("clip"))}`, ...codecs };
const info = { id: "aaaaaaaaaaa", title: "Clip", duration: 10, formats: [f], requested_formats: [f] };
writeFileSync(join(fx, "info.json"), JSON.stringify(info));
const app = await start(resolve(opt("bin")), fx, home, `cat "${fx}/info.json"`);
const { cli, drive } = app;
const shots = opt("shots", "");
const shot = async (which: string, name: string) => {
  await drive(`use ${which}`);
  if (shots) await drive(`grab ${join(resolve(shots), `${name}.png`)}`);
};

let failed = 0;
const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
const until = async (what: string, done: () => Promise<boolean>, got: () => Promise<unknown>) => {
  for (let i = 0; i < 80; i++) {
    if (await done()) return check(what, true);
    await sleep(0.1);
  }
  check(what, false, await got());
};
const said = async (which: string) => {
  await drive(`use ${which}`);
  const v = (await drive("views")) as { controls?: { value: string }[] };
  return (v.controls ?? []).map((c) => c.value).join(" ");
};
const status = async () => (await cli("status")) as Json & { state: string; no_account: string | null };
const asking = "macOS is asking";
const watch = (id: string) => `https://www.youtube.com/watch?v=${id}`;
const saysAsking = (which: string) => async () => (await said(which)).includes(asking);
// `play` answers only when the video plays, so nobody waits for it here.
const play = (id: string) => void app.raw("play", watch(id));
const isPlaying = async () => (await status()).state === "playing";

// ---- Deny: the video plays without the account, and the window says so
play("aaaaaaaaaaa");
await until("the video's window says that macOS is asking", saysAsking("video"), () => said("video"));
await shot("video", "asking");
check("the extractor waits for the answer", app.asked() === "", app.asked());
play("bbbbbbbbbbb");
await until("the second video is asked for", async () => String((await status()).url).includes("bbbbbbbbbbb"), status);
await until("another video meanwhile says it too", saysAsking("video"), () => said("video"));
answer("deny");
await until("after Deny the video plays", isPlaying, status);
check("without the account", !/--cookies|--mark-watched/.test(app.asked()), app.asked());
check("the video given up is not asked for", !app.asked().includes("aaaaaaaaaaa"), app.asked());
check("status says why", String((await status()).no_account).includes("Playing without your account"), await status());
const strip = async () => {
  await drive("use video");
  return String(((await drive("strip")) as { text: string | null }).text);
};
const line = async () => (await strip()).includes("Playing without your account");
await until("so does the line under the title", line, strip);
await shot("video", "denied");
check("the question is gone", !(await saysAsking("video")()), await said("video"));

// ---- History: the results window says it
await cli("stop");
rmSync(join(fx, "answer"));
const list = app.raw("history", "--show");
await until("the results window says that macOS is asking", saysAsking("app"), () => said("app"));
answer("deny");
check("history says why it is not there", (await list).text.includes("not given permission"), await list);
const refused = async () => (await said("app")).includes("not given permission");
await until("so does the window", refused, () => said("app"));

// ---- Allow: with the account, and nothing more to say
rmSync(join(fx, "answer"));
play("ccccccccccc");
await until("asked again for the next video", saysAsking("video"), () => said("video"));
answer("# made up\n");
await until("after Allow the video plays", isPlaying, status);
check("with the account", /--cookies.*--mark-watched.*ccccccccccc/.test(app.asked()), app.asked());
check("nothing to say", (await status()).no_account === null && !(await line()), await strip());

await app.quit();
rmSync(fx, { recursive: true, force: true });
console.log(failed ? `${failed} failed` : "all passed");
process.exit(failed ? 1 : 0);
