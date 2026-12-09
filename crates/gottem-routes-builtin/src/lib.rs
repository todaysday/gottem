//! Built-in vendor route catalogs for gottem.
//!
//! Each vendor is a Cargo feature flag. Routes ship as embedded TOML (`include_str!`)
//! and load into a [`RouteCatalogBuilder`] at runtime — no file I/O, no network during
//! catalog construction.
//!
//! # Quick start
//!
//! ```no_run
//! use gottem_core::RouteCatalogBuilder;
//! use gottem_routes_builtin::register_all;
//!
//! let catalog = register_all(RouteCatalogBuilder::new())
//!     .expect("builtin routes load")
//!     .build();
//! assert!(catalog.len() >= 4); // Spider (4 routes) + Firecrawl (2) by default
//! ```
//!
//! # Per-vendor selection
//!
//! Disable defaults and pick only what you need:
//!
//! ```toml
//! gottem-routes-builtin = { version = "0.1", default-features = false, features = ["zyte", "brightdata"] }
//! ```
//!
//! # Adding a new vendor
//!
//! 1. Drop `routes/<vendor>.toml` into this crate.
//! 2. Add `<vendor>` to `[features]` in `Cargo.toml`.
//! 3. Add `add_<vendor>` and a `cfg`-gated branch in `register_all`.
//! 4. Add a test in `tests/`.
//!
//! No new Rust types, no new release of `gottem-core` — that's the whole point of the
//! data-driven route design.

#![forbid(unsafe_code)]
#![deny(rust_2018_idioms)]

use gottem_core::{FetchError, RouteCatalogBuilder};

/// Load every vendor enabled by Cargo features into the given builder.
///
/// Returns the (possibly extended) builder so calls are chainable. Vendor-by-vendor
/// helpers ([`add_spider_cloud`], [`add_firecrawl`], etc.) are exposed individually if
/// you want finer control.
pub fn register_all(builder: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    let mut b = builder;
    #[cfg(feature = "spider-cloud")]
    {
        b = add_spider_cloud(b)?;
    }
    #[cfg(feature = "firecrawl")]
    {
        b = add_firecrawl(b)?;
    }
    #[cfg(feature = "brightdata")]
    {
        b = add_brightdata(b)?;
    }
    #[cfg(feature = "zyte")]
    {
        b = add_zyte(b)?;
    }
    #[cfg(feature = "zenrows")]
    {
        b = add_zenrows(b)?;
    }
    #[cfg(feature = "scrapingbee")]
    {
        b = add_scrapingbee(b)?;
    }
    #[cfg(feature = "scraperapi")]
    {
        b = add_scraperapi(b)?;
    }
    #[cfg(feature = "brightdata-browser")]
    {
        b = add_brightdata_browser(b)?;
    }
    #[cfg(feature = "browserless")]
    {
        b = add_browserless(b)?;
    }
    #[cfg(feature = "spider-browser")]
    {
        b = add_spider_browser(b)?;
    }
    #[cfg(feature = "apify")]
    {
        b = add_apify(b)?;
    }
    #[cfg(feature = "oxylabs")]
    {
        b = add_oxylabs(b)?;
    }
    #[cfg(feature = "two-captcha")]
    {
        b = add_two_captcha(b)?;
    }
    #[cfg(feature = "browserbase")]
    {
        b = add_browserbase(b)?;
    }
    #[cfg(feature = "browser-use")]
    {
        b = add_browser_use(b)?;
    }
    #[cfg(feature = "crawlbase")]
    {
        b = add_crawlbase(b)?;
    }
    #[cfg(feature = "diffbot")]
    {
        b = add_diffbot(b)?;
    }
    #[cfg(feature = "dataforseo")]
    {
        b = add_dataforseo(b)?;
    }
    #[cfg(feature = "kernel")]
    {
        b = add_kernel(b)?;
    }
    #[cfg(feature = "decodo")]
    {
        b = add_decodo(b)?;
    }
    #[cfg(feature = "scrapingant")]
    {
        b = add_scrapingant(b)?;
    }
    #[cfg(feature = "scrapedo")]
    {
        b = add_scrapedo(b)?;
    }
    #[cfg(feature = "scrapeops")]
    {
        b = add_scrapeops(b)?;
    }
    #[cfg(feature = "context")]
    {
        b = add_context(b)?;
    }
    #[cfg(feature = "scrapfly")]
    {
        b = add_scrapfly(b)?;
    }
    #[cfg(feature = "hasdata")]
    {
        b = add_hasdata(b)?;
    }
    #[cfg(feature = "scrapingdog")]
    {
        b = add_scrapingdog(b)?;
    }
    #[cfg(feature = "scrapeninja")]
    {
        b = add_scrapeninja(b)?;
    }
    #[cfg(feature = "webscrapingai")]
    {
        b = add_webscrapingai(b)?;
    }
    #[cfg(feature = "zenscrape")]
    {
        b = add_zenscrape(b)?;
    }
    #[cfg(feature = "scrapestack")]
    {
        b = add_scrapestack(b)?;
    }
    #[cfg(feature = "firecrawl-free")]
    {
        b = add_firecrawl_free(b)?;
    }
    #[cfg(feature = "browserless-rest")]
    {
        b = add_browserless_rest(b)?;
    }
    #[cfg(feature = "jina")]
    {
        b = add_jina(b)?;
    }
    #[cfg(feature = "microlink")]
    {
        b = add_microlink(b)?;
    }
    #[cfg(feature = "phantomjscloud")]
    {
        b = add_phantomjscloud(b)?;
    }
    #[cfg(feature = "brightdata-fetch")]
    {
        b = add_brightdata_fetch(b)?;
    }
    #[cfg(feature = "tavily")]
    {
        b = add_tavily(b)?;
    }
    #[cfg(feature = "tinyfish")]
    {
        b = add_tinyfish(b)?;
    }
    #[cfg(feature = "exa")]
    {
        b = add_exa(b)?;
    }
    #[cfg(feature = "crawl4ai")]
    {
        b = add_crawl4ai(b)?;
    }
    #[cfg(feature = "scraperapi-free")]
    {
        b = add_scraperapi_free(b)?;
    }
    // `local.crawl` is always loaded — it's the fallback engine for
    // `CrawlEngine::Local` / `CrawlEngine::Auto`. Cost 0, depends on no
    // external vendor; only matters if the caller installs the
    // SpiderLocalCrawlAdapter in their crawl-adapter registry.
    b = add_local(b)?;
    Ok(b)
}

/// Verified synchronous decodo routes; quota activation is configured separately.
#[cfg(feature = "decodo")]
pub fn add_decodo(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/decodo.toml"))
}

/// Verified synchronous scrapingant routes; quota activation is configured separately.
#[cfg(feature = "scrapingant")]
pub fn add_scrapingant(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapingant.toml"))
}

/// Verified synchronous scrapedo routes; quota activation is configured separately.
#[cfg(feature = "scrapedo")]
pub fn add_scrapedo(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapedo.toml"))
}

/// Verified synchronous scrapeops routes; quota activation is configured separately.
#[cfg(feature = "scrapeops")]
pub fn add_scrapeops(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapeops.toml"))
}

/// Verified synchronous context routes; quota activation is configured separately.
#[cfg(feature = "context")]
pub fn add_context(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/context.toml"))
}

/// scrapfly API routes; recurring quota activation is configured separately.
#[cfg(feature = "scrapfly")]
pub fn add_scrapfly(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapfly.toml"))
}

/// hasdata API routes; recurring quota activation is configured separately.
#[cfg(feature = "hasdata")]
pub fn add_hasdata(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/hasdata.toml"))
}

/// scrapingdog API routes; recurring quota activation is configured separately.
#[cfg(feature = "scrapingdog")]
pub fn add_scrapingdog(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapingdog.toml"))
}

/// scrapeninja API routes; recurring quota activation is configured separately.
#[cfg(feature = "scrapeninja")]
pub fn add_scrapeninja(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapeninja.toml"))
}

/// webscrapingai API routes; recurring quota activation is configured separately.
#[cfg(feature = "webscrapingai")]
pub fn add_webscrapingai(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/webscrapingai.toml"))
}

/// zenscrape API routes; recurring quota activation is configured separately.
#[cfg(feature = "zenscrape")]
pub fn add_zenscrape(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/zenscrape.toml"))
}

/// scrapestack API routes; recurring quota activation is configured separately.
#[cfg(feature = "scrapestack")]
pub fn add_scrapestack(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapestack.toml"))
}

/// firecrawl free API routes; recurring quota activation is configured separately.
#[cfg(feature = "firecrawl-free")]
pub fn add_firecrawl_free(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/firecrawl_free.toml"))
}

/// browserless rest API routes; recurring quota activation is configured separately.
#[cfg(feature = "browserless-rest")]
pub fn add_browserless_rest(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/browserless_rest.toml"))
}

/// jina API routes; recurring quota activation is configured separately.
#[cfg(feature = "jina")]
pub fn add_jina(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/jina.toml"))
}

/// microlink API routes; recurring quota activation is configured separately.
#[cfg(feature = "microlink")]
pub fn add_microlink(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/microlink.toml"))
}

/// phantomjscloud API routes; recurring quota activation is configured separately.
#[cfg(feature = "phantomjscloud")]
pub fn add_phantomjscloud(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/phantomjscloud.toml"))
}

/// brightdata fetch API routes; recurring quota activation is configured separately.
#[cfg(feature = "brightdata-fetch")]
pub fn add_brightdata_fetch(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/brightdata_fetch.toml"))
}

/// tavily API routes; recurring quota activation is configured separately.
#[cfg(feature = "tavily")]
pub fn add_tavily(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/tavily.toml"))
}

/// tinyfish API routes; recurring quota activation is configured separately.
#[cfg(feature = "tinyfish")]
pub fn add_tinyfish(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/tinyfish.toml"))
}

/// exa API routes; recurring quota activation is configured separately.
#[cfg(feature = "exa")]
pub fn add_exa(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/exa.toml"))
}

/// crawl4ai API routes; recurring quota activation is configured separately.
#[cfg(feature = "crawl4ai")]
pub fn add_crawl4ai(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/crawl4ai.toml"))
}

/// Local crawl coordinator route. No vendor; uses the scrape ladder for
/// per-URL fetches and spider's link extractor on the bytes already
/// fetched. Always present in the builtin catalog.
pub fn add_local(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/local.toml"))
}

/// ScraperAPI variants with a provider-side credit ceiling per request.
#[cfg(feature = "scraperapi-free")]
pub fn add_scraperapi_free(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scraperapi_free.toml"))
}

/// Spider — JSONL streaming, Bearer auth. 4 routes spanning T4 (HTTP) → T7 (smart unblocker).
/// Requires env var `SPIDER_API_KEY`.
#[cfg(feature = "spider-cloud")]
pub fn add_spider_cloud(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/spider_cloud.toml"))
}

/// Firecrawl — JSON API, Bearer auth. 2 routes: T4 (HTTP) and T5 (JS render).
/// Requires env var `FIRECRAWL_API_KEY`.
#[cfg(feature = "firecrawl")]
pub fn add_firecrawl(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/firecrawl.toml"))
}

/// Brightdata Web Unlocker — JSON API, Bearer auth. One route at T7.
/// Requires env var `BRIGHTDATA_TOKEN`.
#[cfg(feature = "brightdata")]
pub fn add_brightdata(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/brightdata.toml"))
}

/// Zyte API — JSON API, HTTP Basic auth (key as user). One route at T7.
/// Requires env var `ZYTE_API_KEY`.
#[cfg(feature = "zyte")]
pub fn add_zyte(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/zyte.toml"))
}

/// ZenRows — GET with query-string auth via endpoint templating. 3 routes T4-T6.
/// Requires env var `ZENROWS_API_KEY`.
#[cfg(feature = "zenrows")]
pub fn add_zenrows(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/zenrows.toml"))
}

/// ScrapingBee — GET with query-string auth via endpoint templating. 3 routes T4-T6.
/// Requires env var `SCRAPINGBEE_API_KEY`.
#[cfg(feature = "scrapingbee")]
pub fn add_scrapingbee(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scrapingbee.toml"))
}

/// ScraperAPI — GET with query-string auth via endpoint templating. 4 routes
/// T4–T7 (basic / js / premium+geo / ultra_premium). Requires env var
/// `SCRAPERAPI_KEY`.
#[cfg(feature = "scraperapi")]
pub fn add_scraperapi(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/scraperapi.toml"))
}

/// Brightdata Scraping Browser — CDP, WsUserinfo auth. One route at T8.
/// Requires env var `BRIGHTDATA_BROWSER` (format `brd-customer-X-zone-Y:password`).
#[cfg(feature = "brightdata-browser")]
pub fn add_brightdata_browser(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/brightdata_browser.toml"))
}

/// Browserless CDP — token in URL query. One route at T8.
/// Requires env var `BROWSERLESS_TOKEN`.
#[cfg(feature = "browserless")]
pub fn add_browserless(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/browserless.toml"))
}

/// Spider Browser Cloud — CDP, api_key in URL query. One route at T8.
/// Requires env var `SPIDER_API_KEY`.
#[cfg(feature = "spider-browser")]
pub fn add_spider_browser(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/spider_browser.toml"))
}

/// Apify — Bearer auth, sync actor run returning dataset items. One route at T9
/// using the `apify/website-content-crawler` actor. Requires env var `APIFY_API_TOKEN`.
#[cfg(feature = "apify")]
pub fn add_apify(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/apify.toml"))
}

/// Oxylabs Web Scraper API — HTTP Basic auth. One route at T9 with browser rendering.
/// Requires env vars `OXYLABS_USER` and `OXYLABS_PASS`.
#[cfg(feature = "oxylabs")]
pub fn add_oxylabs(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/oxylabs.toml"))
}

/// 2Captcha solver — returns a captcha TOKEN (not page HTML). Use in chains:
/// fetch primary → extract siteKey → solve via this route → replay with token.
/// Requires env var `2CAPTCHA_API_KEY` (set via dotenv / `env` prefix / CI secret —
/// names beginning with a digit aren't POSIX-valid and shells refuse `export` for them).
#[cfg(feature = "two-captcha")]
pub fn add_two_captcha(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/two_captcha.toml"))
}

/// Browserbase — CDP via WebSocket, apiKey + projectId in URL template. One route at T9.
/// Requires env vars `BROWSERBASE_API_KEY` and `BROWSERBASE_PROJECT_ID`.
#[cfg(feature = "browserbase")]
pub fn add_browserbase(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/browserbase.toml"))
}

/// Browser Use Cloud — AI agent that runs a natural-language browser task.
/// Async-only: submits to `/api/v1/run-task` and returns the task ID. Callers poll
/// `/api/v1/task/{id}` for the final output until a polling adapter ships.
/// Requires env var `BROWSER_USE_API_KEY`.
#[cfg(feature = "browser-use")]
pub fn add_browser_use(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/browser_use.toml"))
}

/// Crawlbase Crawling API — GET with token in query string, raw HTML response.
/// One route at T4 (standard / datacenter IPs, no JS). True PAYG: only pay for
/// successful requests, no monthly commitment. Requires env var `CRAWLBASE_TOKEN`.
#[cfg(feature = "crawlbase")]
pub fn add_crawlbase(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/crawlbase.toml"))
}

/// Diffbot Extract (Article API) — GET with token in query string, structured
/// JSON response. One route at T5 with JS rendering. Free tier ships 10k
/// credits/mo (1 credit/page). Requires env var `DIFFBOT_TOKEN`.
#[cfg(feature = "diffbot")]
pub fn add_diffbot(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/diffbot.toml"))
}

/// DataForSEO — POST with HTTP Basic auth, JSON response. Pay-as-you-go
/// SERP and SEO data APIs; prepaid funds never expire ($50 min top-up).
/// Per-request cost is extracted live from `$.cost` (dollars) so the static
/// estimate only matters as a fallback. One route at T7 covering Google
/// Organic SERP Live Regular. Requires env vars `DATAFORSEO_LOGIN` and
/// `DATAFORSEO_PASSWORD`.
#[cfg(feature = "dataforseo")]
pub fn add_dataforseo(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/dataforseo.toml"))
}

/// Kernel (onkernel.com) — cloud Chromium over CDP. One route at T8. Needs the
/// `kernel_cdp` adapter (gottem-adapters-chrome) registered, which mints a
/// per-session browser via `POST /browsers`, drives it with chromey, then
/// releases it. Browser config is tunable via `provider_options.kernel`.
/// Requires env var `KERNEL_API_KEY`.
#[cfg(feature = "kernel")]
pub fn add_kernel(b: RouteCatalogBuilder) -> Result<RouteCatalogBuilder, FetchError> {
    b.add_toml(include_str!("../routes/kernel.toml"))
}

/// Raw access to the embedded TOML strings. Useful for displaying the shipped catalog
/// in CLI output (e.g. `gottem routes show <vendor>`) or for tests.
pub mod embedded {
    #[cfg(feature = "scraperapi-free")]
    pub const SCRAPERAPI_FREE: &str = include_str!("../routes/scraperapi_free.toml");
    #[cfg(feature = "spider-cloud")]
    pub const SPIDER_CLOUD: &str = include_str!("../routes/spider_cloud.toml");
    #[cfg(feature = "firecrawl")]
    pub const FIRECRAWL: &str = include_str!("../routes/firecrawl.toml");
    #[cfg(feature = "brightdata")]
    pub const BRIGHTDATA: &str = include_str!("../routes/brightdata.toml");
    #[cfg(feature = "zyte")]
    pub const ZYTE: &str = include_str!("../routes/zyte.toml");
    #[cfg(feature = "zenrows")]
    pub const ZENROWS: &str = include_str!("../routes/zenrows.toml");
    #[cfg(feature = "scrapingbee")]
    pub const SCRAPINGBEE: &str = include_str!("../routes/scrapingbee.toml");
    #[cfg(feature = "scraperapi")]
    pub const SCRAPERAPI: &str = include_str!("../routes/scraperapi.toml");
    #[cfg(feature = "brightdata-browser")]
    pub const BRIGHTDATA_BROWSER: &str = include_str!("../routes/brightdata_browser.toml");
    #[cfg(feature = "browserless")]
    pub const BROWSERLESS: &str = include_str!("../routes/browserless.toml");
    #[cfg(feature = "spider-browser")]
    pub const SPIDER_BROWSER: &str = include_str!("../routes/spider_browser.toml");
    #[cfg(feature = "apify")]
    pub const APIFY: &str = include_str!("../routes/apify.toml");
    #[cfg(feature = "oxylabs")]
    pub const OXYLABS: &str = include_str!("../routes/oxylabs.toml");
    #[cfg(feature = "two-captcha")]
    pub const TWO_CAPTCHA: &str = include_str!("../routes/two_captcha.toml");
    #[cfg(feature = "browserbase")]
    pub const BROWSERBASE: &str = include_str!("../routes/browserbase.toml");
    #[cfg(feature = "browser-use")]
    pub const BROWSER_USE: &str = include_str!("../routes/browser_use.toml");
    #[cfg(feature = "crawlbase")]
    pub const CRAWLBASE: &str = include_str!("../routes/crawlbase.toml");
    #[cfg(feature = "diffbot")]
    pub const DIFFBOT: &str = include_str!("../routes/diffbot.toml");
    #[cfg(feature = "dataforseo")]
    pub const DATAFORSEO: &str = include_str!("../routes/dataforseo.toml");
    #[cfg(feature = "kernel")]
    pub const KERNEL: &str = include_str!("../routes/kernel.toml");
    #[cfg(feature = "decodo")]
    pub const DECODO: &str = include_str!("../routes/decodo.toml");
    #[cfg(feature = "scrapingant")]
    pub const SCRAPINGANT: &str = include_str!("../routes/scrapingant.toml");
    #[cfg(feature = "scrapedo")]
    pub const SCRAPEDO: &str = include_str!("../routes/scrapedo.toml");
    #[cfg(feature = "scrapeops")]
    pub const SCRAPEOPS: &str = include_str!("../routes/scrapeops.toml");
    #[cfg(feature = "context")]
    pub const CONTEXT: &str = include_str!("../routes/context.toml");
    #[cfg(feature = "scrapfly")]
    pub const SCRAPFLY: &str = include_str!("../routes/scrapfly.toml");
    #[cfg(feature = "hasdata")]
    pub const HASDATA: &str = include_str!("../routes/hasdata.toml");
    #[cfg(feature = "scrapingdog")]
    pub const SCRAPINGDOG: &str = include_str!("../routes/scrapingdog.toml");
    #[cfg(feature = "scrapeninja")]
    pub const SCRAPENINJA: &str = include_str!("../routes/scrapeninja.toml");
    #[cfg(feature = "webscrapingai")]
    pub const WEBSCRAPINGAI: &str = include_str!("../routes/webscrapingai.toml");
    #[cfg(feature = "zenscrape")]
    pub const ZENSCRAPE: &str = include_str!("../routes/zenscrape.toml");
    #[cfg(feature = "scrapestack")]
    pub const SCRAPESTACK: &str = include_str!("../routes/scrapestack.toml");
    #[cfg(feature = "firecrawl-free")]
    pub const FIRECRAWL_FREE: &str = include_str!("../routes/firecrawl_free.toml");
    #[cfg(feature = "browserless-rest")]
    pub const BROWSERLESS_REST: &str = include_str!("../routes/browserless_rest.toml");
    #[cfg(feature = "jina")]
    pub const JINA: &str = include_str!("../routes/jina.toml");
    #[cfg(feature = "microlink")]
    pub const MICROLINK: &str = include_str!("../routes/microlink.toml");
    #[cfg(feature = "phantomjscloud")]
    pub const PHANTOMJSCLOUD: &str = include_str!("../routes/phantomjscloud.toml");
    #[cfg(feature = "brightdata-fetch")]
    pub const BRIGHTDATA_FETCH: &str = include_str!("../routes/brightdata_fetch.toml");
    #[cfg(feature = "tavily")]
    pub const TAVILY: &str = include_str!("../routes/tavily.toml");
    #[cfg(feature = "tinyfish")]
    pub const TINYFISH: &str = include_str!("../routes/tinyfish.toml");
    #[cfg(feature = "exa")]
    pub const EXA: &str = include_str!("../routes/exa.toml");
    #[cfg(feature = "crawl4ai")]
    pub const CRAWL4AI: &str = include_str!("../routes/crawl4ai.toml");
}
