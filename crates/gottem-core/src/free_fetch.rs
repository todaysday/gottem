//! Opt-in, sequential fetching against an explicit list of quota-backed routes.
//!
//! Unlike the general purpose ladder, this path never promotes a route, races
//! providers, or retries a route. A durable reservation precedes each dispatch.
//! Callers must build the HTTP registry with redirects/retries disabled and a
//! streamed response limit, and authorize/resolve the public target URL first.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use url::Url;

use crate::quota::{ActualUsage, QuotaLedger, QuotaUsage, Reservation};
use crate::{
    templating, AdapterKind, AuthSpec, BodyTemplate, CancelToken, DomainHealth, DomainHealthCheck,
    DomainObservation, FetchError, HttpMethod, Orchestrator, ResponseParse, Route, ScrapeRequest,
    ScrapeResponse, Validator,
};

/// Expected representation. `Auto` follows a route's declared output format,
/// or detects HTML/JSON for format-neutral routes. JSON may include provider
/// document extraction, identified by `content_origin = "extracted_document"`;
/// an HTML expectation excludes those routes. This path performs no conversion.
pub type ContentFormat = crate::route::OutputFormat;

#[derive(Debug, Clone)]
pub struct FreeFetchOptions {
    /// Strict ordered allowlist. Empty lists are rejected, never expanded.
    pub routes: Vec<String>,
    /// Deadline for the entire request, including all providers.
    pub timeout: Duration,
    /// Maximum number of actual dispatches; preflight skips do not consume it.
    pub max_attempts: usize,
    pub max_response_bytes: usize,
    pub content_format: ContentFormat,
    /// Site-specific evidence required by the caller's parser.
    pub required_markers: Vec<String>,
    /// Permit provider-reported redirects only within the requested HTTPS origin.
    pub allow_same_origin_redirect: bool,
    /// Persistent host/route history. CLI free-only mode always supplies this;
    /// library callers may opt in without changing their existing state layout.
    pub domain_health: Option<Arc<DomainHealth>>,
}

impl Default for FreeFetchOptions {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            timeout: Duration::from_secs(60),
            max_attempts: 6,
            max_response_bytes: 4 * 1024 * 1024,
            content_format: ContentFormat::Auto,
            required_markers: Vec::new(),
            allow_same_origin_redirect: false,
            domain_health: None,
        }
    }
}

/// A bounded, safe diagnostic. Never contains a vendor response body, rendered
/// endpoint, request credentials, or the underlying network error text.
#[derive(Debug, Clone, Serialize)]
pub struct FreeFetchError {
    pub code: String,
    pub message: String,
}

impl FreeFetchError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FreeFetchAttempt {
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub status: String,
    pub dispatched: bool,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<QuotaUsage>,
    /// Estimated per-request cost, separate from the quota unit/counter.
    pub cost_milli: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_actual_units: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_actual_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain_health: Option<DomainHealthCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<FreeFetchError>,
}

impl FreeFetchAttempt {
    fn new(route: &str) -> Self {
        Self {
            route: route.into(),
            provider: None,
            account: None,
            status: "not_configured".into(),
            dispatched: false,
            elapsed_ms: 0,
            http_status: None,
            usage: None,
            cost_milli: 0,
            cost_actual_units: None,
            cost_actual_unit: None,
            domain_health: None,
            error: None,
        }
    }

    fn fail(&mut self, code: &str, message: &str) {
        self.status = code.into();
        self.error = Some(FreeFetchError::new(code, message));
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FreeFetchReport {
    pub schema_version: u32,
    pub ok: bool,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// `extracted_document` identifies deterministic provider extraction; it
    /// must never be represented to callers as the target's original HTML.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub elapsed_ms: u64,
    /// Actual sum of the static estimates charged to this fetch, not dollars
    /// billed by the providers. Real usage remains separately keyed by unit.
    pub budget_spent_milli: u64,
    pub attempts: Vec<FreeFetchAttempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<FreeFetchError>,
}

impl FreeFetchReport {
    pub fn failure(url: &Url, code: &str, message: &str) -> Self {
        Self {
            schema_version: 1,
            ok: false,
            url: safe_target_url(url),
            route: None,
            provider: None,
            http_status: None,
            content_type: None,
            content_origin: None,
            content: None,
            elapsed_ms: 0,
            budget_spent_milli: 0,
            attempts: Vec::new(),
            error: Some(FreeFetchError::new(code, message)),
        }
    }
}

impl Orchestrator {
    /// Fetch once per allowed route, in order, using durable free quota.
    ///
    /// Every preflight rejection is recorded; absence of keys, an unavailable
    /// adapter, or another provider's exhausted quota does not stop the list.
    /// Target access denial and cancellation stop it immediately. Caller-owned
    /// registries must contain the bounded strict HTTP adapters; browser,
    /// crawl, task and Apify routes are rejected here as well. The dedicated
    /// Bright Data Fetch adapter may poll a single submitted snapshot.
    pub async fn fetch_free(
        &self,
        mut req: ScrapeRequest,
        options: FreeFetchOptions,
        ledger: &QuotaLedger,
        cancel: CancelToken,
    ) -> FreeFetchReport {
        let started = Instant::now();
        let mut report = FreeFetchReport::failure(
            &req.url,
            "all_routes_exhausted",
            "No allowed route returned validated content.",
        );
        if let Some(error) = validate_options(&req, &options) {
            report.error = Some(error);
            return report;
        }

        let timeout = req
            .timeout
            .map_or(options.timeout, |timeout| timeout.min(options.timeout));
        let budget = self.request_budget(&req);
        let mut dispatched = 0usize;
        for id in &options.routes {
            if cancel.is_cancelled() {
                report.error = Some(FreeFetchError::new("cancelled", "Fetch cancelled."));
                break;
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                report.error = Some(FreeFetchError::new("timeout", "Fetch deadline reached."));
                break;
            }
            if dispatched >= options.max_attempts {
                report.error = Some(FreeFetchError::new(
                    "all_routes_exhausted",
                    "Maximum permitted provider attempts reached.",
                ));
                break;
            }
            let mut attempt = FreeFetchAttempt::new(id);
            if let Some(configured_route) = ledger.config().route(id) {
                attempt.account = Some(configured_route.account.clone());
                if let Some(account) = ledger.config().account(&configured_route.account) {
                    attempt.provider = Some(account.provider.clone());
                }
            }
            let route = match self.catalog().get(id) {
                Some(route) => route,
                None => {
                    attempt.fail("not_configured", "Route is absent from the catalog.");
                    report.attempts.push(attempt);
                    continue;
                }
            };
            attempt.cost_milli = route.cost;
            if let Some(error) = preflight(&route, &req, self, options.content_format) {
                attempt.fail(&error.code, &error.message);
                report.attempts.push(attempt);
                continue;
            }
            if let Some(health) = &options.domain_health {
                match health.check(id, req.url.host_str().unwrap_or_default()) {
                    Ok(check) => {
                        let blocked = check.blocked;
                        attempt.domain_health = Some(check);
                        if blocked {
                            attempt.fail("domain_blocked", "Route is blocked for this hostname after repeated failures; an explicit reset is required.");
                            report.attempts.push(attempt);
                            continue;
                        }
                    }
                    Err(error) => {
                        attempt.fail(error.code(), "Domain history cannot be checked safely.");
                        report.error = attempt.error.clone();
                        report.attempts.push(attempt);
                        break;
                    }
                }
            }
            // Test the remaining per-fetch budget before reserving account
            // quota. The same budget is later charged by normal dispatch.
            if route.cost > budget.remaining() {
                attempt.fail(
                    "budget_exhausted",
                    "Per-fetch estimated budget is insufficient.",
                );
                report.attempts.push(attempt);
                continue;
            }

            // One nonblocking account lease spans reservation, dispatch and
            // settlement. Basic/JS variants cannot concurrently spend the same
            // upstream account through separate processes or requests.
            let _account_lease = match ledger.try_account_lease(id) {
                Ok(lease) => lease,
                Err(error) => {
                    attempt.fail(error.code(), "Account is busy or cannot be leased safely.");
                    report.attempts.push(attempt);
                    continue;
                }
            };
            let reservation = match ledger.reserve(id) {
                Ok(reservation) => reservation,
                Err(error) => {
                    attempt.fail(error.code(), "Route has no verified available free quota.");
                    report.attempts.push(attempt);
                    continue;
                }
            };
            attempt.provider = Some(reservation.provider.clone());
            attempt.account = Some(reservation.account.clone());
            attempt.usage = Some(reserved_usage(&reservation));

            // Account reservation is durable now. Cancellation or process death
            // from this point onward cannot silently restore the credits.
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() || cancel.is_cancelled() {
                let code = if cancel.is_cancelled() {
                    "cancelled"
                } else {
                    "timeout"
                };
                attempt.fail(code, "Fetch stopped after reserving quota.");
                report.error = attempt.error.clone();
                report.attempts.push(attempt);
                break;
            }
            req.timeout = Some(remaining.min(route.timeout()));
            let attempt_started = Instant::now();
            attempt.dispatched = true;
            dispatched += 1;
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(FetchError::Cancelled),
                _ = tokio::time::sleep(remaining) => Err(FetchError::Timeout(remaining)),
                result = self.execute_once_budgeted(&route, &req, dispatched as u32 - 1, &cancel, &budget) => result,
            };
            attempt.elapsed_ms = elapsed_ms(attempt_started);
            report.budget_spent_milli = budget.spent();

            match result {
                Ok(response) => {
                    attempt.http_status = Some(target_status(&response));
                    attempt.cost_actual_units =
                        response.cost_actual_units.filter(|x| x.is_finite());
                    attempt.cost_actual_unit = response.cost_actual_unit.clone();
                    let actual = match (response.cost_actual_units, &response.cost_actual_unit) {
                        (Some(amount), Some(unit)) => Some(ActualUsage {
                            amount,
                            unit: unit.clone(),
                        }),
                        _ => None,
                    };
                    // Settlement precedes accepting the response, including
                    // provider errors and failed content validation.
                    match ledger.settle(&reservation, actual) {
                        Ok(usage) => attempt.usage = Some(usage),
                        Err(error) => {
                            attempt
                                .fail(error.code(), "Unable to reconcile provider usage safely.");
                            report.attempts.push(attempt);
                            // reserve() fails closed if state is globally broken;
                            // an inconsistent account need not block independent
                            // verified accounts later in the allowlist.
                            continue;
                        }
                    }
                    let exhausted = response.metadata.get("quota_exhausted")
                        == Some(&serde_json::Value::Bool(true));
                    let unknown = response.metadata.get("quota_unknown")
                        == Some(&serde_json::Value::Bool(true));
                    if exhausted || unknown {
                        // Provider account balance disagrees with local state.
                        // Persist a block rather than retry this account on the
                        // next CLI process. An independent account may proceed.
                        let saved = ledger.mark_unknown(&reservation.account).is_ok();
                        let code = if exhausted && saved {
                            "quota_exhausted"
                        } else {
                            "quota_unknown"
                        };
                        attempt.fail(code, "Provider reported unavailable free account quota.");
                        report.attempts.push(attempt);
                        continue;
                    }
                    match validate_response(&route, &response, &req.url, &options) {
                        Ok((content, content_type)) => {
                            attempt.status = "ok".into();
                            if let Some(error) =
                                record_domain_outcome(&options, &req.url, &mut attempt)
                            {
                                report.error = Some(error);
                                report.attempts.push(attempt);
                                break;
                            }
                            report.ok = true;
                            report.error = None;
                            report.route = Some(id.clone());
                            report.provider = attempt.provider.clone();
                            report.http_status = attempt.http_status;
                            report.content_type = Some(content_type.into());
                            report.content_origin = response
                                .metadata
                                .get("content_origin")
                                .and_then(serde_json::Value::as_str)
                                .filter(|value| {
                                    matches!(
                                        *value,
                                        "source" | "rendered_html" | "extracted_document"
                                    )
                                })
                                .map(str::to_owned);
                            report.content = Some(content);
                            report.attempts.push(attempt);
                            break;
                        }
                        Err(error) => {
                            let stop = error.code == "access_denied";
                            attempt.fail(&error.code, &error.message);
                            if let Some(state_error) =
                                record_domain_outcome(&options, &req.url, &mut attempt)
                            {
                                report.error = Some(state_error);
                                report.attempts.push(attempt);
                                break;
                            }
                            if stop {
                                report.error = Some(error);
                            }
                            report.attempts.push(attempt);
                            if stop {
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    // The adapter might have sent a billable request before
                    // failing. Unknown consumption retains the entire reserve.
                    match ledger.settle(&reservation, None) {
                        Ok(usage) => attempt.usage = Some(usage),
                        Err(_) => {
                            attempt.fail(
                                "quota_unknown",
                                "Unable to persist uncertain provider usage.",
                            );
                            report.attempts.push(attempt);
                            continue;
                        }
                    }
                    let classified = classify_error(&error);
                    let stop = matches!(classified.code.as_str(), "cancelled" | "access_denied")
                        || started.elapsed() >= timeout;
                    if matches!(
                        error,
                        FetchError::CircuitOpen(_)
                            | FetchError::UnknownAdapter(_)
                            | FetchError::BudgetExceeded { .. }
                    ) {
                        attempt.dispatched = false;
                    }
                    attempt.fail(&classified.code, &classified.message);
                    if let Some(error) = record_domain_outcome(&options, &req.url, &mut attempt) {
                        report.error = Some(error);
                        report.attempts.push(attempt);
                        break;
                    }
                    if stop {
                        report.error = Some(classified);
                    }
                    report.attempts.push(attempt);
                    if stop {
                        break;
                    }
                }
            }
        }
        report.elapsed_ms = elapsed_ms(started);
        report.budget_spent_milli = budget.spent();
        report
    }
}

fn validate_options(req: &ScrapeRequest, options: &FreeFetchOptions) -> Option<FreeFetchError> {
    let invalid = |message| Some(FreeFetchError::new("unsupported", message));
    if options.routes.is_empty() {
        return Some(FreeFetchError::new(
            "not_configured",
            "An explicit route allowlist is required.",
        ));
    }
    if options.routes.len() > 256
        || options.max_attempts == 0
        || options.max_attempts > 256
        || options.timeout.is_zero()
        || options.max_response_bytes == 0
    {
        return invalid("Invalid bounded fetch limits.");
    }
    let mut ids = HashSet::new();
    if options
        .routes
        .iter()
        .any(|id| !safe_id(id) || !ids.insert(id))
    {
        return invalid("Route allowlist contains invalid or duplicate identifiers.");
    }
    if req.method != HttpMethod::Get
        || !req.headers.is_empty()
        || req.body.is_some()
        || !req.provider_options.is_empty()
        || !req.extra.is_empty()
        || !req.formats.is_empty()
        || req.return_links
    {
        return invalid("Free-only fetch accepts public GET requests without target credentials or custom parameters.");
    }
    if !matches!(req.url.scheme(), "http" | "https")
        || !req.url.username().is_empty()
        || req.url.password().is_some()
        || req.url.host_str().is_none()
    {
        return invalid("A public HTTP or HTTPS target URL is required.");
    }
    None
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn record_domain_outcome(
    options: &FreeFetchOptions,
    target: &Url,
    attempt: &mut FreeFetchAttempt,
) -> Option<FreeFetchError> {
    if !attempt.dispatched
        || !matches!(
            attempt.status.as_str(),
            "ok" | "timeout"
                | "provider_error"
                | "invalid_content"
                | "access_denied"
                | "domain_unsupported"
        )
    {
        return None;
    }
    let health = options.domain_health.as_ref()?;
    let observation = DomainObservation {
        success: attempt.status == "ok",
        status: attempt.status.clone(),
        http_status: attempt.http_status,
        elapsed_ms: attempt.elapsed_ms,
    };
    match health.record(
        &attempt.route,
        target.host_str().unwrap_or_default(),
        observation,
    ) {
        Ok(entry) => {
            attempt.domain_health = Some(health.summary(&entry));
            None
        }
        Err(error) => {
            attempt.fail(
                error.code(),
                "Domain history could not be saved; further dispatch is stopped.",
            );
            attempt.error.clone()
        }
    }
}

fn preflight(
    route: &Route,
    req: &ScrapeRequest,
    orch: &Orchestrator,
    expected: ContentFormat,
) -> Option<FreeFetchError> {
    let error = |code, message| Some(FreeFetchError::new(code, message));
    let declared = declared_output(route);
    if (matches!(route.parse, ResponseParse::Html) && route.output_format == ContentFormat::Json)
        || matches!(
            (expected, declared),
            (ContentFormat::Html, ContentFormat::Json) | (ContentFormat::Json, ContentFormat::Html)
        )
    {
        return error(
            "unsupported",
            "Route output is incompatible with the requested representation.",
        );
    }
    let supported_adapter = matches!(
        route.adapter,
        AdapterKind::DirectHttp | AdapterKind::HttpJson
    ) || matches!(&route.adapter, AdapterKind::Custom(name) if name.as_ref() == "brightdata_fetch");
    if !supported_adapter || route.id.starts_with("apify.") {
        return error(
            "unsupported",
            "Only bounded HTTP scraping routes are supported in free-only mode.",
        );
    }
    if orch.adapters().get(&route.adapter).is_none() {
        return error("unsupported", "Route adapter is not installed.");
    }
    let mut caps = req.required_caps;
    caps.js |= req.render_js;
    caps.geo |= req.geo.is_some();
    if !caps.satisfied_by(&route.caps) {
        return error(
            "unsupported",
            "Route does not support the required capabilities.",
        );
    }
    match &route.parse {
        ResponseParse::Markdown
        | ResponseParse::RawBytes
        | ResponseParse::JsonlFirst { .. }
        | ResponseParse::JsonlEach { .. } => {
            return error(
                "unsupported",
                "Route does not preserve original HTML or JSON content.",
            );
        }
        ResponseParse::JsonPath { path }
            if ["markdown", "answer", "generated", "summary"]
                .iter()
                .any(|needle| path.to_ascii_lowercase().contains(needle)) =>
        {
            return error(
                "unsupported",
                "Transformed or generated content is not supported.",
            );
        }
        _ => {}
    }
    let required_env: Vec<&str> = match &route.auth {
        AuthSpec::None => Vec::new(),
        AuthSpec::Bearer { env } | AuthSpec::ApiKey { env, .. } => vec![env],
        AuthSpec::Basic { user_env, pass_env } => {
            let mut names = vec![user_env.as_str()];
            names.extend(pass_env.as_deref());
            names
        }
        AuthSpec::WsUserinfo { .. } => {
            return error("unsupported", "WebSocket authentication is not supported.")
        }
    };
    if required_env.iter().any(|name| {
        req.resolve_env(name)
            .map_or(true, |value| value.trim().is_empty())
    }) {
        return error(
            "not_configured",
            "Required provider credentials are not configured.",
        );
    }
    if !template_credentials_present(route.endpoint.as_str(), req) {
        return error(
            "not_configured",
            "Required provider credentials are not configured.",
        );
    }
    match route.endpoint.render(req) {
        Ok(endpoint)
            if endpoint
                .host_str()
                .is_some_and(|host| host == "api.apify.com" || host.ends_with(".apify.com")) =>
        {
            return error(
                "unsupported",
                "Apify is integrated separately from the free fetch pool.",
            );
        }
        Ok(_) => {}
        Err(err) => return Some(classify_preflight_error(&err)),
    }
    // Force resolution of credential placeholders before quota or network work.
    // Rendered values are discarded and are never included in diagnostics.
    for (name, value) in &route.headers {
        for template in [name, value] {
            if !template_credentials_present(template, req) {
                return error(
                    "not_configured",
                    "Required provider credentials are not configured.",
                );
            }
            if let Err(err) = templating::render_body(template, req) {
                return Some(classify_preflight_error(&err));
            }
        }
    }
    match &route.body {
        BodyTemplate::Json { template } if !template_credentials_present(template, req) => {
            return error(
                "not_configured",
                "Required provider credentials are not configured.",
            );
        }
        BodyTemplate::Json { template } => match templating::render_body(template, req) {
            Ok(body) if serde_json::from_str::<serde_json::Value>(&body).is_ok() => {}
            Ok(_) => return error("unsupported", "Route body template is not valid JSON."),
            Err(err) => return Some(classify_preflight_error(&err)),
        },
        BodyTemplate::Form { fields } => {
            for (_, template) in fields {
                if !template_credentials_present(template, req) {
                    return error(
                        "not_configured",
                        "Required provider credentials are not configured.",
                    );
                }
                if let Err(err) = templating::render_body(template, req) {
                    return Some(classify_preflight_error(&err));
                }
            }
        }
        BodyTemplate::Raw { .. } => {
            return error("unsupported", "Opaque request bodies are not supported.")
        }
        BodyTemplate::Empty => {}
    }
    None
}

fn template_credentials_present(mut template: &str, req: &ScrapeRequest) -> bool {
    while let Some(start) = template.find("{{env:") {
        let tail = &template[start + 6..];
        let Some(end) = tail.find("}}") else {
            return false;
        };
        if req
            .resolve_env(&tail[..end])
            .map_or(true, |value| value.trim().is_empty())
        {
            return false;
        }
        template = &tail[end + 2..];
    }
    true
}

fn classify_preflight_error(err: &FetchError) -> FreeFetchError {
    match err {
        FetchError::Auth(_) => FreeFetchError::new(
            "not_configured",
            "Required provider credentials are not configured.",
        ),
        _ => FreeFetchError::new(
            "unsupported",
            "Route configuration cannot be used for this request.",
        ),
    }
}

fn classify_error(err: &FetchError) -> FreeFetchError {
    let (code, message) = match err {
        FetchError::Cancelled => ("cancelled", "Fetch cancelled; reserved usage is retained."),
        FetchError::Timeout(_) => (
            "timeout",
            "Provider request timed out; reserved usage is retained.",
        ),
        FetchError::Auth(_) => ("not_configured", "Provider rejected its credentials."),
        FetchError::Status(409 | 429) => (
            "rate_limited",
            "Provider concurrency or rate allowance is temporarily unavailable.",
        ),
        FetchError::Status(401 | 403 | 451) => (
            "access_denied",
            "Access was denied; no further provider is attempted.",
        ),
        FetchError::UnknownAdapter(_) | FetchError::Config(_) => {
            ("unsupported", "Route is unavailable for this request.")
        }
        FetchError::BudgetExceeded { .. } => (
            "budget_exhausted",
            "Per-fetch estimated budget is insufficient.",
        ),
        FetchError::Validation(_) | FetchError::Parse(_) => (
            "invalid_content",
            "Provider did not return valid source content.",
        ),
        _ => (
            "provider_error",
            "Provider request failed; reserved usage is retained.",
        ),
    };
    FreeFetchError::new(code, message)
}

fn target_status(response: &ScrapeResponse) -> u16 {
    response
        .metadata
        .get("target_http_status")
        .and_then(serde_json::Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or(response.status)
}

fn declared_output(route: &Route) -> ContentFormat {
    if matches!(route.parse, ResponseParse::Html) {
        ContentFormat::Html
    } else {
        route.output_format
    }
}

fn validate_response(
    route: &Route,
    response: &ScrapeResponse,
    target: &Url,
    options: &FreeFetchOptions,
) -> Result<(String, &'static str), FreeFetchError> {
    let error = |code, message| FreeFetchError::new(code, message);
    let status = target_status(response);
    if response.metadata.get("redirect_rejected") == Some(&serde_json::Value::Bool(true)) {
        return Err(error(
            "access_denied",
            "Provider transport redirected to an unverified endpoint.",
        ));
    }
    if response.metadata.get("target_access_denied") == Some(&serde_json::Value::Bool(true)) {
        return Err(error(
            "access_denied",
            "Source denied access; no further provider is attempted.",
        ));
    }
    if response.metadata.get("provider_auth_error") == Some(&serde_json::Value::Bool(true)) {
        return Err(error(
            "not_configured",
            "Provider rejected its credentials.",
        ));
    }
    if response.metadata.get("provider_domain_unsupported") == Some(&serde_json::Value::Bool(true))
    {
        return Err(error(
            "domain_unsupported",
            "This provider plan does not support the requested hostname.",
        ));
    }
    if matches!(response.status, 409 | 429)
        || response.metadata.get("rate_limited") == Some(&serde_json::Value::Bool(true))
    {
        return Err(error(
            "rate_limited",
            "Provider concurrency or rate allowance is temporarily unavailable.",
        ));
    }
    if matches!(status, 401 | 403 | 451) {
        return Err(error(
            "access_denied",
            "Access was denied; no further provider is attempted.",
        ));
    }
    if !(200..300).contains(&response.status) || !(200..300).contains(&status) {
        return Err(error(
            "provider_error",
            "Provider returned an unsuccessful HTTP status.",
        ));
    }
    // A provider-reported redirect must be independently authorized by the
    // caller. An explicit option permits only the same HTTPS origin.
    if let Some(final_url) = response
        .metadata
        .get("final_url")
        .and_then(serde_json::Value::as_str)
    {
        let mut expected = target.clone();
        expected.set_fragment(None);
        let mut final_url = Url::parse(final_url)
            .map_err(|_| error("invalid_content", "Provider returned an invalid final URL."))?;
        final_url.set_fragment(None);
        let same_origin = options.allow_same_origin_redirect
            && expected.scheme() == "https"
            && final_url.scheme() == "https"
            && expected.origin() == final_url.origin()
            && final_url
                .path()
                .strip_suffix(";map")
                .unwrap_or(final_url.path())
                == expected
                    .path()
                    .strip_suffix(";map")
                    .unwrap_or(expected.path())
            && expected.query_pairs().all(|(key, value)| {
                let values: Vec<_> = final_url
                    .query_pairs()
                    .filter(|(k, _)| k == &key)
                    .map(|(_, v)| v.into_owned())
                    .collect();
                values.len() == 1 && values[0] == value
            })
            && final_url.username().is_empty()
            && final_url.password().is_none();
        if final_url != expected && !same_origin {
            return Err(error(
                "access_denied",
                "Provider followed a target redirect that was not authorized.",
            ));
        }
    }
    if response.metadata.get("content_parse_error") == Some(&serde_json::Value::Bool(true)) {
        return Err(error(
            "invalid_content",
            "Provider response did not contain the declared source field.",
        ));
    }
    if options.content_format == ContentFormat::Html
        && response
            .metadata
            .get("content_origin")
            .and_then(serde_json::Value::as_str)
            == Some("extracted_document")
    {
        return Err(error(
            "unsupported",
            "Provider document extraction cannot satisfy an original HTML request.",
        ));
    }
    if response
        .metadata
        .get("target_content_type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|mime| {
            mime.split(';').next().is_some_and(|kind| {
                matches!(
                    kind.trim().to_ascii_lowercase().as_str(),
                    "text/markdown" | "text/x-markdown"
                )
            })
        })
    {
        return Err(error(
            "unsupported",
            "Provider returned Markdown instead of original source content.",
        ));
    }
    let bytes = response.content.as_ref().unwrap_or(&response.body);
    if response.body.len() > options.max_response_bytes || bytes.len() > options.max_response_bytes
    {
        return Err(error(
            "invalid_content",
            "Provider response exceeds the configured size limit.",
        ));
    }
    let content = std::str::from_utf8(bytes)
        .map_err(|_| error("invalid_content", "Source content is not valid UTF-8."))?;
    if access_denial(content) {
        return Err(error(
            "access_denied",
            "Source returned an access restriction or challenge.",
        ));
    }
    let json = serde_json::from_str::<serde_json::Value>(content).ok();
    if json.as_ref().is_some_and(json_error) {
        return Err(error(
            "provider_error",
            "Provider returned a structured error instead of source content.",
        ));
    }
    let is_json = json.is_some();
    let is_html = looks_like_html(content);
    let expected = if options.content_format == ContentFormat::Auto {
        declared_output(route)
    } else {
        options.content_format
    };
    let content_type = match expected {
        ContentFormat::Json if is_json => "application/json",
        ContentFormat::Html if is_html => "text/html",
        ContentFormat::Auto if is_json => "application/json",
        ContentFormat::Auto if is_html => "text/html",
        _ => {
            return Err(error(
                "invalid_content",
                "Provider content does not match the requested representation.",
            ))
        }
    };
    for validator in &route.validate {
        // JSON object/array results such as [] are successful empty results;
        // upstream's generic HTML size heuristic must not reject them.
        if is_json && matches!(validator, Validator::MinBytes { .. }) {
            continue;
        }
        if validator.check(&response.body, Some(content)).is_err() {
            let code = if matches!(validator, Validator::NoWafSignature) {
                "access_denied"
            } else {
                "invalid_content"
            };
            return Err(error(code, "Source content failed a configured validator."));
        }
    }
    if options
        .required_markers
        .iter()
        .any(|marker| !content.contains(marker))
    {
        return Err(error(
            "invalid_content",
            "Source content lacks required data markers.",
        ));
    }
    Ok((content.to_owned(), content_type))
}

fn json_error(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("success") == Some(&serde_json::Value::Bool(false))
        || object.get("ok") == Some(&serde_json::Value::Bool(false))
        || ["error", "errors"].iter().any(|key| {
            object.get(*key).is_some_and(|value| match value {
                serde_json::Value::Null | serde_json::Value::Bool(false) => false,
                serde_json::Value::String(value) => !value.is_empty(),
                serde_json::Value::Array(value) => !value.is_empty(),
                serde_json::Value::Object(value) => !value.is_empty(),
                _ => true,
            })
        })
}

fn looks_like_html(content: &str) -> bool {
    let leading = content
        .trim_start()
        .chars()
        .take(1024)
        .collect::<String>()
        .to_ascii_lowercase();
    [
        "<!doctype html",
        "<html",
        "<head",
        "<body",
        "<div",
        "<main",
        "<section",
        "<table",
        "<article",
        "<p>",
        "<p ",
    ]
    .iter()
    .any(|prefix| leading.starts_with(prefix))
        && leading.contains('>')
}

fn access_denial(content: &str) -> bool {
    let lowercase = content.to_ascii_lowercase();
    [
        "<title>just a moment",
        "checking your browser before accessing",
        "/cdn-cgi/challenge-platform/",
        "<title>access denied",
        "<title>captcha",
        "captcha required",
        "verify you are human",
    ]
    .iter()
    .any(|marker| lowercase.contains(marker))
}

fn reserved_usage(reservation: &Reservation) -> QuotaUsage {
    QuotaUsage {
        amount: reservation.reserved,
        unit: reservation.unit.clone(),
        confirmed: false,
        reserved: reservation.reserved,
        remaining: reservation.remaining,
        reset_at: reservation.reset_at.clone(),
        account: reservation.account.clone(),
        provider: reservation.provider.clone(),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

/// Query names treated as credentials by both CLI authorization and report
/// redaction. Exact names avoid masking ordinary source parameters such as
/// `keyword`, `author`, or `session_count` and breaking caller URL validation.
pub fn sensitive_query_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        key.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "api_key"
            | "apikey"
            | "auth"
            | "authorization"
            | "password"
            | "passwd"
            | "secret"
            | "client_secret"
            | "cookie"
            | "session"
            | "sessionid"
            | "session_id"
            | "sid"
            | "signature"
            | "sig"
    ) || key.starts_with("x_amz_")
        || key.starts_with("x_goog_")
}

fn safe_target_url(url: &Url) -> String {
    let mut safe = url.clone();
    let _ = safe.set_username("");
    let _ = safe.set_password(None);
    safe.set_fragment(None);
    // Keep the original encoding of ordinary public query parameters.
    if safe.query_pairs().any(|(key, _)| sensitive_query_key(&key)) {
        let pairs: Vec<_> = safe
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        safe.query_pairs_mut()
            .clear()
            .extend_pairs(pairs.iter().map(|(key, value)| {
                let sensitive = sensitive_query_key(key);
                (
                    key.as_str(),
                    if sensitive {
                        "REDACTED"
                    } else {
                        value.as_str()
                    },
                )
            }));
    }
    safe.to_string()
}
