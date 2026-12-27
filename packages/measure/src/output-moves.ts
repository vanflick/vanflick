#!/usr/bin/env bun
// The sound moves to another output and back, many times: every pair of speed (1, 1.25, 2) and codec (VP9, H.264),
// playing and paused, each in a player of its own through avsync.ts, which says after every move whether the player
// lives, the new output takes sound and the two are in step. The last one also kills the player and goes on.
//   bun packages/measure/src/output-moves.ts --clips <folder> [--bin ...] [--lib ...] [--moves 6] [--only <n>/<of>]
// --moves: per pair and per playing or paused. --only 1/3: the first of three parts, for shorter runs. Exit status 0 when
// no move failed. Nothing is heard and the real output is not changed. Needs a desktop session.
// # PROCESS-STORM-OK: one avsync.ts at a time, each awaited.
import { join } from "node:path";

const argv = process.argv.slice(2);
const opt = (n: string, d: string): string => {
  const i = argv.indexOf(`--${n}`);
  return (i >= 0 && argv[i + 1]) || d;
};
const pass = ["clips", "bin", "lib"].flatMap((n) => (argv.includes(`--${n}`) ? [`--${n}`, opt(n, "")] : []));
// Sound and picture apart, as YouTube serves them, and one file; with and without a delay of the output.
const cells = [
  { clip: "vp9-30", speed: "1", delay: "160" },
  { clip: "h264-60", speed: "1", delay: "0" },
  { clip: "vp9-60", speed: "1.25", delay: "160" },
  { clip: "h264-30", speed: "1.25", delay: "160" },
  { clip: "vp9-60.webm", speed: "2", delay: "160" },
  { clip: "h264-60", speed: "2", delay: "0" },
];
const [part = 1, of = 1] = opt("only", "1/1").split("/").map(Number);
type Moves = { moves: number; failed: number; offsets_ms: number[]; how: string[]; failures: string[] };
let [moves, failed, broken] = [0, 0, 0];
for (const [i, c] of cells.entries()) {
  if (i % of !== part - 1) continue;
  const phases = `fresh,moves,moves-paused${i === cells.length - 1 ? ",died" : ""}`;
  const args = ["--clip", c.clip, "--speed", c.speed, "--delay", c.delay, "--phases", phases, "--markers", "1"];
  const p = Bun.spawn(
    [process.execPath, join(import.meta.dir, "avsync.ts"), ...pass, ...args, "--moves", opt("moves", "6")],
    {
      stdout: "pipe",
      stderr: "inherit",
    },
  );
  const text = await new Response(p.stdout).text();
  const code = await p.exited;
  const r = JSON.parse(text.trim().split("\n").at(-1) || "{}") as { phases?: Record<string, Moves> };
  for (const name of ["moves", "moves-paused"]) {
    const m = r.phases?.[name];
    moves += m?.moves ?? 0;
    failed += m?.failed ?? 0;
    console.log(JSON.stringify({ ...c, phase: name, ...m }));
  }
  if (r.phases?.died) console.log(JSON.stringify({ ...c, phase: "died", ...r.phases.died }));
  if (code !== 0) broken++;
}
console.log(`${moves} moves, ${failed} failed${broken ? `; ${broken} players with a failure` : ""}`);
process.exit(broken || !moves ? 1 : 0);
