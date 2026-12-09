# Renewable free scraping, without a database

`gottem fetch --free-only` fetches one public URL using an ordered, explicit
list of API routes. It tries each eligible route at most once. Routes at the
same tier remain distinct candidates. It does not race providers, promote
routes, run a local browser, connect to CDP, or fall through into a paid mode.
The regular CLI and library APIs remain available separately.

## Build and configure

```sh
cargo build --release --locked -p gottem-cli --no-default-features
install -m 0755 target/release/gottem /usr/local/bin/gottem
mkdir -p /data/gottem
cp examples/free-only/quotas.toml /data/gottem/quotas.toml
```

The template is deliberately disabled. Route definitions do not prove account
eligibility, remaining credits, or a billing boundary. For each account you
activate, verify its actual recurring free product, free balance, next reset,
worst-case cost for the fixed request options, and provider-side spending cap.
Disable pay-as-you-go, auto-upgrade, wallet spending, and paid top-ups wherever
they could continue requests beyond the free balance. Separate signup bonuses
are not part of `initial_remaining` or `limit`.

This is the shape of an account and a route; the values below illustrate the
schema and keep dispatch disabled:

```toml
version = 1
allow_paid = false
route_order = ["scrapingant.basic", "scrapingant.js"]

[[accounts]]
id = "scrapingant-main"
provider = "scrapingant"
product = "scraping-api-v2"
enabled = false
kind = "free_recurring"
unit = "credits"
# Supply verified numeric limit and initial_remaining, not a signup grant.
# limit = ...
# initial_remaining = ...
hard_cap_verified = false
# verified_at = "2026-12-09T08:00:00Z"
# billing_timezone = "UTC"
# period_start = "2026-12-01T00:00:00Z"
# reset_at = "2027-01-01T00:00:00Z"
reset_policy = "manual"

[[routes]]
id = "scrapingant.basic"
account = "scrapingant-main"
enabled = false
# max_units = ...

[[routes]]
id = "scrapingant.js"
account = "scrapingant-main"
enabled = false
# max_units = ...
```

Basic and rendered variants share **one account pool**. A provider credit is
not interchangeable with another provider's credit. Units must match the actual
billing contract, such as `credits`, `requests`, `records`, `dollars`, or
`provider_credits`. The route catalog's `cost` and the report's
`budget_spent_milli` are legacy estimates for the request budget, not proof of
money billed or a substitute for quota accounting.

Set secrets through environment variables or mounted secret files:

```sh
export SCRAPINGANT_API_KEY_FILE=/run/secrets/scrapingant_api_key
export SCRAPEOPS_API_KEY_FILE=/run/secrets/scrapeops_api_key
```

Every credential placeholder supports `NAME_FILE`. For library requests,
`request.credentials[NAME]` takes precedence, then `NAME`, then `NAME_FILE`.
Files must be readable, nonempty UTF-8 regular files of at most 16 KiB; normal
mounted-file symlinks are supported. An explicitly present empty credential
still takes precedence and is rejected, rather than falling back to its file.
Neither the
quota configuration nor the state/journal needs API keys.

## Fetch one allowed public page

```sh
gottem fetch 'https://www.hotelscombined.com/' \
  --free-only --format json --mode ladder \
  --quota-config /data/gottem/quotas.toml \
  --routes scrapingant.basic,scrapeops.basic,decodo.js \
  --allow-host www.hotelscombined.com \
  --expect html --timeout-ms 60000 \
  --max-response-bytes 4194304 --max-attempts 6
```

`--routes` overrides the configuration's `route_order`. The selected list must
contain 1 to 128 distinct IDs; `route_order` may be empty when `--routes` supplies
the list.
Only selected routes are considered. `--max-attempts` counts dispatched
provider calls, while missing keys, exhausted quotas, blocked domain pairs,
and other preflight skips remain visible in `attempts`. A busy account is
skipped instead of waiting or making a second concurrent call against the same
free plan. Independent accounts can work concurrently.

Defaults are a 60-second deadline, 4 MiB response limit, six dispatched attempts,
and `--expect auto`. The CLI accepts deadlines up to 300 seconds and response
limits up to 64 MiB. `--expect auto` follows a route's declared output format;
routes that allow either source HTML or JSON are checked against their content.

Use `--expect json` for original JSON endpoints. Valid empty JSON arrays and
objects are accepted. A route that declares an incompatible output format is
skipped before quota reservation and does not count as a domain failure. `--must-contain MARKER` may be repeated to require
site-specific evidence expected by the caller's parser. The HTML validator
rejects empty/non-HTML results, recognized challenge pages, and explicitly
reported target denials. A provider authentication error or free-plan domain
restriction is distinguished from a target-site access denial.

Provider-reported redirects are rejected unless `--allow-same-origin-redirect`
is explicitly set. The option accepts only HTTPS with the identical host and
port, the same path (with an optional `;map` suffix), and all original query
parameters unchanged. It never authorizes a different origin or a changed
search path; callers must still validate the returned source content.

The optional `tavily.document`, `tinyfish.document`, and `exa.document` routes
return extracted documents with `content_origin: "extracted_document"`; they
cannot satisfy `--expect html`. Select them explicitly and use a document-aware
parser. They are excluded from the template's default HTML route order.

## Accounting and resets

A durable reservation of `max_units` is written **before** each dispatch. The
ledger uses fixed precision and a process lock, so independent CLI processes
cannot spend the same remaining allowance. One nonblocking process lease per
account also prevents concurrent requests against a one-connection free plan.
The lease is released when that attempt finishes or the process dies; it does not hold the
ledger's short transaction lock while waiting for a provider.

Only a confirmed, matching-unit actual charge can refund the unused portion
of a reservation. Unknown usage, a timeout, cancellation after dispatch, or a
crashed process keeps the full reservation charged. A base price is not a
valid maximum when bandwidth, rendering, domain difficulty, or extra options
can add charges. Inconsistent usage (wrong units or a charge above the bound)
blocks that account for review rather than guessing a conversion.

The following verified schedules are supported:

| `reset_policy` | Behavior |
| --- | --- |
| `manual` | Default. Stop at `reset_at` until an operator verifies and configures the next window. |
| `daily_utc` | Renew at the original UTC time each day. |
| `monthly_utc` | Renew on the original UTC day/time; short months clamp without changing the next month's anchor. |
| `fixed_interval` | Repeat the verified duration between the original UTC start and reset, from one second to 366 days. |

Automatic schedules require whole-second UTC timestamps and
`billing_timezone = "UTC"` or `"Etc/UTC"`. Do not
translate a daylight-saving billing schedule into a guessed UTC calendar rule.
The initial `reset_at` must exactly match the chosen schedule, and `verified_at`
must fall inside that initial period. Keep these original dates as the anchor
when automatic renewal is enabled; the persisted schedule rejects silent
changes of anchor or interval. Use manual windows for a billing schedule that
cannot be represented by those verified dates.
`initial_remaining` applies only to the initial window; subsequent verified
automatic windows begin with `limit`. Editing the balance, restarting Gottem,
changing a route, or retrying a late response cannot refill the current window.
Late responses do not refund the next window. Inconsistent-account blocks do
not disappear merely because the calendar advanced.

Reconciliation of a blocked account requires a newly verified manual window
that starts at or after the ledger's recorded current period ends. A manual
window can adopt an automatic schedule only when their current boundaries
match exactly. Neither transition restores credits in an already tracked period.
Receipt records from definitively ended periods are retired without refunding
their spending. Their late responses cannot refill a new period, and invalid
late usage still blocks the account.

Jina's anonymous allowance is a rate limit per egress IP. A fixed-window local
budget is only a conservative caller allowance; it does not reproduce a
provider's sliding-window rate limiter. Respect 429 responses, and share its
one ledger account across both variants and all local callers on that IP.
PhantomJsCloud refills credits incrementally; do not configure a made-up daily
500-request reset from its approximate pages/day marketing figure.

Inspect local balances without a provider call:

```sh
gottem quotas status --quota-config /data/gottem/quotas.toml
```

This reports local durable accounting, not a live dashboard balance. Usage by
other applications is invisible to Gottem; either give Gottem exclusive use of
the free account or reserve a smaller verified allowance. A provider-side hard
cap remains necessary when the same key is used elsewhere.

## Persistent files and domain history

By default `quota-state.json` and `domain-state.json` live beside `quotas.toml`.
Override them with `--quota-state` / `--domain-state`, or
`GOTTEM_QUOTA_STATE` / `GOTTEM_DOMAIN_STATE`. Mount that whole directory on a
persistent local filesystem, including lock markers and account lease files.
Atomic replacement and fsync protect completed writes. There is no database,
daemon, migration service, or separate Gottem container.

Corrupt, missing-after-initialization, inconsistent, or unwritable state fails
closed. Deleting the JSON file while keeping its lock marker cannot create a
fresh allowance. Back up and restore the directory together; reconcile any
usage since the backup before re-enabling dispatch. An older backup does not
establish the provider's current remaining balance. Investigate damage instead
of deleting state or selecting a fresh state path to retry.

Each exact hostname and route/mode has separate health. Three consecutive
eligible errors block that pair until an explicit reset. A successful attempt
clears its streak; quota/auth/rate/concurrency/preflight errors do not poison
the domain. See [the domain guide](domain-health.md) for counters, journal
retention, concurrent-result semantics, inspection, and reset commands.

## Output and network boundaries

The free-only command prints one JSON object to stdout on success and on an
operational failure. Failure exits nonzero; callers must still parse stdout.
Diagnostics are controlled aliases and messages, without provider error
bodies, API keys, or rendered credential-bearing endpoints. `--format` does
not turn free-only output into raw HTML. Clap syntax/help output is a separate
CLI concern and is not a fetch report.

The CLI requires exact allowed public HTTP(S) hosts, normal ports, and public
DNS results. It rejects IP literals, internal/reserved names, credentials in
URLs, private/metadata addresses, and common sensitive query parameters. No
target cookies, authorization headers, arbitrary bodies, or provider options
are forwarded. The HTTP transport disables redirects and automatic retries,
bounds decompressed responses, and honors the total deadline/cancellation.

Provider-managed page loading is distinct from Gottem's HTTP transport.
Routes disable remote redirect following where the API supports it. A reported
changed final URL is rejected; providers that omit that metadata cannot prove
the full redirect chain. This limitation is recorded in the provider contracts.
Use known public source pages and provider-side controls where relevant.
Library users of `fetch_free` must apply their own target authorization/DNS
policy and install `register_strict`; the CLI is the complete TravelMCP entry
point.

Unsupported, unknown, trial, and paid account kinds never dispatch, including
when a legacy configuration sets `trial_approved=true` or `allow_paid=true`.
No service account was created, upgraded, charged, or live-verified as part of
these code changes. Provider documentation and local HTTP fixtures establish
the implemented contracts; real account eligibility still needs account data.
