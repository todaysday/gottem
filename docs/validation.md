# Free-only pool validation

Validated on 2026-12-09 with Rust 1.100.1, Linux x86_64. This records the
fork's strict HTTP/free-only build; it does not claim a live test of every
provider account or domain. No paid API calls or real provider keys were used.

## Automated checks

```sh
cargo fmt --all -- --check

cargo test --locked --no-default-features \
  -p gottem-core -p gottem-adapters-http -p gottem-routes-builtin \
  -p gottem-cli --features gottem-routes-builtin/all

cargo clippy --locked --no-default-features \
  -p gottem-core -p gottem-adapters-http -p gottem-routes-builtin \
  -p gottem-cli --features gottem-routes-builtin/all \
  --all-targets -- -D warnings -A deprecated

cargo build --release --locked -p gottem-cli --no-default-features
python3 scripts/smoke-free-only.py --binary target/release/gottem
```

Results: formatting passed; **236 tests passed across 17 suites**, including
three documentation tests; Clippy passed; release build passed; all nine real
CLI smoke checks passed. Clippy allows the pre-existing upstream
`AtomicU64::fetch_update` deprecation on the newer compiler. Other warnings are
errors in that check.

The tests cover durable reservation and settlement, verified quota renewal,
account-shared limits and process leases, stale receipts and late responses,
corrupt or missing state, exact host/route history, ordered fallback, validation
before dispatch, bounded HTTP bodies and deadlines, cancellation, redaction,
provider response fixtures, extracted-document provenance and capabilities,
and the builtin route/config catalog. A regression test checks explicit lease
unlocking when a child process inherits the file descriptor.

## Real executable smoke test

The smoke script launches the release CLI repeatedly against a local HTTP
server and temporary TOML/JSON files. Its default Linux fixture simulates only
`example.com -> 93.184.216.34` for the target-publicness check. A subprocess-only
`LD_PRELOAD` shim rejects non-loopback connections and other DNS names. The
production binary and its DNS policy are unchanged; all content and provider
responses come from localhost. See [fixture details](../scripts/fixtures/README.md).

The observed checks were:

1. Success and failure are valid CLI JSON with corresponding exit codes.
2. Same-tier routes execute sequentially in the configured order.
3. An empty JSON array is valid content.
4. Reservations and usage persist between processes.
5. Three consecutive eligible failures persistently block the host/route pair.
6. A blocked route dispatches nothing and spends no credit.
7. Manual reset clears the block/streak while retaining lifetime counts.
8. Private targets and race mode are rejected before requests.
9. Removing an initialized domain journal fails closed.

The final fixture counters were four failed-route requests and five successful
route requests, including the deliberate request after manual reset. The fourth
fetch before reset skipped the failed route entirely.

## Boundaries of this evidence

- Official provider documentation establishes eligibility and request/response
  contracts; fixture tests check those contracts locally. They do not prove a
  particular target works through a particular service today.
- The supplied account template is intentionally disabled. An operator must
  supply real credentials and verify the renewable balance, reset schedule,
  maximum units per request, and a provider-side stop before paid usage.
- Unsupported or ambiguous billing bounds remain disabled. One-off grants,
  trials, paid accounts, and unknown account kinds are ineligible for strict
  free-only execution.
- The full upstream browser stack and unrelated server/client applications
  were not exercised by these commands. The release build excludes the local
  Chrome feature and the strict path rejects browser/CDP/remote execution.
- A locally built binary on a newer distribution is not evidence of Bookworm
  compatibility. The [release workflow](release.md) builds and smoke-tests its
  own artifact on Bookworm and records the binary's runtime dependencies and
  required GLIBC versions in the release provenance.
