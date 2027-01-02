// A server for two-address tests: files with ranges, at a limited speed and with a delay before the first byte, as a
// line to YouTube has. It counts requests, and can refuse. With `paced` it sends like YouTube (measured 2027-01-02,
// docs/jumps.md): a request for more than 10 MB gets twice the pace of playback, a smaller one all the line has. Plain
// sockets, so a client that stops reading stops it. A connection is used again for the next request.
import { closeSync, existsSync, openSync, readSync, statSync } from "node:fs";
import { createServer, type Socket } from "node:net";
import { join } from "node:path";

export interface Asked {
  file: string;
  from: number;
  /** The first byte not asked for; the file's size when the request is open. */
  to: number;
  at: number;
  /** Bytes sent for it so far. */
  sent: number;
}

const PART = 10 << 20;

/**
 * `cut`: the line breaks after so many bytes of this answer (0: it does not). `paced`: bytes a second of playback of a
 * file, to send at YouTube's pace.
 */
export async function serve(
  dir: string,
  rate: (file: string) => number,
  delayMs: number,
  refuses: (file: string) => boolean,
  cut: (file: string) => number = () => 0,
  paced?: (file: string) => number,
) {
  const asked: Asked[] = [];
  let connections = 0;
  const answer = (s: Socket, head: string, done: () => void) => {
    const file = /^GET \/([^ ?]*)/.exec(head)?.[1] ?? "";
    const range = /^range: *bytes=(\d+)-(\d*)/im.exec(head);
    const from = Number(range?.[1] ?? 0);
    const one: Asked = { file, from, to: Number(range?.[2] || -1) + 1, at: Date.now(), sent: 0 };
    asked.push(one);
    if (refuses(file)) return void s.end("HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    const path = join(dir, file);
    if (!existsSync(path))
      return void s.end("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    const breaks = cut(file);
    const size = statSync(path).size;
    const to = one.to > 0 ? Math.min(one.to, size) : size;
    one.to = to;
    const slow = paced && to - from > PART ? 2 * paced(file) : Number.POSITIVE_INFINITY;
    const pace = () => Math.min(rate(file), slow);
    const fd = openSync(path, "r");
    const type = /webm$/.test(file) ? "video/webm" : "video/mp4";
    let at = from;
    let credit = 0;
    let last = Date.now();
    let open = true;
    const over = () => {
      if (!open) return;
      open = false;
      closeSync(fd);
    };
    s.once("close", over);
    const buffer = Buffer.alloc(32768);
    const more = (): void => {
      while (open && at < to) {
        if (breaks && at - from >= breaks) return void setTimeout(() => s.destroy(), 500);
        const now = Date.now();
        credit = Math.min(credit + ((now - last) / 1000) * pace(), pace() / 20); // no burst after a pause
        last = now;
        if (credit < 0) return void setTimeout(more, 4);
        const n = readSync(fd, buffer, 0, Math.min(buffer.length, to - at), at);
        at += n;
        one.sent += n;
        credit -= n;
        if (!s.write(Buffer.from(buffer.subarray(0, n)))) return void s.once("drain", more);
      }
      if (!open) return;
      over();
      s.off("close", over);
      done();
    };
    setTimeout(() => {
      if (!open) return;
      s.write(
        `HTTP/1.1 206 Partial Content\r\naccept-ranges: bytes\r\ncontent-type: ${type}\r\ncontent-length: ${to - from}\r\n` +
          `content-range: bytes ${from}-${to - 1}/${size}\r\nconnection: keep-alive\r\n\r\n`,
      );
      more();
    }, delayMs);
  };
  const server = createServer((s) => {
    let head = "";
    let busy = false;
    connections++;
    const next = () => {
      const end = head.indexOf("\r\n\r\n");
      if (busy || end < 0) return;
      const one = head.slice(0, end + 4);
      head = head.slice(end + 4);
      busy = true;
      answer(s, one, () => {
        busy = false;
        next();
      });
    };
    s.on("error", () => {});
    s.on("data", (d) => {
      head += d.toString("latin1");
      next();
    });
  });
  await new Promise<void>((ok) => server.listen(0, "127.0.0.1", ok));
  const port = (server.address() as { port: number }).port;
  return { asked, port, connections: () => connections, close: () => server.close() };
}
