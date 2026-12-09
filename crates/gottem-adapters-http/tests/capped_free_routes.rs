//! Bounded recurring-free provider contracts, exercised without provider keys.

use gottem_adapters_http::register_strict;
use gottem_core::{
    AdapterContext, AdapterRegistry, CancelToken, EndpointTemplate, RouteCatalogBuilder,
    ScrapeRequest, ScrapeResponse,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use url::Url;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const SCRAPERAPI: &str = include_str!("../../gottem-routes-builtin/routes/scraperapi_free.toml");
const ZENROWS: &str = include_str!("../../gottem-routes-builtin/routes/zenrows.toml");
const TARGET: &str = "https://example.com/article?a=1&max_cost=999&render=true";

async fn execute(
    source: &str,
    id: &str,
    status: u16,
    body: &str,
    headers: &[(&str, &str)],
) -> (ScrapeResponse, BTreeMap<String, String>) {
    let server = MockServer::start().await;
    let mut fixture = ResponseTemplate::new(status).set_body_string(body);
    for (name, value) in headers {
        fixture = fixture.insert_header(*name, *value);
    }
    Mock::given(method("GET"))
        .respond_with(fixture)
        .expect(1)
        .mount(&server)
        .await;
    let catalog = RouteCatalogBuilder::new().add_toml(source).unwrap().build();
    let mut route = catalog.get(id).unwrap().as_ref().clone();
    let (_, query) = route.endpoint.as_str().split_once('?').unwrap();
    let local = format!("{}/?{}", server.uri(), query)
        .replace("{{env:SCRAPERAPI_KEY}}", "fixture-key")
        .replace("{{env:ZENROWS_API_KEY}}", "fixture-key");
    route.endpoint = EndpointTemplate::parse(&local).unwrap();
    let mut registry = AdapterRegistry::new();
    register_strict(&mut registry, 64 * 1024).unwrap();
    let response = registry
        .get(&route.adapter)
        .unwrap()
        .execute(
            &route,
            &ScrapeRequest::get(Url::parse(TARGET).unwrap()),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let params = requests[0].url.query_pairs().into_owned().collect();
    (response, params)
}

#[tokio::test]
async fn scraperapi_fixed_caps_survive_target_query_parameters() {
    for (id, maximum, render) in [
        ("scraperapi.free.basic", "1", "false"),
        ("scraperapi.free.js", "10", "true"),
    ] {
        let (response, params) = execute(
            SCRAPERAPI,
            id,
            200,
            "<html><script>{\"page\":1}</script><body>Original</body></html>",
            &[("sa-credit-cost", maximum)],
        )
        .await;
        assert_eq!(params["url"], TARGET);
        assert_eq!(params["max_cost"], maximum);
        assert_eq!(params["render"], render);
        for name in ["premium", "ultra_premium", "autoparse", "follow_redirect"] {
            assert_eq!(params[name], "false");
        }
        assert!(response
            .content
            .as_ref()
            .unwrap()
            .windows(8)
            .any(|bytes| bytes == b"<script>"));
        assert_eq!(
            response.cost_actual_units,
            Some(maximum.parse::<f64>().unwrap())
        );
        assert_eq!(response.cost_actual_unit.as_deref(), Some("credits"));
    }
}

#[tokio::test]
async fn scraperapi_cost_cap_and_monthly_exhaustion_have_distinct_scopes() {
    let (cap, _) = execute(
        SCRAPERAPI,
        "scraperapi.free.basic",
        403,
        "This request exceeds your max_cost. Fixture continuation.",
        &[],
    )
    .await;
    assert_eq!(cap.metadata["provider_domain_unsupported"], true);
    assert!(!cap.metadata.contains_key("quota_exhausted"));
    assert!(!cap.metadata.contains_key("provider_auth_error"));
    assert_eq!(cap.cost_actual_units, None);

    let (quota, _) = execute(
        SCRAPERAPI,
        "scraperapi.free.basic",
        403,
        "You have exhausted the API Credits available for this fixture.",
        &[],
    )
    .await;
    assert_eq!(quota.metadata["quota_exhausted"], true);
    assert!(!quota.metadata.contains_key("provider_domain_unsupported"));
    assert_eq!(quota.cost_actual_units, None);
}

#[tokio::test]
async fn scraperapi_does_not_reinterpret_arbitrary_target_denials() {
    for body in [
        "<html><body>Forbidden</body></html>",
        "A page mentions max_cost, but access is forbidden.",
        r#"{"error":"quota exhausted"}"#,
    ] {
        let (response, _) = execute(SCRAPERAPI, "scraperapi.free.basic", 403, body, &[]).await;
        assert!(!response
            .metadata
            .contains_key("provider_domain_unsupported"));
        assert!(!response.metadata.contains_key("quota_exhausted"));
        assert!(!response.metadata.contains_key("provider_auth_error"));
        assert_eq!(response.status, 403);
    }
    for (status, name) in [(401, "provider_auth_error"), (429, "rate_limited")] {
        let (response, _) = execute(
            SCRAPERAPI,
            "scraperapi.free.basic",
            status,
            "Provider error",
            &[],
        )
        .await;
        assert_eq!(response.metadata[name], true);
        assert!(!response
            .metadata
            .contains_key("provider_domain_unsupported"));
    }
}

#[tokio::test]
async fn scraperapi_error_preserves_confirmed_usage_without_guessing_refunds() {
    let (response, _) = execute(
        SCRAPERAPI,
        "scraperapi.free.js",
        500,
        "Provider could not complete this request",
        &[("sa-credit-cost", "2.5")],
    )
    .await;
    assert_eq!(response.cost_actual_units, Some(2.5));
    assert_eq!(response.cost_actual_unit.as_deref(), Some("credits"));
    for value in ["unknown", "-1", "NaN", "inf"] {
        let (response, _) = execute(
            SCRAPERAPI,
            "scraperapi.free.basic",
            200,
            "<html><body>Page</body></html>",
            &[("sa-credit-cost", value)],
        )
        .await;
        assert_eq!(response.cost_actual_units, None);
    }
}

#[tokio::test]
async fn zenrows_codes_separate_provider_account_failures_from_target_denials() {
    for (status, code, name) in [
        (401, "AUTH002", "provider_auth_error"),
        (402, "AUTH010", "provider_auth_error"),
        (402, "AUTH011", "provider_auth_error"),
        (403, "AUTH009", "provider_auth_error"),
        (402, "AUTH004", "quota_exhausted"),
        (402, "AUTH014", "quota_exhausted"),
        (403, "BLK0001", "rate_limited"),
        (429, "AUTH006", "rate_limited"),
        (429, "AUTH008", "rate_limited"),
        (400, "REQS001", "provider_domain_unsupported"),
        (400, "REQS002", "provider_domain_unsupported"),
        (424, "RESP006", "target_access_denied"),
    ] {
        let body = json!({"code":code,"title":"Protocol fixture"}).to_string();
        let (response, _) = execute(ZENROWS, "zenrows.basic", status, &body, &[]).await;
        assert_eq!(response.metadata[name], true, "{status} {code}");
        if name != "target_access_denied" {
            assert!(!response.metadata.contains_key("target_access_denied"));
        }
    }
}

#[tokio::test]
async fn zenrows_requires_an_error_code_and_matching_status() {
    for (status, body) in [
        (403, json!({"code":"AUTH002"})),
        (403, json!({"message":"AUTH009"})),
        (403, json!({"code":null})),
        (403, json!({"error":{"code":"AUTH009"}})),
        (200, json!({"code":"AUTH009"})),
    ] {
        let (response, _) = execute(ZENROWS, "zenrows.basic", status, &body.to_string(), &[]).await;
        for name in [
            "provider_auth_error",
            "quota_exhausted",
            "provider_domain_unsupported",
            "rate_limited",
        ] {
            assert!(
                !response.metadata.contains_key(name),
                "unexpected {name} for {status} {body}"
            );
        }
    }
}

#[tokio::test]
async fn zenrows_reports_provider_resolved_url_for_strict_redirect_validation() {
    let (response, _) = execute(
        ZENROWS,
        "zenrows.basic",
        200,
        "<html><body>Page</body></html>",
        &[("zR-fInAl-UrL", "https://other.example/login")],
    )
    .await;
    assert_eq!(
        response.metadata["final_url"],
        Value::String("https://other.example/login".into())
    );
}
