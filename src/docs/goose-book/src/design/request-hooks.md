# Request Hooks

**Decision: build a smaller version in 0.20.** Goose gets two hook points,
`before_send` and `on_response`, behind the experimental `request-hooks`
Cargo feature, which is off by default. An `on_response` hook can ask Goose
for a bounded retry that Goose itself runs and measures. No built in step
of a request becomes a hook. A third hook point, `on_metric`, is sound but
left for later.

The prototype behind `request-hooks` exists so the design can be
tried and its cost measured. It is not a supported API yet: every type in
`goose::goose::hooks` may change without a deprecation cycle.

## The problem

Goose's first requirement is a low cost per request. It has to spend less
CPU making a request than the server under test spends answering it, or it
becomes the bottleneck instead of the measuring stick.

Load test authors ask for the same things over and over, and today each one
means the same code in every transaction function:

- signing a request, or adding authentication to every request;
- correlation and trace headers;
- one response check applied to every request;
- taking a token from one response into the next request;
- recording traffic to a side channel;
- injecting faults.

A hook layer answers all of these at once, but only if it costs nothing
when unused and very little when used. Four rules bound the design:

1. By default, everything a hook does counts in the request's measured time.
2. A hook may change what counts, by retrying or by marking time as hidden,
   but Goose measures that change and reports it. Nothing is silently
   excluded.
3. Performance comes first. A design that costs measurable CPU when no hook
   is registered fails.
4. Goose is before 1.0, so a breaking change in 0.20 is allowed if it is
   worth it, and deferring past 1.0 is an acceptable outcome.

`before_send` and `on_response` serve the first four use cases. Fault
injection is designed but not built (see [Follow ups](#follow-ups)).
Recording traffic to an arbitrary sink needs `on_metric`, which is not in
this design.

## Other tools

| Tool | Hook shape | Time a hook or retry adds |
|---|---|---|
| JMeter | PreProcessor and PostProcessor around a sampler | Excluded by default; one run wide switch includes it |
| Artillery | `beforeRequest` and `afterResponse` | Not documented; no built in retry |
| Locust | `request` event, `measure()` for custom clients | The author decides what to time |
| Gatling | `sign`, `transformResponse`, `tryMax(n)` | Each `tryMax` attempt is its own sample |
| k6 | None; a retry is another call in the script | Each call is its own sample |
| `reqwest-middleware` | Boxed `Middleware::handle` with a `Next` continuation | `reqwest-retry` loops inside one call, so every attempt folds into one sample |

No tool treats a hook's time as free. The closest Rust precedent,
`reqwest-middleware` with `reqwest-retry`, hides retries inside one sample,
which rule 2 forbids, and boxes every call, which rule 3 forbids.

## Design

### Where the hooks sit

`GooseUser::request()` is split into three private methods, with no change
in behavior:

- `prepare_request`: read any unread body an earlier response left, take
  or build the `RequestBuilder`, and name the request.
- `send_request`: wait for the throttle, start the clock, build the
  request, add `Accept-Encoding`, send it, resend once if the server closed
  the connection, and record the response time.
- `finish_request`: wrap the response for unread body tracking, decide
  success or failure, follow `sticky_follow`, run coordinated omission
  mitigation, send the metric, and apply `error_on_fail`.

This split also builds without the feature. Both hooks run inside
`send_request`.

### Hook points

| Point | Kept | Reason |
|---|---|---|
| Before the request is built | No | A transaction function can already change its `GooseRequest` before sending it. |
| `before_send`, after build and before send | Yes | The one place to change every request without touching every transaction: signing, authentication, trace headers. It runs inside the measured time, so rule 1 holds with no extra timer call. |
| Around send, a wrapping continuation | No | Goose could not measure retries the hook runs itself, and a continuation needs a boxed future on every call. |
| `on_response`, after the response or transport error and before success is decided | Yes | Response checks, status based retry, and taking a token into session data. A retry it asks for is run and timed by Goose. |
| Per chunk of the body | No | A call on every chunk of every body costs too much for the few tests that would use it. |
| `on_metric`, after the metric is final | Later | Serves recording traffic to a sink, and adds nothing to measured time. No load test has asked for it yet, and two hook points are less to keep compatible than three. |
| On error, apart from `on_response` | No | `on_response` already receives either the response or the transport error. |

### Dispatch

`GooseUser`, `GooseAttack`, `Scenario` and `Transaction` take no type
parameter, so hooks are closures behind an `Arc`, kept in a `Vec`. This is
the shape `GooseAttack::set_worker_data` already uses.

```rust,ignore
pub type BeforeSendHook = Arc<dyn Fn(&mut HookRequestParts, &mut GooseUser) + Send + Sync>;
pub type OnResponseHook = Arc<
    dyn Fn(Result<&HookResponseParts, &TransportError>, &mut GooseUser) -> ResponseOutcome
        + Send
        + Sync,
>;

pub enum ResponseOutcome {
    Accept,
    Retry { hide_this_attempt: bool },
}
```

A `before_send` hook returns nothing: it changes the request through
`HookRequestParts` or leaves it alone.

`HookRequestParts` gives a hook `headers_mut()`, `method()` and `url()`;
`HookResponseParts` gives `status()`, `headers()` and `url()`. Headers and
method are the `http` crate's types, which reqwest and hyper both use, so
reading or changing a header costs a reference and nothing more. reqwest
keeps a `url::Url`, and turning it into an `http::Uri` is a parse, so
`url()` parses on its first call and caches the result. A hook that only
touches headers never pays for it. `HookRequestParts` still holds the
`reqwest::Request` it borrows; a hook never sees that type, but a client
other than reqwest would need that one internal change.

Each hook takes `&mut GooseUser`, so it can read or write session data,
and can apply itself to one scenario by reading the user's scenario name.

Hooks are registered on the `GooseAttack`, once, and shared by every user
through one `Arc`. Calling a hook needs one `Arc::clone` of the hook set,
since the loop cannot borrow `self.hooks` while it passes `&mut self` to
the hook. That is paid only when a hook is registered. Every user's clone
counts on the same shared reference count, so with many users on many
threads it may contend; no measurement here covers that.

Hooks are synchronous. Every use case above is CPU work. An async
`before_send` shape exists for a hook that must do I/O, such as refreshing
a token: it takes the request's `HeaderMap`, moved out of the request
rather than cloned, and returns it from a boxed future, because a borrow of
the request cannot be held across the `.await`. The boxed future is paid
only by a test that registers one. The
prototype has this shape on `GooseUser` for the benchmark only; there is
no `GooseAttack` method for it yet.

### The zero hook fast path

With the feature off, none of this code is compiled.

With the feature on and no hook registered, each user holds one more
`Arc`, and each request runs four `Vec::is_empty` checks: one pair for the
sync and async `before_send` lists, and two for `on_response`. None
allocates or calls a hook.

### Timing

The clock starts where it does today. `before_send` runs inside it.
`on_response` runs before the response time is recorded, so its work is
counted too; recording after it would break rule 1.

When an `on_response` hook returns `Retry`, Goose:

1. Honors it only for an idempotent method, by the check resend on close
   already uses, unless the hook was registered with
   `RetryPolicy::default().allow_non_idempotent()`. Replaying a `POST` can
   repeat a side effect, and Goose cannot tell whether it did.
2. Honors it only while fewer than `MAX_ATTEMPTS` (3) sends have been made,
   counting the first.
3. Sends a copy of the request as the load test built it, taken before any
   `before_send` hook ran, and runs the `before_send` hooks on that copy.
   Each attempt so runs each hook once: a hook that appends a header or
   signs the request does it once per attempt. A hook can change headers on
   a retry but not the body or URL. A request whose body cannot be cloned,
   such as a stream, is not retried: its `Retry` is refused like any other.
4. Reads the body of the response it replaces to the end, so that
   connection goes back to the pool and the retry can use it, rather than
   holding it while the retry opens another. With `--drop-unread-bodies`
   the body is dropped unread. This reading counts in `response_time`.
5. Times the attempt with its own `Instant` pair. If the hook set
   `hide_this_attempt`, that measured time is added to `hidden_time_us`.
   The hook never supplies a duration, so it cannot report a wrong one.
6. Runs the `on_response` hooks again on the new result.

A refused `Retry` is logged at debug level and treated as `Accept`. The
hooks run in registration order. An honored `Retry` stops the remaining
hooks for that attempt, as its response is replaced; a refused one does
not, so every hook sees the response that ends up final.

Three known gaps. A hook's retry does not get resend on close, so a
connection closed during a retry uses up an attempt. The hidden time
bracket starts after `before_send`, so a hidden retry's `before_send` time
counts in `response_time` but not in `hidden_time_us`. And a retry takes no
throttle slot: with `--throttle-requests`, one slot can admit up to three
sends, as one slot already admits a resend on close. Taking a slot per
retry would put the throttle's wait inside the request's measured time,
which is a choice still to make.

`attempts` is a different number from the run's `resends` total. One hook
attempt can include a resend on close underneath it.

### Visibility

Two fields on `GooseRequestMetric`, with the feature:

- `attempts: u32`, 1 unless a hook's retry was honored.
- `hidden_time_us: u64`, the microseconds of retried attempts a hook marked
  hidden.

**`response_time` is never reduced.** It is always the whole time from the
start to the final response, every attempt and every hook included. A
report can show a figure without the hidden time as
`response_time_micros().saturating_sub(hidden_time_us)`, in microseconds on
both sides; the field a threshold reads keeps its meaning.

Both fields are `#[serde(default)]`, so logs written before them still
parse, and they reach the JSON, raw and pretty request logs already. The
rest is not built:

- **CSV request log**: its header and row macro list fields by hand.
- **Aggregation**: most successful requests are folded into a
  `RequestBatchEntry` and never reach `record_request_metric`, so the batch
  entry needs sums of both fields, merged in `merge_batch_entry`, as well
  as `record_request_metric` for failed and coordinated omission requests.
  A `set_success` or `set_failure` update must not count them twice.
- **Coordinated omission**: its arithmetic is in milliseconds and should
  read `response_time.saturating_sub(hidden_time_us / 1_000)`, so hidden
  retry time does not look like a slow server. The synthetic requests it
  backfills must carry `attempts` 1 and `hidden_time_us` 0.
- **Reports, console tables, the dashboard and Prometheus**: one column or
  line each.
- **Gaggle**: the `RequestPart` wire struct and its merge, with no protocol
  version change.

### Built in steps

None of these change.

| Step | Verdict | Why |
|---|---|---|
| Throttle | Stays inline | Run wide infrastructure, not user logic, and one `bool` check when off. |
| `Accept-Encoding: gzip` | Stays inline | One `bool` check, tied to the response decoder. It fills the header only when absent, so a `before_send` hook composes with it either way. |
| Header copies for the request, debug and error logs | Stays inline | Already skipped when no log needs them. |
| Reading unread bodies | Stays inline | Keeps connections in the pool; a hook order that skipped it would cut throughput without saying why. |
| Resend on close | Stays inline | Depends on `reqwest::Request::try_clone`, and already has its own `resends` count. |

### Fit with `fetch_all` and a non reqwest client

Both hooks work on one request or one response at a time, so a planned
`GooseUser::fetch_all`, sending many requests at once for one user, can
call them per request. Both take `&mut GooseUser`, so `fetch_all` must
serialize access to the user at two points per request; it has to decide
that for metrics and session data anyway. A hook sees only `http` types, so
a client built on hyper changes `HookRequestParts` inside, not any hook.

### Public API

With the feature, `GooseAttack` gains two methods:

```rust,ignore
GooseAttack::register_before_send_hook(
    impl Fn(&mut HookRequestParts, &mut GooseUser) + Send + Sync + 'static,
)
GooseAttack::register_on_response_hook(
    impl Fn(Result<&HookResponseParts, &TransportError>, &mut GooseUser) -> ResponseOutcome
        + Send + Sync + 'static,
    RetryPolicy,
)
```

`RetryPolicy::default()` retries idempotent methods only. For example, in
a load test that also depends on the `http` crate:

```rust,ignore
use goose::goose::hooks::{ResponseOutcome, RetryPolicy};
use goose::prelude::*;
use http::{HeaderValue, StatusCode};

let attack = GooseAttack::initialize()?
    .register_scenario(scenario!("Users").register_transaction(transaction!(index)))
    .register_before_send_hook(|request, _user| {
        request
            .headers_mut()
            .insert("x-trace-id", HeaderValue::from_static("goose"));
    })
    .register_on_response_hook(
        |response, _user| match response {
            Ok(parts) if parts.status() == StatusCode::SERVICE_UNAVAILABLE => {
                ResponseOutcome::Retry {
                    hide_this_attempt: true,
                }
            }
            _ => ResponseOutcome::Accept,
        },
        RetryPolicy::default(),
    );
```

Nothing existing changes: no signature of `GooseRequest`, `GooseResponse`,
`Transaction`, `Scenario` or the macros. A build without the feature is
unchanged. With the feature on and no hook registered, behavior and timing
are unchanged, but the JSON, raw and pretty request logs gain
`attempts: 1` and `hidden_time_us: 0` on every line. goose-eggs needs no
change.
`GooseUser` also has `with_before_send_hook`, `with_before_send_hook_async`
and `with_on_response_hook`, hidden from the documentation, for the
benchmark example, which times one user outside a `GooseAttack`.

## Review

The design went through six rounds of review, each by three fresh reviewers
covering correctness and metrics integrity, cost, and the user facing
surface. Round 6 hit the cap with 3 must fix items, which were found and
fixed, and there was no seventh round to confirm them.

## Measurements

**The numbers come from a shared Linux cloud host, not dedicated
hardware.** Comparisons between arms of the same run are more trustworthy
than any arm's absolute figure. They were taken on the prototype before its
cleanup. Since then `BeforeSendOutcome::FailWith` is gone, the retry copy
is taken before `before_send`, an async hook's headers are moved rather
than cloned, and a retry reads the replaced response's body. None of these
touches the zero hook path; arms (f) and (g) would differ.

End to end (`examples/bench_hooks.rs`, Linux only): one user built with
`GooseUser::single`, with no `GooseAttack` and no throttle, sends 50
warm up requests and then 20,000 `GET /` requests to a minimal HTTP/1.1
server in a child process, so the client's `/proc/self/stat` CPU time
excludes the server. The arms ran interleaved, in order, 20 times; the
table gives the median, minimum and maximum of the 20 samples.

| Arm | Median CPU (µs/req) | Min | Max | Median req/s |
|---|---|---|---|---|
| (a) feature off, as `main` | 145.00 | 126.5 | 171.5 | 4785.6 |
| (b) feature on, no hooks | 145.25 | 125.0 | 160.5 | 4906.2 |
| (c) one `before_send` hook | 141.50 | 127.0 | 158.0 | 4797.2 |
| (d) one `on_response` hook | 141.75 | 127.5 | 158.0 | 4871.1 |
| (e) five hooks | 145.50 | 130.0 | 167.0 | 4919.6 |
| (f) one async `before_send` hook | 150.25 | 136.5 | 174.5 | 4753.6 |
| (g) retry once on a 503, one request in ten | 164.75 | 141.0 | 195.0 | 4325.2 |

CPU per request and requests per second are different clocks: the second
includes time waiting on loopback, which uses no CPU.

Dispatch alone (`benches/hook_dispatch.rs`, criterion, release build, no
network): one sync hook that inserts a header took 196 ns; three 577 ns;
five 985 ns; one async hook 677 ns, the extra being a `HeaderMap` clone the
benchmark makes for its input and a boxed future. These call the hooks
directly, without the `Arc::clone` of the hook set the real call site
makes. The same run timed the zero hook `is_empty` check at 1.44 ns, but
that benchmark's list was a constant the compiler could fold, so the figure
does not measure a check of a list read at run time; the benchmark now
hides the list from the optimizer.

The bar was arm (b) within 0.5% of arm (a), and arm (c) adding under 0.3 µs.

- **Arm (c)** passes: one hook costs 196 ns, linear in the number of hooks.
- **Arm (b)** is not resolved. The paired difference from (a), within each
  of the 20 cycles, has a mean of −0.50 µs and a standard error of 2.65 µs,
  1.83% of (a). That is indistinguishable from zero, but the error is more
  than three times the 0.5% bar. The code argument is that (b) adds four
  `is_empty` checks, each a load and a compare, and a few assignments,
  far below that noise. A pinned rerun must confirm it before a release
  quotes it.
- **Arm (g)** costs 19.75 µs more than (a), 13.6%, as one request in ten
  makes a second round trip.

To reproduce, on Linux:

```bash
# Arm (a): the feature off
cargo run --release --example bench_hooks -- a 20000
# Arms (b) to (g): the feature on
cargo run --release --example bench_hooks --features request-hooks -- b 20000
# Dispatch alone
cargo bench --bench hook_dispatch --features request-hooks
```

## Follow ups

- **A pinned rerun on dedicated hardware**, before any release quotes the
  zero hook cost, with the corrected `is_empty` benchmark, and a run with
  hooks registered on many users at once, to see whether the shared
  reference count of the hook set contends.
- **The throttle for a hook's retry**: whether a retry takes a throttle
  slot, and where its wait is counted.
- **Fault injection.** A `before_send` hook could skip the send and stand
  in a transport error, which `on_response` and the retry loop would treat
  like a real one, under the same idempotency and attempt checks. Designed,
  not built; the prototype has no way for a hook to ask for it.
- **Reports, dashboard, Gaggle and Prometheus** for `attempts` and
  `hidden_time_us`, and coordinated omission's use of them, as
  [Visibility](#visibility) describes.
- **Async registration on `GooseAttack`**, for `before_send` and
  `on_response`.
- **A configurable attempt cap**, in place of `MAX_ATTEMPTS`.
- **Resend on close for a hook's retry.**
- **`HookRequestParts` holding `http` types** rather than a
  `reqwest::Request`, checked against the hyper client once it exists.
- **`fetch_all`**: check both hooks against its real shape once it exists.
- **`on_metric`**, if a load test asks to record traffic to a sink the
  logs cannot serve.
- **Registration per scenario or per transaction**, if a use case needs
  more than a hook reading the user's scenario name.
