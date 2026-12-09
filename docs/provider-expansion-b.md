# Additional recurring free API routes

Verified against provider documentation on **2026-12-09**. Catalog availability
does not enable network use. The free-only quota ledger still requires an
explicitly enabled, verified recurring free account, its actual remaining
allowance, an exact renewal boundary, a safe per-request reservation, and a
provider-side spending cap. One-time signup grants are not recurring allowances.

| Provider / route | Renewable free offer documented today | API and returned content | Accounting constraint |
| --- | --- | --- | --- |
| Firecrawl `firecrawl.raw_html` | Free: 1,000 credits/month, 2 concurrent requests | `POST https://api.firecrawl.dev/v2/scrape`, Bearer `FIRECRAWL_API_KEY`; `formats:["rawHtml"]`; content at `$.data.rawHtml` | Basic scrape is 1 credit/page. No speculative refund: this endpoint does not document a reliable total billed-cost field. |
| Browserless `browserless.content` | Free: 1,000 units/month; exhausted free accounts reject further requests | `POST https://production-sfo.browserless.io/content?token=…`, JSON URL; full rendered HTML response | Browser time is rounded up in 30-second units. Remote timeout is 25 seconds. Operator must verify the reservation and account cap; no paid proxy or CAPTCHA options are requested. |
| Jina `jina.reader.html`, `jina.reader.html.js` | Anonymous Reader: 20 requests/minute per IP | `POST https://r.jina.ai/`, JSON URL and `respondWith:"html"`, JSON envelope `$.data.content`; direct HTTP or default rendered engine | Both variants share one IP allowance. This is a renewable rate allowance, not a monthly token grant. No API key is attached. |
| Microlink `microlink.html`, `microlink.html.keyed` | Current Free: 25 requests/day, 2 concurrent requests | `GET https://api.microlink.io/` (anonymous) or `https://pro.microlink.io/` (`x-api-key: MICROLINK_API_KEY`); `data.html.attr=html&meta=false`; DOM at `$.data.html` | Confirm the actual allowance for the selected endpoint/account. Old articles mentioning 50/day are not the current pricing contract. No inferred refund for cache hits. |
| PhantomJsCloud `phantomjscloud.html` | Free daily credits; pricing estimates approximately 500 pages/day | `POST https://phantomjscloud.com/api/browser/v2/<key>/`, `renderType:"html"`, `outputAsJson:true`; content at `$.content.data` | Actual `$.meta.billing.creditCost` uses `provider_credits`. Page estimate is not a fixed request entitlement. Credit refill is incremental and prepaid balance can be charged after free credits. |

## Exact request and response contracts

Firecrawl requests only raw HTML, disables main-content filtering and file
parsers, uses `maxAge:0`, limits remote execution to 25 seconds, and pins
`proxy:"basic"` to avoid automatic enhanced-proxy retries. Strict parsing checks
`success` and keeps documented `data.metadata.statusCode`, `url`, and
`contentType`. The original v1 Markdown routes remain available separately.
Sources: [pricing](https://www.firecrawl.dev/pricing),
[Scrape API](https://docs.firecrawl.dev/api-reference/endpoint/scrape).

Browserless uses the REST Content API with `gotoOptions.timeout:20000` and
`waitUntil:"domcontentloaded"`; the whole remote operation has a 25-second
timeout. The response is rendered DOM HTML. The client does not connect to CDP
or launch a local browser. HTTP 401 has multiple documented causes, including
authentication and exhausted units, so it is not treated as proof of either.
Sources: [Content API](https://docs.browserless.io/rest-apis/content),
[timeouts](https://docs.browserless.io/rest-apis/timeouts),
[unit consumption](https://docs.browserless.io/overview/unit-consumption).

Jina requests HTML explicitly and accepts the provider's JSON envelope. The
direct variant sends `X-Engine:direct`; the rendered variant uses the default
engine. Both set `X-No-Cache:true` and a 25-second provider timeout. They require
`code:200` and a string `data.content`. The envelope URL is not assumed to prove
the final redirect destination. Neither route uses ReaderLM, OCR, structured AI
extraction, or an authenticated token grant.
Sources: [Reader](https://jina.ai/reader/),
[current rate limits](https://jina.ai/api-dashboard/rate-limit/),
[official API reference](https://github.com/jina-ai/meta-prompt/blob/main/api-docs/api.md).

Microlink's documented full-HTML selector returns hydrated DOM without a
Markdown conversion. The strict adapter requires `status:"success"` and a string
`data.html`; `pending`, `fail`, missing HTML, and provider error envelopes fail
validation. `meta:false` suppresses normal metadata work; no documented final URL
is asserted when it is absent. A keyed endpoint requires verification that the
particular key belongs to a recurring Free account before free-only use.
Sources: [HTML API example](https://microlink.io/html),
[endpoints and authentication](https://microlink.io/docs/api/basics/endpoint),
[response status](https://microlink.io/docs/api/getting-started/overview),
[pricing](https://microlink.io/pricing), [renewal terms](https://microlink.io/terms).

PhantomJsCloud disables its optional proxy and bounds `requestSettings.maxWait`
to 25 seconds. The response must contain UTF-8 HTML and a successful documented
`content.statusCode`; `content.url` is the reported final destination. Billing
comes from `meta.billing.creditCost`, including failed results when present.
The free balance is `meta.billing.dailySubscriptionCreditsRemaining`; it refills
incrementally rather than becoming a new fixed 500-request balance at midnight.
A safe upper bound must cover both runtime and provider traffic. Without that
bound and a verified free-only account spending cap, leave this route disabled.
Sources: [pricing](https://phantomjscloud.com/pricing.html),
[page request](https://phantomjscloud.com/docs/http-api/interfaces/ipagerequest.html),
[request limits](https://phantomjscloud.com/docs/http-api/interfaces/irequestsettings.html),
[response and billing fields](https://phantomjscloud.com/docs/http-api/interfaces/iuserresponse.html).

## Scope and limitations

These routes return original HTML or a browser-rendered DOM. Their JSON
envelopes are provider transport containers, not proof that the target itself
served JSON. No route labels Markdown or generated extraction as source HTML.
Provider-managed caching, page loading, and redirects differ from gottem's
transport redirects. The latter are disabled. A provider-reported changed final
URL is rejected by the strict dispatcher; an omitted final URL remains unknown.

Per-account allowance and `max_units` values belong in the quota configuration,
not in the shared route catalog. Several variants may share the same upstream
account. They must share one quota ledger account rather than each receiving a
copy of its allowance. All timeout/error responses without confirmed usage
consume their full reservation. Catalog `cost` values remain scheduling estimates
and are not a substitute for provider credit accounting.

Only official documentation was fetched during implementation. No authenticated
provider scrape, signup, charge, or paid subscription was performed. Offline
catalog parsing and fixture response tests verify integration; live account
eligibility and balances must still be checked by the account owner.

## Evaluated but excluded from the recurring free pool

| Candidate | Reason and official source |
| --- | --- |
| Authenticated Jina token grant | New-key token balance is a signup grant; the anonymous recurring rate allowance is used instead. [Reader](https://jina.ai/reader/) |
| Olostep | Current pricing labels the 500-credit offer as Trial. [Pricing](https://www.olostep.com/pricing) |
| ScrapeGraphAI | Free 500 credits are explicitly one-time. [Pricing](https://scrapegraphai.com/pricing) |
| Steel Launch | Free $30 credit is one-time. [Pricing](https://steel.dev/pricing) |
| Crawlbase | The documented initial free requests do not establish an ongoing renewable allowance. Existing upstream routes are preserved. [Official pricing explanation](https://crawlbase.com/blog/crawlbase-pricing-explained/) |
| Serper | 2,500 free queries are advertised without a verified renewal contract. [Product site](https://serper.dev/) |

The absence of a verified recurring offer is a reason to leave a provider out
of this pool. It is not a claim that the provider cannot supply a suitable plan
under a separate agreement.
