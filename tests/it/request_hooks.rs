//! The experimental `request-hooks` feature, through a whole load test: a
//! hook registered on the `GooseAttack` reaches every request a user sends.
//! The hook paths themselves are tested in `src/goose/hooks.rs`.

use httpmock::{Method::GET, MockServer};

use crate::common;

use goose::config::GooseConfiguration;
use goose::goose::hooks::{ResponseOutcome, RetryPolicy};
use goose::prelude::*;

async fn get_index(user: &mut GooseUser) -> TransactionResult {
    let _goose = user.get("/").await?;
    Ok(())
}

/// A `before_send` hook registered on the `GooseAttack` adds a header, and
/// the server receives it on every request; an `on_response` hook sees every
/// response.
#[tokio::test]
async fn a_before_send_header_reaches_the_server() {
    let server = MockServer::start();
    let with_header = server.mock(|when, then| {
        when.method(GET).path("/").header("x-hook", "yes");
        then.status(200);
    });
    let without_header = server.mock(|when, then| {
        when.method(GET).path("/").header_missing("x-hook");
        then.status(500);
    });
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = seen.clone();

    let configuration = GooseConfiguration::parse_args_default(&[
        "--host",
        &server.base_url(),
        "--users",
        "1",
        "--increase-rate",
        "1",
        "--iterations",
        "2",
        "--co-mitigation",
        "disabled",
        "--quiet",
    ])
    .unwrap();
    let scenario = scenario!("Hooks").register_transaction(transaction!(get_index));
    let metrics = common::build_load_test(configuration, vec![scenario], None, None)
        .register_before_send_hook(|request, _user| {
            request
                .headers_mut()
                .insert("x-hook", http::HeaderValue::from_static("yes"));
        })
        .register_on_response_hook(
            move |_response, _user| {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ResponseOutcome::Accept
            },
            RetryPolicy::default(),
        )
        .execute()
        .await
        .unwrap();

    with_header.assert_calls(2);
    without_header.assert_calls(0);
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 2);
    let failed: usize = metrics.requests.values().map(|r| r.fail_count).sum();
    assert_eq!(failed, 0);
}
