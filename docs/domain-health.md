# Domain and scraper history

Free-only fetches keep a durable JSON journal of successful and failed
hostname/route pairs. No database is required. After **three consecutive counted
failures**, the pair is blocked before any new quota reservation or provider
dispatch. A blocked attempt reports `domain_blocked`, and the ordered fetch may
continue to its next eligible route.

## Scope and counters

A pair consists of the normalized hostname and exact route ID. For example,
`example.com` with `scrapingant.basic` and `example.com` with `scrapingant.js`
have independent histories. Subdomains are separate. Paths, query strings,
ports, provider credentials, response bodies, and full URLs are not journaled.
Hostnames are stored lowercase without a trailing dot.

Each pair stores:

| Field | Meaning |
| --- | --- |
| `total_success` | All counted successful dispatches for this pair. |
| `total_failure` | All counted failed dispatches, including failures before a reset. |
| `consecutive_failures` | Counted failures since the last success or explicit reset. |
| `blocked` | Persistent suppression after reaching the configured threshold. |
| `last_status`, `last_http_status` | Last counted outcome, or an explicit reset. HTTP status is absent when unavailable. |
| `last_elapsed_ms`, `last_seen_at` | Duration and UTC timestamp of that observation or reset. |

Success clears the failure streak. Once a block is persisted, **only an explicit
reset unblocks it**. Quota renewal, elapsed time, process restart, or a successful
request that was already in flight cannot reopen the pair. Requests admitted
before another process saves a block may finish and update the journal; each new
check reads the persisted state under an OS lock.

## Which outcomes count

| Outcome | Journal / counters |
| --- | --- |
| Validated HTML or JSON (`ok`) | Success; clears the streak. |
| Dispatched network/provider error (`provider_error`) | Failure. |
| Dispatched timeout (`timeout`) | Failure. |
| Missing required data, malformed or invalid content (`invalid_content`) | Failure. |
| Target access denial or challenge (`access_denied`) | Failure; also stops the current fetch immediately. |
| Provider plan does not support this domain (`domain_unsupported`) | Failure; other configured providers may be tried. |
| Missing keys, provider authentication, missing route, unsupported adapter or format | No domain observation. |
| Unavailable, unknown or exhausted account quota | No domain observation. |
| Provider concurrency/rate limits (`rate_limited`, including HTTP 409/429) | No domain observation. |
| Another request holds the provider account lease (`account_busy`) | Pre-quota skip; no domain observation. |
| User cancellation, pre-dispatch skip, estimated budget limit, existing domain block | No domain observation. |

The fetch report includes the checked or updated `domain_health` summary for
each relevant attempt: `blocked`, `consecutive_failures`, and
`failure_threshold`. Route-level configuration and quota skips remain visible
in the fetch's attempt report even though they do not affect domain history.

## Inspect and reset

The normal persistent path is `/data/gottem/domain-state.json`. With a custom
`--quota-config`, free-only fetch defaults to `domain-state.json` beside that
configuration. Set `--domain-state PATH` or `GOTTEM_DOMAIN_STATE` consistently for
fetches and administration commands; the `domains` commands otherwise use the
normal `/data/gottem` path.

```sh
gottem domains status --domain-state /data/gottem/domain-state.json

gottem domains status \
  --domain-state /data/gottem/domain-state.json \
  --host example.com --route scrapingant.basic --events 50

gottem domains reset \
  --domain-state /data/gottem/domain-state.json \
  --host example.com --route scrapingant.basic
```

Reset accepts a hostname, a route, or both. With both, it selects their
intersection. To reset every tracked pair, use explicit `--all`; a bare reset
is rejected, and `--all` cannot be combined with filters. Reset keeps lifetime
success/failure totals, clears the streak and block, and appends a `reset` event.
These commands do not call providers or consume scraping quota.

`status` prints the newest 20 matching events by default. `--events 0` prints
counters without events; the maximum is 20,000. The full bounded journal remains
in the JSON file.

The default `--domain-failure-threshold` is `3`. It is fixed when a file is first
initialized. Every fetch/status/reset using that file must specify the same
threshold. A mismatch fails closed; changing the flag does not silently
reinterpret or erase existing blocks.

## Persistence, bounds, and recovery

Keep **both** `domain-state.json` and `domain-state.json.lock` on the same
persistent local filesystem shared by all workers. The lock covers only file
operations. Updates use an atomic replacement and file/directory `fsync`.
Independent copies of the state do not share suppression decisions.

The file retains up to 10,000 pair entries and the most recent 20,000 journal
events. Only old events are rotated. Pair counters and blocks are never silently
evicted. At pair capacity, new pairs fail closed until deliberate history
maintenance; resetting a pair does not remove its lifetime entry. The serialized
file is also limited to 16 MiB.

Unreadable, corrupt, oversized, or missing initialized state returns
`domain_state_error` and stops further dispatch. The marker also detects removal
of only the JSON file or only its lock file. **Deleting the JSON is not a reset.**
The reset command requires valid state and cannot repair corruption. Stop
writers, preserve the damaged files, and restore a consistent, reconciled backup
of both files before resuming. Threshold changes and capacity archival likewise
require explicit maintenance that preserves the intended blocks and counters.
