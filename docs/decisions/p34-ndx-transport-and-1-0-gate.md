# P34 transport and 1.0 readiness

## Experiment 4

Run from the repository root on Linux x86_64 with a private temporary
directory on a trusted path. The broker and adapter check Unix peer ownership.

```sh
export CARGO_BUILD_JOBS=2
cargo build --release --locked --features ndx-ingress
phc="${CARGO_TARGET_DIR:-target}/release/phc"
python3 scripts/bench-p34-transport.py "$phc"
cargo test --locked -p phc-server --features ndx-ingress ndx::
cargo test --locked -p phc-server --features ndx-ingress ingress::tests
```

The [local harness](../../scripts/bench-p34-transport.py) runs separate PHC
caller and handler processes. A Python broker checks a fresh nonce on each
POST, forwards the pinned C1 metadata over a fresh Unix socket, reads through
EOF and returns the PHP body. The handler emits two bytes. After 20 warmups,
1,000 serial calls contribute to the stage means. Outbound measurements use
PHC's stage counters. Adapter timings use a monotonic clock. The broker call
includes the entire adapter exchange, and the adapter wait includes server
work. Adding these nested intervals would double count it.

| Boundary | Mean µs | Median µs where sampled |
|---|---:|---:|
| PHP outbound call, total | 2,093.79 | |
| Broker socket checks, connect and HTTP/1 handshake | 236.10 | |
| Identity request and fresh nonce | 337.53 | |
| Broker POST through response read | 1,470.79 | |
| Broker reply decode | 5.64 | |
| PNX1 exchange, total | 978.15 | 885.42 |
| Socket creation and connect | 69.37 | 63.89 |
| Frame encode and write | 79.33 | 64.96 |
| Wait and read through EOF | 792.75 | 710.25 |
| Response frame decode and checks | 36.69 | 34.44 |
| Ingress credential and permit checks | 4.18 | |
| Body read after frame parsing | 2.70 | |
| Worker queue | 84.43 | |
| Request materialization | 37.58 | |
| Handler execution | 118.76 | |

The admission counter measures successful credential, connection and request
slot checks before frame reading. Later byte charging, frame parsing, routing,
scheduling and response writing are included in the exchange. Stage counters
do not partition all elapsed time. These shared-host measurements include
Python overhead and concurrent compilation.

**Keep one request per PNX1 connection and fresh local Unix sockets as the
permanent 1.0 transport.** Connect and frame write together averaged 0.149 ms,
about 15% of the adapter exchange. Broker setup took about 11% of the outbound
call. The largest interval was the broker POST. Local setup does not dominate.
No PNX2 or coordinated HTTP/2 pooling is justified by this experiment.
The historical 13.6 ms cross-host median and proposed 3–6 ms target concern a
different path. This experiment cannot attribute the difference to TLS or
establish remote performance.

### Negative controls

All three passed in the Linux ndx-ingress workspace test run.

- `write_delivery_and_metrics` drops the broker after receiving the C2 POST.
  PHP reports transport failure with `isAmbiguous() === true` and retryable
  false. The broker accepts exactly one connection, including a check for
  queued retries after the call returns.
- `revoked_target_denied_on_every_concurrent_call` allows one C1 call, then
  returns REVOKED for the same target. All four concurrent calls must report
  auth_denied and the revocation code, starting with the next request. The
  mock checks each new identity nonce. The broker owns the authorization
  decision. This checks PHC's response to revocation at that boundary.
- `eight_held_c1_exchanges_fit_default_body_budget` holds eight C1 exchanges
  before sending the zero body lengths required by C1. All eight must return
  200 and EOF, with zero rejections and all slots reusable under the default
  64 MiB buffer budget and 32 MiB body limit.
