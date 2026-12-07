#!/usr/bin/env node
// Checks the Goose lockup in a built Goose Book, in Chromium, in both themes:
// the sidebar and the end of each docs page always carry the brand, never
// clipped, with the TAG1 mark at least 75px wide whenever the whole lockup
// shows (the word mark alone where that does not fit); both have an
// accessible name; the title page hero prints with the print padding; and the
// favicon and social preview load.
//
// usage: node brand-check.mjs [BOOK_DIR]   (default ../book, what `mdbook build` writes)
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(process.argv[2] || path.join(HERE, "../book"));
if (!fs.existsSync(path.join(ROOT, "index.html"))) {
  console.error(`no built Book in ${ROOT}: run mdbook build first`);
  process.exit(2);
}

// The lockup file's geometry (viewBox 601.2 x 299), as fractions of its width.
const FILE_W = 601.2;
const MARK = (283.2 - 4.5) * 0.43746 / FILE_W; // the TAG1 mark
const ART_W = (548.22 - 53) / FILE_W;          // the artwork, word mark to endorsement
const ART_H = (246.54 - 50.76) / FILE_W;
const WORD_H = (161.09 - 50.76) / FILE_W;      // the word mark alone
const MIN_MARK = 75;

const TYPES = { ".html": "text/html", ".css": "text/css", ".js": "text/javascript", ".svg": "image/svg+xml", ".png": "image/png", ".jpg": "image/jpeg", ".woff": "font/woff", ".woff2": "font/woff2", ".json": "application/json", ".txt": "text/plain" };
const server = http.createServer((req, res) => {
  let p = decodeURIComponent(new URL(req.url, "http://x").pathname);
  if (p.endsWith("/")) p += "index.html";
  const file = path.join(ROOT, p);
  if (!file.startsWith(ROOT) || !fs.existsSync(file)) { res.writeHead(404); res.end(); return; }
  res.writeHead(200, { "Content-Type": TYPES[path.extname(file)] || "application/octet-stream" });
  fs.createReadStream(file).pipe(res);
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const BASE = `http://127.0.0.1:${server.address().port}`;

const failures = [];
let checks = 0;
function check(ok, what) {
  checks++;
  if (!ok) failures.push(what);
}

const browser = await chromium.launch();

// Measures a lockup drawn as a pseudo-element background.
async function measure(page, selector, pseudo) {
  return page.evaluate(([selector, pseudo]) => {
    const el = document.querySelector(selector);
    const cs = getComputedStyle(el, pseudo);
    const host = getComputedStyle(el);
    const room = el.clientWidth - parseFloat(host.paddingLeft) - parseFloat(host.paddingRight);
    return {
      display: cs.display,
      width: parseFloat(cs.width),
      height: parseFloat(cs.height),
      size: parseFloat(cs.backgroundSize),
      room,
      image: cs.backgroundImage,
    };
  }, [selector, pseudo]);
}

function verify(label, m) {
  check(m.display !== "none", `${label}: no brand shown`);
  if (m.display === "none") return;
  const full = Math.abs(m.height - m.size * ART_H) < 1;
  const word = Math.abs(m.height - m.size * WORD_H) < 1;
  check(full || word, `${label}: neither the whole lockup nor the word mark (height ${m.height}, image ${m.size})`);
  check(m.width >= m.size * ART_W - 0.5, `${label}: artwork clipped (box ${m.width}px, artwork ${(m.size * ART_W).toFixed(1)}px)`);
  check(m.width <= m.room + 0.5, `${label}: wider than its column (${m.width}px in ${m.room}px)`);
  if (full) check(m.height >= m.size * ART_H - 0.05, `${label}: endorsement clipped (box ${m.height}px high, artwork ${(m.size * ART_H).toFixed(2)}px)`);
  if (full) check(m.size * MARK >= MIN_MARK, `${label}: TAG1 mark ${(m.size * MARK).toFixed(1)}px, under ${MIN_MARK}px`);
}

async function open({ theme, w, h, path: p, sidebar, sidebarWidth, media }) {
  const ctx = await browser.newContext({ viewport: { width: w, height: h } });
  await ctx.addInitScript((t) => localStorage.setItem("mdbook-theme", JSON.stringify(t)), theme);
  const page = await ctx.newPage();
  if (media) await page.emulateMedia({ media });
  await page.goto(BASE + p, { waitUntil: "networkidle" });
  if (sidebar && !(await page.evaluate(() => document.documentElement.classList.contains("sidebar-visible")))) {
    await page.click("#mdbook-sidebar-toggle");
    await page.waitForTimeout(500);
  }
  // What dragging the sidebar's resize handle sets
  if (sidebarWidth) await page.evaluate((px) => document.documentElement.style.setProperty("--sidebar-target-width", `${px}px`), sidebarWidth);
  return { ctx, page };
}

for (const theme of ["light", "navy"]) {
  // Sidebar: default desktop width, a phone, a small phone, and dragged narrow on both sides of where the whole lockup stops fitting
  for (const v of [
    { w: 1440, h: 900 }, { w: 390, h: 844 }, { w: 320, h: 640 },
    { w: 1440, h: 900, sidebarWidth: 340 }, { w: 1440, h: 900, sidebarWidth: 337 }, { w: 1440, h: 900, sidebarWidth: 300 }, { w: 1440, h: 900, sidebarWidth: 200 },
  ]) {
    const { ctx, page } = await open({ theme, ...v, path: "/controller/dashboard.html", sidebar: true });
    verify(`${theme} sidebar at ${v.w}px${v.sidebarWidth ? `, dragged to ${v.sidebarWidth}px` : ""}`, await measure(page, ".sidebar .sidebar-scrollbox", "::before"));
    await ctx.close();
  }
  // End of a docs page, from a wide screen to a small phone
  for (const w of [1440, 390, 360, 320]) {
    const { ctx, page } = await open({ theme, w, h: 800, path: "/controller/dashboard.html" });
    const m = await measure(page, ".content main", "::after");
    verify(`${theme} page end at ${w}px`, m);
    const want = theme === "light" ? "Goose_Light_RGB.svg" : "Goose_DarkForkOrange_RGB.svg";
    check(m.image.includes(want), `${theme} page end at ${w}px: ${m.image} is not ${want}`);
    await ctx.close();
  }
}

// Accessible names: the sidebar and page end brands are named in the accessibility tree
{
  const { ctx, page } = await open({ theme: "light", w: 1440, h: 900, path: "/controller/dashboard.html" });
  const cdp = await ctx.newCDPSession(page);
  const { nodes } = await cdp.send("Accessibility.getFullAXTree");
  const names = nodes.filter((n) => !n.ignored).map((n) => n.name?.value || "");
  check(names.filter((n) => n === "Goose, a Tag1 Innovation").length >= 2, `docs page: the sidebar and page end lockups are not both named "Goose, a Tag1 Innovation"`);
  await ctx.close();
}
{
  const { ctx, page } = await open({ theme: "light", w: 1440, h: 900, path: "/" });
  check(await page.locator('.gb-lockup img[alt="Goose, a Tag1 Innovation"]').count() === 1, "title page: hero lockup missing or misnamed");
  await ctx.close();
}

// Print: the title page hero keeps the print padding, and prints the light lockup
{
  const { ctx, page } = await open({ theme: "navy", w: 900, h: 1200, path: "/", media: "print" });
  const r = await page.evaluate(() => {
    const hero = getComputedStyle(document.querySelector(".gb-hero"));
    const band = getComputedStyle(document.querySelector(".gb-band:not(.gb-hero)"));
    return { hero: [hero.paddingTop, hero.paddingBottom], band: [band.paddingTop, band.paddingBottom], img: getComputedStyle(document.querySelector(".gb-lockup img")).content };
  });
  check(r.hero[0] === r.band[0] && r.hero[1] === r.band[1], `print: hero padding ${r.hero.join(" ")}, other bands ${r.band.join(" ")}`);
  check(r.img.includes("Goose_Light_RGB.svg"), `print: hero lockup is not the light colorway (${r.img})`);
  await ctx.close();
}

// Favicon and social preview
{
  const { ctx, page } = await open({ theme: "light", w: 1440, h: 900, path: "/" });
  const head = await page.evaluate(() => ({
    icon: document.querySelector('link[rel="icon"]')?.href,
    og: document.querySelector('meta[property="og:image"]')?.content,
  }));
  check(head.icon && (await fetch(head.icon)).ok, `favicon ${head.icon} does not load`);
  const og = head.og && new URL(head.og).pathname;
  const ogFile = og && path.join(ROOT, og);
  check(ogFile && fs.existsSync(ogFile), `og:image ${head.og} is not in the build`);
  if (ogFile && fs.existsSync(ogFile)) {
    const b = fs.readFileSync(ogFile);
    check(b.readUInt32BE(16) === 1200 && b.readUInt32BE(20) === 630, `og:image is ${b.readUInt32BE(16)}x${b.readUInt32BE(20)}, not 1200x630`);
  }
  await ctx.close();
}

await browser.close();
server.close();
if (failures.length) {
  console.log(`${failures.length} of ${checks} brand checks failed:`);
  for (const f of failures) console.log(`  ${f}`);
  process.exit(1);
}
console.log(`${checks} brand checks passed`);
