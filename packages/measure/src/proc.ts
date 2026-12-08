// Per-process memory counters from the macOS kernel (libproc) through Bun FFI: the same counters `footprint` and
// Activity Monitor report. The method is in docs/memory.md.
import { dlopen, FFIType, ptr } from "bun:ffi";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/** Keep the app's playback options (its state file) in `dir` for the commands this script starts, so a test never
 * changes the options of the app the user runs (crates/player/src/options.rs). Bun.spawn sees it only when given
 * `env: process.env`. */
export function isolateState(dir: string): void {
  const brand = readFileSync(join(import.meta.dir, "../../../brand.toml"), "utf8");
  const prefix = (/^config_dir\s*=\s*"([^"]+)"/m.exec(brand)?.[1] ?? "").toUpperCase().replaceAll("-", "_");
  process.env[`${prefix}_STATE_FILE`] = join(dir, "state.json");
}

const lib = dlopen("/usr/lib/libSystem.B.dylib", {
  proc_listallpids: { args: [FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
  proc_pidinfo: { args: [FFIType.i32, FFIType.i32, FFIType.u64, FFIType.ptr, FFIType.i32], returns: FFIType.i32 },
  proc_pid_rusage: { args: [FFIType.i32, FFIType.i32, FFIType.ptr], returns: FFIType.i32 },
  responsibility_get_pid_responsible_for_pid: { args: [FFIType.i32], returns: FFIType.i32 },
  mach_timebase_info: { args: [FFIType.ptr], returns: FFIType.i32 },
});

const pidBuf = new Int32Array(16384);
function listPids(): number[] {
  const n = lib.symbols.proc_listallpids(ptr(pidBuf), pidBuf.byteLength);
  return Array.from(pidBuf.subarray(0, Math.max(0, n))).filter((p) => p > 0);
}

const bsdBuf = new Uint8Array(136);
const bsdView = new DataView(bsdBuf.buffer);
function bsd(pid: number): { ppid: number; comm: string } | null {
  if (lib.symbols.proc_pidinfo(pid, 3, 0n, ptr(bsdBuf), bsdBuf.byteLength) !== bsdBuf.byteLength) return null;
  const b = bsdBuf.subarray(64, 96);
  const z = b.indexOf(0);
  return { ppid: bsdView.getUint32(16, true), comm: new TextDecoder().decode(z >= 0 ? b.subarray(0, z) : b) };
}

const ruBuf = new BigUint64Array(64);
export interface Mem {
  footprint: number;
  rss: number;
  peak: number;
}
/** CPU time (user + system) of a process in seconds; rusage counts it in mach time units. */
const tb = new Uint32Array(2);
lib.symbols.mach_timebase_info(ptr(tb));
const tickNs = (tb[0] ?? 1) / (tb[1] || 1);
export function cpuSeconds(pid: number): number | null {
  if (lib.symbols.proc_pid_rusage(pid, 6, ptr(ruBuf)) !== 0) return null;
  return (Number(ruBuf[2] ?? 0n) + Number(ruBuf[3] ?? 0n)) * tickNs * 1e-9; // words 2, 3: ri_user_time, ri_system_time
}

/** rusage v6: word 8 resident size, 9 physical footprint, 30 lifetime peak physical footprint. */
export function mem(pid: number): Mem | null {
  if (lib.symbols.proc_pid_rusage(pid, 6, ptr(ruBuf)) !== 0) return null;
  return { rss: Number(ruBuf[8] ?? 0n), footprint: Number(ruBuf[9] ?? 0n), peak: Number(ruBuf[30] ?? 0n) };
}

/** Media helpers macOS starts on a process's behalf (VideoToolbox, audio, WebKit, Metal compiler). */
export const MEDIA_HELPER_RE =
  /^(VTDecoderXPCService|VTEncoderXPCService|com\.apple\.WebKit\.|com\.apple\.audio\.|AudioComponentRegistrar|com\.apple\.coremedia|mediaplaybackd|com\.apple\.MediaPlayer|MTLCompilerService)/;

export function allPids(): number[] {
  return listPids();
}

export function responsibleFor(pid: number): number {
  return lib.symbols.responsibility_get_pid_responsible_for_pid(pid);
}

/**
 * The app's processes: the app and its descendants; processes macOS holds a member responsible for; and media helpers
 * (VTDecoderXPCService, which does the hardware decoding, and friends) that did not exist before the measurement
 * started and are held responsible to the same process as the app. A command-line app's decoder service is tied to
 * the terminal that started it rather than to the app, which is why the last rule exists.
 */
export function tree(root: number, preexisting: Set<number>): { pid: number; name: string }[] {
  const pids = listPids();
  const info = new Map(pids.map((p) => [p, bsd(p)]));
  const resp = new Map(pids.map((p) => [p, responsibleFor(p)]));
  const rootResp = resp.get(root) ?? -1;
  const inTree = new Set([root]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const p of pids) {
      if (inTree.has(p)) continue;
      const r = resp.get(p) ?? -1;
      const viaParent = inTree.has(info.get(p)?.ppid ?? -1);
      const viaResp = r !== p && inTree.has(r);
      const viaHelper =
        !preexisting.has(p) && (r === rootResp || r === root) && MEDIA_HELPER_RE.test(info.get(p)?.comm ?? "");
      if (viaParent || viaResp || viaHelper) {
        inTree.add(p);
        grew = true;
      }
    }
  }
  return [...inTree].map((pid) => ({ pid, name: info.get(pid)?.comm ?? "" }));
}
