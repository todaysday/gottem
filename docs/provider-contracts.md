# Provider contracts for the TravelMCP fork

Checked against the official documentation on 2026-12-09. These are protocol
definitions, not evidence that an account has a free allowance. Adding a route
to the compiled catalog does not enable it in `--free-only`: the operator must
configure a verified quota pool, per-attempt upper bound, current billing
window, and hard spending cap. No production API keys or paid requests were
used to verify these definitions.

Only renewable free plans are eligible for this integration. One-off trials,
welcome credits, and temporary promotional balances are excluded, including
when an upstream route for that provider remains available in legacy modes.

## Verified recurring free plans

These public allowances identify eligible products; they are not automatically
installed account balances or universal per-request costs.

| Product | Recurrence confirmed in official source | Operational qualification |
| --- | --- | --- |
| Decodo Web Data API | [Developer page](https://decodo.com/developers) and [Web Data API crawl FAQ](https://decodo.com/web-data-api/crawl) explicitly describe monthly renewal, up to 10K basic requests. | The free balance is shared across API endpoints. Rendering, proxy pool and target change consumption. |
| ScrapingAnt API v2 | [Product page](https://scrapingant.com/web-scraping-api) explicitly lists 10,000 monthly credits and renewal. | One concurrent request and free-plan domain restrictions. |
| Scrape.do | [Pricing](https://scrape.do/pricing/) lists 1,000 free credits per month and stops requests at the limit unless more credits are purchased. | More expensive domains and render modes consume several credits. |
| ScrapeOps Proxy API | [Official FAQ](https://scrapeops.io/faq/proxy/) lists 1,000 free API credits per month. | One concurrent request. Check account behavior at exhaustion and disable any paid continuation. |
| Context.dev | [Pricing](https://www.context.dev/pricing), [homepage](https://www.context.dev/), and [free-tier announcement](https://www.context.dev/blog/our-free-tier-is-back) confirm a recurring monthly allowance. | Public pages have shown both 500 and 1,000 credits; use the active account's allowance and reset boundary, never a guessed number. Separate one-time Logo Link credits do not belong to this pool. |

## Added synchronous routes

| Routes | Product and authentication | Payload returned | Actual-usage evidence |
| --- | --- | --- | --- |
| `decodo.basic`, `decodo.js` | Web Data API, `POST https://data.decodo.com/v1/scrape`, Bearer `DECODO_API_KEY` | `results[0].content`; JSON and HTML targets remain their original formats. `basic` explicitly selects `proxy_pool=standard`; `js` additionally requests `headless=html`. | No stable per-response billing field was verified. Keep the reserved maximum until reconciliation. |
| `scrapingant.basic`, `scrapingant.js` | API v2, `GET https://api.scrapingant.com/v2/general`, `x-api-key` header from `SCRAPINGANT_API_KEY` | Raw target body. Basic explicitly disables the browser because the vendor's default enables it. | `Ant-credits-cost` response header, in credits. |
| `scrapedo.basic`, `scrapedo.js` | Synchronous API, `GET https://api.scrape.do/`, query token from `SCRAPEDO_API_KEY` | Raw target body, target redirects disabled and transparent target status requested. | `Scrape.do-Request-Cost` response header, in credits. Domain-dependent server-side options can increase cost even when request flags select the basic mode. |
| `scrapeops.basic`, `scrapeops.js` | Proxy API Aggregator, `GET https://proxy.scrapeops.io/v1/`, query key from `SCRAPEOPS_API_KEY` | JSON envelope's `body`, preserving the target HTML/JSON. Target redirects disabled; final target status requested. | JSON `sops_api_credits`, in this aggregator's credits, independently of its upstream providers. |
| `context.html` | Consolidated Scrape API, `POST https://api.context.dev/v1/web/scrape`, Bearer `CONTEXT_DEV_API_KEY` | Explicit `formats.html=true`; rendered HTML in `html.data`. The request asks for fresh, full-page content. | JSON `key_metadata.credits_consumed`, in credits. |

All existing upstream routes remain available to the upstream modes. The static
`cost` values in TOML are scheduling estimates for the legacy per-fetch budget;
they are not prices, observed charges, or free allowances. Free-only accounting
uses the separately configured provider-native units.

Decodo's new Web Data API credentials are not interchangeable with the legacy
Web Scraping API Basic tokens. The older `scraper-api.decodo.com` examples are
not the endpoint used by these routes.

Sources:

- [Decodo quick start and Bearer authentication](https://help.decodo.com/docs/web-data-api-scrape-quick-start)
- [Decodo synchronous response schema](https://help.decodo.com/docs/web-data-api-scrape-real-time-requests)
- [Decodo parameters and their defaults](https://help.decodo.com/docs/web-data-api-scrape-parameters)
- [Decodo response codes and billing distinctions](https://help.decodo.com/docs/web-data-api-response-codes)
- [ScrapingAnt request and response parameters](https://docs.scrapingant.com/request-response-format)
- [ScrapingAnt header authentication](https://scrapingant.com/web-scraping-api)
- [ScrapingAnt actual credit header](https://docs.scrapingant.com/credits-cost)
- [ScrapingAnt provider versus target errors](https://docs.scrapingant.com/errors)
- [Scrape.do request API](https://scrape.do/documentation/)
- [Scrape.do target response and usage headers](https://scrape.do/documentation/api-response/response-output/)
- [ScrapeOps API and JSON response](https://scrapeops.io/docs/web-scraping-proxy-api-aggregator/getting-started/api-basics/)
- [ScrapeOps status codes](https://scrapeops.io/docs/web-scraping-proxy-api-aggregator/getting-started/status-codes/)
- [ScrapeOps transparent target status](https://scrapeops.io/docs/web-scraping-proxy-api-aggregator/advanced-functionality/transparent-status-codes/)
- [Context.dev current scrape request and response](https://docs.context.dev/api-reference/web-scraping/scrape)
- [Context.dev partial output success](https://docs.context.dev/scrape/overview)

## Strict transport and response interpretation

`gottem_adapters_http::register_strict` registers bounded HTTP adapters for
single-page fetching. The client does not follow HTTP redirects or issue automatic
transport retries. Each body is read as a stream with a limit on decompressed
bytes; compressed Content-Length cannot bypass it. Request cancellation covers
both waiting for headers and reading the body. The effective per-attempt
timeout is the smaller of the route timeout and the caller's remaining timeout.
Network diagnostics contain categories rather than full provider URLs, which
may contain API keys.

In strict mode, HTTP failures still return a `ScrapeResponse` to the core. This
retains any reported usage for settlement before the failure is classified.
Failed extraction has `metadata.content_parse_error=true`; it cannot silently
fall back to the provider's JSON error envelope as successful target JSON.
Missing, negative and non-finite actual-cost values remain unknown. Unknown
cost, truncation, cancellation or an unread response retains the reservation.

Provider API success and target success are distinct:

- Decodo's target status comes from `results[0].status_code`.
- ScrapingAnt's target status comes from `Ant-page-status-code`. Its outer 403
  means provider credentials, quota, or an IP restriction; its outer 423 reports
  a target-site detection challenge. Confirmed quota exhaustion is marked only
  for the documented quota-limit error message.
- Scrape.do transparent responses expose target status. Its initial target
  status and resolved URL headers are retained as internal metadata.
- ScrapeOps target status comes from `Sops-Final-Status-Code`; its JSON
  `successful` must be true. Provider HTTP 401 reports exhausted account credits.
- Context.dev's `html.success` must be true even when outer HTTP status is 200.
  `ACCESS_POLICY_DENIED` is a terminal refusal, and `USAGE_EXCEEDED` marks the
  account quota unavailable. Other generic HTTP 429 responses are not assumed
  to prove credit exhaustion.

The additional provider contracts are recorded in
[provider-expansion-a.md](provider-expansion-a.md) and
[provider-expansion-b.md](provider-expansion-b.md). Their strict parsing also
checks documented success/error envelopes: a partial Firecrawl result, failed
Microlink result, non-200 Jina code, non-UTF-8 PhantomJsCloud encoding, failed
HasData request, or explicit Scrapfly error cannot become successful source
content. ScrapeNinja's `info` carries target status, final URL and headers.
Browserless's `X-Response-Code` identifies the initial target document status.
Scrapestack's documented usage-limit code and WebScraping.AI's documented credit
error mark the account unavailable; structured target challenges and redirect
refusals are kept distinct from provider credentials.

Known target metadata is exposed internally as `target_http_status`,
`target_content_type`, and `final_url`. Transport redirect blocking only controls
the call from Gottem to the provider. Providers can fetch and redirect their
own target requests; the API's documented flags and returned final URL must be
checked before activating a route for sources that require strict redirect
guarantees. A provider that does not return a final URL has not proved that no
target redirect happened. The generic client must not claim otherwise.

This fork adds no provider-owned browser sessions, cookies, authenticated target
profiles, crawl jobs, CAPTCHA-solving workflow, or automatic paid top-up.

## Deferred or separate products

### TinyFish: extracted documents only

TinyFish now offers a synchronous TinyFetch product separately from TinyAgent:
`POST https://api.fetch.tinyfish.ai` with `X-API-Key`. The current API supports
Markdown, HTML and a JSON document tree, and reports per-URL failures inside an
HTTP 200 envelope. This is useful for extracted content, but its HTML mode is
cleaned extraction: scripts and styles are removed, and content may be scoped
or have boilerplate removed. Its JSON document tree is also not the original
target JSON response schema. A travel parser that reads embedded application
state must not receive that output labelled as full original page HTML.

This change ships `tinyfish.document` as explicitly labelled
`extracted_document` JSON for a consumer designed for that schema; see the
[extracted-document contracts](provider-extracted-documents.md). It does not
ship a TinyFish raw-page HTML substitute. The account must also have wallet
spending disabled before a daily
free allowance is treated as a hard free-only cap. No daily allowance is copied
into the quota example automatically.

Sources:

- [TinyFetch endpoint, formats, output and per-URL errors](https://docs.tinyfish.ai/tinyfetch/api/fetch)
- [TinyFetch billing and daily exhaustion behavior](https://docs.tinyfish.ai/tinyfetch/reference)
- [TinyFetch format guide](https://docs.tinyfish.ai/tinyfetch/how-to/output-format)

### Apify and remote browser services

The user's later decision places separate Apify Actors directly in TravelMCP /
trvl after this work, not behind Gottem. The upstream generic Apify crawler is
retained for compatibility, but is not added to the free-only pool. Actor
parameters and result schemas require their own mapper.

Cloudflare Browser Run, provider-owned browser/CDP sessions and TinyAgent remain
outside this HTTP implementation. Browserless's REST Content endpoint is a
separate route described in the expansion notes. No browser binaries or new
daemon are required by the strict HTTP transport.
