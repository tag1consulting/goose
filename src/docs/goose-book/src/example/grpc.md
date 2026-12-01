# gRPC Load Test

Each user in [examples/grpc.rs](https://github.com/tag1consulting/goose/blob/main/examples/grpc.rs) opens one tonic channel and reuses it for unary calls and client streaming uploads. Every tenth unary call per user asks the server to return `InvalidArgument` (3). An upload sends 16 chunks of 64 KiB each. Change `CHUNK_SIZE` and `CHUNK_COUNT` to compare chunk sizes at a fixed payload size.

Run against the built in loopback server, or pass `--host http://HOST:PORT` for a service implementing the example's messages and methods.

```bash
cargo run --example grpc -- --users 20 --increase-rate 20 --run-time 15s --no-reset-metrics
```

`unary` and `upload` time the whole call. `upload_tail` starts when tonic takes the last chunk from the client stream and ends when the final response arrives. That interval includes any remaining buffering and transmission. If the call ends before tonic takes the last chunk, only `upload` has a duration. Each interval counts as a request in Goose.

A successful response supplies `Code::Ok`. A tonic status supplies its code and message. A connection error has no status. The example records each interval, then returns a transaction error for a failed call.

```rust,ignore
user.record_custom_request_duration(
    "GRPC",
    name,
    elapsed,
    code == Some(Code::Ok),
    code.map(|code| code as u16),
    error,
)
.await?;
```

In this local run, code 0 is gRPC OK. Goose also stores a custom request with no status as 0. The failure count distinguishes the outcomes.

```text
 Name                     |        # reqs |        # fails |    req/s |  fail/s
 GRPC unary               |           530 |      40 (7.5%) |    33.12 |    2.50
 GRPC upload              |           517 |         0 (0%) |    32.31 |    0.00
 GRPC upload_tail         |           517 |         0 (0%) |    32.31 |    0.00
 Aggregated               |         1,564 |      40 (2.6%) |    97.75 |    2.50
 Name                     |                                        Status codes
 GRPC unary               |                                     490 [0], 40 [3]
 GRPC upload              |                                             517 [0]
 GRPC upload_tail         |                                             517 [0]
 Aggregated               |                                   40 [3], 1,524 [0]
```

## Limits

Goose applies `--throttle-requests` to its HTTP client. Custom calls bypass it: with the throttle set to 1, five users completed 51 unary calls and 50 uploads over a five second hold. Set a scenario wait time to pace users. Per second graphs place a custom duration in the second it is recorded. With a three second delay in the unary handler, a 3,004.743 ms call starting in second 0 appeared in second 3.
