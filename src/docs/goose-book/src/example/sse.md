# Server Sent Events

The [`examples/sse.rs`](https://github.com/tag1consulting/goose/blob/main/examples/sse.rs) example load tests a [server sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html) endpoint: a `GET` whose response is a `text/event-stream` that the server keeps open, writing an event to it whenever it has one.

## What the example does

It defines one scenario, `SseUser`, with one transaction, `events`, and no wait time. Each time the transaction runs, the user:

1. sends `GET /events` with `Accept: text/event-stream` and `Accept-Encoding: identity`, under the request name `events`;
2. marks the request failed if the status is not 200, if `Content-Type` is not `text/event-stream` (in any case, with or without parameters such as `charset=utf-8`), or if the response has a `Content-Encoding` other than `identity` (in any case), which means the body is not encoded; a `Content-Encoding` can list several codings, `identity, identity` say, and each one must be `identity`; a request that gets no response, such as a refused connection, fails the transaction too;
3. reads the stream until it has seen 10 events, then drops the response, which closes the connection, and the transaction runs again on a new one.

When any of these fails, the user waits `RETRY_DELAY`, 1 second, before the transaction ends and runs again. Without it, a user facing a server that is down or broken would retry as fast as it could, sending thousands of requests a second and logging a warning for each. A stream that succeeds is followed by the next at once. The delay is inside the transaction, not a wait time on the scenario, which would slow down every reconnect.

An event ends at a blank line, which the spec allows to be written `\n\n`, `\r\n\r\n` or `\r\r`. An event counts only if it has a `data` field, a line that starts `data:` or is just `data`: a comment, a line that starts with `:`, is what servers send as a keep alive, and a block of comments alone is not an event. A UTF-8 byte order mark at the start of the stream is dropped, as the spec says. The example never logs what an event holds, as events can carry tokens or user data: it reports counts and errors only.

The path, the number of events, the two caps below, the stream's own request timeout and the delay after a failure are constants at the top of the file: `EVENTS_PATH`, `EVENTS_PER_CONNECTION`, `EVENT_TIMEOUT`, `MAX_EVENT_BYTES`, `STREAM_TIMEOUT` and `RETRY_DELAY`.

## Why `into_inner()`

An event stream never ends, so a body read the usual way never finishes:

- `text()`, `bytes()` and `json()` read the body to its end, so they wait until the client's timeout and then fail.
- `chunk()` reads one piece at a time, but the response stays Goose's: when the transaction drops it, Goose reads the rest of the body to the end so the connection can be used again, which on a stream never happens, and the user hangs there.
- [`GooseHttpResponse::into_inner()`](https://docs.rs/goose/*/goose/goose/struct.GooseHttpResponse.html#method.into_inner) returns the `reqwest::Response`, and Goose never reads a body taken that way. The example reads it with `reqwest::Response::chunk()`, and dropping it closes the connection.

A load test of your own that names `reqwest::Response` needs `reqwest` in its own `Cargo.toml`, as Goose does not re-export it.

## Uncompressed

Goose asks for gzip unless a request sets its own `Accept-Encoding`, and a body taken with `into_inner()` is as it came over the wire, so a gzip stream would arrive compressed. The example sends `Accept-Encoding: identity`, and fails the request if the server sends a `Content-Encoding` anyway, unless it is `identity`. A `Content-Encoding` that is not valid header text fails as encoded.

## The two caps

- `EVENT_TIMEOUT`, 30 seconds: each read of the stream is wrapped in `tokio::time::timeout`, and the time runs from the last event, so a server that stops sending, or sends only keep alives, fails the request instead of holding the user. A read error, or a stream that ends before 10 events, fails it too.
- `MAX_EVENT_BYTES`, 64 KiB: each connection has one buffer, and each event is drained from it as it completes. If, before the tenth event, the buffer holds more than this with no complete event, the request fails, so a server that never sends a blank line cannot grow the user's memory without bound. The check runs after each piece the client reads is added and the events in it are drained, so the buffer holds at most this plus one piece. It bounds memory rather than limiting the size of an event exactly: an event a little over 64 KiB fails if a piece ends with more than 64 KiB of it read and its end not yet arrived, and passes if its end arrives in that same piece.

`STREAM_TIMEOUT`, 330 seconds (`EVENT_TIMEOUT` times 11), is set on the request with `reqwest::RequestBuilder::timeout()`. reqwest applies the client's timeout, Goose's `--timeout` (60 seconds by default), until the body is finished, so without it a stream whose 10 events take longer than that would fail with a read error although no event was late; this timeout replaces it for the stream, leaving `EVENT_TIMEOUT` to end one that stalls. The wait for the response headers shares it, so a server slow to answer is also given up to 330 seconds rather than `--timeout`.

Each piece that arrives is added to the buffer, and only the new bytes are searched for the end of an event.

## What the metrics measure

Goose times the `events` request, `GET events` in the metrics, from sending it to the response headers, as it does every request: how long the server takes to open the stream. The example then records the time from sending the request to the tenth event with [`record_custom_request_duration`](https://docs.rs/goose/*/goose/goose/struct.GooseUser.html#method.record_custom_request_duration), as `SSE events (stream)`, which fails when the stream does. A stream that succeeds is counted under the response's status, 200; one that fails is counted with no status, as the failure is the stream's, not the response's, and Goose shows no status as `[0]` in its status code tables, as it does for a request that got no response. The `events` transaction's time is the whole connection, from the request to the tenth event, including the close; a transaction that fails also includes the `RETRY_DELAY` it waits before it ends, so a failed transaction takes at least 1 second even when the connection was refused at once.

## Running it

Against a server with an event stream at `/events`:

```bash
cargo run --example sse -- --host http://localhost:8080 --users 10 --run-time 1m
```

Run with 20 users for 20 seconds against a small local server that writes an event, then a keep alive comment, each 50 ms apart, so 10 events take about a second:

```text
 === PER REQUEST METRICS ===
 ------------------------------------------------------------------------------
 Name                     |        # reqs |        # fails |    req/s |  fail/s
 ------------------------------------------------------------------------------
 GET events               |           419 |         0 (0%) |    20.95 |    0.00
 SSE events (stream)      |           419 |         0 (0%) |    20.95 |    0.00
 -------------------------+---------------+----------------+----------+--------
 Aggregated               |           838 |         0 (0%) |    41.90 |    0.00
 ------------------------------------------------------------------------------
 Name                     |    Avg (ms) |        Min |         Max |     Median
 ------------------------------------------------------------------------------
 GET events               |        1.53 |       0.89 |        8.92 |       1.43
 SSE events (stream)      |       1,006 |        954 |       1,046 |      1,004
 -------------------------+-------------+------------+-------------+-----------
 Aggregated               |         504 |       0.89 |       1,046 |        8.9
```

## Tests

The example's tests run with `cargo test --example sse`: unit tests of the function that finds the events in the buffer, of the `Content-Type` and `Content-Encoding` checks, and of the stream reader on bodies that arrive whole, and five load tests with 1 user. Against a local server that sends an event every 20 ms and never ends its response, every request succeeds in 2 seconds, and also when the server sends `Content-Encoding: identity`, where every stream is counted under 200; against one that sends an event every 150 ms, every request succeeds over 4 seconds with `--timeout 1`, which the stream outlives; against one that sends bytes with no blank line, every request fails on `MAX_EVENT_BYTES`, and every `SSE events (stream)` is counted with no status, none under 200; against a port nothing listens on, every request and transaction fails, and the user makes at most one attempt for each `RETRY_DELAY` the run takes, plus the first, as each waits `RETRY_DELAY`. Each must end within 10 seconds, which a stream left open would prevent.

## Complete Source Code

```rust,ignore
{{#include ../../../../../examples/sse.rs}}
```
