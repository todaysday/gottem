//! gottem HTTP adapters: dispatch routes against vendor REST APIs.
//!
//! Three adapter types, all sharing one `reqwest::Client` for connection pooling:
//!
//! - [`DirectHttpAdapter`] — plain GET/POST. Body passed through as-is. Useful for routes
//!   that just want to fetch a URL through a particular endpoint without JSON wrapping.
//! - [`HttpJsonAdapter`] — POST a JSON body (rendered from the route's
//!   [`BodyTemplate`](gottem_core::BodyTemplate) with `{{url}}` substitution), parse the
//!   JSON response with the route's [`ResponseParse`](gottem_core::ResponseParse) spec
//!   (`JsonPath`, `JsonlFirst`, `RawText`, etc.). Covers Firecrawl, ZenRows, ScrapingBee,
//!   Zyte, Brightdata Web Unlocker.
//! - [`HttpJsonlStreamAdapter`] — same as [`HttpJsonAdapter`] but the response is treated as
//!   newline-delimited JSONL. Spider's `/scrape` endpoint *requires* this — calling
//!   `.json()` on its response hangs because it streams chunked JSONL.
//!
//! ## Cancellation
//!
//! Each adapter wraps the reqwest `send()` and `bytes()` futures in
//! `tokio::select!` against [`CancelToken::cancelled`](gottem_core::CancelToken). On cancel
//! the in-flight request is dropped, which closes the TCP connection.
//!
//! ## Registration
//!
//! ```no_run
//! use std::sync::Arc;
//! use gottem_core::AdapterRegistry;
//! use gottem_adapters_http::register_all;
//!
//! let mut reg = AdapterRegistry::new();
//! register_all(&mut reg, None);
//! let reg = Arc::new(reg);
//! ```

#![forbid(unsafe_code)]
#![deny(rust_2018_idioms)]

use std::sync::Arc;

use async_trait::async_trait;
use gottem_core::{
    Adapter, AdapterContext, AdapterKind, AdapterRegistry, CancelToken, CrawlAdapterRegistry,
    FetchError, ResponseParse, Route, ScrapeRequest, ScrapeResponse,
};
use reqwest::Client;

mod brightdata_fetch;
mod extraction_metadata;
mod jsonl_many;
mod shared;
pub use brightdata_fetch::BrightDataFetchAdapter;
pub use jsonl_many::HttpJsonlStreamManyAdapter;
pub use shared::{build_default_client, build_strict_client};

use shared::{
    apply_auth, apply_geo_query, extract_content_and_cost, merge_query_provider_options,
    render_json_body, send_with_cancel, to_reqwest_method, HttpOutcome,
};

/// Register all three single-page HTTP adapters into a [`AdapterRegistry`], sharing one
/// `reqwest::Client` across them for connection pooling. Pass `None` to use the default
/// client builder, or `Some(client)` to plug in a pre-configured one.
pub fn register_all(reg: &mut AdapterRegistry, client: Option<Client>) {
    let client = client.unwrap_or_else(build_default_client);
    reg.register(Arc::new(DirectHttpAdapter::new(client.clone())));
    reg.register(Arc::new(HttpJsonAdapter::new(client.clone())));
    reg.register(Arc::new(HttpJsonlStreamAdapter::new(client.clone())));
    reg.register(Arc::new(BrightDataFetchAdapter::new(
        client,
        4 * 1024 * 1024,
    )));
}

/// Register only the bounded single-page HTTP adapters for free-only dispatch.
///
/// Transport redirects and automatic transport retries are disabled. HTTP
/// errors are returned as responses, so the caller can account for reported
/// usage before classifying provider/target failures. The caller must inspect
/// status, `target_http_status`, and `content_parse_error` before using content.
pub fn register_strict(
    reg: &mut AdapterRegistry,
    max_response_bytes: usize,
) -> Result<(), FetchError> {
    if max_response_bytes == 0 {
        return Err(FetchError::Config(
            "response byte limit must be positive".into(),
        ));
    }
    let client = build_strict_client()?;
    reg.register(Arc::new(DirectHttpAdapter {
        client: client.clone(),
        max_response_bytes: Some(max_response_bytes),
    }));
    reg.register(Arc::new(HttpJsonAdapter {
        client: client.clone(),
        max_response_bytes: Some(max_response_bytes),
    }));
    reg.register(Arc::new(HttpJsonlStreamAdapter {
        client: client.clone(),
        max_response_bytes: Some(max_response_bytes),
    }));
    reg.register(Arc::new(BrightDataFetchAdapter::new(
        client,
        max_response_bytes,
    )));
    Ok(())
}

/// Register all crawl-capable HTTP adapters. Currently just
/// [`HttpJsonlStreamManyAdapter`] for Spider `/crawl`.
pub fn register_crawl_all(reg: &mut CrawlAdapterRegistry, client: Option<Client>) {
    let client = client.unwrap_or_else(build_default_client);
    reg.register(Arc::new(HttpJsonlStreamManyAdapter::new(client)));
}

/// Plain GET/POST adapter. Sends `req.body` directly (if any), returns the response body
/// as content per the route's parse spec.
#[derive(Debug, Clone)]
pub struct DirectHttpAdapter {
    client: Client,
    max_response_bytes: Option<usize>,
}

impl DirectHttpAdapter {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            max_response_bytes: None,
        }
    }

    pub fn shared() -> Arc<dyn Adapter> {
        Arc::new(Self::new(build_default_client()))
    }
}

#[async_trait]
impl Adapter for DirectHttpAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::DirectHttp
    }

    async fn execute(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
    ) -> Result<ScrapeResponse, FetchError> {
        let mut resolved = route.endpoint.render(req)?;
        // direct_http vendors take their native options as query params
        // (ZenRows/ScrapingBee/ScraperAPI style) — geo first, then the
        // caller's provider_options so explicit options win.
        apply_geo_query(&mut resolved, route, req);
        merge_query_provider_options(&mut resolved, route, req)?;
        let mut builder = self
            .client
            .request(to_reqwest_method(route.method), resolved)
            .timeout(
                req.timeout
                    .map_or(route.timeout(), |t| t.min(route.timeout())),
            );

        for (k, v) in &route.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        builder = apply_auth(builder, &route.auth, req)?;

        if let Some(body) = req.body.clone() {
            builder = builder.body(body);
        }

        let outcome = send_with_cancel(builder, cancel, self.max_response_bytes).await?;
        finish_response(route, req, ctx, outcome, self.max_response_bytes.is_some())
    }
}

/// JSON-API adapter. Renders the route's body template with `{{url}}` substitution,
/// POSTs (or whatever `route.method` is) it as `application/json`, parses the JSON
/// response per `route.parse`.
#[derive(Debug, Clone)]
pub struct HttpJsonAdapter {
    client: Client,
    max_response_bytes: Option<usize>,
}

impl HttpJsonAdapter {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            max_response_bytes: None,
        }
    }
    pub fn shared() -> Arc<dyn Adapter> {
        Arc::new(Self::new(build_default_client()))
    }
}

#[async_trait]
impl Adapter for HttpJsonAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::HttpJson
    }

    async fn execute(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
    ) -> Result<ScrapeResponse, FetchError> {
        let mut resolved = route.endpoint.render(req)?;
        apply_geo_query(&mut resolved, route, req);
        let mut builder = self
            .client
            .request(to_reqwest_method(route.method), resolved)
            .timeout(
                req.timeout
                    .map_or(route.timeout(), |t| t.min(route.timeout())),
            )
            .header("content-type", "application/json")
            .header("accept", "application/json");

        for (k, v) in &route.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        builder = apply_auth(builder, &route.auth, req)?;

        if let Some(body) = render_json_body(route, req)? {
            builder = builder.body(body);
        }

        let outcome = send_with_cancel(builder, cancel, self.max_response_bytes).await?;
        finish_response(route, req, ctx, outcome, self.max_response_bytes.is_some())
    }
}

/// Streaming JSONL adapter. Identical to [`HttpJsonAdapter`] on the request side, but
/// the response is parsed as newline-delimited JSONL — take the first complete record.
/// Spider's `/scrape` endpoint requires this; calling `.json()` on its response hangs.
#[derive(Debug, Clone)]
pub struct HttpJsonlStreamAdapter {
    client: Client,
    max_response_bytes: Option<usize>,
}

impl HttpJsonlStreamAdapter {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            max_response_bytes: None,
        }
    }
    pub fn shared() -> Arc<dyn Adapter> {
        Arc::new(Self::new(build_default_client()))
    }
}

#[async_trait]
impl Adapter for HttpJsonlStreamAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::HttpJsonlStream
    }

    async fn execute(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
    ) -> Result<ScrapeResponse, FetchError> {
        let mut resolved = route.endpoint.render(req)?;
        apply_geo_query(&mut resolved, route, req);
        let mut builder = self
            .client
            .request(to_reqwest_method(route.method), resolved)
            .timeout(
                req.timeout
                    .map_or(route.timeout(), |t| t.min(route.timeout())),
            )
            .header("content-type", "application/json")
            .header(
                "accept",
                "application/jsonl, application/x-ndjson, application/json",
            );

        for (k, v) in &route.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        builder = apply_auth(builder, &route.auth, req)?;

        if let Some(body) = render_json_body(route, req)? {
            builder = builder.body(body);
        }

        let outcome = send_with_cancel(builder, cancel, self.max_response_bytes).await?;
        finish_response(route, req, ctx, outcome, self.max_response_bytes.is_some())
    }
}

fn finish_response(
    route: &Route,
    req: &ScrapeRequest,
    ctx: &AdapterContext,
    outcome: HttpOutcome,
    strict: bool,
) -> Result<ScrapeResponse, FetchError> {
    if !strict && outcome.status >= 400 {
        return Err(FetchError::Status(outcome.status));
    }
    // A provider may charge a request returning an error or an invalid content
    // envelope. Preserve its cost for settlement before reporting that failure.
    let parse = if strict && !(200..300).contains(&outcome.status) {
        &ResponseParse::RawBytes
    } else {
        &route.parse
    };
    let extracted = extract_content_and_cost(
        parse,
        route.cost_extract.as_ref(),
        &outcome.headers,
        &outcome.body,
    );
    let (content, cost, parse_failed) = match extracted {
        Ok((content, cost)) => (content, cost, false),
        Err(e) if !strict => return Err(e),
        Err(_) => {
            let (_, cost) = extract_content_and_cost(
                &ResponseParse::RawBytes,
                route.cost_extract.as_ref(),
                &outcome.headers,
                &outcome.body,
            )?;
            (Some(bytes::Bytes::new()), cost, true)
        }
    };
    let mut response = response_from(route, req, ctx, outcome, content, cost);
    if strict {
        if parse_failed {
            response
                .metadata
                .insert("content_parse_error".into(), true.into());
        }
        if (300..400).contains(&response.status) {
            response
                .metadata
                .insert("redirect_rejected".into(), true.into());
        }
        add_provider_metadata(route, &mut response);
    }
    extraction_metadata::add_extraction_metadata(route, &mut response);
    Ok(response)
}

/// Only protocol facts used by strict dispatch are extracted. Provider messages,
/// cookies and request IDs never become public diagnostics here.
fn add_provider_metadata(route: &Route, response: &mut ScrapeResponse) {
    let provider = route.id.split('.').next().unwrap_or_default();
    let header = |name: &str| {
        response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let (status_header, url_header) = match provider {
        "scrapingant" => (Some("ant-page-status-code"), None),
        "scrapedo" => (
            Some("scrape.do-initial-status-code"),
            Some("scrape.do-resolved-url"),
        ),
        "scrapeops" => (Some("sops-final-status-code"), Some("sops-final-url")),
        "browserless" => (Some("x-response-code"), None),
        _ => (None, None),
    };
    let target_status = status_header
        .and_then(header)
        .and_then(|s| s.parse::<u16>().ok());
    let final_url = url_header.and_then(header);
    if let Some(status) = target_status {
        response
            .metadata
            .insert("target_http_status".into(), status.into());
    }
    if let Some(url) = final_url {
        response.metadata.insert("final_url".into(), url.into());
    }
    // These statuses are provider access failures according to the vendors'
    // API documentation, rather than responses from the target website.
    let provider_auth_error = match provider {
        "scrapingant" => response.status == 403,
        "scrapeops" => matches!(response.status, 401 | 403),
        "decodo" => matches!(response.status, 401 | 403),
        "webscrapingai" => response.status == 403,
        _ => false,
    };
    if provider_auth_error {
        response
            .metadata
            .insert("provider_auth_error".into(), true.into());
    }
    if provider == "scrapeops" && response.status == 401 {
        response
            .metadata
            .insert("quota_exhausted".into(), true.into());
    }
    if provider == "webscrapingai" && response.status == 402 {
        response
            .metadata
            .insert("quota_exhausted".into(), true.into());
    }
    if provider == "webscrapingai" && response.status >= 400 {
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&response.body) {
            let code = doc.get("error_code").and_then(serde_json::Value::as_str);
            if matches!(
                code,
                Some("target_blocked" | "target_challenge" | "forbidden_target")
            ) {
                response
                    .metadata
                    .insert("target_access_denied".into(), true.into());
            }
            if code == Some("target_redirect") {
                response
                    .metadata
                    .insert("redirect_rejected".into(), true.into());
            }
            if let Some(status) = doc.get("status_code").and_then(serde_json::Value::as_u64) {
                response
                    .metadata
                    .insert("target_http_status".into(), status.into());
            }
        }
    }
    if provider == "scrapestack" {
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&response.body) {
            if doc.get("success").and_then(serde_json::Value::as_bool) == Some(false) {
                response
                    .metadata
                    .insert("content_parse_error".into(), true.into());
                match doc
                    .pointer("/error/code")
                    .and_then(serde_json::Value::as_u64)
                {
                    Some(104) => {
                        response
                            .metadata
                            .insert("quota_exhausted".into(), true.into());
                    }
                    Some(101 | 102 | 105) => {
                        response
                            .metadata
                            .insert("provider_auth_error".into(), true.into());
                    }
                    _ => {}
                }
            }
        }
    }
    if provider == "scrapingant" && response.status == 423 {
        response
            .metadata
            .insert("target_access_denied".into(), true.into());
    }
    if provider == "scrapingant" && response.status == 403 {
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&response.body) {
            if doc
                .get("detail")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s.starts_with("Requests quota limit reached."))
            {
                response
                    .metadata
                    .insert("quota_exhausted".into(), true.into());
            }
        }
    }
    if !matches!(
        provider,
        "decodo"
            | "context"
            | "scrapeops"
            | "scrapeninja"
            | "scrapfly"
            | "hasdata"
            | "firecrawl"
            | "phantomjscloud"
            | "microlink"
            | "jina"
    ) {
        return;
    }
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&response.body) else {
        return;
    };
    let (status, final_url, failed) = match provider {
        "decodo" => (
            doc.pointer("/results/0/status_code")
                .and_then(serde_json::Value::as_u64),
            None,
            false,
        ),
        "context" => (
            None,
            doc.get("url").and_then(serde_json::Value::as_str),
            doc.pointer("/html/success")
                .and_then(serde_json::Value::as_bool)
                != Some(true),
        ),
        "scrapeops" => (
            None,
            None,
            doc.get("successful").and_then(serde_json::Value::as_bool) != Some(true),
        ),
        "scrapeninja" => (
            doc.pointer("/info/statusCode")
                .and_then(serde_json::Value::as_u64),
            doc.pointer("/info/finalUrl")
                .and_then(serde_json::Value::as_str),
            !doc.get("body").is_some_and(serde_json::Value::is_string),
        ),
        "scrapfly" => (
            doc.pointer("/result/status_code")
                .and_then(serde_json::Value::as_u64),
            None,
            doc.get("success").and_then(serde_json::Value::as_bool) == Some(false)
                || doc
                    .pointer("/result/success")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false)
                || doc
                    .pointer("/result/error")
                    .is_some_and(|error| !error.is_null()),
        ),
        "hasdata" => (
            None,
            None,
            doc.pointer("/requestMetadata/status")
                .and_then(serde_json::Value::as_str)
                != Some("ok"),
        ),
        "firecrawl" => (
            doc.pointer("/data/metadata/statusCode")
                .and_then(serde_json::Value::as_u64),
            doc.pointer("/data/metadata/url")
                .and_then(serde_json::Value::as_str),
            doc.get("success").and_then(serde_json::Value::as_bool) != Some(true),
        ),
        "phantomjscloud" => (
            doc.pointer("/content/statusCode")
                .and_then(serde_json::Value::as_u64),
            doc.pointer("/content/url")
                .and_then(serde_json::Value::as_str),
            doc.pointer("/content/encoding")
                .and_then(serde_json::Value::as_str)
                != Some("utf8"),
        ),
        "microlink" => (
            None,
            None,
            doc.get("status").and_then(serde_json::Value::as_str) != Some("success")
                || !doc
                    .pointer("/data/html")
                    .is_some_and(serde_json::Value::is_string),
        ),
        "jina" => (
            None,
            None,
            doc.get("code").and_then(serde_json::Value::as_u64) != Some(200)
                || !doc
                    .pointer("/data/content")
                    .is_some_and(serde_json::Value::is_string),
        ),
        _ => unreachable!(),
    };
    if let Some(status) = status {
        response
            .metadata
            .insert("target_http_status".into(), status.into());
    }
    if let Some(url) = final_url {
        response.metadata.insert("final_url".into(), url.into());
    }
    if failed {
        response
            .metadata
            .insert("content_parse_error".into(), true.into());
    }
    let content_type = match provider {
        "decodo" => doc
            .pointer("/results/0/headers/content-type")
            .and_then(serde_json::Value::as_str),
        "scrapeops" => doc.get("content_type").and_then(serde_json::Value::as_str),
        "context" if !failed => Some("text/html"),
        "hasdata" => doc
            .pointer("/headers/content-type")
            .and_then(serde_json::Value::as_str),
        "firecrawl" => doc
            .pointer("/data/metadata/contentType")
            .and_then(serde_json::Value::as_str),
        "phantomjscloud" => doc
            .pointer("/content/headers/content-type")
            .and_then(serde_json::Value::as_str),
        "scrapeninja" => doc
            .pointer("/info/headers")
            .and_then(serde_json::Value::as_array)
            .and_then(|headers| {
                headers
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-type"))
                    .map(|(_, value)| value.trim())
            }),
        _ => None,
    };
    if let Some(content_type) = content_type {
        response
            .metadata
            .insert("target_content_type".into(), content_type.into());
    }
    if provider == "context"
        && doc.get("error_code").and_then(serde_json::Value::as_str) == Some("ACCESS_POLICY_DENIED")
    {
        response
            .metadata
            .insert("target_access_denied".into(), true.into());
    }
    if provider == "context"
        && doc.get("error_code").and_then(serde_json::Value::as_str) == Some("USAGE_EXCEEDED")
    {
        response
            .metadata
            .insert("quota_exhausted".into(), true.into());
    }
}

fn response_from(
    route: &Route,
    req: &ScrapeRequest,
    ctx: &AdapterContext,
    outcome: HttpOutcome,
    content: Option<bytes::Bytes>,
    cost: Option<(f64, String)>,
) -> ScrapeResponse {
    // Per-request cost was extracted alongside content in one JSON parse. Missing data
    // (header absent, JSON path miss, malformed) is normal — it arrives here as None.
    let (actual_units, actual_unit) = match cost {
        Some((n, u)) => (Some(n), Some(u)),
        None => (None, None),
    };
    ScrapeResponse {
        url: req.url.clone(),
        status: outcome.status,
        headers: outcome.headers,
        body: outcome.body,
        content,
        route_id: route.id.clone(),
        tier: route.tier,
        cost_milli: route.cost,
        cost_actual_units: actual_units,
        cost_actual_unit: actual_unit,
        elapsed: ctx.elapsed(),
        attempt: ctx.attempt,
        metadata: Default::default(),
    }
}
