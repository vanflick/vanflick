#!/usr/bin/env bun
// Repo checks, run by moon tasks and the git hooks (scripts/hooks). JSON on stdout with --json; exit 1 on findings.
//   pii staged | pii tracked | pii files <path>... | pii artifacts <path>...
//   tracked [--staged]          default-deny allowlist of committed paths
//   brand                       the visible name lives only in brand.toml
import { existsSync, readFileSync, statSync } from "node:fs";
import { type Finding, printableRuns, runtimeTerms, screenText } from "./pii.ts";
import { judge } from "./tracked.ts";

const args = process.argv.slice(2);
const json = args.includes("--json");
const pos = args.filter((a) => !a.startsWith("--"));

function git(...a: string[]): string {
  const r = Bun.spawnSync(["git", ...a], { stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`git ${a.join(" ")}: ${r.stderr.toString()}`);
  return r.stdout.toString();
}
const lines = (s: string) => s.split("\n").filter(Boolean);

function report(name: string, findings: unknown[], render: (f: never) => string): never {
  if (json) console.log(JSON.stringify({ check: name, ok: findings.length === 0, findings }, null, 2));
  else if (findings.length === 0) console.error(`[${name}] ok`);
  else {
    console.error(`[${name}] ${findings.length} finding(s):`);
    for (const f of findings) console.error(`  ${render(f as never)}`);
  }
  process.exit(findings.length === 0 ? 0 : 1);
}

const renderPii = (f: Finding) => `${f.file}:${f.line} ${f.rule} ${f.excerpt}`;
const isBinary = (b: Uint8Array) => b.subarray(0, 8000).includes(0);

function screenBuffer(file: string, buf: Uint8Array, extra: ReturnType<typeof runtimeTerms>): Finding[] {
  const text = isBinary(buf) ? printableRuns(buf) : new TextDecoder().decode(buf);
  return screenText(file, text, extra);
}

const [cmd, sub] = pos;
if (cmd === "pii") {
  const extra = runtimeTerms();
  const found: Finding[] = [];
  if (sub === "staged") {
    for (const p of lines(git("diff", "--cached", "--name-only", "--diff-filter=ACMR"))) {
      const r = Bun.spawnSync(["git", "show", `:${p}`], { stdout: "pipe" });
      found.push(...screenBuffer(p, r.stdout, extra));
    }
    // The commit message is screened by the commit-msg hook (pii files .git/COMMIT_EDITMSG).
  } else if (sub === "tracked") {
    for (const p of lines(git("ls-files"))) if (existsSync(p)) found.push(...screenBuffer(p, readFileSync(p), extra));
  } else if (sub === "files" || sub === "artifacts") {
    const paths = pos.slice(2);
    if (paths.length === 0) {
      console.error(`pii ${sub}: give at least one path`);
      process.exit(2);
    }
    for (const p of paths) {
      if (!existsSync(p) || !statSync(p).isFile()) {
        console.error(`pii ${sub}: not a file: ${p}`);
        process.exit(2);
      }
      found.push(...screenBuffer(p, readFileSync(p), extra));
    }
  } else {
    console.error("usage: pii staged|tracked|files <path>...|artifacts <path>...");
    process.exit(2);
  }
  report(`pii-${sub}`, found, renderPii);
} else if (cmd === "tracked") {
  const paths = args.includes("--staged")
    ? lines(git("diff", "--cached", "--name-only", "--diff-filter=ACMR"))
    : lines(git("ls-files"));
  report(
    "tracked",
    paths.map(judge).filter((v) => !v.ok),
    (v: { path: string; why: string }) => `${v.path}: ${v.why}`,
  );
} else if (cmd === "brand") {
  const brand = Bun.TOML.parse(readFileSync("brand.toml", "utf8")) as Record<string, string>;
  const problems: string[] = [];
  const cargoPath = "crates/player/Cargo.toml";
  const cargo = existsSync(cargoPath) ? readFileSync(cargoPath, "utf8") : null;
  const bin = cargo === null ? brand.command : /\[\[bin\]\][^[]*?name\s*=\s*"([^"]+)"/s.exec(cargo)?.[1];
  if (bin !== brand.command)
    problems.push(`crates/player/Cargo.toml [[bin]] name is ${bin}, brand.toml command is ${brand.command}`);
  const display = brand.display_name ?? "";
  for (const p of lines(git("ls-files", "crates", "packages"))) {
    if (!/\.(rs|m|h|ts)$/.test(p) || p === "packages/checks/src/cli.ts") continue;
    if (display && existsSync(p) && readFileSync(p, "utf8").includes(display))
      problems.push(`${p}: spells the display name; read it from brand.toml instead`);
  }
  report("brand", problems, (s: string) => s);
} else {
  console.error("usage: cli.ts pii|tracked|brand ... [--json]");
  process.exit(2);
}
