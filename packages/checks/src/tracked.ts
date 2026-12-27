// Default-deny for committed files: a path may be committed only when it matches the allowlist below, and never when
// it looks like a personal settings file, a cookie jar or a secret. New kinds of files need a line here, in review.

/** Paths (globs) that may be committed. */
export const ALLOW: string[] = [
  ".gitignore",
  ".prototools",
  "rust-toolchain.toml",
  "rustfmt.toml",
  ".moon/workspace.yml",
  ".moon/toolchains.yml",
  "**/moon.yml",
  "package.json",
  "packages/*/package.json",
  "packages/*/tsconfig.json",
  "bun.lock",
  "tsconfig.base.json",
  "biome.json",
  "Cargo.toml",
  "Cargo.lock",
  "LICENSE",
  "README.md",
  "CLAUDE.md",
  "AGENTS.md",
  "brand.toml",
  "docs/**/*.md",
  "docs/**/*.json",
  "crates/*/Cargo.toml",
  "crates/*/build.rs",
  "crates/*/CLAUDE.md",
  "crates/*/src/**/*.rs",
  "crates/*/src/**/*.m",
  "crates/*/src/**/*.h",
  "crates/*/src/**/*.toml",
  "crates/*/tests/**/*.rs",
  "crates/*/examples/*.rs",
  "crates/*/macos/Info.plist.in",
  "crates/*/macos/*.swift",
  "crates/*/macos/AppIcon.icns",
  "packages/*/CLAUDE.md",
  "packages/*/src/**/*.ts",
  "packages/*/src/**/*.swift",
  "packages/*/src/**/*.m",
  "packages/*/test/**/*.ts",
  "schemas/**/*.json",
  "scripts/*.sh",
  "scripts/hooks/*",
  "examples/settings/**/*.toml",
  "examples/settings/**/*.md",
  ".claude/settings.json",
  ".claude/skills/**",
];

/** Never committed, even when an allow glob matches (personal settings, cookies, keys, local state). */
export const DENY: string[] = [
  "**/*.local.toml",
  "**/hosts/**",
  "**/cookies*",
  "**/*.cookies",
  "**/*.netscape",
  "**/.env",
  "**/.env.*",
  "**/*.pem",
  "**/*.key",
  "**/*.p12",
  "**/settings.local.json",
  "measurements/**",
  "fixtures/**",
];

export function globToRegExp(glob: string): RegExp {
  let re = "";
  for (let i = 0; i < glob.length; i++) {
    const c = glob[i] ?? "";
    if (c === "*") {
      if (glob[i + 1] === "*") {
        const slash = glob[i + 2] === "/";
        re += slash ? "(?:.*/)?" : ".*";
        i += slash ? 2 : 1;
      } else re += "[^/]*";
    } else if (c === "?") re += "[^/]";
    else re += c.replace(/[.+^${}()|[\]\\]/g, "\\$&");
  }
  return new RegExp(`^${re}$`);
}

const allowRe = ALLOW.map(globToRegExp);
const denyRe = DENY.map(globToRegExp);

export interface Verdict {
  path: string;
  ok: boolean;
  why: string;
}

export function judge(path: string): Verdict {
  const deny = DENY.find((_, i) => denyRe[i]?.test(path));
  if (deny) return { path, ok: false, why: `matches deny ${deny}` };
  if (allowRe.some((r) => r.test(path))) return { path, ok: true, why: "allowed" };
  return { path, ok: false, why: "not on the allowlist (packages/checks/src/tracked.ts)" };
}
