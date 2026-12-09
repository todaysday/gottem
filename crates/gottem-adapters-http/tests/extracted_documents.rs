//! Fixtures exercise the shipped route templates and full strict HTTP adapter.
//! Every request goes to a local server; no provider credentials are needed.

use gottem_adapters_http::register_strict;
use gottem_core::{
    AdapterContext, AdapterKind, AdapterRegistry, AuthSpec, CancelToken, EndpointTemplate, Route,
    RouteCatalogBuilder, ScrapeRequest, ScrapeResponse,
};
use serde_json::{json, Value};
use url::Url;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const TAVILY: &str = include_str!("../../gottem-routes-builtin/routes/tavily.toml");
const TINYFISH: &str = include_str!("../../gottem-routes-builtin/routes/tinyfish.toml");
const EXA: &str = include_str!("../../gottem-routes-builtin/routes/exa.toml");
const CRAWL4AI: &str = include_str!("../../gottem-routes-builtin/routes/crawl4ai.toml");
const SCRAPINGANT: &str = include_str!("../../gottem-routes-builtin/routes/scrapingant.toml");

fn route(source: &str, id: &str, endpoint: &str) -> Route {
    let catalog = RouteCatalogBuilder::new().add_toml(source).unwrap().build();
    let mut route = catalog.get(id).unwrap().as_ref().clone();
    route.endpoint = EndpointTemplate::parse(endpoint).unwrap();
    route.auth = AuthSpec::None;
    route
}

async fn execute(source: &str, id: &str, status: u16, body: Value) -> (ScrapeResponse, Value) {
    let server = MockServer::start().await;
    Mock::given(method(if id.starts_with("scrapingant.") {
        "GET"
    } else {
        "POST"
    }))
    .respond_with(ResponseTemplate::new(status).set_body_json(body))
    .expect(1)
    .mount(&server)
    .await;
    let route = route(source, id, &server.uri());
    let mut registry = AdapterRegistry::new();
    register_strict(&mut registry, 64 * 1024).unwrap();
    let adapter = registry.get(&route.adapter).unwrap();
    let response = adapter
        .execute(
            &route,
            &ScrapeRequest::get(Url::parse("https://example.com/article?a=1&b=two").unwrap()),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let request_body = serde_json::from_slice(&requests[0].body).unwrap_or(Value::Null);
    (response, request_body)
}

fn tavily_result() -> Value {
    json!({
        "results": [{"url":"https://example.com/article?a=1&b=two", "raw_content":"Page title\nExtracted paragraph.", "images":[]}],
        "failed_results": [], "usage":{"credits":0}
    })
}

fn tinyfish_result() -> Value {
    json!({
        "results": [{
            "url":"https://example.com/article?a=1&b=two",
            "final_url":"https://example.com/article?a=1&b=two",
            "format":"json",
            "text":{"type":"document","children":[{"type":"paragraph","text":"Extracted paragraph."}]}
        }],
        "errors": []
    })
}

#[tokio::test]
async fn tavily_returns_a_labeled_document_and_retains_confirmed_zero_usage() {
    let (response, sent) = execute(TAVILY, "tavily.document", 200, tavily_result()).await;
    assert_eq!(
        sent["urls"],
        json!(["https://example.com/article?a=1&b=two"])
    );
    assert_eq!(sent["format"], "text");
    assert_eq!(sent["extract_depth"], "basic");
    assert_eq!(sent["include_usage"], true);
    assert!(sent.get("query").is_none());
    let content: Value = serde_json::from_slice(response.content.as_ref().unwrap()).unwrap();
    assert_eq!(content["raw_content"], "Page title\nExtracted paragraph.");
    assert_eq!(response.metadata["content_origin"], "extracted_document");
    assert!(!response.metadata.contains_key("content_parse_error"));
    assert_eq!(response.cost_actual_units, Some(0.0));
    assert_eq!(response.cost_actual_unit.as_deref(), Some("credits"));
}

#[tokio::test]
async fn tavily_empty_failed_and_wrongly_typed_results_are_rejected() {
    let malformed = [
        json!({"results":[], "failed_results":[], "usage":{"credits":1}}),
        json!({"results":[], "failed_results":[{"url":"https://example.com/article?a=1&b=two","error":"Failed to retrieve content"}],"usage":{"credits":1}}),
        json!({"results":[{"url":"https://example.com/article?a=1&b=two","raw_content":"  "}],"failed_results":[],"usage":{"credits":1}}),
        json!({"results":[{"url":"https://example.com/article?a=1&b=two","raw_content":{"text":"not a string"}}],"failed_results":[],"usage":{"credits":1}}),
        json!({"results":[{"url":"https://elsewhere.example/","raw_content":"unrelated page"}],"failed_results":[],"usage":{"credits":1}}),
        json!({"results":[{"url":"https://example.com/article?a=1&b=two","raw_content":"# markdown", "format":"markdown"}],"failed_results":[],"usage":{"credits":1}}),
    ];
    for body in malformed {
        let (response, _) = execute(TAVILY, "tavily.document", 200, body).await;
        assert_eq!(response.metadata["content_parse_error"], true);
        assert_eq!(response.cost_actual_units, Some(1.0));
    }
}

#[tokio::test]
async fn tavily_plan_limits_and_auth_are_provider_failures() {
    for (status, flag) in [
        (432, "quota_exhausted"),
        (433, "quota_exhausted"),
        (401, "provider_auth_error"),
        (403, "provider_auth_error"),
        (429, "rate_limited"),
    ] {
        let (response, _) = execute(
            TAVILY,
            "tavily.document",
            status,
            json!({"detail":{"error":"provider failure"}}),
        )
        .await;
        assert_eq!(response.metadata[flag], true);
        assert!(!response.metadata.contains_key("target_access_denied"));
        if status == 429 {
            assert!(!response.metadata.contains_key("quota_exhausted"));
        }
    }
}

#[tokio::test]
async fn tinyfish_keeps_the_document_tree_and_resolved_url() {
    let (response, sent) = execute(TINYFISH, "tinyfish.document", 200, tinyfish_result()).await;
    assert_eq!(sent["format"], "json");
    assert_eq!(sent["ttl"], 0);
    assert_eq!(sent["per_url_timeout_ms"], 45000);
    let content: Value = serde_json::from_slice(response.content.as_ref().unwrap()).unwrap();
    assert_eq!(content["children"][0]["text"], "Extracted paragraph.");
    assert_eq!(response.metadata["content_origin"], "extracted_document");
    assert_eq!(
        response.metadata["final_url"],
        "https://example.com/article?a=1&b=two"
    );
    assert!(!response.metadata.contains_key("content_parse_error"));
    assert_eq!(response.cost_actual_units, None);
}

#[tokio::test]
async fn tinyfish_rejects_empty_wrong_format_and_partial_failure_envelopes() {
    let mut cases = vec![];
    for text in [
        json!(null),
        json!("<p>cleaned HTML</p>"),
        json!("# markdown"),
        json!({}),
        json!({"type":"document", "children":[]}),
    ] {
        let mut value = tinyfish_result();
        value["results"][0]["text"] = text;
        cases.push(value);
    }
    let mut wrong_format = tinyfish_result();
    wrong_format["results"][0]["format"] = json!("html");
    cases.push(wrong_format);
    let mut failed = tinyfish_result();
    failed["errors"] = json!([{"url":"https://example.com/article?a=1&b=two","error":"timeout"}]);
    cases.push(failed);
    cases.push(json!({"results":[],"errors":[]}));
    for body in cases {
        let (response, _) = execute(TINYFISH, "tinyfish.document", 200, body).await;
        assert_eq!(response.metadata["content_parse_error"], true);
    }
}

#[tokio::test]
async fn tinyfish_distinguishes_daily_exhaustion_from_request_rate_limits() {
    let (daily, _) = execute(
        TINYFISH,
        "tinyfish.document",
        429,
        json!({"error":{
            "code":"RATE_LIMIT_EXCEEDED", "details":{"reason":"free_allowance_exhausted"}
        }}),
    )
    .await;
    assert_eq!(daily.metadata["quota_exhausted"], true);
    assert!(!daily.metadata.contains_key("rate_limited"));
    let (rate, _) = execute(
        TINYFISH,
        "tinyfish.document",
        429,
        json!({"error":{"code":"RATE_LIMIT_EXCEEDED"}}),
    )
    .await;
    assert_eq!(rate.metadata["rate_limited"], true);
    assert!(!rate.metadata.contains_key("quota_exhausted"));
}

#[tokio::test]
async fn tinyfish_target_errors_cannot_trigger_access_bypass() {
    for (error, status, flag) in [
        ("bot_blocked", Value::Null, "target_access_denied"),
        ("login_required", Value::Null, "target_access_denied"),
        ("invalid_redirect_url", Value::Null, "redirect_rejected"),
        ("target_http_error", json!(403), "target_http_status"),
    ] {
        let (response, _) = execute(TINYFISH, "tinyfish.document", 200, json!({
            "results":[], "errors":[{"url":"https://example.com/article?a=1&b=two","error":error,"status":status}]
        })).await;
        assert!(response.metadata.contains_key(flag));
        assert_eq!(response.metadata["content_parse_error"], true);
    }
}

#[tokio::test]
async fn scrapingant_domain_plan_rejection_is_distinct_from_rate_limit() {
    let (unsupported, _) = execute(
        SCRAPINGANT,
        "scrapingant.basic",
        422,
        json!({"detail":"This domain is not allowed for Free subscription plan. Contact support."}),
    )
    .await;
    assert_eq!(unsupported.metadata["provider_domain_unsupported"], true);
    let (ordinary, _) = execute(
        SCRAPINGANT,
        "scrapingant.basic",
        422,
        json!({"detail":"Invalid argument"}),
    )
    .await;
    assert!(!ordinary
        .metadata
        .contains_key("provider_domain_unsupported"));
    for status in [409, 429] {
        let (limited, _) = execute(
            SCRAPINGANT,
            "scrapingant.basic",
            status,
            json!({"detail":"limit reached"}),
        )
        .await;
        assert_eq!(limited.metadata["rate_limited"], true);
        assert!(!limited.metadata.contains_key("provider_domain_unsupported"));
    }
}

#[tokio::test]
async fn exa_text_document_never_settles_estimated_cost_as_actual() {
    let (response, sent) = execute(EXA, "exa.document", 200, json!({
        "results":[{"id":"https://example.com/article?a=1&b=two", "url":"https://example.com/article?a=1&b=two", "text":"# Heading\n\nOriginal extracted passage."}],
        "statuses":[{"id":"https://example.com/article?a=1&b=two", "status":"success", "source":"live"}],
        "costDollars":{"total":0}
    })).await;
    assert_eq!(sent["text"], true);
    assert_eq!(sent["highlights"], false);
    assert_eq!(sent["subpages"], 0);
    assert!(sent.get("summary").is_none());
    assert_eq!(response.metadata["content_origin"], "extracted_document");
    assert!(!response.metadata.contains_key("content_parse_error"));
    assert_eq!(response.cost_actual_units, None);
    assert_eq!(response.cost_actual_unit, None);
}

#[tokio::test]
async fn exa_rejects_failed_status_and_generated_summary() {
    let (failed, _) = execute(EXA, "exa.document", 200, json!({
        "results":[],
        "statuses":[{"id":"https://example.com/article?a=1&b=two", "status":"error", "error":{"tag":"CRAWL_ERROR", "httpStatusCode":403}}]
    })).await;
    assert_eq!(failed.metadata["content_parse_error"], true);
    assert_eq!(failed.metadata["target_http_status"], 403);
    let (summary, _) = execute(EXA, "exa.document", 200, json!({
        "results":[{"url":"https://example.com/article?a=1&b=two", "text":"Page text", "summary":"Generated summary"}],
        "statuses":[{"id":"https://example.com/article?a=1&b=two", "status":"success"}]
    })).await;
    assert_eq!(summary.metadata["content_parse_error"], true);
}

#[tokio::test]
async fn crawl4ai_html_preserves_markup_and_confirmed_fractional_usage() {
    let html = "<html><head><script type=\"application/ld+json\">{\"name\":\"Hotel\"}</script></head><body>Hotel</body></html>";
    let (response, sent) = execute(CRAWL4AI, "crawl4ai.html", 200, json!({
        "tool":"scrape", "usage":{"credits":0.1}, "data":{
            "ok":true, "html":html, "engine":"http", "final_url":"https://example.com/article?a=1&b=two"
        }
    })).await;
    assert_eq!(sent["format"], "html");
    assert_eq!(sent["proxy"], "standard");
    assert!(sent.get("country").is_none());
    assert_eq!(response.content.as_deref(), Some(html.as_bytes()));
    assert_eq!(response.metadata["content_origin"], "source");
    assert_eq!(
        response.metadata["final_url"],
        "https://example.com/article?a=1&b=two"
    );
    assert_eq!(response.cost_actual_units, Some(0.1));
    assert_eq!(response.cost_actual_unit.as_deref(), Some("credits"));
    assert!(!response.metadata.contains_key("content_parse_error"));
}

#[tokio::test]
async fn crawl4ai_errors_are_not_successful_html() {
    let (failed, _) = execute(
        CRAWL4AI,
        "crawl4ai.html",
        200,
        json!({
            "tool":"scrape", "usage":{"credits":0}, "data":{"ok":false, "html":"<html>Error</html>"}
        }),
    )
    .await;
    assert_eq!(failed.metadata["content_parse_error"], true);
    assert_eq!(failed.cost_actual_units, Some(0.0));
    let (denied, _) = execute(CRAWL4AI, "crawl4ai.html", 424,
        json!({"error":"target_login_required", "failure":{"failed_by":"target", "reason":"login_required"}})).await;
    assert_eq!(denied.metadata["target_access_denied"], true);
    let (empty, _) = execute(CRAWL4AI, "crawl4ai.html", 402, json!({"error":"plan_cap"})).await;
    assert_eq!(empty.metadata["quota_exhausted"], true);
    let (origin, _) = execute(
        CRAWL4AI,
        "crawl4ai.html",
        424,
        json!({"error":"target_error", "failure":{"target_status":451}}),
    )
    .await;
    assert_eq!(origin.metadata["target_http_status"], 451);
}

#[test]
fn document_templates_use_runtime_secrets_and_json_projection() {
    for (source, id, expected_env) in [
        (TAVILY, "tavily.document", "TAVILY_API_KEY"),
        (TINYFISH, "tinyfish.document", "TINYFISH_API_KEY"),
        (EXA, "exa.document", "EXA_API_KEY"),
        (CRAWL4AI, "crawl4ai.html", "CRAWL4AI_API_KEY"),
    ] {
        let catalog = RouteCatalogBuilder::new().add_toml(source).unwrap().build();
        let route = catalog.get(id).unwrap();
        assert_eq!(route.adapter, AdapterKind::HttpJson);
        let env = match &route.auth {
            AuthSpec::Bearer { env } | AuthSpec::ApiKey { env, .. } => env,
            _ => panic!("extraction provider must require runtime authentication"),
        };
        assert_eq!(env, expected_env);
    }
}
