#!/usr/bin/env bun
// How far the sound is from the picture, marker by marker, in the running player (docs/sync.md has the method and what
// it cannot see). The clip has a white flash and a tone that start together every two seconds (scripts/sync-clips.sh);
// avsync.m, loaded into the player, notes when each flash is due on the display layer's clock and when each tone leaves
// for the output device. Offset = tone + the device's delay - flash, in ms: above 0 the sound is late, below 0 early.
// One app on its own socket, settings and state; nothing is heard (the library clears what it has read), nothing goes to
// YouTube (a made-up extractor answers with the local clips over HTTP, sound and picture apart as YouTube serves them).
//   bun packages/measure/src/avsync.ts --clips <folder> --clip vp9-30 [--speed 1.25] [--delay 160] [--bin ...]
//       [--phases fresh,seek,burst,pause,paused,quality,speed,output,delay,seeks,moves,moves-paused,died] [--moves 10] [--heights 720,360] [--markers 6] [--max 40] [--out result.json]
// --clip <name>.<ext> plays that file; without an extension the streams come apart over HTTP (needed for `quality`).
// --delay: the output device's delay in ms, or "-" for the device's own. Exit status 0 when every phase's median offset
// is within --max ms of 0. Needs a desktop session.
// # PROCESS-STORM-OK: one app, one status command at a time, each awaited.
import { dlopen, FFIType } from "bun:ffi";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { isolateState } from "./proc.ts";

const argv = process.argv.slice(2);
const opt = (n: string, d?: string): string => {
  const i = argv.indexOf(`--${n}`);
  const v = i >= 0 ? argv[i + 1] : d;
  if (v === undefined) throw new Error(`--${n} is required`);
  return v;
};
const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
const command = /^command\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "";
const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
const bin = resolve(opt("bin", join(import.meta.dir, "../../../target/release", command)));
const clips = resolve(opt("clips"));
const clip = opt("clip", "vp9-30");
const speed = Number(opt("speed", "1"));
const delay = opt("delay", "0");
const want = Number(opt("markers", "6"));
const max = Number(opt("max", "40"));
const phases = opt("phases", "fresh,seek,burst,pause,paused,quality,speed,output,delay").split(",");

const dir = mkdtempSync(join(tmpdir(), "avsync-"));
isolateState(dir);
const [log, ctl] = [join(dir, "onsets.log"), join(dir, "ctl")];
writeFileSync(log, "");
writeFileSync(ctl, `${delay} 0\n`);

let lib = join(dir, "avsync.dylib");
if (argv.includes("--lib")) lib = resolve(opt("lib"));
else {
  const fw = ["AVFoundation", "AudioToolbox", "CoreAudio", "CoreMedia", "CoreVideo", "Foundation"];
  const flags = ["-fobjc-arc", "-dynamiclib", ...fw.flatMap((f) => ["-framework", f])];
  const r = Bun.spawnSync(["/usr/bin/xcrun", "clang", ...flags, "-o", lib, join(import.meta.dir, "avsync.m")]);
  if (r.exitCode !== 0) throw new Error(`avsync.m: ${r.stderr}`);
}

// The clips over HTTP, with ranges, and the extractor that names them.
const server = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  idleTimeout: 0, // a paused or full player reads nothing for a while
  fetch(req) {
    const path = join(clips, new URL(req.url).pathname.replaceAll("/", ""));
    if (!existsSync(path)) return new Response("no", { status: 404 });
    const f = Bun.file(path);
    const m = /bytes=(\d+)-(\d*)/.exec(req.headers.get("range") ?? "");
    const head = { "accept-ranges": "bytes" };
    if (!m) return new Response(f, { headers: head });
    const [a, b] = [Number(m[1]), m[2] ? Number(m[2]) : f.size - 1];
    return new Response(f.slice(a, b + 1), {
      status: 206,
      headers: { ...head, "content-range": `bytes ${a}-${b}/${f.size}` },
    });
  },
});
const [codec, fps] = clip.split("-");
const h264 = codec === "h264";
const url = (name: string) => `http://127.0.0.1:${server.port}/${name}`;
const video = (h: number) => ({
  format_id: `v${h}`,
  url: url(`v${fps}-${h}.${h264 ? "mp4" : "webm"}`),
  vcodec: h264 ? "avc1.4d401f" : "vp9",
  acodec: "none",
  width: (h * 16) / 9,
  height: h,
  fps: Number(fps),
  tbr: h,
  protocol: "https",
});
const sound = {
  format_id: "a",
  url: url(h264 ? "a.m4a" : "a.webm"),
  vcodec: "none",
  acodec: h264 ? "mp4a.40.2" : "opus",
  tbr: 128,
  protocol: "https",
};
const heights = opt("heights", "720,360").split(",").map(Number);
const answer = { id: "aaaaaaaaaaa", title: "sync clip", duration: 200, formats: [...heights.map(video), sound] };
writeFileSync(
  join(dir, "answer.json"),
  JSON.stringify({ ...answer, requested_formats: [video(heights[0] ?? 720), sound] }),
);
writeFileSync(
  join(dir, "extractor"),
  `#!/bin/sh\n[ "$1" = --version ] && echo 2026.12.01 && exit 0\ncat "${join(dir, "answer.json")}"\n`,
  { mode: 0o755 },
);
const settings = `[extractor]\nupdate = "off"\ncommand = "${join(dir, "extractor")}"\n[network]\nproxy = "none"\n`;
writeFileSync(join(dir, "settings.toml"), settings);
const source = clip.includes(".") ? join(clips, clip) : "https://www.youtube.com/watch?v=aaaaaaaaaaa";

const env = { ...process.env, [`${prefix}_DATA_DIR`]: join(dir, "data") };
const where = ["--socket", join(dir, "app.sock"), "--config-dir", dir];
type Status = Record<string, unknown> & { state?: string; position_s?: number; error?: string | null };
async function cli(...args: string[]): Promise<Status> {
  const p = Bun.spawn([bin, ...args, ...where], { env, stdout: "pipe", stderr: "pipe" });
  const text = await new Response(p.stdout).text();
  await p.exited;
  try {
    return JSON.parse(text) as Status;
  } catch {
    return {};
  }
}

type Marker = { k: number; ms: number; late: boolean };
/** The markers whose flash and tone both came after `since` (host ns), paired by the number each carries, so a sound that
 * plays another part of the clip shows as seconds of offset or as no pair at all; and what was seen and heard last. */
function markers(since: number): { pairs: Marker[]; seen: number | undefined; heard: number | undefined } {
  const rows = readFileSync(log, "utf8")
    .split("\n")
    .map((l) => l.split(" "))
    .filter((r) => Number(r[1]) > since);
  const tones = rows
    .filter((r) => r[0] === "A")
    .map((r) => ({ k: Number(r[2]), at: Number(r[1]) + Number(r[3]) * 1e6 }));
  const flashes = rows
    .filter((r) => r[0] === "V")
    .map((r) => ({ k: Number(r[2]), at: Number(r[1]), late: r[3] === "1" }));
  const pairs = flashes.flatMap((f) => {
    const t = tones.find((x) => x.k === f.k);
    return t ? [{ k: f.k, ms: (t.at - f.at) / 1e6, late: f.late }] : [];
  });
  return { pairs, seen: flashes.at(-1)?.k, heard: tones.at(-1)?.k };
}
const median = (x: number[]) => x.toSorted((a, b) => a - b)[Math.floor(x.length / 2)] ?? Number.NaN;
/** The host clock the library's times are on (CLOCK_UPTIME_RAW). */
const libc = dlopen("/usr/lib/libSystem.B.dylib", {
  clock_gettime_nsec_np: { args: [FFIType.i32], returns: FFIType.u64 },
});
const uptime = () => Number(libc.symbols.clock_gettime_nsec_np(8));
let speedNow = speed;

const result: Record<string, unknown> = {};
let ok = true;
/** Do `act`, then collect `want` markers and grade them. */
async function phase(name: string, act: () => Promise<unknown>): Promise<void> {
  const from = uptime();
  await act();
  const t0 = performance.now();
  let r = markers(from);
  const limit = 12_000 + (want * 2000) / speedNow;
  while (r.pairs.length < want && performance.now() - t0 < limit) {
    await Bun.sleep(200);
    r = markers(from);
  }
  const m = r.pairs;
  const off = m.map((x) => x.ms);
  const s = await cli("status");
  const med = median(off);
  const good = m.length >= want && Math.abs(med) <= max;
  ok &&= good;
  result[name] = {
    ok: good,
    median_ms: Math.round(med * 10) / 10,
    ...(good ? {} : { seen_marker: r.seen, heard_marker: r.heard }),
    offsets_ms: off.map((x) => Math.round(x)),
    late_flashes: m.filter((x) => x.late).length,
    sync: s.sync ?? null,
    ...(s.state === "playing" ? {} : { state: s.state, error: s.error }),
  };
}

type Move = { ok: boolean; ms: number | null; why?: string; how?: unknown; pid?: unknown };
let alias = 0;
type Output = { output_changes?: number; last_output_change?: { how?: unknown } | null };
const output = (s: Status) => (s.audio ?? {}) as Output;
/** Move the sound to the other output `n` times, playing or paused, and after each check that the same player process
 * goes on, that the new sink takes sound and that sound and picture are in step (one marker). A move that breaks the
 * playback counts as failed, and the clip is started again for the next one. */
async function moves(name: string, n: number, paused: boolean): Promise<void> {
  const done: Move[] = [];
  for (let i = 0; i < n; i++) {
    const before = await cli("status");
    if (paused) await cli("pause");
    // Not always at the same place between two markers: a move must work whatever the sink is doing.
    await Bun.sleep(150 + ((i * 370) % 900));
    const changes = output(before).output_changes ?? 0;
    alias = 1 - alias;
    writeFileSync(ctl, `${delay} ${alias}\n`);
    const t0 = performance.now();
    let s: Status = {};
    while (performance.now() - t0 < 4000 && (output(s).output_changes ?? 0) <= changes) {
      await Bun.sleep(60);
      s = await cli("status");
    }
    if (paused) await cli("resume");
    const from = uptime();
    let r = markers(from);
    const t1 = performance.now();
    while (r.pairs.length < 1 && performance.now() - t1 < 6000) {
      await Bun.sleep(100);
      r = markers(from);
    }
    s = await cli("status");
    const ms = r.pairs[0]?.ms ?? null;
    const why =
      s.player_pid !== before.player_pid
        ? "the player process ended"
        : (output(s).output_changes ?? 0) <= changes
          ? "the player did not notice the new output"
          : ms === null
            ? `no marker seen and heard (seen ${r.seen}, heard ${r.heard}, ${s.state})`
            : Math.abs(ms) > max
              ? "out of step"
              : undefined;
    if (why && argv.includes("--keep"))
      console.error(
        i,
        why,
        Date.now() / 1000,
        JSON.stringify({
          was: before.player_pid,
          player: s.player_pid,
          state: s.state,
          position_s: s.position_s,
          stall: s.stall,
          audio: s.audio,
        }),
      );
    const m = { ok: !why, ms: ms === null ? null : Math.round(ms), how: output(s).last_output_change?.how };
    done.push(why ? { ...m, why } : m);
    if (why || (s.position_s ?? 0) > 170) {
      await cli("play", source);
      await Bun.sleep(2500);
    }
  }
  const bad = done.filter((m) => !m.ok);
  ok &&= bad.length === 0;
  const off = done.flatMap((m) => (m.ms === null ? [] : [m.ms]));
  result[name] = {
    ok: bad.length === 0,
    moves: n,
    failed: bad.length,
    median_ms: median(off),
    offsets_ms: off,
    how: [...new Set(done.map((m) => m.how))],
    failures: bad.map((m) => m.why),
  };
}

const app = Bun.spawn([bin, "app", ...where], {
  env: { ...env, DYLD_INSERT_LIBRARIES: lib, AVSYNC_LOG: log, AVSYNC_CTL: ctl },
  stdout: "ignore",
  stderr: "ignore",
});
try {
  for (let i = 0; i < 50 && !(await cli("status")).state; i++) await Bun.sleep(100);
  await cli("options", "--speed", String(speed), "--volume", "1");
  const acts: Record<string, () => Promise<unknown>> = {
    fresh: () => cli("play", source),
    seek: () => cli("seek", "61"),
    burst: async () => {
      for (const at of [21, 91, 33, 75, 45]) {
        await cli("seek", String(at)); // as when an arrow key is held down: none waits for the one before
        await Bun.sleep(60);
      }
    },
    paused: async () => {
      await cli("pause");
      await cli("seek", "101");
      await Bun.sleep(1000);
      await cli("resume");
    },
    pause: async () => {
      await cli("pause");
      await Bun.sleep(1500);
      await cli("resume");
    },
    quality: () => cli("options", "--quality", "360"),
    speed: async () => {
      speedNow = speed === 1.5 ? 1 : 1.5;
      await cli("options", "--speed", String(speedNow));
    },
    output: async () => writeFileSync(ctl, `${delay} 1\n`),
    delay: async () => writeFileSync(ctl, `${delay === "250" ? 0 : 250} ${phases.includes("output") ? 1 : 0}\n`),
  };
  for (const p of phases) {
    if (p === "seeks") {
      // How long the picture takes after a seek, for a clip with or without markers: eight places, none on a keyframe.
      await cli("play", source);
      await Bun.sleep(2500);
      const from = uptime();
      for (const at of [31.3, 12.9, 44.7, 7.7, 25.1, 38.9, 3.3, 19.5]) {
        await cli("seek", String(at));
        await Bun.sleep(1500);
      }
      const lines = readFileSync(log, "utf8").split("\n");
      const first = lines.map((l) => l.split(" ")).filter((r) => r[0] === "F" && Number(r[1]) > from);
      const ms = first.map((r) => Math.round(Number(r[2])));
      result.seeks = { median_ms: median(ms), first_frame_ms: ms };
      continue;
    }
    if (p === "moves" || p === "moves-paused") {
      await moves(p, Number(opt("moves", "10")), p === "moves-paused");
      continue;
    }
    if (p === "died") {
      // The player process dies: the app must say so, keep the place, and go on from there when asked to.
      const s = await cli("status");
      process.kill(Number(s.player_pid), "SIGKILL");
      let d: Status = {};
      for (let i = 0; i < 40 && typeof d.resume_s !== "number"; i++) {
        await Bun.sleep(100);
        d = await cli("status");
      }
      const at = Number(d.resume_s);
      await phase(p, () => cli("resume"));
      const back = Number((await cli("status")).position_s);
      // It goes on where it was: at most the second between two reports behind, and not from the beginning.
      const kept = d.state === "error" && Math.abs(at - Number(s.position_s)) < 1.6 * speedNow && back >= at - 0.1;
      ok &&= kept;
      Object.assign(result[p] as object, {
        was_s: s.position_s,
        resume_s: d.resume_s,
        back_s: back,
        kept,
        said: d.error,
      });
      continue;
    }
    const act = acts[p];
    if (!act) throw new Error(`no phase ${p}`);
    if (p === "quality" && clip.includes(".")) continue;
    await phase(p, act);
  }
} finally {
  await cli("quit");
  await Promise.race([app.exited, Bun.sleep(5000)]);
  app.kill();
  server.stop(true);
  if (argv.includes("--keep")) console.error(dir);
  else rmSync(dir, { recursive: true, force: true });
}
const report = { clip, speed, delay_ms: delay, ok, phases: result };
if (argv.includes("--out")) {
  const o = resolve(opt("out"));
  mkdirSync(join(o, ".."), { recursive: true });
  writeFileSync(o, `${JSON.stringify(report, null, 2)}\n`);
}
console.log(JSON.stringify(report));
process.exit(ok ? 0 : 1);
