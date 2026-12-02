//! Load test unary and client streaming gRPC calls with Goose.
//!
//! Run `cargo run --example grpc -- --users 20 --run-time 15s` for a local
//! server, or pass its HTTP address with `--host`.
//!
//! ## License
//!
//! Copyright 2020-2026 Jeremy Andrews
//!
//! Licensed under the Apache License, Version 2.0 (the "License");
//! you may not use this file except in compliance with the License.
//! You may obtain a copy of the License at
//!
//! <http://www.apache.org/licenses/LICENSE-2.0>
//!
//! Unless required by applicable law or agreed to in writing, software
//! distributed under the License is distributed on an "AS IS" BASIS,
//! WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//! See the License for the specific language governing permissions and
//! limitations under the License.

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
    channel: Channel,
    unary_calls: usize,
}

async fn connect(user: &mut GooseUser) -> TransactionResult {
    let endpoint = Endpoint::from_shared(user.base_url.to_string())
        .map_err(|e| Box::new(TransactionError::Custom(e.to_string())))?;
    user.set_session_data(Session {
        channel: endpoint
            .connect_timeout(Duration::from_secs(5))
            .connect_lazy(),
        unary_calls: 0,
    });
    Ok(())
}

enum CallError {
    Transport(String),
    Status(Status),
}

fn session(user: &mut GooseUser) -> Result<&mut Session, CallError> {
    user.get_session_data_mut::<Session>()
        .ok_or_else(|| CallError::Transport("invalid gRPC endpoint".to_owned()))
}

async fn client(session: &Session) -> Result<Grpc<Channel>, CallError> {
    let mut client = Grpc::new(session.channel.clone());
    client
        .ready()
        .await
        .map_err(|e| CallError::Transport(e.to_string()))?;
    Ok(client)
}

async fn unary(user: &mut GooseUser) -> TransactionResult {
    let started = Instant::now();
    let result = async {
        let session = session(user)?;
        session.unary_calls += 1;
        let request = Chunk {
            reject: session.unary_calls.is_multiple_of(FAIL_EVERY),
            ..Default::default()
        };
        client(session)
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

/// Measure the tail when tonic polls the final chunk, since the stream can be
/// buffered before the server receives it.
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
        client(session(user)?)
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
        Err(CallError::Status(status)) => {
            let code = status.code();
            let message = if status.message().is_empty() {
                code.description()
            } else {
                status.message()
            };
            (Some(code), Some(message))
        }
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

/// Handwritten dispatch keeps the loopback server buildable without protoc.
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

#[cfg(test)]
mod tests {
    use super::*;
    use goose::logger::GooseLog;
    use tokio::net::TcpSocket;

    #[tokio::test]
    async fn user_recovers_when_server_starts_after_first_call() {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let host = format!("http://{}", socket.local_addr().unwrap());
        let mut user =
            GooseUser::single(host.parse().unwrap(), &GooseConfiguration::default()).unwrap();

        connect(&mut user).await.unwrap();
        unary(&mut user).await.unwrap_err();
        let incoming = tonic::transport::server::TcpIncoming::from(socket.listen(16).unwrap());
        let server = tokio::spawn(
            Server::builder()
                .add_service(local::Load)
                .serve_with_incoming(incoming),
        );
        unary(&mut user).await.unwrap();
        upload(&mut user).await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn empty_status_message_records_the_code_description() {
        let config =
            GooseConfiguration::parse_args_default(&["--request-log", "requests.log"]).unwrap();
        let mut user = GooseUser::single("http://127.0.0.1".parse().unwrap(), &config).unwrap();
        let (sender, receiver) = flume::unbounded();
        user.logger = Some(sender);
        let result = Err(CallError::Status(Status::invalid_argument("")));
        let error = record(&mut user, result, &[("unary", Duration::ZERO)])
            .await
            .unwrap_err();
        let message = Code::InvalidArgument.description();
        assert!(matches!(*error, TransactionError::Custom(ref text) if text == message));
        let Some(GooseLog::Request(metric)) = receiver.try_recv().unwrap() else {
            panic!("expected request log");
        };
        assert!(!metric.success);
        assert_eq!(metric.status_code, 3);
        assert_eq!(metric.error, message);
    }
}
