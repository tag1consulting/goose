//! `GooseAttack::set_before_send_hook`: a hook that changes every request's
//! headers just before it is sent.

use httpmock::{
    Method::{GET, POST},
    MockServer,
};

use crate::common;

use goose::config::GooseConfiguration;
use goose::prelude::*;

/// A token a transaction stores in the user's session data.
#[derive(Clone)]
struct Token(String);

/// Each user runs its scenario `iterations` times, all users started at once.
fn configuration(host: &str, users: &str, iterations: &str) -> GooseConfiguration {
    configuration_with(host, users, iterations, &[])
}

/// [`configuration`], with the options `extra` as well.
fn configuration_with(
    host: &str,
    users: &str,
    iterations: &str,
    extra: &[&str],
) -> GooseConfiguration {
    let mut args = vec![
        "--host",
        host,
        "--users",
        users,
        "--increase-rate",
        users,
        "--iterations",
        iterations,
        "--co-mitigation",
        "disabled",
        "--quiet",
        "--no-telnet",
    ];
    args.extend_from_slice(extra);
    GooseConfiguration::parse_args_default(&args).unwrap()
}

/// Adds `x-hook: METHOD PATH`, from the method and URL the hook is given.
fn add_x_hook(
    headers: &mut http::HeaderMap,
    method: &http::Method,
    url: &url::Url,
    _user: &GooseUser,
) {
    let value = format!("{} {}", method, url.path());
    headers.insert("x-hook", value.parse().unwrap());
}

async fn get_index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/").await?.discard_body().await;
    Ok(())
}

async fn get_start(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/start").await?.discard_body().await;
    Ok(())
}

async fn get_stop(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/stop").await?.discard_body().await;
    Ok(())
}

/// Stores a token unique to the user, then sends a request.
async fn get_with_token(user: &mut GooseUser) -> TransactionResult {
    user.set_session_data(Token(format!("token-{}", user.weighted_users_index)));
    let _ = user.get("/").await?.discard_body().await;
    Ok(())
}

/// A header the hook adds, built from the request's method and URL, reaches
/// the server.
#[tokio::test]
async fn the_hook_header_reaches_the_server() {
    let server = MockServer::start();
    let with_header = server.mock(|when, then| {
        when.method(GET).path("/").header("x-hook", "GET /");
        then.status(200);
    });
    let other = server.mock(|when, then| {
        when.method(GET).path("/").header_missing("x-hook");
        then.status(500);
    });

    let scenario = scenario!("Hook").register_transaction(transaction!(get_index));
    let metrics = common::build_load_test(
        configuration(&server.base_url(), "1", "3"),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(add_x_hook)
    .execute()
    .await
    .unwrap();

    with_header.assert_calls(3);
    other.assert_calls(0);
    let failed: usize = metrics.requests.values().map(|r| r.fail_count).sum();
    assert_eq!(failed, 0);
}

/// The hook also runs on the requests of `test_start` and `test_stop`.
#[tokio::test]
async fn the_hook_runs_on_test_start_and_test_stop() {
    let server = MockServer::start();
    let start = server.mock(|when, then| {
        when.method(GET)
            .path("/start")
            .header("x-hook", "GET /start");
        then.status(200);
    });
    let stop = server.mock(|when, then| {
        when.method(GET).path("/stop").header("x-hook", "GET /stop");
        then.status(200);
    });
    let index = server.mock(|when, then| {
        when.method(GET).path("/");
        then.status(200);
    });

    let scenario = scenario!("Hook").register_transaction(transaction!(get_index));
    let start_transaction = transaction!(get_start);
    let stop_transaction = transaction!(get_stop);
    common::build_load_test(
        configuration(&server.base_url(), "1", "1"),
        vec![scenario],
        Some(&start_transaction),
        Some(&stop_transaction),
    )
    .set_before_send_hook(add_x_hook)
    .execute()
    .await
    .unwrap();

    start.assert_calls(1);
    stop.assert_calls(1);
    index.assert_calls(1);
}

/// The hook reads the user's session data, set by the transaction before the
/// request, and puts it in a header: each user sends its own token.
#[tokio::test]
async fn the_hook_reads_session_data() {
    let server = MockServer::start();
    let user_0 = server.mock(|when, then| {
        when.method(GET)
            .path("/")
            .header("authorization", "Bearer token-0");
        then.status(200);
    });
    let user_1 = server.mock(|when, then| {
        when.method(GET)
            .path("/")
            .header("authorization", "Bearer token-1");
        then.status(200);
    });
    let other = server.mock(|when, then| {
        when.method(GET).path("/").header_missing("authorization");
        then.status(500);
    });

    let scenario = scenario!("Hook").register_transaction(transaction!(get_with_token));
    let metrics = common::build_load_test(
        configuration(&server.base_url(), "2", "2"),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(|headers, _method, _url, user| {
        if let Some(token) = user.get_session_data::<Token>() {
            let value = format!("Bearer {}", token.0);
            headers.insert("authorization", value.parse().unwrap());
        }
    })
    .execute()
    .await
    .unwrap();

    user_0.assert_calls(2);
    user_1.assert_calls(2);
    other.assert_calls(0);
    let failed: usize = metrics.requests.values().map(|r| r.fail_count).sum();
    assert_eq!(failed, 0);
}

/// Without a hook no header is added: the same load test sends `x-hook` with
/// a hook registered, and does not without one.
#[tokio::test]
async fn without_a_hook_no_header_is_added() {
    let server = MockServer::start();
    let with_header = server.mock(|when, then| {
        when.method(GET).path("/").header_exists("x-hook");
        then.status(200);
    });
    let without_header = server.mock(|when, then| {
        when.method(GET).path("/").header_missing("x-hook");
        then.status(200);
    });
    let scenario = scenario!("Hook").register_transaction(transaction!(get_index));

    // With the hook, every request carries the header.
    common::build_load_test(
        configuration(&server.base_url(), "1", "2"),
        vec![scenario.clone()],
        None,
        None,
    )
    .set_before_send_hook(add_x_hook)
    .execute()
    .await
    .unwrap();
    with_header.assert_calls(2);
    without_header.assert_calls(0);

    // Without it, none does.
    common::build_load_test(
        configuration(&server.base_url(), "1", "2"),
        vec![scenario],
        None,
        None,
    )
    .execute()
    .await
    .unwrap();
    with_header.assert_calls(2);
    without_header.assert_calls(2);
}

async fn get_first(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/first").await?.discard_body().await;
    Ok(())
}

/// A redirect the client follows carries the headers the hook set, and the
/// hook runs once, with the URL the transaction requested.
#[tokio::test]
async fn a_redirect_carries_the_hook_headers_without_running_it_again() {
    let server = MockServer::start();
    let first = server.mock(|when, then| {
        when.method(GET)
            .path("/first")
            .header("x-hook", "GET /first");
        then.status(302).header("location", "/second");
    });
    let second = server.mock(|when, then| {
        when.method(GET)
            .path("/second")
            .header("x-hook", "GET /first");
        then.status(200);
    });
    let paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hook_paths = paths.clone();

    let scenario = scenario!("Hook").register_transaction(transaction!(get_first));
    common::build_load_test(
        configuration(&server.base_url(), "1", "1"),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(move |headers, method, url, user| {
        hook_paths.lock().unwrap().push(url.path().to_string());
        add_x_hook(headers, method, url, user);
    })
    .execute()
    .await
    .unwrap();

    first.assert_calls(1);
    second.assert_calls(1);
    assert_eq!(*paths.lock().unwrap(), vec!["/first".to_string()]);
}

#[cfg(feature = "raw-hyper")]
async fn raw_get_index(user: &mut GooseUser) -> TransactionResult {
    let _ = user.raw_get("/").await?.discard_body().await;
    Ok(())
}

/// A raw hyper request runs the hook once and carries its header.
#[cfg(feature = "raw-hyper")]
#[tokio::test]
async fn the_hook_runs_once_on_a_raw_request() {
    let server = MockServer::start();
    let with_header = server.mock(|when, then| {
        when.method(GET).path("/").header("x-hook", "GET /");
        then.status(200);
    });
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_calls = calls.clone();

    let scenario = scenario!("Hook").register_transaction(transaction!(raw_get_index));
    let metrics = common::build_load_test(
        configuration(&server.base_url(), "1", "1"),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(move |headers, method, url, user| {
        hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        add_x_hook(headers, method, url, user);
    })
    .execute()
    .await
    .unwrap();

    with_header.assert_calls(1);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let failed: usize = metrics.requests.values().map(|r| r.fail_count).sum();
    assert_eq!(failed, 0);
}

/// A GET with a header of its own, then with `raw-hyper` the same GET sent raw.
async fn get_with_own_header(user: &mut GooseUser) -> TransactionResult {
    let builder = user
        .get_request_builder(&GooseMethod::Get, "/")?
        .header("x-own", "visible");
    let request = GooseRequest::builder().set_request_builder(builder).build();
    let _ = user.request(request).await?.discard_body().await;
    #[cfg(feature = "raw-hyper")]
    {
        let builder = user
            .get_request_builder(&GooseMethod::Get, "/raw")?
            .header("x-own", "visible");
        let request = GooseRequest::builder()
            .set_request_builder(builder)
            .raw(true)
            .build();
        let _ = user.request(request).await?.discard_body().await;
    }
    Ok(())
}

/// The request log shows each request's headers as they were before the hook ran:
/// the header the hook adds reaches the server but never the log, so a credential
/// the hook adds is not written to disk. With `raw-hyper`, raw requests too.
#[tokio::test]
async fn the_request_log_never_shows_the_hook_headers() {
    let server = MockServer::start();
    let with_both = server.mock(|when, then| {
        when.method(GET)
            .header("x-own", "visible")
            .header("x-hook-secret", "hook-marker");
        then.status(200);
    });
    let log = std::env::temp_dir().join(format!(
        "goose-before-send-hook-request-log-{}.json",
        std::process::id()
    ));
    let log_path = log.to_str().unwrap();
    let requests = if cfg!(feature = "raw-hyper") { 2 } else { 1 };

    let scenario = scenario!("Hook").register_transaction(transaction!(get_with_own_header));
    let configuration = configuration_with(
        &server.base_url(),
        "1",
        "1",
        &["--request-log", log_path, "--request-format", "json"],
    );
    let metrics = common::build_load_test(configuration, vec![scenario], None, None)
        .set_before_send_hook(|headers, _method, _url, _user| {
            headers.insert("x-hook-secret", "hook-marker".parse().unwrap());
        })
        .execute()
        .await
        .unwrap();
    let written = std::fs::read_to_string(&log).unwrap();
    let _ = std::fs::remove_file(&log);

    with_both.assert_calls(requests);
    let failed: usize = metrics.requests.values().map(|r| r.fail_count).sum();
    assert_eq!(failed, 0);
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), requests, "{}", written);
    for line in lines {
        assert!(line.contains(r#"(\"x-own\", \"visible\")"#), "{}", line);
        assert!(!line.contains("hook-marker"), "{}", line);
        assert!(!line.contains("x-hook-secret"), "{}", line);
    }
}

/// The `Authorization` value for the last token, and the origin it was fetched
/// from, as the Book's token example stores them.
#[derive(Clone)]
struct OriginToken {
    bearer: String,
    origin: String,
}

/// The Book's token example's hook: the token goes only to the origin it was
/// fetched from.
fn add_origin_token(
    headers: &mut http::HeaderMap,
    _method: &http::Method,
    url: &url::Url,
    user: &GooseUser,
) {
    if let Some(token) = user.get_session_data::<OriginToken>() {
        if url.origin().ascii_serialization() != token.origin {
            return;
        }
        if let Ok(value) = token.bearer.parse() {
            headers.insert("authorization", value);
        }
    }
}

/// The Book's token example's `fetch_token`: an error status fails the
/// transaction and keeps the old token.
async fn fetch_token(
    user: &mut GooseUser,
    path: &str,
    params: &[(&str, &str)],
) -> TransactionResult {
    let origin = user.base_url.origin().ascii_serialization();
    let token = user
        .post_form(path, params)
        .await?
        .response?
        .error_for_status()?
        .text()
        .await?;
    let bearer = format!("Bearer {}", token.trim());
    user.set_session_data(OriginToken { bearer, origin });
    Ok(())
}

async fn login(user: &mut GooseUser) -> TransactionResult {
    fetch_token(user, "/login", &[("username", "test_user")]).await
}

async fn refresh(user: &mut GooseUser) -> TransactionResult {
    fetch_token(user, "/token/refresh", &[]).await
}

async fn list_orders(user: &mut GooseUser) -> TransactionResult {
    let _ = user.get("/api/orders").await?.discard_body().await;
    Ok(())
}

/// A refresh that gets an error status fails, and the next request carries the
/// token the login stored, not the error's body.
#[tokio::test]
async fn a_failed_refresh_keeps_the_old_token() {
    let server = MockServer::start();
    let login_mock = server.mock(|when, then| {
        when.method(POST).path("/login");
        then.status(200).body("tok-1\n");
    });
    let refresh_mock = server.mock(|when, then| {
        when.method(POST).path("/token/refresh");
        then.status(503).body("Unavailable");
    });
    let orders = server.mock(|when, then| {
        when.method(GET)
            .path("/api/orders")
            .header("authorization", "Bearer tok-1");
        then.status(200);
    });

    let scenario = scenario!("Api")
        .register_transaction(transaction!(login).set_on_start())
        .register_transaction(transaction!(list_orders))
        .register_transaction(transaction!(refresh));
    let metrics = common::build_load_test(
        configuration(&server.base_url(), "1", "2"),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(add_origin_token)
    .execute()
    .await
    .unwrap();

    login_mock.assert_calls(1);
    refresh_mock.assert_calls(2);
    orders.assert_calls(2);
    let transactions = &metrics.transactions[0];
    assert_eq!(transactions[1].success_count, 2);
    assert_eq!(transactions[1].fail_count, 0);
    assert_eq!(transactions[2].success_count, 0);
    assert_eq!(transactions[2].fail_count, 2);
}

/// The Book's API key example's hook: the key goes only to `api_origin`.
fn api_key_hook(
    api_origin: String,
) -> impl Fn(&mut http::HeaderMap, &http::Method, &url::Url, &GooseUser) + Send + Sync + 'static {
    move |headers, _method, url, _user| {
        if url.origin().ascii_serialization() != api_origin.trim_end_matches('/') {
            return;
        }
        if let Ok(value) = "ApiKey key-1".parse() {
            headers.insert("authorization", value);
        }
    }
}

/// Runs a login and then `/api/orders` twice with `--sticky-follow`, where the
/// first `/api/orders` redirects to another origin, so the user's base URL moves
/// there. `make_hook` is given the target's origin. Returns the calls to the
/// other origin with and without an `Authorization` header.
async fn sticky_redirect_calls<F, H>(make_hook: F) -> (usize, usize)
where
    F: FnOnce(String) -> H,
    H: Fn(&mut http::HeaderMap, &http::Method, &url::Url, &GooseUser) + Send + Sync + 'static,
{
    let target = MockServer::start();
    let other = MockServer::start();
    target.mock(|when, then| {
        when.method(POST).path("/login");
        then.status(200).body("tok-1");
    });
    let redirect = target.mock(|when, then| {
        when.method(GET).path("/api/orders");
        then.status(302)
            .header("location", other.url("/api/orders").as_str());
    });
    let with_credential = other.mock(|when, then| {
        when.method(GET)
            .path("/api/orders")
            .header_exists("authorization");
        then.status(200);
    });
    let without_credential = other.mock(|when, then| {
        when.method(GET)
            .path("/api/orders")
            .header_missing("authorization");
        then.status(200);
    });

    let scenario = scenario!("Api")
        .register_transaction(transaction!(login).set_on_start())
        .register_transaction(transaction!(list_orders));
    common::build_load_test(
        configuration_with(&target.base_url(), "1", "2", &["--sticky-follow"]),
        vec![scenario],
        None,
        None,
    )
    .set_before_send_hook(make_hook(target.base_url()))
    .execute()
    .await
    .unwrap();

    // The redirect is followed once; the second request goes to the other
    // origin directly.
    redirect.assert_calls(1);
    (with_credential.calls(), without_credential.calls())
}

/// After a redirect followed with `--sticky-follow` moves the user to another
/// origin, the token example's hook sends that origin no token.
#[tokio::test]
async fn a_sticky_redirect_takes_no_token_to_another_origin() {
    let (with, without) = sticky_redirect_calls(|_| add_origin_token).await;
    assert_eq!(with, 0);
    assert_eq!(without, 2);
}

/// After a redirect followed with `--sticky-follow` moves the user to another
/// origin, the API key example's hook sends that origin no key.
#[tokio::test]
async fn a_sticky_redirect_takes_no_api_key_to_another_origin() {
    let (with, without) = sticky_redirect_calls(api_key_hook).await;
    assert_eq!(with, 0);
    assert_eq!(without, 2);
}
