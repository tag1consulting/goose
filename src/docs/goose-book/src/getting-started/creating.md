# Creating A Load Test

## Cargo

[Cargo](https://doc.rust-lang.org/cargo/) is the Rust package manager. To create a new load test, use Cargo to create a new application. You can give it any name; this page uses `loadtest`:

```bash
$ cargo new loadtest
    Creating binary (application) `loadtest` package
note: see more `Cargo.toml` keys and their definitions at https://doc.rust-lang.org/cargo/reference/manifest.html
$ cd loadtest/
```

This creates a new directory named `loadtest/` containing `loadtest/Cargo.toml` and `loadtest/src/main.rs`. Edit `Cargo.toml` and add Goose and [Tokio](https://tokio.rs/) under the `[dependencies]` heading, so the file reads:

```toml
[package]
name = "loadtest"
version = "0.1.0"
edition = "2024"

[dependencies]
goose = "^0.19"
tokio = "^1"
```

The `edition` line is the one your version of Cargo wrote; leave it as it is.

You can now compile all dependencies, though the program still only prints "Hello, world!". The first build downloads and compiles every crate Goose depends on, so it takes a while:

```bash
$ cargo run
    Updating crates.io index
     Locking 253 packages to highest Rust 1.99.0 compatible versions
      Adding generic-array v0.14.7 (available: v0.14.9)
 Downloading crates ...
  Downloaded goose v0.19.1
      ...
   Compiling goose v0.19.1
   Compiling loadtest v0.1.0 (/home/you/loadtest)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 27.70s
     Running `target/debug/loadtest`
Hello, world!
```

The package count, the Rust version and the build time depend on your toolchain and your machine. This debug build only checks that everything compiles; [Running A Load Test](running.md) builds with `--release`, which compiles the dependencies once more.

## Creating the load test

To create an actual load test, first add the following line to the top of `src/main.rs` to make Goose's functionality available to your code:

```rust,ignore
use goose::prelude::*;
```

> **Note:** The prelude adds the following `use` statements for you, so you don't need to write them out:
>
> ```rust,ignore
> use goose::config::{GooseDefault, GooseDefaultType};
> use goose::goose::{
>     GooseMethod, GooseRequest, GooseUser, Scenario, Transaction, TransactionError,
>     TransactionFunction, TransactionResult,
> };
> use goose::metrics::{GooseCoordinatedOmissionMitigation, GooseMetrics};
> use goose::{scenario, transaction, GooseAttack, GooseError, GooseScheduler};
> ```

Then create a transaction function: an async function that makes requests, which Goose runs as a [transaction](../glossary.md#transaction). Goose passes every transaction function a mutable reference to a `GooseUser`, which makes the web requests and records their metrics. Each `GooseUser` has its own [Reqwest](https://docs.rs/reqwest/) client, and with Goose's default features that client keeps the user's cookies from one request to the next (see [Cookies](../config/cookie.md)). A transaction function usually does not set the host: you give the host when you run the load test, so the same load test runs against different environments without recompiling.

Below the `use` line, add the following `loadtest_index` function, which loads the front page:

```rust,ignore
async fn loadtest_index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("").await?.discard_body().await;

    Ok(())
}
```

The function is declared `async`, so a user waiting for a page does not block a CPU core. It returns a `TransactionResult`, which is either an empty `Ok(())` on success or a boxed `TransactionError` on failure. Here the `GooseUser` makes a `GET` request for the front page, given as the empty path `""`. The `.await` lets other users run while the server responds. The trailing `?` returns early in two cases: Goose could not build or record the request, for example because the URL is invalid, or the run ended while the request waited on a [throttle](throttle.md). If the request fails because the server answers with a `404` or because Goose cannot connect to it, the `?` does not return. Goose records a failed request, and the function carries on.

The request returns a `GooseResponse`, which holds Goose's record of the request and the server's response. This function does not need the page, so it calls the response's `discard_body()`, which reads the body to the end and throws it away; the user then keeps its connection for the next request (see [Read every response body](tips.md#read-every-response-body)). `let _ =` ignores what `discard_body()` returns, the number of bytes read or an error, on purpose. The function then returns `Ok(())`, so Goose counts the transaction as a success even if its request failed. [Validating Requests](validation.md) shows how to fail a transaction.

Replace the `main()` function with the following, which gives it a return type and registers `loadtest_index` with Goose:

```rust,ignore
#[tokio::main]
async fn main() -> Result<(), GooseError> {
    GooseAttack::initialize()?
        .register_scenario(scenario!("LoadtestTransactions")
            .register_transaction(transaction!(loadtest_index))
        )
        .execute()
        .await?;

    Ok(())
}
```

`scenario!` creates a [scenario](../glossary.md#scenario), the list of transactions each user runs over and over, and `register_transaction` adds `loadtest_index` to it.

`#[tokio::main]` is a Tokio macro. Goose is an asynchronous library, and the macro lets you declare `main()` as `async`.

If you're new to Rust, the return type `Result<(), GooseError>` says that `main` returns nothing (`()`) on success and a `GooseError` on failure. `initialize()` and `execute()` can each fail, and the `?` after each one ends the program with its error. `.execute()` is asynchronous, so `.await` comes before its `?`. The final line, `Ok(())`, returns the empty result expected on success.

The whole `src/main.rs` now reads:

```rust,ignore
use goose::prelude::*;

async fn loadtest_index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("").await?.discard_body().await;

    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    GooseAttack::initialize()?
        .register_scenario(scenario!("LoadtestTransactions")
            .register_transaction(transaction!(loadtest_index))
        )
        .execute()
        .await?;

    Ok(())
}
```

That is your first load test.

### Paths and the host

Goose joins each path to the host the way a browser resolves a link. With a host that has no path, such as `http://local.dev/`, `about/` and `/about/` both request `http://local.dev/about/`. With a host that has a path, use paths that do not start with a `/` so they stay under it: with `--host http://local.dev/site/`, `about/` requests `http://local.dev/site/about/`, while `/about/` requests `http://local.dev/about/`. End such a host with a `/`. Without it, `--host http://local.dev/site` drops `site`, and `about/` requests `http://local.dev/about/`.

## Naming Transactions

A transaction without a name is listed by its number alone in the transaction metrics. Goose has two methods for naming a transaction, which you call on the `transaction!(...)` you register. They differ in what they do to the names of the transaction's requests.

### `set_name()`

Names the transaction only. Each request the transaction makes keeps its own name, which is its path unless the request was given a name.

```rust,ignore
.register_transaction(transaction!(loadtest_index).set_name("Homepage Load"))
```

**Use when:** you want a readable transaction name and still want each request listed by its own path.

### `set_name_for_transaction_and_requests()`

Names the transaction, and every request it makes that has no name of its own. A request named with `GooseRequest::builder().name()` keeps its own name; every other request in the transaction is listed under the transaction's name in the request metrics, in place of its path.

Here `checkout_flow` stands for a transaction function of your own that makes several requests:

```rust,ignore
.register_transaction(transaction!(checkout_flow).set_name_for_transaction_and_requests("Checkout"))
```

**Use when:** a transaction is a multistep flow, such as a login or a checkout, and you want its requests counted together under one name.

## Changing Every Request's Headers

`GooseAttack::set_before_send_hook` registers one closure that runs on every request just before it is sent. It is given the request's headers to change, its method and URL, and the user sending it, so it reaches requests from transactions you did not write, and can add a header that depends on the URL, on the request or on the user's state. For a fixed header sent to one host, set reqwest's `default_headers` with `GooseUser::set_client_builder`, as the [Basic Auth example](../example/basic-auth.md) does; for a header on one request, call `.header()` on its request builder.

### An API key for the target only

Transactions from a shared crate, such as goose-eggs, send requests you cannot edit, and some of them may call other hosts. `default_headers` sends a key to every host a transaction calls; the hook sees the URL, so it adds the key only on the origin the key belongs to, given in `API_ORIGIN`:

```rust,ignore
use goose::prelude::*;

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    // The key, and the one origin it belongs to, such as https://api.example.com.
    let api_key = std::env::var("API_KEY").expect("set API_KEY");
    let api_origin = std::env::var("API_ORIGIN").expect("set API_ORIGIN");

    GooseAttack::initialize()?
        .set_before_send_hook(move |headers, _method, url, _user| {
            // Compared with a fixed origin, not the user's base URL, which a
            // redirect followed with --sticky-follow changes.
            if url.origin().ascii_serialization() != api_origin.trim_end_matches('/') {
                return;
            }
            // A value that is not a valid header is skipped, not unwrapped.
            if let Ok(value) = format!("ApiKey {api_key}").parse() {
                headers.insert("authorization", value);
            }
        })
        .register_scenario(
            scenario!("Browse")
                // A transaction from another crate, registered here, gets the key too.
                .register_transaction(transaction!(index)),
        )
        .execute()
        .await?;

    Ok(())
}

async fn index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/").await?.discard_body().await;
    Ok(())
}
```

Every request to `API_ORIGIN` carries the key, and a request to any other host, port or scheme carries none.

### A trace header on each request

To find in the server's APM the Goose user that sent a slow request, each request needs a trace id of its own. Default headers are fixed per client, so they cannot give one; the hook builds a W3C `traceparent` from the user's index and a counter:

```rust,ignore
use goose::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    // The start time in nanoseconds and the process id tell runs apart, even
    // two started in the same second.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u32)
        .unwrap_or(0);
    let run = nanos ^ std::process::id();
    let counter = AtomicU64::new(1);

    GooseAttack::initialize()?
        .set_before_send_hook(move |headers, _method, _url, user| {
            let n = counter.fetch_add(1, Ordering::Relaxed);
            // Trace id: run, then user index, then request counter; never 0.
            let trace_id =
                (run as u128) << 96 | (user.weighted_users_index as u128) << 64 | n as u128;
            let traceparent = format!("00-{trace_id:032x}-{n:016x}-01");
            if let Ok(value) = traceparent.parse() {
                headers.insert("traceparent", value);
            }
        })
        .register_scenario(scenario!("Browse").register_transaction(transaction!(index)))
        .execute()
        .await?;

    Ok(())
}

async fn index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/").await?.discard_body().await;
    Ok(())
}
```

Each request carries a header such as `00-9c41e07a00000003000000000000002a-000000000000002a-01`: the first 8 digits of the trace id stand for the run, digits 9 to 16 are the user's `weighted_users_index`, here 3, and the last 16 count the requests.

### A token that changes during the run

A login transaction gets a token, and a refresh transaction later replaces it. With `default_headers` the token is fixed when the client is built; the hook reads the user's current token with `get_session_data` on each request, and sends it only to the origin it was fetched from:

```rust,ignore
use goose::prelude::*;

/// The `Authorization` value for the last token, and the origin it was fetched from.
#[derive(Clone)]
struct Token {
    bearer: String,
    origin: String,
}

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    GooseAttack::initialize()?
        .set_before_send_hook(|headers, _method, url, user| {
            if let Some(token) = user.get_session_data::<Token>() {
                if url.origin().ascii_serialization() != token.origin {
                    return;
                }
                // A token that is not a valid header value is skipped, not unwrapped.
                if let Ok(value) = token.bearer.parse() {
                    headers.insert("authorization", value);
                }
            }
        })
        .register_scenario(
            scenario!("Api")
                .register_transaction(transaction!(login).set_on_start())
                .register_transaction(transaction!(list_orders))
                .register_transaction(transaction!(refresh)),
        )
        .execute()
        .await?;

    Ok(())
}

/// Posts `params` to `path` and stores the token in the response body.
async fn fetch_token(
    user: &mut GooseUser,
    path: &str,
    params: &[(&str, &str)],
) -> TransactionResult {
    // Taken before the request: a redirect followed with --sticky-follow
    // changes the user's base URL.
    let origin = user.base_url.origin().ascii_serialization();
    // An error status fails the transaction and keeps the old token.
    let token = user
        .post_form(path, params)
        .await?
        .response?
        .error_for_status()?
        .text()
        .await?;
    let bearer = format!("Bearer {}", token.trim());
    user.set_session_data(Token { bearer, origin });
    Ok(())
}

async fn login(user: &mut GooseUser) -> TransactionResult {
    fetch_token(
        user,
        "/login",
        &[("username", "test_user"), ("password", "secret")],
    )
    .await
}

/// Sent with the token the hook adds.
async fn list_orders(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/api/orders").await?.discard_body().await;
    Ok(())
}

/// Swaps the token for a new one; the next request carries the new one.
async fn refresh(user: &mut GooseUser) -> TransactionResult {
    fetch_token(user, "/token/refresh", &[]).await
}
```

After the login, each request to the origin the token came from carries `Authorization: Bearer` with the user's current token, and the first one after a refresh carries the new one. A refresh that gets an error status fails, and the old token stays.

### Signing and raw hyper requests

The hook sees the method, URL and headers but never the body. So it can sign those: for example an HMAC over the method, the path and a timestamp header it also sets. A signature over the body, such as the payload hash of AWS SigV4, has to be computed in the transaction.

The hook also runs on [raw hyper](../config/raw-hyper.md) requests (`raw_get`, `raw_post` and `.raw(true)` on a request builder). They take no client default headers, so the hook is how to add a header to all of them.

### When the hook runs

The hook runs on every request, those of `test_start` and `test_stop` too. It runs inside the request's timed window, so its cost counts in the response time: keep it quick and never block in it. A request sent again after the server closed the connection, and a redirect the client follows, carry the headers the hook set, without running it again. Registering a second hook replaces the first. The request log shows the headers as they were before the hook ran.

Take care where a credential goes. Check the URL's origin (`url.origin()`), as the examples do, not only its host: a check of the host alone sends the credential over plain HTTP, or to another port, too. Compare it with an origin fixed when the credential was set, not with `user.base_url`, which a redirect followed with `--sticky-follow` moves to another origin. A redirect to another origin keeps custom headers the hook set: of the credential headers, reqwest removes only `Authorization`, `Cookie`, `Cookie2`, `Proxy-Authorization` and `WWW-Authenticate`, so a custom header such as `x-api-key` goes on to the new host. Put a credential in `Authorization` where the server allows it, as the examples do. Raw hyper requests follow no redirects.

A hook cannot retry a request. A load test should record each attempt as a request of its own, so its failures and response times show in the metrics: to retry, loop in the transaction, checking each response and sending the request again.

[Running A Load Test](running.md) runs the load test; to watch a run live in your browser, add `--dashboard` (see [Live Dashboard](../controller/dashboard.md)).
