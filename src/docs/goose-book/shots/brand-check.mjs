#!/usr/bin/env node
// Checks the Goose lockup in a built Goose Book, in Chromium, in both themes:
// the hero and the sidebar lockups are links to the top of the home page,
// named "Goose, a Tag1 Innovation, home", never clipped, with the TAG1 mark at
// least 75px wide whenever the whole lockup shows (the sidebar shows the word
// mark alone where that does not fit); docs pages end on the credit line, not
// on a lockup; the hero's Get started button is in the first screen on a
// laptop; the home page has one URL; the hero prints with the print padding
// and the light lockup; and the favicon and social preview load. Every brand
// image must also decode, not only be named in the markup or the CSS.
//
// usage: node brand-check.mjs [BOOK_DIR]   (default ../book, what `mdbook build` writes)
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { chromium } from "playwright";
import { serveBook } from "./serve.mjs";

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
const MIN_LW = MIN_MARK / MARK;                 // the file width that draws the mark at 75px

const { server, base: BASE } = await serveBook(ROOT);

const failures = [];
let checks = 0;
function check(ok, what) {
  checks++;
  if (!ok) failures.push(what);
}

const browser = await chromium.launch();

// Measures a lockup link: the link box shows the artwork (or the word mark
// alone), cut from an image of the whole file drawn --lw wide.
async function measure(page, selector) {
  return page.evaluate((selector) => {
    const a = document.querySelector(selector);
    if (!a) return null;
    const img = a.querySelector("img");
    const col = a.parentElement;
    const cs = getComputedStyle(col);
    const r = a.getBoundingClientRect();
    return {
      tag: a.tagName,
      href: a.href,
      name: img?.alt,
      display: getComputedStyle(a).display,
      width: r.width,
      height: r.height,
      size: img ? img.getBoundingClientRect().width : 0,
      room: col.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight),
      cursor: getComputedStyle(a).cursor,
    };
  }, selector);
}

// The whole lockup where its artwork fits the column, the word mark alone only where it does not
function verify(label, m, { wordAllowed = false, href = `${BASE}/` } = {}) {
  check(m, `${label}: no lockup link`);
  if (!m) return;
  check(m.tag === "A", `${label}: the lockup is a ${m.tag}, not a link`);
  check(m.href === href, `${label}: links to ${m.href}, not the top of the home page`);
  check(m.name === "Goose, a Tag1 Innovation, home", `${label}: named "${m.name}"`);
  check(m.cursor === "pointer", `${label}: cursor ${m.cursor}`);
  check(m.display !== "none", `${label}: not shown`);
  if (m.display === "none") return;
  const full = Math.abs(m.height - m.size * ART_H) < 1;
  const word = Math.abs(m.height - m.size * WORD_H) < 1;
  const fits = m.room >= MIN_LW * ART_W - 0.05;
  if (fits) check(full, `${label}: the whole lockup fits its ${m.room}px column but does not show`);
  check(full || (wordAllowed && word), `${label}: neither the whole lockup${wordAllowed ? " nor the word mark" : ""} (height ${m.height}, image ${m.size})`);
  check(m.width >= m.size * ART_W - 0.5, `${label}: artwork clipped (box ${m.width}px, artwork ${(m.size * ART_W).toFixed(1)}px)`);
  check(m.width <= m.room + 0.5, `${label}: wider than its column (${m.width}px in ${m.room}px)`);
  if (full) check(m.size * MARK >= MIN_MARK - 0.05, `${label}: TAG1 mark ${(m.size * MARK).toFixed(1)}px, under ${MIN_MARK}px`);
}

async function open({ theme, w, h, path: p, sidebar, sidebarWidth, media }) {
  const ctx = await browser.newContext({ viewport: { width: w, height: h } });
  await ctx.addInitScript(([t, s]) => {
    localStorage.setItem("mdbook-theme", JSON.stringify(t));
    if (s != null) localStorage.setItem("mdbook-sidebar", s ? "visible" : "hidden");
  }, [theme, sidebar]);
  const page = await ctx.newPage();
  if (media) await page.emulateMedia({ media });
  await page.goto(BASE + p, { waitUntil: "networkidle" });
  await page.evaluate(() => document.fonts.ready);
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
    { w: 1440, h: 900, sidebarWidth: 340 }, { w: 1440, h: 900, sidebarWidth: 335 }, { w: 1440, h: 900, sidebarWidth: 330 }, { w: 1440, h: 900, sidebarWidth: 300 }, { w: 1440, h: 900, sidebarWidth: 200 },
  ]) {
    const { ctx, page } = await open({ theme, ...v, path: "/controller/dashboard.html", sidebar: true });
    verify(`${theme} sidebar at ${v.w}px${v.sidebarWidth ? `, dragged to ${v.sidebarWidth}px` : ""}`, await measure(page, ".sidebar .sidebar-scrollbox > .gb-lockup-link"), { wordAllowed: true });
    // The image the sidebar lockup draws decodes, in each theme
    if (v.w === 1440 && !v.sidebarWidth) {
      const url = await page.evaluate(() => document.querySelector(".sidebar .gb-lockup-link img")?.currentSrc);
      check(url && (await decodes(page, url)).ok, `${theme} sidebar: lockup ${url} does not load`);
    }
    await ctx.close();
  }
  // End of a docs page, from a wide screen to a small phone: the credit line, no lockup
  for (const w of [1440, 390, 320]) {
    const { ctx, page } = await open({ theme, w, h: 800, path: "/controller/dashboard.html" });
    const r = await page.evaluate(() => {
      const main = document.querySelector(".content main");
      const after = getComputedStyle(main, "::after");
      const credit = main.lastElementChild;
      return {
        after: [after.content, after.backgroundImage],
        brandImgs: [...main.querySelectorAll("img")].filter((i) => i.src.includes("/images/brand/")).length,
        credit: credit?.classList.contains("gb-credit") ? credit.textContent : null,
        link: credit?.querySelector("a")?.href,
        height: credit?.getBoundingClientRect().height,
        shown: credit ? credit.checkVisibility({ visibilityProperty: true, opacityProperty: true }) && credit.getBoundingClientRect().height > 0 : false,
        // Lines the credit's text takes: the distinct tops of its text boxes
        lines: credit ? (() => { const range = document.createRange(); range.selectNodeContents(credit); return new Set([...range.getClientRects()].filter((r) => r.width > 0).map((r) => Math.round(r.top))).size; })() : 0,
      };
    });
    check((r.after[0] === "none" || r.after[0] === "normal") && r.after[1] === "none", `${theme} page end at ${w}px: main::after still draws ${r.after.join(" ")}`);
    check(r.brandImgs === 0, `${theme} page end at ${w}px: ${r.brandImgs} lockup images in the page`);
    check(r.credit === "Goose, a Tag1 Innovation", `${theme} page end at ${w}px: credit line is ${JSON.stringify(r.credit)}`);
    check(r.link === "https://www.tag1.com/", `${theme} page end at ${w}px: Tag1 links to ${r.link}`);
    check(r.shown, `${theme} page end at ${w}px: credit line is not shown`);
    check(r.lines === 1, `${theme} page end at ${w}px: credit takes ${r.lines} lines, not 1`);
    check(r.height < 60, `${theme} page end at ${w}px: credit line ${r.height}px high`);
    await ctx.close();
  }
  // Title page hero: the lockup links home at every width, the word mark alone where the column is
  // too narrow for the whole lockup; and Get started is in the first screen on a laptop. The home
  // page hides the sidebar, so a sidebar left open on a docs page must not push the button down.
  for (const v of [
    { w: 1440, h: 900, fold: true }, { w: 1280, h: 800, fold: true }, { w: 1440, h: 900, sidebar: true, fold: true }, { w: 1280, h: 800, sidebar: true, fold: true },
    { w: 960, h: 800 }, { w: 390, h: 844 }, { w: 360, h: 740 }, { w: 320, h: 640 },
  ]) {
    const { ctx, page } = await open({ theme, w: v.w, h: v.h, path: "/", sidebar: v.sidebar ? true : false });
    const label = `${theme} title page at ${v.w}x${v.h}${v.sidebar ? ", sidebar left open" : ""}`;
    const m = await measure(page, ".gb-hero .gb-lockup-link");
    verify(`${label}, hero`, m, { wordAllowed: true });
    // The image the hero lockup draws decodes
    if (theme === "light" && v.w === 1440 && !v.sidebar) {
      const url = await page.evaluate(() => document.querySelector(".gb-hero .gb-lockup img")?.currentSrc);
      check(url && (await decodes(page, url)).ok, `title page: hero lockup ${url} does not load`);
    }
    if (m) {
      const edge = await page.evaluate(() => { const r = document.querySelector(".gb-hero .gb-lockup-link").getBoundingClientRect(); return { right: r.right + 6, vw: document.documentElement.clientWidth }; });
      check(edge.right <= edge.vw, `${label}: hero lockup and its focus ring end at ${edge.right}px, past the ${edge.vw}px screen`);
    }
    if (v.fold) {
      const b = await page.evaluate(() => {
        const btn = document.querySelector(".gb-hero .gb-btn");
        const r = btn.getBoundingClientRect();
        return { top: r.top, bottom: r.bottom, width: r.width, vh: innerHeight, visible: btn.checkVisibility({ visibilityProperty: true, opacityProperty: true }) };
      });
      check(b.visible && b.width > 0 && b.bottom > b.top, `${label}: Get started is not shown`);
      check(b.top >= 0 && b.bottom <= b.vh, `${label}: Get started at ${b.top}px to ${b.bottom}px, not in the first ${b.vh}px`);
    }
    await ctx.close();
  }
}

// Accessible names: on a docs page the sidebar lockup is a link named for home
{
  const { ctx, page } = await open({ theme: "light", w: 1440, h: 900, path: "/controller/dashboard.html" });
  const link = page.getByRole("link", { name: "Goose, a Tag1 Innovation, home", exact: true });
  check(await link.count() === 1, `docs page: ${await link.count()} links named "Goose, a Tag1 Innovation, home", not 1`);
  // The home page has one URL: no link on the page leads to index.html
  const toIndex = await page.evaluate((index) => [...document.querySelectorAll("a")].filter((a) => {
    const u = new URL(a.href);
    return u.origin + u.pathname === index;
  }).map((a) => a.textContent.trim() || a.getAttribute("aria-label")), `${BASE}/index.html`);
  check(toIndex.length === 0, `docs page: links to index.html, not the root: ${toIndex.join(", ")}`);
  // Keyboard: Tab from the top of the page reaches it first, with a visible focus ring, and Enter goes home
  await page.keyboard.press("Tab");
  const f = await page.evaluate(() => {
    const a = document.activeElement;
    const cs = getComputedStyle(a);
    return { cls: a.className, outline: `${cs.outlineStyle} ${cs.outlineWidth}` };
  });
  check(f.cls.includes("gb-lockup-link"), `docs page: the first Tab reaches ${f.cls || "an unnamed element"}, not the sidebar lockup`);
  check(f.outline.startsWith("solid") && parseFloat(f.outline.split(" ")[1]) >= 2, `docs page: sidebar lockup focus ring is ${f.outline}`);
  if (f.cls.includes("gb-lockup-link")) {
    await Promise.all([page.waitForURL(`${BASE}/`), page.keyboard.press("Enter")]);
    check(await page.evaluate(() => scrollY) === 0, "docs page: Enter on the sidebar lockup does not land at the top of the home page");
  }
  await ctx.close();
}

// One URL for the home page: index.html is canonical at the root, and title-page.html redirects there
{
  const index = fs.readFileSync(path.join(ROOT, "index.html"), "utf8");
  const canon = [...index.matchAll(/<link rel="canonical" href="([^"]*)">/g)].map((m) => m[1]);
  check(canon.length === 1 && canon[0] === "https://www.goose.rs/", `index.html canonical: ${JSON.stringify(canon)}`);
  const old = path.join(ROOT, "title-page.html");
  const redirect = fs.existsSync(old) && fs.readFileSync(old, "utf8");
  check(redirect && /http-equiv="refresh" content="0; URL=\/"/.test(redirect), "title-page.html does not redirect to /");
  const oldCanon = redirect ? [...redirect.matchAll(/rel="canonical" href="([^"]*)"/g)].map((m) => m[1]) : [];
  check(oldCanon.every((c) => c === "/" || c === "https://www.goose.rs/"), `title-page.html canonical points elsewhere: ${oldCanon}`);
}

// Print: the title page hero keeps the print padding, prints the light lockup
// and no URL after it, on a wide page and on an A5 page (559px), where the
// narrow screen rules also match
for (const w of [900, 559]) {
  const { ctx, page } = await open({ theme: "navy", w, h: 1200, path: "/", media: "print" });
  const r = await page.evaluate(() => {
    const hero = getComputedStyle(document.querySelector(".gb-hero"));
    const band = getComputedStyle(document.querySelector(".gb-band:not(.gb-hero)"));
    return {
      hero: [hero.paddingTop, hero.paddingBottom],
      band: [band.paddingTop, band.paddingBottom],
      img: getComputedStyle(document.querySelector(".gb-lockup img")).content,
      after: document.querySelector(".gb-hero .gb-lockup-link") ? getComputedStyle(document.querySelector(".gb-hero .gb-lockup-link"), "::after").content : "no lockup link",
    };
  });
  check(r.hero[0] === r.band[0] && r.hero[1] === r.band[1], `print at ${w}px: hero padding ${r.hero.join(" ")}, other bands ${r.band.join(" ")}`);
  check(r.img.includes("Goose_Light_RGB.svg"), `print at ${w}px: hero lockup is not the light colorway (${r.img})`);
  check(r.after === "none" || r.after === "normal", `print at ${w}px: hero lockup link prints ${r.after} after it`);
  await ctx.close();
}

// Decodes an image in the page: the lockups and the social preview must load, not only be named
async function decodes(page, url) {
  return page.evaluate(async (url) => {
    const img = new Image();
    img.src = url;
    try {
      await img.decode();
    } catch {
      return { ok: false };
    }
    return { ok: img.naturalWidth > 0 && img.naturalHeight > 0, w: img.naturalWidth, h: img.naturalHeight };
  }, url);
}

// Read from disk: both lockups open index.html, not the folder
{
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  await ctx.addInitScript(() => localStorage.setItem("mdbook-sidebar", "visible"));
  const page = await ctx.newPage();
  const home = pathToFileURL(path.join(ROOT, "index.html")).href;
  await page.goto(home, { waitUntil: "load" });
  const hero = await page.evaluate(() => document.querySelector(".gb-hero .gb-lockup-link")?.href);
  check(hero === home, `file: hero lockup links to ${hero}, not ${home}`);
  await page.goto(pathToFileURL(path.join(ROOT, "controller/dashboard.html")).href, { waitUntil: "load" });
  const side = await page.evaluate(() => document.querySelector(".sidebar .gb-lockup-link")?.href);
  check(side === home, `file: sidebar lockup links to ${side}, not ${home}`);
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
    // Served from this build, decoded by Chromium: a truncated or corrupt file fails
    const m = await decodes(page, BASE + og);
    check(m.ok && m.w === 1200 && m.h === 630, `og:image does not decode as a 1200x630 image (${m.ok ? `${m.w}x${m.h}` : "no image"})`);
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
