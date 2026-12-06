import { expect, test } from "bun:test";
import { printableRuns, screenText } from "../src/pii.ts";
import { globToRegExp, judge } from "../src/tracked.ts";

const rules = (t: string) => screenText("x", t).map((f) => f.rule);
// Fixtures are assembled at run time so this public file holds no literal path, address or email.
const home = (root: string, name: string) => `/${root}/${name}`;
const ip = (...o: number[]) => o.join(".");
const mail = (user: string, domain: string) => [user, domain].join("@");

test("home folders are found, placeholders are not", () => {
  expect(rules(`${home("Users", "alice")}/Library`)).toEqual(["home-folder"]); // pii-screen: allow
  expect(rules(`${home("home", "bob")}/.config`)).toEqual(["home-folder"]); // pii-screen: allow
  expect(rules(`${home("Users", "you")}/.config and ${home("Users", "Shared")}/x`)).toEqual([]); // pii-screen: allow
});

test("public and private addresses are found; loopback and documentation ranges are not", () => {
  expect(rules(`from ${ip(8, 8, 4, 4)} and ${ip(10, 0, 0, 12)}`)).toEqual(["ip-address", "ip-address"]); // pii-screen: allow
  expect(rules("127.0.0.1 0.0.0.0 192.0.2.10 version 1.28.9 vp09.00.51.08 v1.2.3.4")).toEqual([]); // pii-screen: allow
});

test("emails are found except noreply and example", () => {
  expect(rules(`mail ${mail("alice", "corp.io")}`)).toEqual(["email-address"]); // pii-screen: allow
  expect(
    rules(`${mail("1+x", "users.noreply.github.com")} ${mail("a", "example.com")} ${mail("git", "github.com")}`),
  ).toEqual([]); // pii-screen: allow
});

test("cookie values are found, cookie names alone are not", () => {
  expect(rules(`SAPISID=${"Ab".repeat(10)}/x`)).toEqual(["youtube-cookie"]); // pii-screen: allow
  expect(rules(".youtube.com\tTRUE\t/\tTRUE\t0\tPREF\tx")).toEqual(["netscape-cookie-line"]); // pii-screen: allow
  expect(rules("strip SAPISID before logging")).toEqual([]); // pii-screen: allow
});

test("the allow mark skips a line, and findings never echo the whole value", () => {
  expect(rules(`${home("Users", "alice")} # pii-screen: allow`)).toEqual([]); // pii-screen: allow
  const f = screenText("x", `contact ${mail("alice.longname", "corp.io")}`)[0]; // pii-screen: allow
  expect(f?.excerpt).not.toContain("longname");
});

test("binaries are screened through their printable runs", () => {
  const b = new Uint8Array([0, 1, ...new TextEncoder().encode(`${home("Users", "carol")}/src/main.rs`), 0, 2]); // pii-screen: allow
  expect(rules(printableRuns(b))).toEqual(["home-folder"]); // pii-screen: allow
});

test("default-deny: allowlisted paths pass, personal settings never do", () => {
  expect(judge("crates/player/src/main.rs").ok).toBe(true);
  expect(judge("examples/settings/player.toml").ok).toBe(true);
  expect(judge("examples/settings/player.local.toml").ok).toBe(false);
  expect(judge("examples/settings/hosts/laptop.toml").ok).toBe(false);
  expect(judge("cookies.txt").ok).toBe(false);
  expect(judge("random.bin").ok).toBe(false);
  expect(globToRegExp("docs/**/*.md").test("docs/a.md")).toBe(true);
  expect(globToRegExp("docs/**/*.md").test("docs/x/y/a.md")).toBe(true);
});
