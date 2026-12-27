// Starts a debug build on synthetic answers with drive.m loaded into it, and sends it commands: what table-gui.ts and
// table-scroll.ts share. Everything (socket, settings, data, state) is in a scratch folder; nothing goes to YouTube.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isolateState } from "./proc.ts";

export const argv = process.argv.slice(2);
export const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
export const sleep = (s: number) => new Promise((r) => setTimeout(r, s * 1000));
export type Json = Record<string, unknown>;

/** The library, built from drive.m unless `--drive` gives one. */
function library(scratch: string): string {
  if (argv.includes("--drive")) return opt("drive");
  const out = join(scratch, "drive.dylib");
  const flags = "-fobjc-arc -dynamiclib -framework Cocoa -framework QuartzCore -Wno-deprecated-declarations".split(" ");
  const r = Bun.spawnSync(["/usr/bin/xcrun", "clang", ...flags, "-o", out, join(import.meta.dir, "drive.m")]);
  if (r.exitCode !== 0) throw new Error(`drive.m: ${r.stderr}`);
  return out;
}

/**
 * `home`: the scratch folder of an app that `quit(true)` ended, to open it again with the same data and settings.
 * `extractor`: a shell script to run in place of the extractor (its last argument is the link); without one it fails.
 */
export async function start(bin: string, fixtures: string, home?: string, extractor = "exit 1") {
  const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
  const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
  const scratch = home ?? mkdtempSync(join(tmpdir(), "drive-"));
  isolateState(scratch);
  const sock = join(scratch, "c.sock");
  const cfg = join(scratch, "settings");
  mkdirSync(cfg, { recursive: true });
  // Opening a row starts this instead of yt-dlp: it only writes down what it was asked for.
  const asked = join(scratch, "asked.txt");
  const fake = join(scratch, "extractor");
  writeFileSync(asked, "");
  writeFileSync(
    fake,
    `#!/bin/sh\n[ "$1" = --version ] && echo 2026.12.01 && exit 0\necho "$@" >> "${asked}"\n${extractor}\n`,
    { mode: 0o755 },
  );
  writeFileSync(
    join(cfg, "settings.toml"),
    `[player]\nmute = true\n[extractor]\nupdate = "off"\ncommand = "${fake}"\n`,
  );
  mkdirSync(join(cfg, "channels.d"), { recursive: true });
  writeFileSync(join(cfg, "channels.d", "one.toml"), `title = "Some Channel"\nchannel_id = "UC${"f".repeat(22)}"\n`);
  const env = {
    ...process.env,
    [`${prefix}_DATA_DIR`]: join(scratch, "data"),
    [`${prefix}_SEARCH_REPLAY`]: join(fixtures, "search"),
    [`${prefix}_ENRICH_REPLAY`]: join(fixtures, "enrich"),
    [`${prefix}_FEED_REPLAY`]: join(fixtures, "feed"),
    [`${prefix}_ACCOUNT_REPLAY`]: join(fixtures, "account"),
  };
  const where = ["--socket", sock, "--config-dir", cfg];
  const drive = join(scratch, "d.sock");
  const app = Bun.spawn([bin, "app", ...where], {
    env: { ...env, DYLD_INSERT_LIBRARIES: library(scratch), DRIVE_SOCKET: drive },
    stdout: "ignore",
    stderr: "inherit",
  });
  const raw = async (...args: string[]): Promise<{ text: string; err: string; code: number }> => {
    const p = Bun.spawn([bin, ...args, ...where], { env, stdout: "pipe", stderr: "pipe" });
    const [text, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
    return { text, err, code: await p.exited };
  };
  const cli = async (...args: string[]): Promise<Json> => {
    const r = await raw(...args);
    try {
      return JSON.parse(r.text) as Json;
    } catch {
      return { raw: r.text, err: r.err };
    }
  };
  for (let i = 0; i < 100 && !(await cli("status")).pid; i++) await sleep(0.1);

  // One connection, one command at a time.
  let answer: ((line: string) => void) | null = null;
  let buffer = "";
  const link = await Bun.connect({
    unix: drive,
    socket: {
      data(_, d) {
        buffer += d.toString();
        const at = buffer.indexOf("\n");
        if (at < 0) return;
        const line = buffer.slice(0, at);
        buffer = buffer.slice(at + 1);
        answer?.(line);
      },
    },
  });
  const drive_ = (cmd: string): Promise<Json> =>
    new Promise((ok, bad) => {
      const t = setTimeout(() => bad(new Error(`no answer to: ${cmd}`)), 60_000);
      answer = (line) => {
        clearTimeout(t);
        ok(JSON.parse(line) as Json);
      };
      link.write(`${cmd}\n`);
    });
  // Clicks and keys reach only a window with the keyboard. When something else on the desktop holds it (a dialog of
  // macOS's, another app), "show" alone may not get it, so the window server is asked too. Without it every click would
  // fail for no fault of the app's, so the test stops instead.
  const front = async (): Promise<void> => {
    for (let i = 0; i < 10; i++) {
      await drive_("show");
      if ((await drive_("views")).key) return;
      const asn = Bun.spawnSync(["/usr/bin/lsappinfo", "find", `pid=${app.pid}`])
        .stdout.toString()
        .trim();
      if (asn) Bun.spawnSync(["/usr/bin/lsappinfo", "setfront", asn.replace(/:$/, "")]);
      await sleep(0.3);
    }
    app.kill();
    throw new Error("the window does not get the keyboard: something else on this desktop holds it");
  };
  const quit = async (keep = false) => {
    link.end();
    await cli("quit");
    await app.exited;
    if (!keep) rmSync(scratch, { recursive: true, force: true });
  };
  const asked_ = () => readFileSync(asked, "utf8");
  return { cli, raw, where, drive: drive_, front, quit, scratch, pid: app.pid, asked: asked_ };
}
