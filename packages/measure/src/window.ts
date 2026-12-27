// What the window tests share beside drive.ts: reading the window and the table, waiting, and counting what failed.
import type { start } from "./drive.ts";
import { sleep } from "./drive.ts";

export interface Views {
  controls: { class: string; title: string; value: string; x: number; y: number; w: number; h: number }[];
  columns: { title: string; x: number; w: number; arrow: string }[];
  rows: number;
  header_y: number;
  row0_y: number;
  row_h: number;
  sheet: boolean;
}
export interface Table {
  list: { list: string } | null;
  columns: { field: string; width?: number }[];
  sort: { field: string; descending: boolean }[];
  filter: string;
  selected: string[];
  summary: { loaded: number; shown: number };
  window: { summary: string; filter_notice: string; details: string; paging: string; more: boolean };
}
export type App = Awaited<ReturnType<typeof start>>;
export const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

let failed = 0;
export const check = (what: string, ok: boolean, got?: unknown) => {
  if (!ok) failed++;
  console.log(`${ok ? "ok  " : "FAIL"} ${what}${ok ? "" : `: ${JSON.stringify(got)}`}`);
};
export const until = async (what: string, f: () => Promise<boolean>, secs = 15) => {
  for (let i = 0; i < secs * 5; i++) {
    if (await f()) return;
    await sleep(0.2);
  }
  check(`${what} (waited ${secs} s)`, false);
};
export const finish = (): never => {
  console.log(failed ? `${failed} checks failed` : "all checks passed");
  process.exit(failed ? 1 : 0);
};

/** `app` is asked for each time: a test may quit the app and open it again. */
export const tools = (app: () => App) => {
  const views = async () => (await app().drive("views")) as unknown as Views;
  const table = async (...a: string[]) => (await app().cli("table", ...a)) as unknown as Table;
  const button = async (title: string) => (await views()).controls.find((c) => c.title === title);
  const press = async (title: string) => {
    const b = await button(title);
    if (!b) return check(`a button ${title}`, false);
    await app().drive(`click ${b.x + b.w / 2} ${b.y + b.h / 2}`);
  };
  const said = async (text: string) => (await views()).controls.some((c) => c.value.includes(text));
  const header = async (title: string) => {
    const v = await views();
    const c = v.columns.find((x) => x.title.startsWith(title));
    if (!c) return check(`a column ${title}`, false);
    await app().drive(`click ${c.x + 14} ${v.header_y}`);
  };
  const row = async (n: number, count = 1) => {
    const v = await views();
    await app().drive(`click 200 ${v.row0_y + n * v.row_h} - ${count}`);
  };
  const ids = async () =>
    ((await app().cli("rows", "--fields", "id", "--limit", "500")).rows as { id: string }[]).map((r) => r.id);
  return { views, table, button, press, said, header, row, ids };
};
