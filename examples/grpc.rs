//! Load test unary and client streaming gRPC calls with Goose.
//!
//! Run `cargo run --example grpc -- --users 20 --run-time 15s` for a local
//! server, or pass its HTTP address with `--host`.

use futures::stream;
use goose::config::GooseConfiguration;
use goose::prelude::*;
use http::uri::PathAndQuery;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tonic::client::Grpc;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Code, Request, Response, Status};
use tonic_prost::ProstCodec;

const CHUNK_SIZE: usize = 64 * 1024;
const CHUNK_COUNT: usize = 16;
const FAIL_EVERY: usize = 10;
const UNARY: &str = "/example.Load/Unary";
const UPLOAD: &str = "/example.Load/Upload";

#[derive(Clone, prost::Message)]
struct Chunk {
    #[prost(bytes = "bytes", tag = "1")]
    data: bytes::Bytes,
    #[prost(bool, tag = "2")]
    reject: bool,
}

#[derive(prost::Message)]
struct Reply {}

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    let mut config = GooseConfiguration::parse_args_default_or_exit();
    if config.host.is_none() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        config.host = Some(format!("http://{}", listener.local_addr()?));
        let incoming = tonic::transport::server::TcpIncoming::from(listener);
        tokio::spawn(
            Server::builder()
                .add_service(local::Load)
                .serve_with_incoming(incoming),
        );
    }
    GooseAttack::initialize_with_config(config)?
        .register_scenario(
            scenario!("GrpcUser")
                .set_wait_time(Duration::from_millis(100), Duration::from_millis(500))?
                .register_transaction(transaction!(connect).set_name("connect").set_on_start())
                .register_transaction(transaction!(unary).set_name("unary"))
                .register_transaction(transaction!(upload).set_name("upload")),
        )
        .execute()
        .await?;
    Ok(())
}

#[derive(Clone)]
struct Session {
    channel: Result<Channel, String>,
    unary_calls: usize,
}

async fn connect(user: &mut GooseUser) -> TransactionResult {
    let channel = async {
        Endpoint::from_shared(user.base_url.to_string())?
            .connect()
            .await
    }
    .await
    .map_err(|e| e.to_string());
    let result = channel
        .as_ref()
        .map(|_| ())
        .map_err(|e| Box::new(TransactionError::Custom(e.clone())));
    user.set_session_data(Session {
        channel,
        unary_calls: 0,
    });
    result
}

enum CallError {
    Transport(String),
    Status(Status),
}

async fn client(user: &GooseUser) -> Result<Grpc<Channel>, CallError> {
    let channel = user
        .get_session_data_unchecked::<Session>()
        .channel
        .clone()
        .map_err(CallError::Transport)?;
    let mut client = Grpc::new(channel);
    client
        .ready()
        .await
        .map_err(|e| CallError::Transport(e.to_string()))?;
    Ok(client)
}

async fn unary(user: &mut GooseUser) -> TransactionResult {
    let session = user.get_session_data_unchecked_mut::<Session>();
    session.unary_calls += 1;
    let request = Chunk {
        reject: session.unary_calls.is_multiple_of(FAIL_EVERY),
        ..Default::default()
    };
    let started = Instant::now();
    let result = async {
        client(user)
            .await?
            .unary(
                Request::new(request),
                PathAndQuery::from_static(UNARY),
                ProstCodec::default(),
            )
            .await
            .map_err(CallError::Status)
    }
    .await;
    record(user, result, &[("unary", started.elapsed())]).await
}

async fn upload(user: &mut GooseUser) -> TransactionResult {
    let data = bytes::Bytes::from(vec![0; CHUNK_SIZE]);
    let last_chunk = Arc::new(OnceLock::new());
    let sent = last_chunk.clone();
    let chunks = stream::iter((1..=CHUNK_COUNT).map(move |i| {
        if i == CHUNK_COUNT {
            let _ = sent.set(Instant::now());
        }
        Chunk {
            data: data.clone(),
            reject: false,
        }
    }));
    let started = Instant::now();
    let result = async {
        client(user)
            .await?
            .client_streaming(
                Request::new(chunks),
                PathAndQuery::from_static(UPLOAD),
                ProstCodec::default(),
            )
            .await
            .map_err(CallError::Status)
    }
    .await;
    let finished = Instant::now();
    let mut times = vec![("upload", finished - started)];
    if let Some(sent) = last_chunk.get() {
        times.push(("upload_tail", finished.saturating_duration_since(*sent)));
    }
    record(user, result, &times).await
}

async fn record(
    user: &mut GooseUser,
    result: Result<Response<Reply>, CallError>,
    times: &[(&str, Duration)],
) -> TransactionResult {
    let (code, error) = match &result {
        Ok(_) => (Some(Code::Ok), None),
        Err(CallError::Status(status)) => (Some(status.code()), Some(status.message())),
        Err(CallError::Transport(message)) => (None, Some(message.as_str())),
    };
    for &(name, elapsed) in times {
        user.record_custom_request_duration(
            "GRPC",
            name,
            elapsed,
            code == Some(Code::Ok),
            code.map(|code| code as u16),
            error,
        )
        .await?;
    }
    match error {
        Some(message) => Err(Box::new(TransactionError::Custom(message.to_owned()))),
        None => Ok(()),
    }
}

mod local {
    use super::*;
    use std::convert::Infallible;
    use std::task::{Context, Poll};
    use tonic::body::Body;
    use tonic::codegen::{BoxFuture, Service};
    use tonic::server::{ClientStreamingService, Grpc, NamedService, UnaryService};

    #[derive(Clone)]
    pub(super) struct Load;

    impl NamedService for Load {
        const NAME: &'static str = "example.Load";
    }

    impl UnaryService<Chunk> for Load {
        type Response = Reply;
        type Future = BoxFuture<Response<Reply>, Status>;

        fn call(&mut self, request: Request<Chunk>) -> Self::Future {
            Box::pin(async move {
                if request.into_inner().reject {
                    return Err(Status::invalid_argument("requested unary failure"));
                }
                Ok(Response::new(Reply {}))
            })
        }
    }

    impl ClientStreamingService<Chunk> for Load {
        type Response = Reply;
        type Future = BoxFuture<Response<Reply>, Status>;

        fn call(&mut self, request: Request<tonic::Streaming<Chunk>>) -> Self::Future {
            Box::pin(async move {
                let mut chunks = request.into_inner();
                while chunks.message().await?.is_some() {}
                Ok(Response::new(Reply {}))
            })
        }
    }

    impl Service<http::Request<Body>> for Load {
        type Response = http::Response<Body>;
        type Error = Infallible;
        type Future = BoxFuture<Self::Response, Self::Error>;

        fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, request: http::Request<Body>) -> Self::Future {
            Box::pin(async move {
                let mut grpc = Grpc::new(ProstCodec::default());
                Ok(match request.uri().path() {
                    UNARY => grpc.unary(Load, request).await,
                    UPLOAD => grpc.client_streaming(Load, request).await,
                    _ => Status::unimplemented("unknown method").into_http(),
                })
            })
        }
    }
}
