// Tests for serve.mjs: npm test (node --test).
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { serveBook } from "./serve.mjs";

let tmp, server, base;

before(async () => {
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), "goose-book-serve-"));
  const book = path.join(tmp, "book");
  fs.mkdirSync(path.join(book, "controller"), { recursive: true });
  fs.writeFileSync(path.join(book, "index.html"), "<p>book</p>");
  fs.writeFileSync(path.join(book, "controller", "index.html"), "<p>controller</p>");
  // A sibling whose name starts with the Book folder's name, and a file outside both
  fs.mkdirSync(path.join(tmp, "book-private"));
  fs.writeFileSync(path.join(tmp, "book-private", "secret.txt"), "secret");
  fs.writeFileSync(path.join(tmp, "outside.txt"), "outside");
  fs.symlinkSync(path.join(tmp, "outside.txt"), path.join(book, "link.txt"));
  ({ server, base } = await serveBook(book));
});

after(() => {
  server.close();
  fs.rmSync(tmp, { recursive: true, force: true });
});

// A raw request, so ".." and bad escapes reach the server as written
function get(rawPath) {
  return new Promise((resolve, reject) => {
    const { hostname, port } = new URL(base);
    http.get({ hostname, port, path: rawPath }, (res) => {
      let body = "";
      res.on("data", (c) => (body += c));
      res.on("end", () => resolve({ status: res.statusCode, body }));
    }).on("error", reject);
  });
}

test("serves files in the Book", async () => {
  assert.deepEqual(await get("/"), { status: 200, body: "<p>book</p>" });
  assert.deepEqual(await get("/controller/"), { status: 200, body: "<p>controller</p>" });
});

test("refuses a sibling folder that shares the Book folder's name prefix", async () => {
  assert.equal((await get("/../book-private/secret.txt")).status, 404);
  assert.equal((await get("/%2e%2e/book-private/secret.txt")).status, 404);
  // An escaped slash is not a path separator to the URL parser, only once decoded
  assert.equal((await get("/..%2fbook-private/secret.txt")).status, 404);
});

test("refuses a symlink that leads out of the Book", async () => {
  assert.equal((await get("/link.txt")).status, 404);
});

test("answers a malformed path or a folder with an error and keeps serving", async () => {
  assert.equal((await get("/%E0%A4%A")).status, 400);
  assert.equal((await get("/controller")).status, 404);
  assert.equal((await get("/missing.html")).status, 404);
  assert.deepEqual(await get("/"), { status: 200, body: "<p>book</p>" });
});
