// A server for two-address tests: files with ranges, at a limited speed and with a delay before the first byte, as a
// line to YouTube has. It counts requests, and can refuse. Plain sockets, so a client that stops reading stops it.
import { closeSync, existsSync, openSync, readSync, statSync } from "node:fs";
import { createServer, type Socket } from "node:net";
import { join } from "node:path";

export interface Asked {
  file: string;
  from: number;
  at: number;
}

/** `cut`: the line breaks after so many bytes of this answer (0: it does not). */
export async function serve(
  dir: string,
  rate: () => number,
  delayMs: number,
  refuses: (file: string) => boolean,
  cut: (file: string) => number = () => 0,
) {
  const asked: Asked[] = [];
  const answer = (s: Socket, head: string) => {
    const file = /^GET \/([^ ?]*)/.exec(head)?.[1] ?? "";
    const from = Number(/^range: *bytes=(\d+)-/im.exec(head)?.[1] ?? 0);
    asked.push({ file, from, at: Date.now() });
    if (refuses(file)) return void s.end("HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    const path = join(dir, file);
    if (!existsSync(path))
      return void s.end("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    const breaks = cut(file);
    const size = statSync(path).size;
    const fd = openSync(path, "r");
    const type = /webm$/.test(file) ? "video/webm" : "video/mp4";
    let at = from;
    let credit = 0;
    let last = Date.now();
    let open = true;
    s.once("close", () => {
      open = false;
      closeSync(fd);
    });
    const buffer = Buffer.alloc(32768);
    const more = (): void => {
      while (open && at < size) {
        if (breaks && at - from >= breaks) return void setTimeout(() => s.destroy(), 500);
        const now = Date.now();
        credit = Math.min(credit + ((now - last) / 1000) * rate(), rate() / 20); // no burst after a pause
        last = now;
        if (credit < 0) return void setTimeout(more, 4);
        const n = readSync(fd, buffer, 0, buffer.length, at);
        at += n;
        credit -= n;
        if (!s.write(Buffer.from(buffer.subarray(0, n)))) return void s.once("drain", more);
      }
      if (open && at >= size) s.end();
    };
    setTimeout(() => {
      if (!open) return;
      s.write(
        `HTTP/1.1 206 Partial Content\r\naccept-ranges: bytes\r\ncontent-type: ${type}\r\ncontent-length: ${size - from}\r\n` +
          `content-range: bytes ${from}-${size - 1}/${size}\r\nconnection: close\r\n\r\n`,
      );
      more();
    }, delayMs);
  };
  const server = createServer((s) => {
    let head = "";
    s.on("error", () => {});
    s.on("data", (d) => {
      if (head.includes("\r\n\r\n")) return;
      head += d.toString("latin1");
      if (head.includes("\r\n\r\n")) answer(s, head);
    });
  });
  await new Promise<void>((ok) => server.listen(0, "127.0.0.1", ok));
  const port = (server.address() as { port: number }).port;
  return { asked, port, close: () => server.close() };
}
