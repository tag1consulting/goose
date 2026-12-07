// A static file server for a built Goose Book, on a free loopback port.
//
// It serves only regular files whose real path, after following any symlink,
// lies inside the Book folder. Anything else gets an HTTP error and the server
// keeps running: a malformed path is 400, a path outside the Book, a missing
// file or a folder is 404, and a file that fails while it is read is 500.
import fs from "node:fs";
import http from "node:http";
import path from "node:path";

const TYPES = { ".html": "text/html", ".css": "text/css", ".js": "text/javascript", ".svg": "image/svg+xml", ".png": "image/png", ".jpg": "image/jpeg", ".woff": "font/woff", ".woff2": "font/woff2", ".json": "application/json", ".txt": "text/plain" };

// The real path of the file a request path names, or null when it is not a
// regular file inside root (itself a real path).
export function resolveInside(root, pathname) {
  let file;
  try {
    file = fs.realpathSync(path.join(root, pathname));
  } catch {
    return null;
  }
  const rel = path.relative(root, file);
  if (rel === "" || rel.startsWith("..") || path.isAbsolute(rel)) return null;
  try {
    return fs.statSync(file).isFile() ? file : null;
  } catch {
    return null;
  }
}

// Starts the server; resolves to { server, base }, base being its http URL.
export async function serveBook(dir) {
  const root = fs.realpathSync(dir);
  const server = http.createServer((req, res) => {
    const fail = (code) => {
      if (!res.headersSent) res.writeHead(code);
      res.end();
    };
    let p;
    try {
      p = decodeURIComponent(new URL(req.url, "http://x").pathname);
    } catch {
      fail(400);
      return;
    }
    if (p.endsWith("/")) p += "index.html";
    const file = resolveInside(root, p);
    if (!file) {
      fail(404);
      return;
    }
    const stream = fs.createReadStream(file);
    stream.on("error", () => {
      if (res.headersSent) res.destroy();
      else fail(500);
    });
    stream.once("open", () => {
      res.writeHead(200, { "Content-Type": TYPES[path.extname(file)] || "application/octet-stream" });
      stream.pipe(res);
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return { server, base: `http://127.0.0.1:${server.address().port}` };
}
