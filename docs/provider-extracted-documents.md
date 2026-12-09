# Extracted documents and the Crawl4AI HTML route

Official contracts reviewed on **2026-12-09**. These routes require runtime API
keys and explicitly verified recurring-free ledger accounts. No provider
account was created and no live extraction request was sent during development.

## Representations are explicit

`tavily.document`, `tinyfish.document`, and `exa.document` are opt-in JSON
document alternatives. They carry `content_origin = "extracted_document"`
and must stay outside the default HTML provider order. Their JSON is the
provider's extraction result, not JSON returned unchanged by the source site.
The strict `--expect html` path rejects them.

These formats lose page markup, scripts, application state, and potentially
navigation or other omitted content. Wrapping extracted text in a JSON object
does not recover those details. Use the HTML routes when downstream code needs
embedded JSON-LD, script data, DOM selectors, or complete page markup. No
summarization, question answering, generated-answer endpoint, or extra subpage
request is enabled by these document routes.

| Route | Request | Selected result | Quota unit and public allowance |
| --- | --- | --- | --- |
| `tavily.document` | `POST https://api.tavily.com/extract` | `$.results[0]`, containing `raw_content` as plain text | `credits`: 1,000/month |
| `tinyfish.document` | `POST https://api.fetch.tinyfish.ai` | `$.results[0].text`, a JSON document-tree object | `urls`: 1,000 successful URLs/day |
| `exa.document` | `POST https://api.exa.ai/contents` | `$.results[0]`, containing the extracted `text` field | `dollars`: $10/month free balance |
| `crawl4ai.html` | `POST https://api.crawl4ai.com/tools/scrape` | `$.data.html`, page HTML | `credits`: 1,000/month after email verification |

Public allowance sources: [Tavily pricing](https://www.tavily.com/pricing),
[TinyFish pricing](https://www.tinyfish.ai/pricing),
[Exa pricing](https://exa.ai/pricing), and
[Crawl4AI Cloud pricing](https://crawl4ai.com/pricing/).
The actual account's plan, remaining free balance, billing boundary, and hard
cap are prerequisites for dispatch. Dollars, credits, and URL allowances are
distinct; they must never be combined into a nominal total.

## Tavily Extract

The [Extract API reference](https://docs.tavily.com/documentation/api-reference/endpoint/extract)
specifies bearer authentication, supplied by `TAVILY_API_KEY`. The route sends
exactly one URL with `extract_depth="basic"`, `format="text"`, and
`include_usage=true`. No query is supplied, avoiding query-based selection of
only a few content chunks. The selected JSON object must contain the requested
URL and nonempty string `raw_content`.

HTTP 200 can contain URL failures. The adapter requires exactly one successful
result and an empty `failed_results` array. Missing results, unrelated URLs,
empty content, incorrectly typed content, or an explicit wrong format set
`content_parse_error`. There is no separately documented resolved final URL;
the adapter verifies the returned source URL without inventing redirect
metadata.

The [credit rules](https://docs.tavily.com/documentation/api-credits) charge one
credit per five successful basic URL extractions. Reserve **one credit** before
each single-URL call and settle from `usage.credits` only when it is a valid
matching amount. A reported zero is legitimate before the group of five is
completed. Missing or invalid usage retains the reservation; cost is preserved
even when the document itself fails validation.

The [pricing FAQ](https://www.tavily.com/pricing) describes monthly free
replenishment and a stop when credits run out. PAYG and paid plans must be
disabled for this pool. Use the verified account's timezone and reset boundary;
the public reference to the first day of a month does not establish a timezone.

The [official Tavily integration's error table](https://github.com/tavily-ai/tavily-n8n-node)
distinguishes 401 authentication, 429 rate limiting, 432 plan limit, and 433 PAYG
limit. The adapter marks 432/433 as unavailable quota, 401/403 as provider access
errors, and 429 as a rate limit. A PAYG-limit response is inconsistent with the
intended free-only account and leaves that account blocked pending review.

## TinyFish TinyFetch

The [Fetch reference](https://docs.tinyfish.ai/tinyfetch/api/fetch) specifies
`X-API-Key` authentication using `TINYFISH_API_KEY`. The route requests one URL,
`format="json"`, `ttl=0`, and a 45-second per-URL timeout. The `text` result must
be an object document tree, with `format` explicitly equal to `json`; strings
containing Markdown, cleaned HTML, or CSV are rejected. An empty tree or a
`not_modified` result is not a successful document for this route.

The response's `errors` array must exist and be empty. Per-URL failures can
occur in an HTTP 200 response. Bot blocks and login walls become terminal target
denials, rejected redirect destinations remain rejected, and explicit upstream
HTTP status is preserved. `results[0].final_url`, when provided, reaches strict
redirect validation. The requested `ttl=0` favors live content, but documented
provider exceptions mean it is not an absolute freshness guarantee.

The [TinyFetch billing and rate reference](https://docs.tinyfish.ai/tinyfetch/reference)
describes a free allowance of 1,000 successful URLs per day, resetting at
**00:00 UTC**, and a 150-URL/minute limit. Select the applicable free/Hobby plan
and disable wallet spending. Builder pricing, welcome wallet funds, paid
top-ups, and automatic reload do not qualify as recurring free quota.

Reserve one `urls` unit per attempt. No undocumented per-request cost field is
assumed, so the reservation remains charged if the provider gives no confirmed
usage. An HTTP 429 with `error.code="RATE_LIMIT_EXCEEDED"` and
`error.details.reason="free_allowance_exhausted"` is daily exhaustion; an
ordinary 429 is rate limiting. HTTP 402 is unavailable quota and 401/403 is a
provider access failure. No retry with a paid wallet or another plan is made.

## Exa Contents

The [current pricing](https://exa.ai/pricing) states that the Starter free
balance resets to **$10 every month**. Its separate first-team onboarding bonus
is one-off and must not be counted in the ledger. Paid prepaid balances and
automatic recharges likewise do not belong to this free pool.

The [Contents reference](https://exa.ai/docs/reference/get-contents) specifies
`POST /contents` and `x-api-key` authentication, supplied by `EXA_API_KEY`.
The route requests one URL with `text=true`, `highlights=false`, `subpages=0`,
`maxAgeHours=0`, and a bounded live-crawl timeout. It does not request summary,
answer, entities, or additional pages. The selected result needs nonempty text,
the requested URL, and one matching successful `statuses` entry. Failed status
HTTP codes are preserved; unexpected summaries or extra-page output are
rejected.

The [output-format guide](https://exa.ai/docs/contents/quickstart) calls full
text a cleaned page body in **Markdown**. It remains inside an explicitly
labeled JSON document here; it is not renamed HTML or original source JSON.
The guide distinguishes this extraction from summary, which invokes a language
model. `maxAgeHours=0` asks for a recent live fetch, but provider cache and
fallback behavior still applies.

The text-only Contents price is **$0.001 per page**. Reserve that amount in a
`dollars` ledger after verifying the current fixed request settings and account
hard cap. The API reference labels `costDollars` an **estimated** cost. It is
deliberately not configured as actual usage, and cannot refund a reservation.
Changing the content types or enabling extra pages would require a new verified
ceiling before dispatch.

## Crawl4AI Cloud: separate HTML support

This is the hosted service, not a local browser installation. The
[Cloud pricing page](https://crawl4ai.com/pricing/) grants 1,000 credits monthly
after email verification; temporary pass keys and one-off rewards do not
qualify. The [API overview](https://api.crawl4ai.com/llms.txt) specifies bearer
authentication, supplied by `CRAWL4AI_API_KEY`, and current account limit errors.

The [Scrape tool contract](https://crawl4ai.com/tools/scrape) supports
`format="html"` and returns page markup in `data.html`. The route selects that
field, checks `tool="scrape"` and `data.ok=true`, and preserves `data.final_url`.
It never substitutes `data.markdown`. Known HTTP/archive engine responses are
labeled `source`; other engine responses are conservatively labeled
`rendered_html`. The core still validates the selected representation and
rejects challenges or unauthorized redirects.

The route fixes `proxy="standard"`, does not set a country, and sends
`Crawl4AI-Fresh: true` with a bounded timeout. Current documented standard costs
range up to **3 credits** per URL. Extra proxies and some country choices can
multiply cost by four, so neither is exposed by this template. Verify the
current rate card before setting the account's `max_units=3` ceiling. Actual
`usage.credits` is extracted for settlement.

The [toolkit error contract](https://crawl4ai.com/docs/toolkit) distinguishes
provider authentication and quota failures from target failures. The adapter
maps 401 to provider credentials, 402 to unavailable quota, and 429 to rate
limiting. Target blocks and login requirements remain terminal denials;
`failure.target_status` or `origin_status` is preserved when present. Error
envelopes, failed `data.ok`, and missing HTML cannot masquerade as success.

## Offline verification

`gottem-adapters-http/tests/extracted_documents.rs` loads the shipped TOMLs and
sends each request to a local HTTP fixture. It covers request bodies, JSON
projection, zero and fractional confirmed usage, exclusion of estimated Exa
usage, malformed and empty results, partial URL errors, wrong formats, target
denials, redirect metadata, and quota/auth/rate classification. It also tests
ScrapingAnt's documented domain-plan rejection separately from 409/429 rate
limits. These checks establish implementation behavior, not live account
eligibility or provider availability.
