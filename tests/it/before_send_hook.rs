//! `GooseAttack::set_before_send_hook`: a hook that changes every request's
//! headers just before it is sent.

use httpmock::{Method::GET, MockServer};

use crate::common;

use goose::config::GooseConfiguration;
use goose::prelude::*;

/// A token a transaction stores in the user's session data.
#[derive(Clone)]
struct Token(String);

/// Each user runs its scenario `iterations` times, all users started at once.
fn configuration(server: &MockServer, users: &str, iterations: &str) -> GooseConfiguration {
    GooseConfiguration::parse_args_default(&[
        "--host",
        &server.base_url(),
        "--users",
        users,
        "--increase-rate",
        users,
        "--iterations",
        iterations,
        "--co-mitigation",
        "disabled",
        "--quiet",
    ])
    .unwrap()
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
    let metrics =
        common::build_load_test(configuration(&server, "1", "3"), vec![scenario], None, None)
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
        configuration(&server, "1", "1"),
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
    let metrics =
        common::build_load_test(configuration(&server, "2", "2"), vec![scenario], None, None)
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
        configuration(&server, "1", "2"),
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
    common::build_load_test(configuration(&server, "1", "2"), vec![scenario], None, None)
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
    common::build_load_test(configuration(&server, "1", "1"), vec![scenario], None, None)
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
