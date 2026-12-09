# Recurring-free provider catalog

Public contracts were reviewed on **2026-12-09** using the official sources
linked below and in the detailed provider guides. These are advertised product
allowances, not provisioned accounts or an automatically usable combined quota.
The free-only pool accepts only verified recurring balances. No API keys,
provider registrations, paid upgrades, or live account balances ship here.

Each product has its own account pool. Alternative basic/rendered routes share
that pool; limits in different units cannot be added into a request total.
The [configuration template](../examples/free-only/quotas.toml) is disabled
until account-specific facts are supplied. For some providers a published free
plan is clear but the safe per-request upper bound or hard cap remains unknown;
those integrations stay disabled until that uncertainty is resolved.

## Source HTML and rendered HTML

| Provider / product | Published renewable allowance | Routes and qualification |
| --- | --- | --- |
| [Decodo Web Data API](https://decodo.com/developers) | Up to 10,000 basic requests/month | `decodo.basic`, `.js`. Verify the actual shared free product and rendering/target cost. |
| [ZenRows account Free](https://www.zenrows.com/pricing) | 5,000 credits/month | Existing `zenrows.basic`, `.js`, `.premium`; fixed options. The separate agent-storefront one-off grant is excluded. |
| [ScraperAPI](https://docs.scraperapi.com/resources/faq/plans-and-billing) | 1,000 credits/month | Bounded free variants described below. Separate first-week trial credits are excluded. |
| [ScrapingAnt](https://scrapingant.com/web-scraping-api) | 10,000 credits/month | `scrapingant.basic`, `.js`; free-plan domain restrictions are journaled separately from bad credentials. |
| [Scrape.do](https://scrape.do/pricing/) | 1,000 credits/month | `scrapedo.basic`, `.js`; domain/mode cost must fit the verified reservation. |
| [ScrapeOps Proxy API](https://scrapeops.io/faq/proxy/) | 1,000 credits/month | `scrapeops.basic`, `.js`; this aggregator's balance is separate from its upstream providers' accounts. |
| [Bright Data Fetch](https://brightdata.com/products/fetch-api) | 5,000 records/month | `brightdata.fetch`; raw HTML, one record per submission, optional read-only snapshot polling. Separate from Web Unlocker and Browser products; no JavaScript rendering guarantee. |
| [Context.dev](https://www.context.dev/pricing) | Recurring monthly free plan | `context.html`. Public pages disagree between 500 and 1,000 credits; the active account must establish the amount. |
| [Scrapfly](https://scrapfly.io/pricing) | 1,000 credits/month | `scrapfly.basic`, `.js`; bandwidth can increase cost, so base costs 1/6 are not safe maxima. |
| [HasData](https://hasdata.com/prices) | 1,000 credits/month | `hasdata.basic`, `.js`; formerly Scrape-it.cloud, counted once. |
| [ScrapingDog](https://www.scrapingdog.com/pricing/) | 100 credits/month in current pricing | `scrapingdog.basic`, `.js`; older 200-credit references are not used as default balances. |
| [ScrapeNinja / APIRoad](https://apiroad.net/marketplace/apis/scrapeninja) | 100 billing points/month, hard limit | `scrapeninja.basic`, `.js`; rendered calls cost 7 points, both share one APIRoad pool. |
| [WebScraping.AI](https://webscraping.ai/) | 2,000 credits/month | `webscrapingai.basic`, `.js`; only the HTML endpoint, no AI extraction. |
| [Zenscrape](https://zenscrape.com/) | 1,000 credits/month | `zenscrape.basic`; browser eligibility on Free was not assumed. |
| [Scrapestack](https://scrapestack.com/pricing) | 100 requests/month | `scrapestack.basic`; HTTPS, non-commercial Free plan. Leave disabled for incompatible use or unverified overage behavior. |
| [Firecrawl](https://www.firecrawl.dev/pricing) | 1,000 credits/month | `firecrawl.raw_html`; v2 raw HTML, no Markdown substitution or enhanced-proxy escalation. |
| [Browserless](https://www.browserless.io/pricing) | 1,000 units/month | `browserless.content`; REST Content API with remote timeout, no local browser/CDP. Units measure time, not a guaranteed page count. |
| [Jina Reader anonymous](https://jina.ai/api-dashboard/rate-limit/) | 20 requests/minute per IP | `jina.reader.html`, `.html.js`; no API key or one-off token grant. Share the IP allowance across both routes. |
| [Microlink](https://microlink.io/pricing) | 25 requests/day in current pricing | `microlink.html`, `.html.keyed`; verify Free eligibility for the chosen endpoint/key. |
| [PhantomJsCloud](https://phantomjscloud.com/pricing.html) | Daily credit refill; approximately 500 pages/day | `phantomjscloud.html`; the estimate is not a 500-request quota. Incremental refill, runtime/bandwidth cost, and paid-balance fallback require explicit verification. |
| [Crawl4AI Cloud](https://crawl4ai.com/pricing/) | 1,000 credits/month after email verification | `crawl4ai.html`; hosted HTML API, standard proxy, no country surcharge or local browser. |

## Optional extracted documents

These three products add document alternatives. They return
`content_origin="extracted_document"` and are not part of the default HTML
order. Downstream parsers must explicitly support the returned document schema.

| Provider | Published renewable allowance | Route and representation |
| --- | --- | --- |
| [Tavily](https://www.tavily.com/pricing) | 1,000 credits/month | `tavily.document`: basic extraction as a JSON object containing plain text. |
| [TinyFish TinyFetch](https://www.tinyfish.ai/pricing) | 1,000 successful URLs/day, 00:00 UTC reset | `tinyfish.document`: deterministic JSON document tree. Wallet spending must be disabled. |
| [Exa Contents](https://exa.ai/pricing) | $10 free balance/month | `exa.document`: JSON object with cleaned Markdown text. Separate onboarding bonus excluded; estimated cost is not treated as confirmed usage. |

## Implementation details and limitations

The catalog adds 22 product integrations (33 routes) beyond the original upstream
route files, plus two capped ScraperAPI variants. ZenRows and ScraperAPI already had upstream definitions; their current
recurring plans are documented here without counting them as new providers.
The quota ledger always requires the account's actual balance, renewal policy,
safe per-attempt ceiling, and zero-paid continuation setting.

Bright Data uses the Fetch dataset `gd_m6gjtfmeh43we6cqc` with `page_html` output.
The adapter submits exactly one URL once, accepts an immediate result or a
snapshot receipt, and polls/downloads only on that same provider origin. No
returned arbitrary URL is followed and no job is resubmitted after a timeout.
The record reservation remains charged when the final remote cost is unknown.
The Fetch/MCP allowance may be shared on the account; do not allocate it twice.
Sources: [Fetch product](https://brightdata.com/products/fetch-api),
[Fetch documentation](https://docs.brightdata.com/products/scrapers/fetch-api/introduction),
[official submit/poll example](https://brightdata.com/blog/ai/best-llm-ready-markdown-fetch-tools).

ZenRows routes pin basic/rendered options. The current documentation does not
establish that the old `Zr-Cost` header is a confirmed charge in credits, so this
fork removes that unverified extraction and conservatively retains reservations.
The normal account Free plan and the one-off agent storefront are distinct.

ScraperAPI's current cost-control API supports a maximum cost per request.
The `scraperapi.free.basic` and `scraperapi.free.js` variants fix that ceiling and
disable premium options. A domain above the ceiling can be unavailable for that
route without spending an unconstrained amount. Existing generic routes remain
available separately and need their own verified bound.

Detailed primary-source audits, endpoint/auth/parse contracts, actual-usage
fields, and qualifications:

- [Decodo, ScrapingAnt, Scrape.do, ScrapeOps, Context](provider-contracts.md)
- [Scrapfly, HasData, ScrapingDog, ScrapeNinja, WebScraping.AI, Zenscrape, Scrapestack](provider-expansion-a.md)
- [Firecrawl, Browserless, Jina, Microlink, PhantomJsCloud](provider-expansion-b.md)
- [Tavily, TinyFetch, Exa, Crawl4AI](provider-extracted-documents.md)
- [Machine-readable public limits and verified bounds for the audited subset](provider-limits.json)

Providers returning only a trial, signup grant, temporary reward, or unverified
free allowance are excluded from this pool. The audit records examples such as
Olostep, ScrapeGraphAI, Steel, WebScrapingAPI, ScrapeOwl, and authenticated Jina
welcome tokens. Current ScrapingBee and Spider signup grants do not establish
a renewable plan. Apify is intentionally separate per the TravelMCP design.
Upstream route definitions can remain in legacy modes without becoming eligible
for free-only dispatch.

Local HTTP fixtures validate request construction, parsing, costs, error
classification, redirects, cancellation, and bounded responses. They do not
prove a provider works for a specific travel domain. The persistent
[domain journal](domain-health.md) records that operational evidence as real
configured requests succeed or fail.
