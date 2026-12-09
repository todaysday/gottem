# Additional recurring-free HTTP providers

Reviewed against official pricing and API documentation on **2026-12-09**. This
audit covers seven new providers and twelve routes, plus existing-provider
eligibility and two bounded ScraperAPI variants. It records the public offer;
it does not claim that an individual account has been provisioned or verified.
No signup, credential use, or live billed scraping request was performed.

Only renewable free allocations qualify for the strict free-only pool. A
welcome credit, a free trial, or an introductory period is insufficient. The
route definitions describe request protocols; the durable quota configuration
separately controls permission to dispatch. Leave every new account and route
disabled until its actual free allowance, reset boundary, remaining balance,
worst-case attempt cost, and provider-side zero-paid hard cap are verified.
The regular catalog's `cost` value is the legacy estimated cost used for
scheduling, **not** a quota amount or a safe reservation ceiling.

## Coverage

| Provider | Public recurring free allocation | Added route IDs | Runtime secret |
| --- | --- | --- | --- |
| [Scrapfly](https://scrapfly.io/pricing) | 1,000 credits/month | `scrapfly.basic`, `scrapfly.js` | `SCRAPFLY_API_KEY` |
| [HasData](https://hasdata.com/prices) | 1,000 credits/month | `hasdata.basic`, `hasdata.js` | `HASDATA_API_KEY` |
| [ScrapingDog](https://www.scrapingdog.com/pricing/) | 100 credits/month in the current plan comparison | `scrapingdog.basic`, `scrapingdog.js` | `SCRAPINGDOG_API_KEY` |
| [ScrapeNinja through APIRoad](https://apiroad.net/marketplace/apis/scrapeninja) | 100 basic-request billing points/month, published hard limit | `scrapeninja.basic`, `scrapeninja.js` | `SCRAPENINJA_APIROAD_KEY` |
| [WebScraping.AI](https://webscraping.ai/) | 2,000 credits/month | `webscrapingai.basic`, `webscrapingai.js` | `WEBSCRAPINGAI_API_KEY` |
| [Zenscrape](https://zenscrape.com/) | 1,000 credits/month; [official free-plan explanation](https://zenscrape.com/how-to-use-a-web-scraping-api-for-free/) | `zenscrape.basic` | `ZENSCRAPE_API_KEY` |
| [Scrapestack](https://scrapestack.com/pricing) | 100 requests/month, non-commercial use | `scrapestack.basic` | `SCRAPESTACK_API_KEY` |

These are independent provider balances. A credit from one provider cannot be
added to or substituted for a credit from another. Basic and rendered routes
for one subscription share one ledger account. HasData, formerly
Scrape-it.cloud, is represented once. APIRoad and RapidAPI subscriptions must
never share an assumed allowance merely because both sell ScrapeNinja.

The TOML filenames and Cargo feature names match the provider IDs in the first
column, except the normalized `webscrapingai` spelling. Each route uses the
existing synchronous HTTP adapters and an HTTPS provider endpoint.

## Request and response contracts

### Scrapfly

The [Scrape API reference](https://scrapfly.io/docs/scrape-api/getting-started)
documents `GET https://api.scrapfly.io/scrape`, query-key authentication, and
the original response in `result.content`. Both routes request `format=raw`,
select `public_datacenter_pool`, and explicitly disable Unblocker and provider
retries. Their only rendering difference is `render_js=false` versus `true`.
The JSON wrapper lets the adapter inspect target status as well as content;
the original HTML is extracted from `$.result.content`.

The same reference documents `X-Scrapfly-Api-Cost`. It is the only added provider
for which these route files assume a documented actual-usage header. Its unit
is `credits`; settlement must match that exact ledger unit.

The [billing documentation](https://scrapfly.io/docs/scrape-api/billing) lists
one credit for a basic datacenter request and five additional credits for
rendering, but response and browser bandwidth can add cost. **One and six
credits are base prices, not safe upper bounds.** A `cost_budget` parameter
does not establish a bandwidth-inclusive bound. Neither route should be
enabled until a real worst-case bound can be established for its configuration;
otherwise it remains `quota_unknown` even if free credits exist.

Large content may be represented by a storage URL rather than inline markup.
That value must not be presented as page HTML or fetched through an unaccounted
extra request. The strict content validator rejects such a non-HTML result.

### HasData

The [quickstart](https://docs.hasdata.com/apis/web-scraping-api/quickstart)
specifies `POST https://api.hasdata.com/scrape/web` with `x-api-key`
authentication. The response contains the original page in `content` and a
`requestMetadata.status` success indicator. Routes select `$.content`, request
`outputFormat=["html"]`, and disable screenshots. The basic route disables
JavaScript. The browser route enables it and blocks extra resources.

The [parameter reference](https://docs.hasdata.com/apis/web-scraping-api/api-params)
documents these settings and the `proxyCountry` country code. Both routes use
datacenter proxies; no AI extraction or Markdown conversion is requested.

The [request-cost reference](https://docs.hasdata.com/apis/web-scraping-api/request-cost)
lists one credit for a basic datacenter request and ten for a rendered
datacenter request. The [account guidance](https://docs.hasdata.com/credits-and-concurrency)
explains the shared credit balance. No undocumented cost field is treated as
confirmed actual usage; absent confirmation, the ledger retains its
reservation. Configure both routes against the same HasData account pool.

### ScrapingDog

The [Web Scraping API reference](https://www.scrapingdog.com/documentation/web-scraping-api/)
specifies `GET https://api.scrapingdog.com/scrape` with `api_key` and `url`
query parameters. `dynamic=false` selects the basic route and `dynamic=true`
enables JavaScript. The response is passed through as original content using
`raw_text`; the implementation does not add premium proxy or extraction flags.

The [current pricing comparison](https://www.scrapingdog.com/pricing/) lists
100 monthly credits for the free tier, costs of one basic or five JavaScript
credits, and one concurrent request. Its FAQ says requests stop after the
allowance is used until the billing period resets. Older
[overview documentation](https://www.scrapingdog.com/documentation/index.html)
still advertises 200 free monthly credits. The actual account dashboard is the
authority for activation; the larger stale number is not a default.
No actual-usage field is assumed.

### ScrapeNinja through APIRoad

The [official APIRoad listing](https://apiroad.net/marketplace/apis/scrapeninja)
documents the HTTPS API base, the `X-Apiroad-Key` header, and a free monthly
hard limit of 100 basic-request billing points. A rendered request consumes
seven of those points. Both routes must reserve from the same pool; the free
allowance is not 100 requests of each type. The implemented routes deliberately
use APIRoad rather than inferring its terms from a RapidAPI subscription.

The [basic endpoint reference](https://scrapeninja.net/docs/api-reference/scrape/)
documents `POST /scrape`, `body`, and `info.statusCode`, `info.finalUrl`, and
`info.headers`. The [browser reference](https://scrapeninja.net/docs/api-reference/scrape-js/)
documents `POST /scrape-js`. Routes request the original body and disable
provider retries with `retryNum=0`; the basic route also disables redirect
following. The parser extracts `$.body`, retaining target metadata for strict
classification. No extractors, presets, or Markdown transformations are enabled.
No undocumented actual-cost field is assumed.

### WebScraping.AI

The [API documentation](https://webscraping.ai/docs) includes an original-HTML
endpoint at `GET https://api.webscraping.ai/html`. These routes use that endpoint
with query-key authentication, `format=text`, a fixed datacenter proxy tier,
and `js=false` or `js=true`. The documented default text format is raw HTML.
No `/ai`, question-answering, or structured AI extraction endpoint is used.

The same documentation lists costs of one credit without rendering and five
with rendering. `error_on_redirect=true` prevents a redirect from silently
becoming a successful result; the provider can still charge for that response,
so uncertain usage remains reserved. `proxy=auto` is not enabled, avoiding
implicit changes of proxy cost tier. No actual-cost header is assumed.

The [public plan description](https://webscraping.ai/) offers 2,000 credits per
month and two concurrent requests on the free plan. It also describes paid
top-ups. Activation therefore requires confirmation that the selected account
cannot draw from paid credits or automatically replenish them. Provider errors
must be distinguished from target-site denials before fallback decisions.

### Zenscrape

The [official free API guide](https://zenscrape.com/how-to-use-a-web-scraping-api-for-free/)
documents `GET https://app.zenscrape.com/api/v1/get`, the `apikey` request
header, and original page content in the response. The route uses those HTTPS
and header-auth paths with `premium=false` and `render=false`.

The [current homepage](https://zenscrape.com/) still lists a zero-cost monthly
plan with 1,000 credits, but does not individually promise every premium or
browser feature for that tier. Only the basic route is added. The
[parameter and credit guide](https://zenscrape.com/what-is-the-best-method-for-web-scraping-api/)
describes additional costs for premium and rendered requests; neither is
silently enabled. There is no assumed usage header or provider-side hard cap.
Verify both the actual cost ceiling and hard-stop behavior before activation.
The [standard-proxy comparison](https://zenscrape.com/netnut-alternative/)
states one credit per request with no bandwidth metering; that is the public
bound recorded for this fixed basic configuration.

### Scrapestack

The [current pricing page](https://scrapestack.com/pricing) offers 100 requests
per month on its free plan and restricts it to non-commercial use. The generic
FAQ also mentions overage billing. A published monthly quantity alone is not
proof of zero paid overage for a particular account.

Unlike older accounts of its free tier, the current
[authentication and HTTPS documentation](https://docs.apilayer.com/scrapestack/docs/getting-started)
explicitly makes HTTPS available on all plans. The route therefore uses
`https://api.scrapestack.com/scrape`, with `access_key` supplied at runtime.
It never falls back to plaintext HTTP.

The [API feature reference](https://docs.apilayer.com/scrapestack/docs/api-features)
documents raw HTML success responses, a single request for standard proxies,
and plan restrictions on browser and premium proxy use. The route explicitly
sets `render_js=0`, `premium_proxy=0`, and `keep_headers=0`; no paid-only feature
is advertised as part of the free route. No usage field is assumed.
The error reference defines `success=false` plus an `error` object, including
`usage_limit_reached`. Such envelopes are provider errors, not scraped JSON.

## Existing provider accounts

These checks reuse existing provider identities and balances. They do not add
an independent allowance for a renamed product or an extra route variant.

### ScraperAPI: bounded recurring-free variants

The [current billing FAQ](https://docs.scraperapi.com/resources/faq/plans-and-billing)
confirms **1,000 API credits each month**, with five concurrent connections.
The separate introductory allowance lasts seven days and is excluded. The
provider normally pauses at exhaustion; paid overages and auto-upgrade must
remain disabled for the strict pool.

JavaScript rendering is explicitly available on
[all plans](https://docs.scraperapi.com/javascript-rendering/overview).
`scraperapi_free.toml` therefore adds `scraperapi.free.basic` and
`scraperapi.free.js`, behind the `scraperapi-free` Cargo feature. Both use the
existing `SCRAPERAPI_KEY` and the same ledger account as other ScraperAPI routes.

Their fixed `max_cost` values are **1** and **10 credits**, respectively. The
[cost-control contract](https://docs.scraperapi.com/control-and-optimization/cost-control)
guarantees a provider rejection when the required credit cost exceeds this cap.
This is necessary because domain surcharges can exceed ordinary base prices.
The existing uncapped routes remain available in the general catalog, but no
general worst-case bound is inferred for them. Premium and ultra-premium proxy
routes are not selected for the recurring-free profile.

Both bounded variants explicitly disable premium flags, automatic structured
extraction, and redirect following. They return original source content or the
rendered page, without requesting summaries or Markdown. The documented
[`sa-credit-cost` header](https://docs.scraperapi.com/getting-started/quick-start/credits-and-requests-costs)
provides credit usage; absent or invalid values retain the reservation.

The adapter distinguishes the documented plain-text cost-cap rejection from
the [monthly-quota rejection](https://docs.scraperapi.com/responses-and-formats/api-status-codes).
A cost-cap refusal makes that route unsuitable for the current hostname and
allows another bounded candidate. Monthly exhaustion blocks the account.
Unrecognized HTTP 403 responses retain terminal access-denial handling. No
error response is automatically assigned zero usage.

### ZenRows: existing Fetch routes qualify

The current [Free account plan](https://www.zenrows.com/pricing) includes
**5,000 credits per month**. This differs from one-off agent onboarding offers.
The [API reference](https://docs.zenrows.com/fetch/api-reference) still documents
the existing `https://api.zenrows.com/v1/` endpoint, with JavaScript and premium
proxies disabled by default unless explicitly selected. No duplicate provider
or replacement API version is needed.

The [pricing contract](https://docs.zenrows.com/first-steps/pricing) fixes the
existing basic, JavaScript, and JavaScript-plus-premium variants at **1, 5,
and 25 credits**. The Free plan permits those Fetch configurations, has five
concurrent slots, and does not offer paid top-ups. Standalone Browser and
`js_instructions` are excluded; the existing routes request neither.

Current docs do not establish the old `Zr-Cost` header as confirmed credit usage.
The new free-only path must retain its reservation rather than assume a unit for
`X-Request-Cost`. The separately documented `Zr-Final-Url` reaches strict redirect
validation. Exact [provider error codes](https://docs.zenrows.com/api-error-codes)
separate credentials, unverified accounts, plan restrictions, quota exhaustion,
and provider throttling from target-site denial. A generic 403 is not exempted.

### Existing trial-only integrations stay outside this pool

[ScrapingBee's current plan table](https://help.scrapingbee.com/en/article/available-plans-explained-kbinm/)
describes a 1,000-credit trial lasting 14 days, followed by paid plans.
[Spider's current homepage](https://spider.cloud/) describes 2,500 welcome credits
for new accounts and paid prepaid or subscription usage. No recurring free
renewal is verified for either. Their existing catalog integrations are retained,
but neither is eligible under the renewable-only policy.

## Machine-readable limits

[`provider-limits.json`](provider-limits.json) records the public allowances,
exact ledger units, route-specific reservation bounds, evidence links, and
unknown values for this audit and the extracted-document providers. It contains
no credentials or enabled account configuration. A null bound means dispatch
must remain disabled until the uncertainty is resolved.

The local `capped_free_routes` fixture suite loads the shipped ScraperAPI and
ZenRows templates. It checks that target query strings cannot change a cost
cap, real usage survives error responses, invalid usage does not create a
refund, documented provider errors are classified narrowly, and resolved URLs
reach redirect validation. No fixture contacts a provider endpoint.

## Evaluated but not added

| Candidate | Current evidence and exclusion reason |
| --- | --- |
| [ScrapeOwl](https://scrapeowl.com/pricing/) | Offers 1,000 credits at signup and links paid plans to a free trial. Monthly replenishment of those signup credits is not documented. |
| [WebScrapingAPI](https://www.webscrapingapi.com/pricing/scraper-api) | Current pricing labels the zero-cost allocation as a 5,000-request trial; recurring plans are paid. Older blog claims about a perpetual monthly free tier are not sufficient. |
| [ScrapingRobot](https://scrapingrobot.com/pricing/) | Current pricing describes non-expiring credits and pay-as-you-go use without monthly commitments. The homepage's introductory free scrapes do not establish recurring renewal. Older monthly-free blog descriptions were not used to authorize a route. |
| [ScrapingFish](https://scrapingfish.com/) | The official shutdown notice specifies 2026-12-05 at 17:00 UTC, before this review. Its earlier request packs were paid in any event. |
| [Scraperbox](https://scraperbox.com/) | The current domain no longer presents the former scraping API product or a verifiable recurring free plan. No obsolete endpoint or key handling was invented. |

## Activation and verification boundaries

Route loading and compilation can be tested without provider accounts. Actual
success rates, account restrictions, and quota reset times require account
evidence and are not established by these templates. All new routes use fixed
request settings so an operator can check a concrete billing configuration.
Unknown actual usage remains conservatively charged, and an error response
does not by itself justify refunding the reservation.

The ledger must use the provider's billing window rather than guessing the
first day of a calendar month. If an explicit automatic reset schedule is
configured, it must describe the verified recurring free period. Changing
route variants or restarting the process never creates another allowance.
One-off trial kinds remain ineligible even when a legacy configuration marks
the trial as approved.
