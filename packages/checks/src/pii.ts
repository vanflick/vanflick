// PII screen: finds personal data in text or in built binaries, with no personal terms stored in this public repo.
// Patterns are generic (home folders, IP addresses, email addresses, cookies, tokens); the user name, computer name
// and full name of whoever runs the screen are read at run time and never written anywhere.
import { hostname, userInfo } from "node:os";

export interface Finding {
  file: string;
  line: number;
  rule: string;
  excerpt: string;
}

export interface Rule {
  name: string;
  re: RegExp;
  allow?: (m: RegExpMatchArray) => boolean;
}

const PLACEHOLDER_USERS = new Set([
  "you",
  "me",
  "user",
  "username",
  "name",
  "example",
  "shared",
  "runner",
  "someone",
  "localhost",
]);

const isPublicIp = (ip: string): boolean => {
  const o = ip.split(".").map(Number);
  if (o.length !== 4 || o.some((n) => !Number.isInteger(n) || n > 255)) return false;
  if (ip.split(".").some((part) => part.length > 1 && part.startsWith("0"))) return false; // codec strings such as vp09.00.51.08
  const [a = 0, b = 0, c = 0] = o;
  if (a === 0 || a === 127 || a === 255) return false; // this host, loopback, broadcast
  if (a === 192 && b === 0 && c === 2) return false; // documentation (RFC 5737)
  if (a === 198 && b === 51 && c === 100) return false;
  if (a === 203 && b === 0 && c === 113) return false;
  return true; // private ranges count too: they map a home or office network
};

export const RULES: Rule[] = [
  {
    name: "home-folder",
    re: /(?:\/Users\/|\/home\/|[A-Za-z]:\\\\?Users\\\\?)([A-Za-z0-9._-]+)/g,
    allow: (m) => PLACEHOLDER_USERS.has((m[1] ?? "").toLowerCase()),
  },
  {
    name: "ip-address",
    re: /(?<![\w.])(?:\d{1,3}\.){3}\d{1,3}(?![\w.])/g,
    allow: (m) => !isPublicIp(m[0]),
  },
  {
    name: "email-address",
    re: /[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}/g,
    allow: (m) =>
      /@(?:users\.noreply\.github\.com|example\.(?:com|org|net))$/i.test(m[0]) || /^git@github\.com$/i.test(m[0]),
  },
  {
    name: "youtube-cookie",
    re: /(?:__Secure-[0-9A-Z]+PSID[A-Z]*|SAPISID|APISID|LOGIN_INFO|\bHSID|\bSSID|\bSID)[=\t:][A-Za-z0-9_\-./%:]{16,}/g,
  },
  {
    name: "netscape-cookie-line",
    re: /\.youtube\.com\t(?:TRUE|FALSE)\t\//g,
  },
  {
    name: "token",
    re: /\b(?:ghp_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,}|sk-[A-Za-z0-9_-]{32,}|xox[abp]-[A-Za-z0-9-]{20,})/g,
  },
];

/** Terms that identify whoever runs the screen, read at run time (never stored). Short or generic ones are skipped. */
export function runtimeTerms(): { name: string; re: RegExp }[] {
  const terms = new Set<string>();
  const add = (t: string | undefined) => {
    const v = (t ?? "").trim();
    if (v.length >= 4 && !PLACEHOLDER_USERS.has(v.toLowerCase())) terms.add(v);
  };
  try {
    add(userInfo().username);
  } catch {}
  add(hostname().replace(/\.local$/, ""));
  try {
    const full = Bun.spawnSync(["id", "-F"]).stdout.toString().trim();
    add(full);
  } catch {}
  return [...terms].map((t) => ({
    name: "runtime-identity",
    re: new RegExp(`(?<![A-Za-z0-9])${t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![A-Za-z0-9])`, "gi"),
  }));
}

const ALLOW_MARK = "pii-screen: allow";

/** Screen one text (a source file, or a binary decoded as latin1 so every byte maps to one char). */
export function screenText(file: string, text: string, extra: { name: string; re: RegExp }[] = []): Finding[] {
  const out: Finding[] = [];
  const lines = text.split(/\n/);
  lines.forEach((ln, i) => {
    if (ln.includes(ALLOW_MARK)) return;
    for (const r of [...RULES, ...extra]) {
      r.re.lastIndex = 0;
      for (const m of ln.matchAll(r.re)) {
        const hit = m[0];
        if ("allow" in r && typeof r.allow === "function" && r.allow(m)) continue;
        out.push({ file, line: i + 1, rule: r.name, excerpt: redact(hit) });
      }
    }
  });
  return out;
}

/** Never echo a full value: keep the shape, hide most characters. */
export function redact(s: string): string {
  if (s.length <= 6) return `${s[0] ?? ""}***`;
  return `${s.slice(0, 3)}…${s.slice(-2)} (${s.length} chars)`;
}

/** Strings in a binary, like strings(1): runs of 6+ printable characters, one per line. */
export function printableRuns(buf: Uint8Array, min = 6): string {
  const parts: string[] = [];
  let cur: number[] = [];
  const flush = () => {
    if (cur.length >= min) parts.push(String.fromCharCode(...cur));
    cur = [];
  };
  for (const b of buf) {
    if (b >= 0x20 && b < 0x7f) {
      cur.push(b);
      if (cur.length > 4096) flush();
    } else flush();
  }
  flush();
  return parts.join("\n");
}
