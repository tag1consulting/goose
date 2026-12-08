# Goose Book screenshots

This folder retakes the Book's screenshots from real load tests. `shots.json` lists every image:
the file it writes, the run it needs, when to take it and what to capture. `shots.mjs` builds
Goose, starts each run, drives the dashboard in Chromium and writes the PNG files into
`../src/`. CI never runs it.

## What it needs

- Rust and Cargo, to build the examples. The rig builds each example once per feature set.
- Node.js 20 or later.
- Chromium for Playwright: `npx playwright install chromium` once, after `npm ci`.
- For the `metrics` run, built with `pdf-reports`: network access, so Goose can download a Chrome
  for Testing headless shell when it finds no Chrome, and so Chrome can load the HTML report's
  graphs from their CDN while it writes the PDF. An installed Chrome, or one named in `CHROME`,
  saves the download.
- Network access for every `report` capture of a graph (`report-rps`, `metrics-html-*`): the
  report loads ECharts from a CDN, and offline the graphs come out blank with no error from the rig.
- The Umami target, a stock Drupal 11.4 site installed with the Umami demo profile and left as
  installed, CSS and JS aggregation on; `examples/umami/README.md` shows one way to install it.
  Warm it before a pass with one unmeasured run of `examples/umami`, as its README says: on a new
  site the first seconds of a run fail while Drupal generates each image derivative (503) and
  creates its cache tables (a rare 500), and a run that should show no errors would be taken
  again. Its admin account must be `admin` with password `P@ssw0rd1234`, the defaults of
  `examples/umami`. Set its address in `GOOSE_SHOTS_UMAMI`.
- For the Examples chapter's shots, four small local targets, each named by an environment
  variable. They are not in this repository; any server that answers the same way will do.
  - `GOOSE_SHOTS_HTTP`, such as `http://127.0.0.1:8080`, for `simple`, `closure` and `basic_auth`:
    pages at `/`, `/about/`, `/about` and `/our-team`; `POST /login` answers 200;
    `/basic-auth/user/passwd` answers 401 unless the request has Basic auth with the user `user`
    and the password `passwd`; `/user-agent`, `/json` and `POST /post` answer 200 with a JSON body.
  - `GOOSE_SHOTS_SESSION`, such as `http://127.0.0.1:8081`, for `session`: `POST /signup` answers
    `{"jwtToken":"goose-example-token"}`, and `/` answers 401 unless the request carries
    `Authorization: Bearer goose-example-token`.
  - `GOOSE_SHOTS_GRAPHQL`, such as `http://127.0.0.1:4400`, for `graphql_loadtest`: `POST /graphql`
    answers each of the example's four operations with a 200 and a JSON `data` body.
  - `GOOSE_SHOTS_TCP`, such as `tcp://127.0.0.1:9000`, for `tcp_loadtest`: a TCP echo server.
    The example reads the port from it.
- The `errors` run sets a wrong admin password on purpose, so each pass makes one failed admin
  login. Drupal blocks the account after 5 failed logins in 6 hours, and a good login clears the
  count; the other runs log in with the right password, so a full pass leaves the count at zero.
  Taking `--only dashboard-errors` 5 times in a row would lock the account.
- No failed requests before a pass. Drupal can serve a cached page that still names a Spanish
  translations file it has since replaced, and every Spanish page then gets a 404 for it. Check
  that `curl -s $GOOSE_SHOTS_UMAMI/es | grep -o 'languages/es_[^"]*'` names a file that answers
  200; if not, rebuild the site's caches (`drush cr`).
- Free ports 5116 (telnet Controller) and 5118 (dashboard), and 5126 and 5128 for the `metrics`
  run, which moves its ports there. The rig refuses to start a run while an HTTP server answers on
  that run's dashboard port.
- `pdftoppm` from Poppler, for the `pdf` capture (`brew install poppler`, `apt install poppler-utils`).
- For the `co-average` run, a local server that stalls a share of requests; see
  [The stall server](#the-stall-server). Name the command that starts it in
  `GOOSE_SHOTS_STALL_SERVER`.
- `oxipng`, optional. When it is installed, every image goes through `oxipng -o 4`.

## Running it

From this folder:

```bash
npm ci
npx playwright install chromium
GOOSE_SHOTS_UMAMI=http://umami.example.com \
  GOOSE_SHOTS_HTTP=http://127.0.0.1:8080 GOOSE_SHOTS_SESSION=http://127.0.0.1:8081 \
  GOOSE_SHOTS_GRAPHQL=http://127.0.0.1:4400 GOOSE_SHOTS_TCP=tcp://127.0.0.1:9000 \
  GOOSE_SHOTS_STALL_SERVER="node /path/to/stall-server.mjs" node shots.mjs
```

The rig stops before the first run if any selected run's target or env variable is not set.

That builds Goose, runs every run in `shots.json` one after another, and writes every image. A
pass takes as long as its runs, most of it waiting for runs to reach the times the shots need: each
run lasts until its last shot's or event's `at`, after any preludes, plus the stop.
The seven Examples runs alone take about 15 minutes, the `metrics` and `co-average` runs about 8
more, and two to three more for each run taken again.
The rig's log prints its times in UTC; run folders and file times are local.

To take some shots only, name them:

```bash
GOOSE_SHOTS_UMAMI=http://umami.example.com node shots.mjs --only dashboard-hero,dashboard-rps
```

The coordinated omission shots need only the stall server, not the Umami site:

```bash
GOOSE_SHOTS_STALL_SERVER="node /path/to/stall-server.mjs" node shots.mjs \
  --only co-dashboard,co-dashboard-whole-run,co-html-requests,co-html-percentiles,co-html-events
```

`GOOSE_SHOTS_BEFORE_RUN`, when set, is a shell command the rig runs before each run, such as one
that reopens an ssh tunnel to the target, so no run outlives a connection the network limits.

A run still waits for every event it has, so a later shot takes as long as the run needs to reach
it. Images that one page shows together should come from one run, so the rig warns when `--only`
names some of a run's shots and not the others. `--skip-build` reuses the binaries the last build
copied into `.work/bin`. `--list` lists the shots and exits.

Each run gets a fresh folder, `.work/runs/<run>/`, which holds Goose's log (`goose.log`), its
run folders, and its images in `shots/`, which the rig copies into `../src/` once the run passes
its check; if one image is over its size limit, none of that run's images are copied. When the
last shot of a run is taken, the rig sends Goose Ctrl-C and waits for it to exit, then kills it if
it is still up after 20 seconds.
If the rig itself fails or is interrupted, it kills every Goose process it started.

The rig fails with a list of problems when an image is over 500 KB, or over its shot's `maxKB`. A
run that should show no errors but had failed requests, such as from a dropped connection to the
target, is taken again, up to `attempts` times, and only the attempt kept reports its images'
problems. Each failed attempt's folder is kept as `.work/runs/<run>.attempt-<n>`, so its
`goose.log` says which requests failed, until the next pass of that run. A run that still has
failed requests on its last attempt stays in `.work/runs/<run>`, and the pass stops there.

## Checking the brand

`brand-check.mjs` checks the Goose lockup in a built Book, in Chromium, light and dark. It
fails, naming each problem, when:

- the title page hero or the sidebar lockup is not a link to the top of the home page named
  "Goose, a Tag1 Innovation, home", with a pointer cursor, at the sizes it measures: the sidebar
  at 1440px, 390px and 320px wide and dragged to 340px, 335px, 330px, 300px and 200px on a
  1440px screen, the hero at 1440x900, 1280x800, 960px, 390px, 360px and 320px (widths in
  between are not checked);
- a lockup or word mark is clipped, or wider than its column;
- the whole lockup shows with its TAG1 mark under 75px wide (the word mark alone should show
  there instead), or the word mark shows alone where the whole lockup fits;
- the hero lockup or its focus ring runs past the edge of the screen;
- a lockup the sidebar or the title page hero draws does not load;
- a lockup opened from disk (`file://`) leads to the Book's folder rather than its `index.html`;
- a docs page still ends on a lockup, or does not end on the credit line, "Goose, a Tag1
  Innovation", shown on one line, with Tag1 linking to tag1.com, at 1440px, 390px and 320px;
- the hero's Get started button is hidden, or not wholly in the first screen at 1440x900 or
  1280x800, with the sidebar closed or left open (the home page hides the sidebar);
- Tab from the top of a docs page does not reach the sidebar lockup first, with a focus ring, or
  Enter there does not land at the top of the home page;
- a docs page links to the Book's own `index.html` rather than the site root, `index.html` does
  not carry exactly one canonical link, to `https://www.goose.rs/`, or `title-page.html` does not
  redirect to `/`;
- the title page hero prints with more padding than the other bands, on a 900px page or an
  A5 (559px) one, prints the dark lockup, or prints a URL after the lockup;
- the favicon does not load, or the social preview in the build does not decode as a 1200x630
  image.

Run it after any change to `theme/custom.css`, `theme/head.hbs`, the title page hero or
`src/images/brand/`:

```bash
mdbook build                       # in src/docs/goose-book, writes book/
cd shots && npm ci && npx playwright install chromium
npm run brand-check                # or: node brand-check.mjs <built book folder>
```

It serves the Book from `serve.mjs`, which serves only regular files inside the Book folder;
`npm test` runs that server's tests.

CI does not run it.

## The manifest

```json
{
  "defaults": { "viewport": { "width": 1440, "height": 900 }, "scale": 2, "colorScheme": "light", "locale": "en-US" },
  "runs": { "<run>": { ... } },
  "shots": [ { ... } ]
}
```

`timezone` may be added to `defaults`; without it the browser uses the machine's time zone, as Goose does when it names run folders, so the Runs panel's Started column agrees with the folder names.

A run:

| Field | Meaning |
|-------|---------|
| `example` | The example to build and run, such as `umami` |
| `features` | Cargo features to build it with, such as `["dashboard"]` |
| `target` | The host to load test, passed as `-H`. `${NAME}` is read from the environment, and the rig stops when it is not set |
| `flags` | The rest of the command line |
| `env` | Environment variables for the run |
| `dashboard` | The dashboard's address, `http://127.0.0.1:5118` by default |
| `token` | The dashboard token, when the flags set one |
| `prelude` | Runs to finish first in the same folder, each a list of flags, so that the Runs panel has earlier runs to list |
| `events` | Actions at set times that take no image, each `{ "name", "at", "actions" }` |
| `allowFailures` | `true` when the run's images are about errors. Otherwise, a run with any failed request is taken again, its images with it |
| `attempts` | How many times to take a run before giving up, 3 by default |
| `server` | A load target the rig starts before the run and stops after it: `command` (with `${NAME}` read from the environment), `args`, and `ready`, an address that answers once the server is up |

A shot:

| Field | Meaning |
|-------|---------|
| `name` | The name `--only` takes |
| `output` | The image, relative to `src/docs/goose-book/src/` |
| `run` | The run it needs |
| `at` | Seconds after the run's Goose process started. The shot waits until then, and every element and band shot waits until the element it captures holds data, and a viewport or page shot until its `ready` element does; a `report` shot waits 2 seconds after the page loads, and a `pdf` shot does not wait |
| `viewport` | The viewport for this shot, when not the default |
| `actions` | What to do in the page before capturing |
| `settle` | Seconds to wait after the actions |
| `capture` | What to capture |
| `maxKB` | A lower limit than 500 KB for this image, in KB; a thumbnail sets 100 |

A capture is one of:

- `{ "type": "element", "selector": "#errors" }`: one element. `pad` adds a margin, and `width` and
  `height` cut it to at most that many CSS pixels from the top left corner of the padded box.
  `right` and `bottom`, each a selector, end the cut at that element's right or bottom edge,
  such as a table column's header cell (`#requests-table th:nth-child(7)`) or a row, so a cut
  never splits a column or a row however wide the data is. They set that edge, with no `pad`
  beyond it, when it falls inside the box.
- `{ "type": "band", "from": "#a", "to": "#b" }`: the box around two elements. It takes `width`,
  `height`, `right`, `bottom` and `pad` as `element` does.
- `{ "type": "viewport", "column": "#kpis", "pad": 16 }`: the first screen, cut to the left and
  right edges of the `column` element. Without `column`, the whole first screen.
- `{ "type": "page" }`: the whole page.
- `{ "type": "report", "file": "report.html", "selector": "#graphs" }`: a report from the
  newest of the run's run folders that holds `file`, or from the run's own folder when none holds
  it (a `--report-file` path without a folder), opened in the browser; the whole page without
  `selector`. `selector` may be a list, to capture the box around them all. With `selector` it
  takes `width`, `height`, `right`, `bottom` and `pad` as `element` does.
- `{ "type": "pdf", "file": "report.pdf", "dpi": 150, "height": 1500 }`: the top of a PDF report,
  found as for `report`, drawn by `pdftoppm` at `dpi` and cut to `height` pixels (and, with `height`,
  to `width` pixels when given).

`element`, `band` and `report` also take `rows`: the image then ends under that many table rows,
after the header row, of the last element named.

A cut made from element boxes, by `band`, by `report` with `selector`, and by `element` with any
of `width`, `height`, `right`, `bottom` or a non-zero `pad`, is snapped inward to whole device
pixels, so it never takes a pixel from beyond the cut's rectangle (the boxes plus `pad`) and loses
at most one device pixel of its own edge. Other captures, a `viewport` `column` cut among them,
are not snapped.

`viewport` and `page` take `ready`, a selector to wait for, and `element` waits on its own
selector; all three take `text`, a regular expression that element's text must match before the
capture. An element is not ready while its text says
`No data yet`, `No reports yet` or `connecting`.

An action is `{ "do": ... }` with one of:

| `do` | Fields | What it does |
|------|--------|--------------|
| `click` | `selector` | Clicks it |
| `fill` | `selector`, `value` | Types the value into a field |
| `select` | `selector`, `value` | Picks the option with that value or that label |
| `check` | `selector` | Checks a checkbox |
| `open` | `selector` | Opens a `<details>` element, if closed |
| `scroll` | `selector` | Scrolls it into view |
| `wait` | `seconds` | Waits |
| `waitFor` | `selector`, `text`, `timeout` | Waits until the element holds data and its text matches |
| `api` | `method`, `path`, `body` | Sends a request to the dashboard, with the run's token |
| `telnet` | `command`, `port` | Sends one command to the telnet Controller |

Shots and events run in the order of `at`, so a later shot sees what an earlier action did.

## The stall server

The `co-average` run measures coordinated omission against a server that stalls every `--every`th
request for `--stall-ms` milliseconds and answers the others after a random delay from `--min-ms`
to `--max-ms` milliseconds. It is not in this repository; any server that takes these options and
answers `GET /stats`, the run's `ready` address, with 200 will do. The run starts it as:

```text
$GOOSE_SHOTS_STALL_SERVER --port 18900 --every 1000 --stall-ms 1000 --min-ms 5 --max-ms 15
```

It must answer every request with `200`, with a JSON body for a `POST` (the run uses
`examples/graphql_loadtest`), and count requests across all connections, so that one request
in 1,000 stalls whatever the number of users.

## Adding a shot

1. Pick the run it needs, or add one to `runs`. Shots that can share a run should: every run costs
   its full length.
2. Add the shot with a time at least 90 seconds into the run, so the panels hold data.
3. Take it alone with `--only <name>`, and look at it at the Book's column width, about 750
   pixels.
4. Reference it from the Book page with alt text that says what it shows and a one sentence
   caption.
