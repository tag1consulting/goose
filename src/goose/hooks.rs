//! An experimental request-hook layer, off by default behind the
//! `request-hooks` Cargo feature. Exists to prototype and benchmark the
//! design at `src/docs/goose-book/src/design/request-hooks.md`; not a
//! supported public API yet. Every type here may change or disappear
//! without a deprecation cycle while the feature is unreleased.

use std::cell::OnceCell;
use std::sync::Arc;

use http::{HeaderMap, Method, StatusCode};
use url::Url;

use crate::goose::GooseUser;

/// The error a transport (today, reqwest; tomorrow, maybe a raw hyper
/// client) returned instead of a response. A thin wrapper, not
/// `reqwest::Error` itself, so a hook never has to name a specific client's
/// error type.
#[derive(Debug, Clone)]
pub struct TransportError(pub(crate) String);

impl TransportError {
    pub(crate) fn new(e: &reqwest::Error) -> Self {
        TransportError(e.to_string())
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What a `before_send` hook sees and can mutate: one `&mut` borrow of the
/// request actually about to be sent, re-borrowed per accessor call so a
/// hook can call `headers_mut()` and `method()`/`url()` in any order
/// without the borrow checker treating them as held simultaneously.
///
/// `url()` is the one accessor that costs anything beyond a header lookup:
/// converting reqwest's `url::Url` into an `http::Uri` is a parse, done at
/// most once per request no matter how many hooks call it, and never done
/// at all for a hook that only touches headers.
pub struct HookRequestParts<'a> {
    request: &'a mut reqwest::Request,
    uri_cache: Option<http::Uri>,
}

impl<'a> HookRequestParts<'a> {
    pub fn new(request: &'a mut reqwest::Request) -> Self {
        HookRequestParts {
            request,
            uri_cache: None,
        }
    }

    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        self.request.headers_mut()
    }

    pub fn method(&self) -> &Method {
        self.request.method()
    }

    /// The request's URL as an `http::Uri`, parsed and cached on first call.
    pub fn url(&mut self) -> &http::Uri {
        if self.uri_cache.is_none() {
            self.uri_cache = Some(
                self.request
                    .url()
                    .as_str()
                    .parse()
                    .expect("a built request's URL is already a valid URI"),
            );
        }
        self.uri_cache.as_ref().unwrap()
    }
}

/// What an `on_response` hook sees: borrowed response parts, never the
/// body. `url()` is lazily converted the same way `HookRequestParts::url`
/// is, but through a `OnceCell` rather than a plain field, since this side
/// only ever hands out a shared reference.
pub struct HookResponseParts<'a> {
    status: StatusCode,
    headers: &'a HeaderMap,
    url: &'a Url,
    uri_cache: OnceCell<http::Uri>,
}

impl<'a> HookResponseParts<'a> {
    pub(crate) fn new(status: StatusCode, headers: &'a HeaderMap, url: &'a Url) -> Self {
        HookResponseParts {
            status,
            headers,
            url,
            uri_cache: OnceCell::new(),
        }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        self.headers
    }

    pub fn url(&self) -> &http::Uri {
        self.uri_cache.get_or_init(|| {
            self.url
                .as_str()
                .parse()
                .expect("a received response's URL is already a valid URI")
        })
    }
}

/// What an `on_response` hook returns.
#[derive(Debug, Clone, Copy)]
pub enum ResponseOutcome {
    /// Use this response (or error) as the request's final result.
    Accept,
    /// Ask Goose to retry. Honored only when the retry's registration
    /// allows it for this request's method (see [`RetryPolicy`]) and the
    /// attempt cap hasn't been reached; otherwise treated as `Accept`.
    /// `hide_this_attempt` only marks the retried attempt as one whose time
    /// Goose should also add to `hidden_time_us`. It carries no duration:
    /// Goose always measures the attempt itself.
    Retry { hide_this_attempt: bool },
}

/// Whether an `on_response` hook's `Retry` is honored for a non-idempotent
/// method. By default it is not: replaying a `POST` against a live backend
/// can repeat a side effect the first attempt already caused, and Goose has
/// no way to tell whether it did.
#[derive(Debug, Clone, Copy, Default)]
pub struct RetryPolicy {
    allow_non_idempotent: bool,
}

impl RetryPolicy {
    pub fn allow_non_idempotent(mut self) -> Self {
        self.allow_non_idempotent = true;
        self
    }

    pub(crate) fn permits(&self, method: &Method) -> bool {
        self.allow_non_idempotent || super::is_idempotent(method)
    }
}

/// A `before_send` hook: `Send + Sync` so it can be shared across every
/// user's thread, taking `&mut GooseUser` so it can read or write session
/// data (e.g. a token an `on_response` hook stashed on an earlier request).
pub type BeforeSendHook = Arc<dyn Fn(&mut HookRequestParts, &mut GooseUser) + Send + Sync>;

/// An `on_response` hook; see [`BeforeSendHook`] for why it takes
/// `&mut GooseUser`.
pub type OnResponseHook = Arc<
    dyn Fn(Result<&HookResponseParts, &TransportError>, &mut GooseUser) -> ResponseOutcome
        + Send
        + Sync,
>;

/// An async `before_send` hook, for a hook that must do I/O, such as an
/// external token refresh. It takes the request's headers, moved out of the
/// request, and returns the headers to send, rather than borrowing through
/// `HookRequestParts`: a borrow of the request cannot be held across the
/// `.await` by a trait object without a higher rank lifetime bound. The
/// boxed future is paid only when an async hook is registered.
pub type AsyncBeforeSendHook =
    Arc<dyn Fn(HeaderMap) -> futures::future::BoxFuture<'static, HeaderMap> + Send + Sync>;

/// Every hook a `GooseAttack` registered, shared read only by every
/// `GooseUser` through one `Arc` once the attack starts.
#[derive(Default, Clone)]
pub struct HookSet {
    pub(crate) before_send: Vec<BeforeSendHook>,
    pub(crate) before_send_async: Vec<AsyncBeforeSendHook>,
    pub(crate) on_response: Vec<(OnResponseHook, RetryPolicy)>,
}

impl HookSet {
    /// Whether any `before_send` hook, sync or async, is registered: the
    /// check both call sites in `GooseUser` need, kept in one place.
    pub(crate) fn has_before_send(&self) -> bool {
        !self.before_send.is_empty() || !self.before_send_async.is_empty()
    }
}

/// A closure isn't `Debug`; `GooseUser`'s derived `Debug` only needs to know
/// how many of each hook are registered.
impl std::fmt::Debug for HookSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookSet")
            .field("before_send", &self.before_send.len())
            .field("before_send_async", &self.before_send_async.len())
            .field("on_response", &self.on_response.len())
            .finish()
    }
}

/// How many times Goose will resend a request an `on_response` hook asks to
/// retry, including the first attempt. A hook's `Retry` past this cap is
/// treated as `Accept` with the response already in hand.
pub(crate) const MAX_ATTEMPTS: u32 = 3;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GooseConfiguration;
    use httpmock::{
        Method::{GET, POST},
        MockServer,
    };
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    fn user(server: &MockServer) -> GooseUser {
        let configuration = GooseConfiguration::parse_args_default(&[] as &[&str]).unwrap();
        GooseUser::single(server.base_url().parse().unwrap(), &configuration).unwrap()
    }

    /// A `before_send` hook runs once on each attempt, on the request as the
    /// load test built it: a hook that appends a header sends it once on the
    /// retry too, not once for each time the hook has run.
    #[tokio::test]
    async fn a_retry_runs_before_send_once() {
        let server = MockServer::start();
        let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
        let recorded = seen.clone();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/").is_true(move |request| {
                let count = request.headers().get_all("x-trace").iter().count();
                recorded.lock().unwrap().push(count);
                true
            });
            then.status(200);
        });
        let retried = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut user = user(&server)
            .with_before_send_hook(|request, _user| {
                request
                    .headers_mut()
                    .append("x-trace", http::HeaderValue::from_static("1"));
            })
            .with_on_response_hook(
                move |_response, _user| {
                    if retried.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        ResponseOutcome::Accept
                    } else {
                        ResponseOutcome::Retry {
                            hide_this_attempt: false,
                        }
                    }
                },
                RetryPolicy::default(),
            );

        let goose = user.get("/").await.unwrap();
        assert_eq!(goose.request.attempts, 2);
        mock.assert_calls(2);
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|&count| count == 1), "{:?}", *seen);
    }

    /// How long the mock server waits before each response in the retry
    /// tests, so each attempt takes at least this long.
    const DELAY: Duration = Duration::from_millis(50);

    /// A GET to a server that always answers 503 after `DELAY`, with one
    /// `on_response` hook that retries a 503 once, hiding the retried
    /// attempt's time when `hide`.
    async fn retry_a_503_once(hide: bool) -> crate::metrics::GooseRequestMetric {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/");
            then.status(503).delay(DELAY);
        });
        let retried = AtomicBool::new(false);
        let mut user = user(&server).with_on_response_hook(
            move |response, _user| match response {
                Ok(parts)
                    if parts.status() == StatusCode::SERVICE_UNAVAILABLE
                        && !retried.swap(true, Ordering::Relaxed) =>
                {
                    ResponseOutcome::Retry {
                        hide_this_attempt: hide,
                    }
                }
                _ => ResponseOutcome::Accept,
            },
            RetryPolicy::default(),
        );
        let goose = user.get("/").await.unwrap();
        mock.assert_calls(2);
        goose.request
    }

    /// A retried 503 is sent twice and `response_time` covers both attempts;
    /// with the attempt not hidden, `hidden_time_us` stays 0.
    #[tokio::test]
    async fn a_503_retried_once_counts_both_attempts() {
        let metric = retry_a_503_once(false).await;
        assert_eq!(metric.attempts, 2);
        assert!(
            metric.response_time >= 2 * DELAY.as_millis() as u64,
            "{}",
            metric.response_time
        );
        assert_eq!(metric.hidden_time_us, 0);
        assert_eq!(metric.status_code, 503);
    }

    /// A hidden retry adds its own time to `hidden_time_us`, and
    /// `response_time` still covers both attempts: hiding never shortens it.
    #[tokio::test]
    async fn a_hidden_retry_sets_hidden_time_and_keeps_response_time() {
        let metric = retry_a_503_once(true).await;
        assert_eq!(metric.attempts, 2);
        assert!(
            metric.response_time >= 2 * DELAY.as_millis() as u64,
            "{}",
            metric.response_time
        );
        assert!(
            metric.hidden_time_us >= DELAY.as_micros() as u64,
            "{}",
            metric.hidden_time_us
        );
        // Only the retried attempt is hidden, not the first.
        let total_us = metric.response_time * 1000 + metric.response_time_fraction_us as u64;
        assert!(metric.hidden_time_us < total_us, "{:?}", metric);
    }

    /// Under the default policy a POST is not retried: it is sent once,
    /// `attempts` stays 1, and a hook registered after the one that asked for
    /// the retry still sees the response.
    #[tokio::test]
    async fn a_post_is_not_retried_by_default() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(POST).path("/");
            then.status(503);
        });
        let second_saw = Arc::new(AtomicU32::new(0));
        let counter = second_saw.clone();
        let mut user = user(&server)
            .with_on_response_hook(
                |_response, _user| ResponseOutcome::Retry {
                    hide_this_attempt: false,
                },
                RetryPolicy::default(),
            )
            .with_on_response_hook(
                move |response, _user| {
                    assert_eq!(response.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
                    counter.fetch_add(1, Ordering::Relaxed);
                    ResponseOutcome::Accept
                },
                RetryPolicy::default(),
            );
        let goose = user.post("/", "body").await.unwrap();
        assert_eq!(goose.request.attempts, 1);
        assert_eq!(second_saw.load(Ordering::Relaxed), 1);
        mock.assert_calls(1);
    }

    /// A hook that always asks to retry stops at `MAX_ATTEMPTS` sends.
    #[tokio::test]
    async fn retries_stop_at_the_attempt_cap() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(GET).path("/");
            then.status(503);
        });
        let mut user = user(&server).with_on_response_hook(
            |_response, _user| ResponseOutcome::Retry {
                hide_this_attempt: false,
            },
            RetryPolicy::default(),
        );
        let goose = user.get("/").await.unwrap();
        assert_eq!(goose.request.attempts, MAX_ATTEMPTS);
        mock.assert_calls(MAX_ATTEMPTS as usize);
    }

    /// A retry of a request whose body can't be cloned is refused like any
    /// other: the request is sent once and a hook registered after the one
    /// that asked still sees the response.
    #[tokio::test]
    async fn a_body_that_cannot_be_cloned_is_not_retried() {
        let server = MockServer::start();
        let mock = server.mock(|when, then| {
            when.method(httpmock::Method::PUT).path("/");
            then.status(503);
        });
        let second_saw = Arc::new(AtomicU32::new(0));
        let counter = second_saw.clone();
        let mut user = user(&server)
            .with_on_response_hook(
                |_response, _user| ResponseOutcome::Retry {
                    hide_this_attempt: false,
                },
                RetryPolicy::default(),
            )
            .with_on_response_hook(
                move |_response, _user| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    ResponseOutcome::Accept
                },
                RetryPolicy::default(),
            );
        // A body wrapped this way is streamed, so it can't be cloned.
        let request_builder = user
            .get_request_builder(&crate::goose::GooseMethod::Put, "/")
            .unwrap()
            .body(reqwest::Body::wrap(String::from("streamed")));
        let request = crate::goose::GooseRequest::builder()
            .set_request_builder(request_builder)
            .build();
        let goose = user.request(request).await.unwrap();
        assert_eq!(goose.request.attempts, 1);
        assert_eq!(second_saw.load(Ordering::Relaxed), 1);
        mock.assert_calls(1);
    }

    /// The response a retry replaces is read to the end before the retry is
    /// sent, so the retry goes out on the same connection rather than a
    /// second one while the first is still busy with an unread body.
    #[tokio::test]
    async fn a_retry_reuses_the_connection() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        // Larger than the client reads ahead, so it stays on the connection
        // until read.
        const BODY: usize = 256 * 1024;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        {
            let connections = connections.clone();
            let requests = requests.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    connections.fetch_add(1, Ordering::SeqCst);
                    let requests = requests.clone();
                    std::thread::spawn(move || {
                        let mut pending = Vec::new();
                        let mut buffer = [0u8; 4096];
                        loop {
                            while !pending.windows(4).any(|w| w == b"\r\n\r\n") {
                                match stream.read(&mut buffer) {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => pending.extend_from_slice(&buffer[..n]),
                                }
                            }
                            let end = pending.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                            pending.drain(..end + 4);
                            let response = if requests.fetch_add(1, Ordering::SeqCst) == 0 {
                                let mut r = format!(
                                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\n\r\n",
                                    BODY
                                )
                                .into_bytes();
                                r.extend(std::iter::repeat_n(b'x', BODY));
                                r
                            } else {
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()
                            };
                            if stream.write_all(&response).is_err() {
                                return;
                            }
                        }
                    });
                }
            });
        }

        let configuration = GooseConfiguration::parse_args_default(&[] as &[&str]).unwrap();
        let retried = AtomicBool::new(false);
        let mut user = GooseUser::single(
            format!("http://{}", address).parse().unwrap(),
            &configuration,
        )
        .unwrap()
        .with_on_response_hook(
            move |_response, _user| {
                if retried.swap(true, Ordering::Relaxed) {
                    ResponseOutcome::Accept
                } else {
                    ResponseOutcome::Retry {
                        hide_this_attempt: false,
                    }
                }
            },
            RetryPolicy::default(),
        );
        let goose = user.get("/").await.unwrap();
        assert_eq!(goose.request.attempts, 2);
        assert_eq!(goose.request.status_code, 200);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }
}
