# gRPC Load Test

Each user in [examples/grpc.rs](https://github.com/tag1consulting/goose/blob/main/examples/grpc.rs) creates one tonic channel and reuses it for unary calls and client streaming uploads. The first call connects, and later calls can reconnect if the service was unavailable. Every tenth unary call per user asks the server to return `InvalidArgument` (3). An upload sends 16 chunks of 64 KiB each. Change `CHUNK_SIZE` and `CHUNK_COUNT` to compare chunk sizes at a fixed payload size.

Run against the built in loopback server, or pass `--host http://HOST:PORT` for a service implementing the example's messages and methods.

```bash
cargo run --example grpc -- --users 20 --increase-rate 20 --run-time 15s
```

`unary` and `upload` time the whole call. `upload_tail` starts when tonic takes the last chunk from the client stream and ends when the final response arrives. That interval includes any remaining buffering and transmission. If the call ends before tonic takes the last chunk, only `upload` has a duration. Each interval counts as a request in Goose. For RPC throughput, add the rates for `unary` and `upload`. The aggregate also counts `upload_tail`.

A successful response supplies `Code::Ok`. A failed RPC supplies a tonic status, including when tonic translates a transport failure into a status. The example records its code and message, using the code description for an empty message. An error preparing the client has no status. The example records each interval, then returns a transaction error for a failed call.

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

gRPC OK is code 0. Goose also stores a missing status as 0, so a failed request with code 0 in this example means the client failed before it had a tonic status.

```text
 Name                     |        # reqs |        # fails |    req/s |  fail/s
 GRPC unary               |           510 |      40 (7.8%) |    34.00 |    2.67
 GRPC upload              |           508 |         0 (0%) |    33.87 |    0.00
 GRPC upload_tail         |           508 |         0 (0%) |    33.87 |    0.00
 Aggregated               |         1,526 |      40 (2.6%) |   101.73 |    2.67
 Name                     |                                        Status codes
 GRPC unary               |                                     40 [3], 470 [0]
 GRPC upload              |                                             508 [0]
 GRPC upload_tail         |                                             508 [0]
 Aggregated               |                                   40 [3], 1,486 [0]
```

## Limits

Goose applies `--throttle-requests` to its HTTP client. Custom calls bypass it: with the throttle set to 1, five users completed 46 unary calls and 45 uploads over a five second hold. Set a scenario wait time to pace users. Per second graphs place a custom duration in the second it is recorded. With a three second delay in the unary handler, a 3,003.766 ms call starting in second 0 appeared in second 3.
