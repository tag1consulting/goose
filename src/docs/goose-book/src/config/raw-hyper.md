# Raw Hyper Client

Goose sends requests through [reqwest](https://docs.rs/reqwest/0.13/reqwest/), which is built on [hyper](https://docs.rs/hyper/1/hyper/). With the `raw-hyper` feature, a load test can send chosen requests over hyper directly instead: one HTTP/1.1 connection per user, without reqwest's layer. The load test still calls Goose methods, such as `user.raw_get("/")`. It writes no hyper code: Goose opens the connection, sends the request, records the metrics and hands back the same `GooseResponse` as for any other request.

Nothing changes until a load test turns the feature on, and then only the requests it marks raw take the other path.

## Why you would use it

A raw request costs about 20 to 24% less CPU in Goose than the same request over reqwest. In the benchmark below, that let one machine send about 15% more requests per second (99,905 against 86,831).

The gain shows only when the load generator runs out of CPU before the target does. You can tell by watching both while the test runs:

- **The load generator is the limit** when the Goose process uses all the CPU it has, while the target still has headroom: its CPU is not saturated and response times stay flat as you add users. Raw requests help here.
- **The target is the limit** when response times climb or errors appear as you add users, while Goose has CPU to spare. Raw requests change nothing here: the target can't answer faster.

## What you give up

Keep any request that needs one of these on reqwest:

- **Redirects.** A 3xx comes back as it came, and counts as a failure unless the request expects that status; `--sticky-follow` does not apply.
- **Proxies.** A raw request connects directly, ignoring `HTTP_PROXY`, `HTTPS_PROXY` and any proxy on the client.
- **Decompression.** A raw request never decompresses a response. It sends no `Accept-Encoding`, so most servers answer uncompressed, but a server may compress anyway, and a request may set that header itself: either way, the test reads the compressed bytes.
- **HTTP/2.** A raw request is always HTTP/1.1. One whose `RequestBuilder` sets another version is refused with `TransactionError::Custom`.
- **Other client builder settings.** Default headers, a referer, a local address, DNS overrides and client certificates do not reach raw requests. A raw request takes only the user agent, timeout and `--accept-invalid-certs` from the user's client. The [before send hook](../getting-started/creating.md#changing-every-requests-headers) does run on raw requests.

Errors differ in one way. A raw request that gets no response at all (the connection can't be opened, the TLS handshake fails, the connection fails, or the timeout passes) is recorded as a failed request, as on reqwest, but then returns `TransactionError::RequestFailed` instead of a `GooseResponse` holding the error. So `user.raw_get(path).await?` fails the transaction. To go on instead, match the error:

```rust
match user.raw_get("/").await {
    Ok(goose) => {
        let _ = goose.discard_body().await;
    }
    Err(e) => match *e {
        // Already recorded as a failed request.
        TransactionError::RequestFailed { .. } => {}
        _ => return Err(e),
    },
}
```

Two things to watch for:

- **One connection per user.** A raw request goes out only once the user's previous raw response has been read to the end or dropped. Goose reads a dropped response for you, so the usual `discard_body()` or `text()` before the next request is all it takes. If a transaction holds a raw response unread and sends another raw request, the held body decides what happens. If hyper has already received all of it, as with a small body that arrives in one read, the second request goes out at once. Otherwise the second request waits out its timeout (`--timeout`, 60 seconds by default) and fails without being sent, and reading the held body then fails with the same timeout. reqwest would open a second connection instead.
- **Cookies.** Raw requests share the cookie jar of the client Goose built for the user, so a login over reqwest carries over to raw requests and back. They send no cookies when the user has a client the test built itself (`GooseUser::set_client_builder`, or a client handed to `GooseUser::new`) or a client every user shares (`GooseAttack::set_client_builder_without_cookies`), as Goose holds no jar for those.

## How to use it

In the load test's `Cargo.toml`:

```toml
[dependencies]
goose = { version = "^0.20", features = ["raw-hyper"] }
```

Then, per request:

- `user.raw_get(path)` and `user.raw_get_named(path, name)` in place of `get` and `get_named`;
- `user.raw_post(path, body)` in place of `post`;
- `.raw(true)` on a `GooseRequest` builder, for any other method, a name, an expected status code, or headers, a body, query parameters and a timeout set on a reqwest `RequestBuilder` given with `set_request_builder`.

A raw request sends `Host`, `User-Agent` and `Accept: */*` unless it sets its own, keeps its connection alive, and works over `http://` and `https://` (rustls, with the certificate checks Goose's other clients use). Its timeout covers the whole exchange, the body included. It records the same metrics as any other request.

A user logs in over reqwest, then loads pages and sends an API call over the raw client, with the session cookie the login set:

```rust
use goose::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    GooseAttack::initialize()?
        .register_scenario(
            scenario!("RawPages")
                .register_transaction(transaction!(login).set_on_start())
                .register_transaction(transaction!(pages)),
        )
        .execute()
        .await?;

    Ok(())
}

/// Over reqwest: the session cookie the site sets lands in the user's cookie jar.
async fn login(user: &mut GooseUser) -> TransactionResult {
    let params = [("username", "test_user"), ("password", "")];
    let _ = user.post_form("/login", &params).await?.discard_body().await;

    Ok(())
}

/// Over the raw client, with the session cookie.
async fn pages(user: &mut GooseUser) -> TransactionResult {
    let _ = user.raw_get("/").await?.discard_body().await;
    let _ = user.raw_get_named("/node/1", "node").await?.discard_body().await;

    // A header and a body of the request's own, set as for any request.
    let request_builder = user
        .get_request_builder(&GooseMethod::Put, "/api/item/1")?
        .header("content-type", "application/json")
        .body(r#"{"title":"Goose"}"#);
    let goose_request = GooseRequest::builder()
        .set_request_builder(request_builder)
        .name("api item")
        .raw(true)
        .build();
    let _ = user.request(goose_request).await?.discard_body().await;

    Ok(())
}
```

## Measurements

CPU time of the Goose process per request, median of 9 runs, 16 users each on one kept alive connection to a local hyper server, measured with `benches/client_overhead.rs` on an Apple M3 Ultra running macOS:

| Request | reqwest µs | raw µs | Cut |
|---|---:|---:|---:|
| GET | 33.05 | 25.28 | 23.5% |
| GET with two headers | 33.78 | 26.84 | 20.5% |
| GET with a cookie | 33.57 | 26.49 | 21.1% |
| POST, 33 byte body | 33.31 | 26.56 | 20.3% |
| GET over HTTPS | 33.75 | 26.31 | 22.0% |
| POST over HTTPS | 34.35 | 27.63 | 19.6% |

To reproduce, on a quiet machine:

```bash
cargo bench --bench client_overhead --features raw-hyper -- suite --runs 9 \
    --modes goose,goose-raw,goose+headers,goose-raw+headers,goose+cookie,goose-raw+cookie,\
goose-post,goose-raw-post
cargo bench --bench client_overhead --features raw-hyper -- suite --runs 9 --tls \
    --modes goose,goose-raw,goose-post,goose-raw-post
```

## Further reading

You need none of this to use raw requests. It is for readers who want to see what the raw client does underneath, or to write a hyper client of their own.

- [hyper's client guide](https://hyper.rs/guides/1/client/basic/): a whole HTTP/1.1 client in one page, the handshake, `send_request` and reading the body frame by frame, which is what Goose does for each raw request.
- [`hyper::client::conn::http1`](https://docs.rs/hyper/1/hyper/client/conn/http1/index.html): the connection API the raw client uses, one connection with no pool.
- [`SendRequest`](https://docs.rs/hyper/1/hyper/client/conn/http1/struct.SendRequest.html): `ready()` and `send_request()`, and why a connection sends one request at a time.
- [hyper's `client.rs` example](https://github.com/hyperium/hyper/blob/v1.13.0/examples/client.rs): a runnable client, for hyper 1.13; in your own code take `TokioIo` from `hyper_util::rt`, not from the example's support module.
- [hyper-util](https://docs.rs/hyper-util/0.1/hyper_util/): `TokioIo`, which runs a hyper connection on a tokio socket, and the pooled client reqwest builds on.
- [tokio-rustls](https://docs.rs/tokio-rustls/0.26/tokio_rustls/): `TlsConnector`, which wraps the socket in TLS before the hyper handshake, as the raw client does for `https://`.
- [reqwest's `ClientBuilder`](https://docs.rs/reqwest/0.13/reqwest/struct.ClientBuilder.html): everything reqwest adds over hyper (redirect policy, proxies, cookies, decompression, HTTP/2), each a setting a raw request does without.
