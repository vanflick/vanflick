// Wall time and peak physical footprint of one command and every process it starts, for comparing extractor builds
// (docs/yt-dlp.md). The tree is sampled every 10 ms; each process's lifetime peak is the kernel's own counter, read on
// its last sample, so a short process is counted even when no sample saw it at its peak.
//   bun src/run.ts [--runs N] [--label <name>] -- <command> [args...]
// Prints one JSON line per run: wall_ms, peak_mb of the first process (its own lifetime peak), tree_peak_mb (the
// highest sum of the footprints sampled at one moment) and per-name peaks (yt-dlp's PyInstaller start-up process, its
// Python process, Deno).

import { dlopen, FFIType, ptr } from "bun:ffi";
import { allPids, mem } from "./proc";

const lib = dlopen("/usr/lib/libSystem.B.dylib", {
  proc_pidinfo: { args: [FFIType.i32, FFIType.i32, FFIType.u64, FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
});
const bsdBuf = new Uint8Array(136);
const bsdView = new DataView(bsdBuf.buffer);
function info(pid: number): { ppid: number; comm: string } | null {
  if (lib.symbols.proc_pidinfo(pid, 3, 0n, ptr(bsdBuf), bsdBuf.byteLength) !== bsdBuf.byteLength) return null;
  const b = bsdBuf.subarray(64, 96);
  const z = b.indexOf(0);
  return { ppid: bsdView.getUint32(16, true), comm: new TextDecoder().decode(z >= 0 ? b.subarray(0, z) : b) };
}

const args = process.argv.slice(2);
const sep = args.indexOf("--");
if (sep < 0 || sep === args.length - 1) {
  console.error("usage: bun src/run.ts [--runs N] [--label <name>] -- <command> [args...]");
  process.exit(2);
}
const opts = args.slice(0, sep);
const cmd = args.slice(sep + 1);
const opt = (name: string) => {
  const i = opts.indexOf(name);
  return i >= 0 ? opts[i + 1] : undefined;
};
const runs = Number(opt("--runs") ?? "1");
const label = opt("--label") ?? cmd[0];
const MB = 1024 * 1024;

for (let r = 0; r < runs; r++) {
  const t0 = performance.now();
  const child = Bun.spawn(cmd, { stdout: "ignore", stderr: "pipe" });
  const root = child.pid;
  const known = new Map<number, { name: string; peak: number }>();
  let treePeak = 0;
  // exitCode stays null until the process has exited.
  while (child.exitCode === null) {
    const pids = allPids();
    const parent = new Map<number, number>();
    const names = new Map<number, string>();
    for (const p of pids) {
      const i = info(p);
      if (i) {
        parent.set(p, i.ppid);
        names.set(p, i.comm);
      }
    }
    const inTree = new Set([root]);
    let grew = true;
    while (grew) {
      grew = false;
      for (const p of pids) {
        if (!inTree.has(p) && inTree.has(parent.get(p) ?? -1)) {
          inTree.add(p);
          grew = true;
        }
      }
    }
    let sum = 0;
    for (const p of inTree) {
      const m = mem(p);
      if (!m) continue;
      sum += m.footprint;
      known.set(p, { name: names.get(p) || known.get(p)?.name || "", peak: m.peak });
    }
    treePeak = Math.max(treePeak, sum);
    await Bun.sleep(10);
  }
  const wall = performance.now() - t0;
  const code = await child.exited;
  const err = await new Response(child.stderr).text();
  const byName: Record<string, number> = {};
  for (const [pid, k] of known) {
    const key = pid === root ? `${k.name} (first)` : k.name;
    byName[key] = Math.round(Math.max(byName[key] ?? 0, k.peak / MB) * 10) / 10;
  }
  const rootPeak = known.get(root)?.peak ?? 0;
  console.log(
    JSON.stringify({
      label,
      run: r + 1,
      exit: code,
      wall_ms: Math.round(wall),
      peak_mb: Math.round((rootPeak / MB) * 10) / 10,
      tree_peak_mb: Math.round((treePeak / MB) * 10) / 10,
      processes: byName,
      ...(code !== 0 ? { stderr_tail: err.trim().split("\n").slice(-1)[0] } : {}),
    }),
  );
}
