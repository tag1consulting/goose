# Throttling Requests

By default, Goose will generate as much load as it can. If this is not desirable, the throttle allows optionally limiting the maximum number of requests per second made during a load test. This can be helpful to ensure consistency when running a load test from multiple different servers with different available resources.

The throttle is specified as an integer and imposes a maximum number of requests, not a minimum number of requests. `0`, the default, means no throttle. Set it in code with `GooseDefault::ThrottleRequests`.

The throttle spreads requests evenly over each second: before each request a user claims the next slot, `1 / rate` of a second after the last one, and waits for it if it has not come yet. After a quiet spell, users may send up to one second of the rate at once; at the start, only one. A rate changed while the load test runs, from a [Controller](../controller/overview.md) or the dashboard, takes effect on the next request, for the users already waiting too. When the load test ends, every user still waiting for a slot stops at once, and its request is canceled (`TransactionError::RequestCanceled`), which is no error.

An `rps` [threshold](thresholds.md) that the throttle keeps the run from reaching is refused before the load test starts. `--throttle-requests 0` turns the throttle off, so it refuses none.

## Example

In this example, Goose will launch 100 GooseUser threads, but the throttle will prevent them from generating a combined total of more than 5 requests per second.

```bash
$ cargo run --release -- -H http://local.dev/ -u100 -r20 --throttle-requests 5
```

![Throttled load test](throttle.png)