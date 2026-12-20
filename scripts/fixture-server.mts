// Serve web/dist with the recorded API fixture (web/src/fixtures/real-rf.ts) instead of a running monitor.
// Used by scripts/screenshots.sh; also handy for UI work without a radio.
// Usage: node scripts/fixture-server.mts <port> [dmr|ysf]   (Node >= 23 strips the types)
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { instances } from "../web/src/fixtures/real-rf.ts";

const port = Number(process.argv[2] ?? 18290);
const which = (process.argv[3] ?? "dmr") as keyof typeof instances;
const api: Record<string, unknown> = instances[which];
if (!api) throw new Error(`unknown instance ${which}`);
const dist = fileURLToPath(new URL("../web/dist/", import.meta.url));
const types: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".css": "text/css",
  ".svg": "image/svg+xml",
};

createServer(async (req, res) => {
  const path = new URL(req.url ?? "/", "http://x").pathname;
  if (path === "/healthz") return void res.end("ok");
  if (path === "/api/v1/events") {
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    const send = () => res.write(`event: status\ndata: ${JSON.stringify(api["/api/v1/status"])}\n\n`);
    send();
    const t = setInterval(send, 1000);
    req.on("close", () => clearInterval(t));
    return undefined;
  }
  if (path in api) {
    res.writeHead(200, { "content-type": "application/json" });
    return void res.end(JSON.stringify(api[path]));
  }
  const file = normalize(join(dist, path === "/" ? "index.html" : path));
  if (!file.startsWith(dist)) return void res.writeHead(403).end();
  try {
    const body = await readFile(file);
    res.writeHead(200, { "content-type": types[extname(file)] ?? "application/octet-stream" });
    return void res.end(body);
  } catch {
    return void res.writeHead(404).end();
  }
}).listen(port, "127.0.0.1", () => console.log(`fixture ${which} on http://127.0.0.1:${port}/`));
