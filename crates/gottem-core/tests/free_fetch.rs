//! Strict fallback contract tested without contacting a paid provider.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use gottem_core::quota::{QuotaConfig, QuotaLedger};
use gottem_core::{
    Adapter, AdapterContext, AdapterKind, AdapterRegistry, AuthSpec, Budget, CancelToken,
    ContentFormat, DomainHealth, FetchError, FreeFetchOptions, Orchestrator, ResponseParse, Route,
    RouteCatalog, ScrapeRequest, ScrapeResponse, Validator,
};
use url::Url;

#[derive(Clone)]
struct Behavior {
    status: u16,
    content: &'static str,
    delay: Duration,
    actual: Option<f64>,
    metadata: HashMap<String, serde_json::Value>,
    network_error: bool,
    entered: Option<Arc<tokio::sync::Notify>>,
}

impl Behavior {
    fn response(status: u16, content: &'static str) -> Self {
        Self {
            status,
            content,
            delay: Duration::ZERO,
            actual: Some(1.0),
            metadata: HashMap::new(),
            network_error: false,
            entered: None,
        }
    }
}

struct MockHttp {
    behavior: HashMap<String, Behavior>,
    calls: AtomicUsize,
    order: gottem_core::DashMap<usize, String>,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl MockHttp {
    fn new(behavior: impl IntoIterator<Item = (&'static str, Behavior)>) -> Arc<Self> {
        Arc::new(Self {
            behavior: behavior.into_iter().map(|(id, b)| (id.into(), b)).collect(),
            calls: AtomicUsize::new(0),
            order: Default::default(),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        })
    }

    fn called(&self) -> Vec<String> {
        (0..self.calls.load(Ordering::SeqCst))
            .map(|i| self.order.get(&i).unwrap().clone())
            .collect()
    }
}

struct Active<'a>(&'a AtomicUsize);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Adapter for MockHttp {
    fn kind(&self) -> AdapterKind {
        AdapterKind::HttpJson
    }

    async fn execute(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        _ctx: &AdapterContext,
        _cancel: &CancelToken,
    ) -> Result<ScrapeResponse, FetchError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        self.order.insert(index, route.id.to_string());
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let _active = Active(&self.active);
        let behavior = self
            .behavior
            .get(route.id.as_ref())
            .expect("unplanned provider was dispatched");
        if let Some(entered) = &behavior.entered {
            entered.notify_one();
        }
        tokio::time::sleep(behavior.delay).await;
        if behavior.network_error {
            return Err(FetchError::Network(
                "https://provider.example/?api_key=SECRET_TOKEN".into(),
            ));
        }
        let body = Bytes::from_static(behavior.content.as_bytes());
        Ok(ScrapeResponse {
            url: req.url.clone(),
            status: behavior.status,
            headers: Vec::new(),
            body: body.clone(),
            content: Some(body),
            route_id: route.id.clone(),
            tier: route.tier,
            cost_milli: route.cost,
            cost_actual_units: behavior.actual,
            cost_actual_unit: behavior.actual.map(|_| "credits".into()),
            elapsed: Duration::ZERO,
            attempt: 0,
            metadata: behavior.metadata.clone(),
        })
    }
}

struct Fixture {
    path: PathBuf,
    ledger: QuotaLedger,
}

impl Fixture {
    fn new(ids: &[&str], limit: f64) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gottem-free-fetch-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        let mut text = format!(
            r#"
            version = 1
            [[accounts]]
            id = "test"
            provider = "test"
            product = "scrape"
            enabled = true
            kind = "free_recurring"
            unit = "credits"
            limit = {limit}
            initial_remaining = {limit}
            hard_cap_verified = true
            verified_at = "2020-01-01T00:00:00Z"
            billing_timezone = "UTC"
            period_start = "2020-01-01T00:00:00Z"
            reset_at = "2099-01-01T00:00:00Z"
        "#
        );
        for id in ids {
            text.push_str(&format!(
                r#"
                [[routes]]
                id = "{id}"
                account = "test"
                enabled = true
                max_units = 2.0
            "#
            ));
        }
        let ledger = QuotaLedger::new(
            QuotaConfig::from_toml(&text).unwrap(),
            path.join("quota-state.json"),
        )
        .unwrap();
        Self { path, ledger }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn route(id: &str, cost: u64) -> Route {
    let catalog = RouteCatalog::builder()
        .add_toml(&format!(
            r#"
        [[route]]
        id = "{id}"
        adapter = "http_json"
        endpoint = "https://provider.example/scrape"
        tier = 4
        cost = {cost}
    "#
        ))
        .unwrap()
        .build();
    catalog.get(id).unwrap().as_ref().clone()
}

fn orchestrator(routes: Vec<Route>, adapter: Arc<MockHttp>) -> Orchestrator {
    let catalog = routes
        .into_iter()
        .fold(RouteCatalog::builder(), |catalog, route| catalog.add(route))
        .build();
    let mut registry = AdapterRegistry::new();
    registry.register(adapter);
    Orchestrator::new(
        Arc::new(catalog),
        Arc::new(registry),
        Arc::new(Budget::new(100)),
    )
}

fn request() -> ScrapeRequest {
    ScrapeRequest::get(Url::parse("https://example.com/search?date=2027-01-01").unwrap())
}

fn options(ids: &[&str]) -> FreeFetchOptions {
    FreeFetchOptions {
        routes: ids.iter().map(|id| (*id).into()).collect(),
        content_format: ContentFormat::Json,
        ..Default::default()
    }
}

#[tokio::test]
async fn visits_same_tier_in_requested_order_stops_on_valid_empty_json() {
    let fixture = Fixture::new(&["expensive", "cheap", "outside"], 10.0);
    let adapter = MockHttp::new([
        (
            "expensive",
            Behavior::response(500, "temporary upstream failure"),
        ),
        ("cheap", Behavior::response(200, "[]")),
    ]);
    let mut cheap = route("cheap", 1);
    cheap.validate.push(Validator::MinBytes { n: 500 });
    let orch = orchestrator(
        vec![route("expensive", 7), cheap, route("outside", 0)],
        adapter.clone(),
    );
    let report = orch
        .fetch_free(
            request(),
            options(&["expensive", "cheap"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(adapter.called(), ["expensive", "cheap"]);
    assert_eq!(adapter.max_active.load(Ordering::SeqCst), 1);
    assert_eq!(report.content.as_deref(), Some("[]"));
    assert_eq!(report.content_type.as_deref(), Some("application/json"));
    assert_eq!(report.budget_spent_milli, 8);
    assert_eq!(report.attempts[0].status, "provider_error");
    assert_eq!(report.attempts[0].usage.as_ref().unwrap().amount, 1.0);
    assert!(report.attempts[0].usage.as_ref().unwrap().confirmed);
    assert_eq!(report.attempts[1].status, "ok");
}

#[tokio::test]
async fn skips_missing_credentials_and_unknown_routes_before_charging() {
    let fixture = Fixture::new(&["missing", "good"], 2.0);
    let adapter = MockHttp::new([("good", Behavior::response(200, "{}"))]);
    let mut missing = route("missing", 1);
    missing.auth = AuthSpec::Bearer {
        env: "GOTTEM_TEST_STRICT_MISSING_TOKEN".into(),
    };
    let mut req = request();
    req.credentials
        .insert("GOTTEM_TEST_STRICT_MISSING_TOKEN".into(), "".into());
    let orch = orchestrator(vec![missing, route("good", 1)], adapter.clone());
    let report = orch
        .fetch_free(
            req,
            options(&["absent", "missing", "good"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(adapter.called(), ["good"]);
    assert_eq!(report.attempts.len(), 3);
    assert!(!report.attempts[0].dispatched);
    assert!(!report.attempts[1].dispatched);
    assert!(report.attempts[1].usage.is_none());
}

#[tokio::test]
async fn unknown_quota_and_exhausted_pool_never_dispatch() {
    let fixture = Fixture::new(&["exhausted"], 1.0);
    let adapter = MockHttp::new([]);
    let orch = orchestrator(
        vec![route("unconfigured", 1), route("exhausted", 1)],
        adapter.clone(),
    );
    let report = orch
        .fetch_free(
            request(),
            options(&["unconfigured", "exhausted"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(!report.ok);
    assert_eq!(adapter.called(), Vec::<String>::new());
    assert_eq!(report.attempts[0].status, "not_configured");
    assert_eq!(report.attempts[1].status, "quota_exhausted");
    assert_eq!(report.budget_spent_milli, 0);
}

#[tokio::test]
async fn target_denial_terminates_fallback_and_retains_actual_usage() {
    let fixture = Fixture::new(&["denied", "next"], 10.0);
    let adapter = MockHttp::new([("denied", Behavior::response(403, "forbidden"))]);
    let orch = orchestrator(vec![route("denied", 1), route("next", 1)], adapter.clone());
    let report = orch
        .fetch_free(
            request(),
            options(&["denied", "next"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(!report.ok);
    assert_eq!(report.error.unwrap().code, "access_denied");
    assert_eq!(adapter.called(), ["denied"]);
    assert_eq!(report.attempts[0].usage.as_ref().unwrap().amount, 1.0);
}

#[tokio::test]
async fn explicit_provider_auth_rejection_can_continue_to_another_provider() {
    let fixture = Fixture::new(&["expired", "next"], 10.0);
    let mut auth = Behavior::response(403, "provider auth failure");
    auth.metadata
        .insert("provider_auth_error".into(), true.into());
    let adapter = MockHttp::new([("expired", auth), ("next", Behavior::response(200, "[]"))]);
    let orch = orchestrator(vec![route("expired", 1), route("next", 1)], adapter.clone());
    let report = orch
        .fetch_free(
            request(),
            options(&["expired", "next"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(adapter.called(), ["expired", "next"]);
    assert_eq!(report.attempts[0].status, "not_configured");
}

#[tokio::test]
async fn cancellation_and_timeout_keep_uncertain_reservations() {
    for cancelled in [false, true] {
        let fixture = Fixture::new(&["slow", "next"], 2.0);
        let entered = Arc::new(tokio::sync::Notify::new());
        let mut slow = Behavior::response(200, "[]");
        slow.delay = Duration::from_secs(30);
        slow.entered = Some(entered.clone());
        let adapter = MockHttp::new([("slow", slow)]);
        let orch = orchestrator(vec![route("slow", 1), route("next", 1)], adapter.clone());
        let cancel = CancelToken::new();
        let signal = cancel.clone();
        let mut opts = options(&["slow", "next"]);
        // Quota/domain preflight performs durable filesystem work. Give it a
        // realistic budget, then prove this case reached the adapter before
        // cancellation or the deadline interrupts its deliberately slow reply.
        opts.timeout = Duration::from_secs(2);
        let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
        opts.domain_health = Some(health.clone());
        let fetch = orch.fetch_free(request(), opts, &fixture.ledger, cancel);
        tokio::pin!(fetch);
        tokio::select! {
            _ = entered.notified() => {}
            report = &mut fetch => panic!("fetch ended before adapter entry: {report:?}"),
        }
        if cancelled {
            signal.cancel();
        }
        let report = fetch.await;
        assert!(!report.ok);
        assert_eq!(
            report.error.unwrap().code,
            if cancelled { "cancelled" } else { "timeout" }
        );
        assert_eq!(adapter.called(), ["slow"]);
        let usage = report.attempts[0].usage.as_ref().unwrap();
        assert_eq!(usage.amount, 2.0);
        assert!(!usage.confirmed);
        assert_eq!(usage.remaining, 0.0);
        assert!(fixture.ledger.reserve("next").is_err());
        let history = health.status().unwrap();
        if cancelled {
            assert!(history.entries.is_empty());
            assert!(history.events.is_empty());
        } else {
            assert_eq!(history.entries[0].consecutive_failures, 1);
            assert_eq!(history.events[0].status, "timeout");
        }
    }
}

#[tokio::test]
async fn limits_dispatch_count_without_charging_skips() {
    let fixture = Fixture::new(&["bad", "next"], 10.0);
    let adapter = MockHttp::new([("bad", Behavior::response(500, "bad"))]);
    let orch = orchestrator(vec![route("bad", 1), route("next", 1)], adapter.clone());
    let mut opts = options(&["absent", "bad", "next"]);
    opts.max_attempts = 1;
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(!report.ok);
    assert_eq!(adapter.called(), ["bad"]);
    assert_eq!(report.attempts.len(), 2);
}

#[tokio::test]
async fn does_not_expose_network_error_tokens_and_obeys_size_limit() {
    let fixture = Fixture::new(&["network", "large", "good"], 10.0);
    let mut network = Behavior::response(500, "irrelevant");
    network.network_error = true;
    let adapter = MockHttp::new([
        ("network", network),
        (
            "large",
            Behavior::response(200, r#"{"results":[1,2,3,4,5,6,7,8,9]}"#),
        ),
        ("good", Behavior::response(200, "[]")),
    ]);
    let orch = orchestrator(
        vec![route("network", 1), route("large", 1), route("good", 1)],
        adapter.clone(),
    );
    let mut opts = options(&["network", "large", "good"]);
    opts.max_response_bytes = 10;
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(report.attempts[1].status, "invalid_content");
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("SECRET_TOKEN"));
    assert!(!report.attempts[0].usage.as_ref().unwrap().confirmed);
}

#[tokio::test]
async fn markdown_browser_and_apify_are_rejected_without_dispatch() {
    let fixture = Fixture::new(&["markdown", "browser", "apify.web_scraper"], 10.0);
    let adapter = MockHttp::new([]);
    let mut markdown = route("markdown", 1);
    markdown.parse = ResponseParse::Markdown;
    let mut browser = route("browser", 1);
    browser.adapter = AdapterKind::ChromeCdp;
    let orch = orchestrator(
        vec![markdown, browser, route("apify.web_scraper", 1)],
        adapter.clone(),
    );
    let report = orch
        .fetch_free(
            request(),
            options(&["markdown", "browser", "apify.web_scraper"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(!report.ok);
    assert!(adapter.called().is_empty());
    assert!(report
        .attempts
        .iter()
        .all(|a| a.status == "unsupported" && !a.dispatched && a.usage.is_none()));
}

#[tokio::test]
async fn forbids_duplicate_allowlist_and_sensitive_target_headers() {
    let fixture = Fixture::new(&["good"], 10.0);
    let adapter = MockHttp::new([]);
    let orch = orchestrator(vec![route("good", 1)], adapter.clone());
    let report = orch
        .fetch_free(
            request(),
            options(&["good", "good"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert_eq!(report.error.unwrap().code, "unsupported");
    let mut req = request();
    req.headers
        .push(("Cookie".into(), "session=PRIVATE_SESSION".into()));
    let report = orch
        .fetch_free(req, options(&["good"]), &fixture.ledger, CancelToken::new())
        .await;
    assert_eq!(report.error.as_ref().unwrap().code, "unsupported");
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("PRIVATE_SESSION"));
    assert!(adapter.called().is_empty());
}

#[tokio::test]
async fn refuses_unverified_redirects_and_structured_challenges() {
    for (metadata, code) in [
        (
            ("redirect_rejected", serde_json::json!(true)),
            "access_denied",
        ),
        (
            (
                "final_url",
                serde_json::json!("http://169.254.169.254/latest/meta-data"),
            ),
            "access_denied",
        ),
        (
            ("target_access_denied", serde_json::json!(true)),
            "access_denied",
        ),
    ] {
        let fixture = Fixture::new(&["first", "next"], 10.0);
        let mut behavior = Behavior::response(200, "[]");
        behavior.metadata.insert(metadata.0.into(), metadata.1);
        let adapter = MockHttp::new([("first", behavior)]);
        let orch = orchestrator(vec![route("first", 1), route("next", 1)], adapter.clone());
        let report = orch
            .fetch_free(
                request(),
                options(&["first", "next"]),
                &fixture.ledger,
                CancelToken::new(),
            )
            .await;
        assert!(!report.ok);
        assert_eq!(report.error.unwrap().code, code);
        assert_eq!(adapter.called(), ["first"]);
        assert!(report.attempts[0].usage.as_ref().unwrap().confirmed);
    }
}

#[tokio::test]
async fn failed_extraction_does_not_lose_usage_or_return_provider_envelope() {
    let fixture = Fixture::new(&["bad_parse", "next"], 10.0);
    let mut behavior = Behavior::response(200, r#"{"html":{"error":"not found"},"credits":1}"#);
    behavior
        .metadata
        .insert("content_parse_error".into(), true.into());
    let adapter = MockHttp::new([
        ("bad_parse", behavior),
        ("next", Behavior::response(200, "[]")),
    ]);
    let orch = orchestrator(
        vec![route("bad_parse", 1), route("next", 1)],
        adapter.clone(),
    );
    let report = orch
        .fetch_free(
            request(),
            options(&["bad_parse", "next"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(report.content.as_deref(), Some("[]"));
    assert_eq!(report.attempts[0].status, "invalid_content");
    assert!(report.attempts[0].usage.as_ref().unwrap().confirmed);
}

#[tokio::test]
async fn provider_quota_exhaustion_blocks_future_routes_using_the_same_account() {
    let fixture = Fixture::new(&["first", "next"], 10.0);
    let mut behavior = Behavior::response(401, "provider credits exhausted");
    behavior
        .metadata
        .insert("quota_exhausted".into(), true.into());
    let adapter = MockHttp::new([("first", behavior)]);
    let orch = orchestrator(vec![route("first", 1), route("next", 1)], adapter.clone());
    let report = orch
        .fetch_free(
            request(),
            options(&["first", "next"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(!report.ok);
    assert_eq!(adapter.called(), ["first"]);
    assert_eq!(report.attempts[0].status, "quota_exhausted");
    assert_eq!(report.attempts[1].status, "quota_unknown");
    assert!(!report.attempts[1].dispatched);
    assert_eq!(
        fixture.ledger.reserve("first").unwrap_err().code(),
        "quota_unknown"
    );
}

#[tokio::test]
async fn accepts_original_html_with_unicode_without_reformatting() {
    let fixture = Fixture::new(&["html"], 10.0);
    let body = "<html><body>Пропозиції готелів — ₱ / € / ¥ / 日</body></html>";
    let adapter = MockHttp::new([("html", Behavior::response(200, body))]);
    let orch = orchestrator(vec![route("html", 1)], adapter);
    let mut opts = options(&["html"]);
    opts.content_format = ContentFormat::Html;
    opts.required_markers = vec!["Пропозиції".into()];
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(report.content.as_deref(), Some(body));
    assert_eq!(report.content_type.as_deref(), Some("text/html"));
}

#[tokio::test]
async fn domain_block_is_checked_before_quota_and_other_pairs_remain_available() {
    let fixture = Fixture::new(&["bad", "good"], 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let adapter = MockHttp::new([
        ("bad", Behavior::response(500, "source error")),
        ("good", Behavior::response(200, "[]")),
    ]);
    let orch = orchestrator(vec![route("bad", 1), route("good", 1)], adapter.clone());
    let mut bad_options = options(&["bad"]);
    bad_options.domain_health = Some(health.clone());
    for expected in 1..=3 {
        let report = orch
            .fetch_free(
                request(),
                bad_options.clone(),
                &fixture.ledger,
                CancelToken::new(),
            )
            .await;
        assert!(!report.ok);
        assert_eq!(
            report.attempts[0]
                .domain_health
                .as_ref()
                .unwrap()
                .consecutive_failures,
            expected
        );
    }
    // Reopen from disk, as another CLI process would.
    let reopened = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let remaining = fixture.ledger.status().unwrap()[0].remaining.unwrap();
    let mut fallback_options = options(&["bad", "good"]);
    fallback_options.domain_health = Some(reopened.clone());
    let report = orch
        .fetch_free(
            request(),
            fallback_options,
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(report.attempts[0].status, "domain_blocked");
    assert!(!report.attempts[0].dispatched);
    assert!(report.attempts[0].usage.is_none());
    assert_eq!(
        fixture.ledger.status().unwrap()[0].remaining,
        Some(remaining - 1.0)
    );
    assert_eq!(adapter.called(), ["bad", "bad", "bad", "good"]);

    let other = ScrapeRequest::get(
        Url::parse("https://other.example.com/private?token=NEVER_JOURNALED").unwrap(),
    );
    let report = orch
        .fetch_free(other, bad_options, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.attempts[0].dispatched);
    assert_eq!(
        report.attempts[0]
            .domain_health
            .as_ref()
            .unwrap()
            .consecutive_failures,
        1
    );
    assert!(!reopened.check("bad", "other.example.com").unwrap().blocked);
    let journal = std::fs::read_to_string(fixture.path.join("domains.json")).unwrap();
    assert!(!journal.contains("NEVER_JOURNALED"));
    assert!(!journal.contains("/private"));
    assert!(!journal.contains("date="));
}

#[tokio::test]
async fn provider_domain_restriction_counts_as_pair_failure_and_allows_fallback() {
    let fixture = Fixture::new(&["restricted", "good"], 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let mut restricted = Behavior::response(422, "provider free plan does not support this domain");
    restricted
        .metadata
        .insert("provider_domain_unsupported".into(), true.into());
    let adapter = MockHttp::new([
        ("restricted", restricted),
        ("good", Behavior::response(200, "[]")),
    ]);
    let orch = orchestrator(
        vec![route("restricted", 1), route("good", 1)],
        adapter.clone(),
    );
    let mut opts = options(&["restricted", "good"]);
    opts.domain_health = Some(health.clone());
    for _ in 0..3 {
        let report = orch
            .fetch_free(request(), opts.clone(), &fixture.ledger, CancelToken::new())
            .await;
        assert!(report.ok);
        assert_eq!(report.attempts[0].status, "domain_unsupported");
    }
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.ok);
    assert_eq!(report.attempts[0].status, "domain_blocked");
    assert_eq!(
        adapter
            .called()
            .iter()
            .filter(|id| *id == "restricted")
            .count(),
        3
    );
    assert_eq!(
        health
            .status()
            .unwrap()
            .entries
            .iter()
            .find(|entry| entry.route == "restricted")
            .unwrap()
            .total_failure,
        3
    );
}

#[tokio::test]
async fn skips_auth_quota_and_provider_rate_limits_do_not_poison_domain_history() {
    let ids = ["missing", "browser", "auth", "busy", "limited", "quota"];
    let fixture = Fixture::new(&ids, 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let mut auth = Behavior::response(403, "bad credentials");
    auth.metadata
        .insert("provider_auth_error".into(), true.into());
    let mut quota = Behavior::response(401, "no account balance");
    quota.metadata.insert("quota_exhausted".into(), true.into());
    let adapter = MockHttp::new([
        ("auth", auth),
        ("busy", Behavior::response(409, "busy")),
        ("limited", Behavior::response(429, "rate limited")),
        ("quota", quota),
    ]);
    let mut routes: Vec<_> = ids.iter().map(|id| route(id, 1)).collect();
    routes[0].auth = AuthSpec::Bearer {
        env: "GOTTEM_DOMAIN_MISSING_KEY".into(),
    };
    routes[1].adapter = AdapterKind::ChromeCdp;
    let orch = orchestrator(routes, adapter.clone());
    let mut opts = options(&ids);
    opts.domain_health = Some(health.clone());
    let mut req = request();
    req.credentials
        .insert("GOTTEM_DOMAIN_MISSING_KEY".into(), "".into());
    let report = orch
        .fetch_free(req, opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(!report.ok);
    assert_eq!(adapter.called(), ["auth", "busy", "limited", "quota"]);
    assert_eq!(
        report
            .attempts
            .iter()
            .map(|attempt| attempt.status.as_str())
            .collect::<Vec<_>>(),
        [
            "not_configured",
            "unsupported",
            "not_configured",
            "rate_limited",
            "rate_limited",
            "quota_exhausted"
        ]
    );
    assert!(health.status().unwrap().entries.is_empty());
    assert!(health.status().unwrap().events.is_empty());
}

#[tokio::test]
async fn corrupt_domain_state_stops_dispatch_before_quota_is_reserved() {
    let fixture = Fixture::new(&["good"], 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    std::fs::write(
        fixture.path.join("domains.json"),
        b"corrupt PRIVATE_HISTORY",
    )
    .unwrap();
    let adapter = MockHttp::new([]);
    let orch = orchestrator(vec![route("good", 1)], adapter.clone());
    let mut opts = options(&["good"]);
    opts.domain_health = Some(health);
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert_eq!(report.error.as_ref().unwrap().code, "domain_state_error");
    assert!(adapter.called().is_empty());
    assert!(report.attempts[0].usage.is_none());
    assert_eq!(fixture.ledger.status().unwrap()[0].remaining, Some(20.0));
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("PRIVATE_HISTORY"));
}

#[tokio::test]
async fn extracted_document_provenance_is_preserved_and_cannot_satisfy_html() {
    let fixture = Fixture::new(&["document"], 20.0);
    let mut document = Behavior::response(
        200,
        r#"{"url":"https://example.com","raw_content":"provider text"}"#,
    );
    document
        .metadata
        .insert("content_origin".into(), "extracted_document".into());
    let adapter = MockHttp::new([("document", document)]);
    let mut declared = route("document", 1);
    declared.output_format = ContentFormat::Json;
    let orch = orchestrator(vec![declared], adapter.clone());
    let report = orch
        .fetch_free(
            request(),
            options(&["document"]),
            &fixture.ledger,
            CancelToken::new(),
        )
        .await;
    assert!(report.ok);
    assert_eq!(report.content_origin.as_deref(), Some("extracted_document"));
    let mut opts = options(&["document"]);
    opts.content_format = ContentFormat::Html;
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(!report.ok);
    assert_eq!(report.attempts[0].status, "unsupported");
    assert!(!report.attempts[0].dispatched);
    assert!(report.attempts[0].usage.is_none());
    assert_eq!(adapter.called(), ["document"]);
}

#[tokio::test]
async fn incompatible_output_contracts_skip_before_quota_and_domain_observation() {
    let fixture = Fixture::new(&["html", "inferred_html", "raw"], 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let adapter = MockHttp::new([("raw", Behavior::response(200, "[]"))]);
    let mut html = route("html", 1);
    html.output_format = ContentFormat::Html;
    let mut inferred = route("inferred_html", 1);
    inferred.parse = ResponseParse::Html;
    let orch = orchestrator(vec![html, inferred, route("raw", 1)], adapter.clone());
    let mut opts = options(&["html", "inferred_html", "raw"]);
    opts.domain_health = Some(health.clone());
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.ok, "{report:?}");
    assert!(report.attempts[..2]
        .iter()
        .all(|attempt| attempt.status == "unsupported"
            && !attempt.dispatched
            && attempt.usage.is_none()));
    assert_eq!(adapter.called(), ["raw"]);
    assert_eq!(fixture.ledger.status().unwrap()[0].remaining, Some(19.0));
    let entries = health.status().unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].route, "raw");
}

#[tokio::test]
async fn auto_expectation_still_validates_a_declared_html_contract() {
    let fixture = Fixture::new(&["html"], 20.0);
    let adapter = MockHttp::new([(
        "html",
        Behavior::response(200, r#"{"message":"provider envelope"}"#),
    )]);
    let mut declared = route("html", 1);
    declared.output_format = ContentFormat::Html;
    let orch = orchestrator(vec![declared], adapter);
    let mut opts = options(&["html"]);
    opts.content_format = ContentFormat::Auto;
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(!report.ok);
    assert_eq!(report.attempts[0].status, "invalid_content");
}

#[tokio::test]
async fn busy_account_skips_all_shared_variants_without_spending_or_domain_failures() {
    let fixture = Fixture::new(&["basic", "js"], 20.0);
    let health = Arc::new(DomainHealth::new(fixture.path.join("domains.json"), 3).unwrap());
    let adapter = MockHttp::new([("basic", Behavior::response(200, "[]"))]);
    let orch = orchestrator(vec![route("basic", 1), route("js", 1)], adapter.clone());
    let lease = fixture.ledger.try_account_lease("basic").unwrap();
    let mut opts = options(&["basic", "js"]);
    opts.domain_health = Some(health.clone());
    let report = orch
        .fetch_free(request(), opts.clone(), &fixture.ledger, CancelToken::new())
        .await;
    assert!(!report.ok);
    assert!(report
        .attempts
        .iter()
        .all(|attempt| attempt.status == "account_busy"
            && !attempt.dispatched
            && attempt.usage.is_none()));
    assert_eq!(report.budget_spent_milli, 0);
    assert!(adapter.called().is_empty());
    assert!(health.status().unwrap().events.is_empty());
    assert_eq!(fixture.ledger.status().unwrap()[0].remaining, Some(20.0));

    drop(lease);
    let report = orch
        .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
        .await;
    assert!(report.ok, "{report:?}");
    assert_eq!(adapter.called(), ["basic"]);
    assert_eq!(health.status().unwrap().entries[0].total_success, 1);
}

#[tokio::test]
async fn same_origin_redirect_is_explicit_and_never_permits_other_origins() {
    for (final_url, allow, accepted) in [
        (
            "https://example.com/search;map?date=2027-01-01",
            false,
            false,
        ),
        (
            "https://example.com/search;map?date=2027-01-01&sort=rank_a",
            true,
            true,
        ),
        ("https://example.com/other?date=2027-01-01", true, false),
        ("https://example.com/search?date=2027-01-02", true, false),
        ("https://evil.example/other", true, false),
        ("http://example.com/other", true, false),
        ("https://example.com:444/other", true, false),
        ("https://user@example.com/other", true, false),
    ] {
        let fixture = Fixture::new(&["first"], 10.0);
        let mut behavior = Behavior::response(200, "[]");
        behavior
            .metadata
            .insert("final_url".into(), final_url.into());
        let adapter = MockHttp::new([("first", behavior)]);
        let orch = orchestrator(vec![route("first", 1)], adapter);
        let mut opts = options(&["first"]);
        opts.allow_same_origin_redirect = allow;
        let report = orch
            .fetch_free(request(), opts, &fixture.ledger, CancelToken::new())
            .await;
        assert_eq!(report.ok, accepted, "{final_url}, allow={allow}");
    }
}
