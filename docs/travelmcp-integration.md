# TravelMCP integration contract

Gottem is a local Rust subprocess inside the existing TravelMCP image. The Go
caller uses `exec.CommandContext`, an argument array, bounded stdout/stderr,
and a deadline. There is no Gottem HTTP service, MCP tool, separate container,
database, or local browser. Apify remains a separate deferred integration.

## Reproducible binary

Build this fork from an exact reviewed Git commit, with its checked-in lockfile:

```sh
cargo build --release --locked -p gottem-cli --no-default-features
```

Use a Rust builder stage in the existing TravelMCP Dockerfile and copy only
`target/release/gottem` to `/usr/local/bin/gottem` in the final image. Pin the
Gottem Git revision rather than following a moving branch or installing the
upstream crates.io CLI. Preserve upstream license files. The builder and final
base must have compatible architecture/libc; a Debian builder should not be
copied unchanged into Alpine. `--no-default-features` removes the optional
Chrome adapter; no Chromium package or browser process is needed at runtime.

Expose provider credentials as environment variables or `NAME_FILE` secret
mounts. Mount the same persistent `/data/gottem` directory in all callers that
share an account. The directory contains the quota configuration, durable
quota state, domain journal, and their lock/lease files. Never bake credentials
or a user's current balance into the image.

The Go wrapper's `Config.EnvFrom` forwards only explicitly selected variable
names. Include the literal `NAME_FILE` name when using a mounted secret; naming
`NAME` alone does not automatically forward `NAME_FILE`. The mounted path must
also be readable inside the subprocess's container.

## Invocation

This is an example argument vector, not an activated-account guarantee:

```text
/usr/local/bin/gottem fetch https://www.hotelscombined.com/
  --free-only --format json --mode ladder
  --quota-config /data/gottem/quotas.toml
  --quota-state /data/gottem/quota-state.json
  --domain-state /data/gottem/domain-state.json
  --domain-failure-threshold 3
  --routes decodo.basic,scrapeops.basic,scrapingant.js
  --allow-host www.hotelscombined.com,hotelscombined.com
  --timeout-ms 60000 --max-response-bytes 4194304 --max-attempts 6
  --expect html
```

Use an explicit ordered route allowlist from trusted server configuration.
Use `--must-contain` only for stable page evidence required by the relevant
adapter. Pass no user-controlled provider options or shell command strings.
The source allowlist belongs to the source adapter, not to untrusted tool
input. For JSON/XHR public GET endpoints, choose `--expect json`. POST/authenticated
target requests are outside this interface.

## JSON protocol, version 1

Always parse stdout even if `Wait` returns `*exec.ExitError`. Success exits 0;
operational failures exit nonzero but still carry structured attempts. Help
and malformed CLI syntax are not protocol responses.

| Field | Meaning |
| --- | --- |
| `schema_version` | `1`; reject versions the Go client does not understand. |
| `ok` | Whether validated content was obtained. |
| `url` | Sanitized target URL; may be empty for CLI preflight failures. |
| `route`, `provider` | Winning route/account provider when successful. |
| `http_status`, `content_type` | Documented target status when available, otherwise the outer API HTTP status; `content_type` is the validated content format. |
| `content_origin` | Optional `source`, `rendered_html`, or `extracted_document`; absence means no extra provenance claim. |
| `content` | UTF-8 HTML or JSON content; optional on failures. |
| `elapsed_ms` | Duration of the operation. |
| `budget_spent_milli` | Sum of legacy static request-cost estimates, separate from real free quota units. |
| `attempts` | Ordered dispatched calls and preflight skips. |
| `error` | Optional controlled `{code, message}` diagnostic. |

Each attempt includes `route`, optional `provider`/`account`, `status`,
`dispatched`, `elapsed_ms`, optional `http_status`, and `cost_milli`. Actual
usage, when present, has separate `cost_actual_units` / `cost_actual_unit`.
The nested `usage` object records `amount`, `unit`, `confirmed`, `reserved`,
`remaining`, `reset_at`, and account identity. When `confirmed=false`, `amount`
is the conservative reserved charge, not a measured vendor bill.

An attempt can include `domain_health` with `blocked`, `consecutive_failures`,
and `failure_threshold`. Use these diagnostics for visibility, not for a
second retry loop that circumvents the shared domain block or account cap.

Common statuses include `ok`, `not_configured`, `paid_disabled`,
`quota_unknown`, `quota_exhausted`, `account_busy`, `domain_blocked`,
`domain_unsupported`, `rate_limited`, `unsupported`,
`invalid_content`, `access_denied`, `timeout`, `cancelled`, and
`provider_error`. Terminal errors can also include `invalid_input`,
`domain_state_error`, or `all_routes_exhausted`. Treat unknown future status
aliases as a controlled failure, not as success.

HTML-only travel adapters must reject `extracted_document` regardless of
its JSON container. Tavily/Exa return cleaned document text and TinyFetch
returns a deterministic document tree. They do not replace page HTML or the
site's own structured JSON. A structurally valid empty JSON result remains a
successful empty result and should not trigger paid escalation.

## Resource and cancellation handling

Give the Go process context a small allowance beyond `--timeout-ms` for clean
JSON serialization and state settlement. Bound stdout above the configured
content limit to allow JSON escaping and diagnostics (for example 8 times the
response limit plus 1 MiB); bound stderr separately. Kill the subprocess when
the parent deadline or output bound is exceeded. Do not return partial JSON.

Signals and client timeouts stop local work. They cannot prove a remote API
aborted its already accepted job. A cancelled or crashed dispatch therefore
retains its quota reservation. Bright Data Fetch submits only one URL once;
an asynchronous receipt is handled with read-only progress/snapshot requests,
never another charged job submission.

Account leases are shared across CLI processes using the same state path.
The current conservative limit is one in-flight request per account even when
the plan allows more. A busy account is skipped, allowing the next independent
provider. No user-facing booking flow should wait indefinitely for a quota
file or a provider slot.

## Operational commands

```sh
gottem quotas status --quota-config /data/gottem/quotas.toml
gottem domains status --domain-state /data/gottem/domain-state.json --events 50
gottem domains reset --domain-state /data/gottem/domain-state.json \
  --host www.hotelscombined.com --route scrapeops.basic
```

The reset is an explicit operator action. It preserves lifetime totals and
adds a reset event; it does not replenish provider credits. See
[domain-health.md](domain-health.md) and [free-only.md](free-only.md) for state
recovery and verified renewal rules. Credentials, live plan verification,
travel-source parsing, Docker pinning, and deployment belong to the TravelMCP
integration step; mock success here does not prove a target site works on a
particular provider's free plan.
