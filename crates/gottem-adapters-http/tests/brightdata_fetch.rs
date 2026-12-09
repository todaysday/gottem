//! One submitted record may complete synchronously or require read-only polling.
//! None of these fixtures contact Bright Data or consume a real allowance.

use std::sync::Arc;
use std::time::Duration;

use gottem_adapters_http::register_strict;
use gottem_core::{
    Adapter, AdapterContext, AdapterKind, AdapterRegistry, BodyTemplate, CancelToken, FetchError,
    Route, RouteCatalogBuilder, ScrapeRequest,
};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn route(server: &MockServer) -> Route {
    let catalog = RouteCatalogBuilder::new()
        .add_toml(&format!(
            r#"
[[route]]
id = "brightdata.fetch"
adapter = "brightdata_fetch"
endpoint = "{}/datasets/v3/scrape?dataset_id=fixture"
method = "POST"
tier = 5
timeout_ms = 5000
[route.auth]
kind = "bearer"
env = "BRIGHTDATA_TOKEN"
[route.body]
kind = "json"
template = '[{{"url":"{{{{url}}}}"}}]'
[route.parse]
kind = "json_path"
path = "$[0].page_html"
"#,
            server.uri()
        ))
        .unwrap()
        .build();
    catalog.get("brightdata.fetch").unwrap().as_ref().clone()
}

fn adapter(limit: usize) -> Arc<dyn Adapter> {
    let mut registry = AdapterRegistry::new();
    register_strict(&mut registry, limit).unwrap();
    registry
        .get(&AdapterKind::Custom(Arc::from("brightdata_fetch")))
        .unwrap()
}

fn request() -> ScrapeRequest {
    let mut request = ScrapeRequest::get("https://example.com/".parse().unwrap());
    request
        .credentials
        .insert("BRIGHTDATA_TOKEN".into(), "fixture-secret".into());
    request
}

#[tokio::test]
async fn synchronous_result_preserves_source_and_final_destination() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/datasets/v3/scrape"))
        .and(header("authorization", "Bearer fixture-secret"))
        .and(body_json(json!([{"url":"https://example.com/"}])))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"page_html":"<html>source</html>","final_url":"https://example.com/"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let result = adapter(4096)
        .execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.content.as_deref(),
        Some(b"<html>source</html>".as_slice())
    );
    assert_eq!(result.metadata["final_url"], "https://example.com/");
    assert_eq!(result.metadata["content_origin"], "source");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn accepted_job_submits_once_then_only_reads_same_origin() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/datasets/v3/scrape"))
        .respond_with(ResponseTemplate::new(202).set_body_json(
            json!({"snapshot_id":"s_fixture-1","url":"https://untrusted.invalid/job"}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/progress/s_fixture-1"))
        .and(header("authorization", "Bearer fixture-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"ready"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/snapshot/s_fixture-1"))
        .and(query_param("format", "json"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"page_html":"<html>async</html>"}])),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = adapter(4096)
        .execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.content.as_deref(),
        Some(b"<html>async</html>".as_slice())
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn invalid_snapshot_id_cannot_change_poll_destination() {
    for snapshot in [
        "../outside",
        "https://attacker.invalid/",
        "x?token=secret",
        "",
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":snapshot})))
            .expect(1)
            .mount(&server)
            .await;
        let error = adapter(4096)
            .execute(
                &route(&server),
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, FetchError::Parse(_)));
        assert!(!error.to_string().contains(snapshot) || snapshot.is_empty());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn failed_job_never_resubmits_or_downloads() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":"s_failed"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/progress/s_failed"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status":"failed","error":"private vendor detail"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let error = adapter(4096)
        .execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, FetchError::Parse(_)));
    assert!(!error.to_string().contains("private vendor detail"));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn polling_obeys_whole_request_deadline_without_resubmission() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":"s_running"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/progress/s_running"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"running"})))
        .mount(&server)
        .await;
    let mut request = request();
    request.timeout = Some(Duration::from_millis(60));
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        adapter(4096).execute(
            &route(&server),
            &request,
            &AdapterContext::new(0),
            &CancelToken::new(),
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(FetchError::Timeout(_))));
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST")
            .count(),
        1
    );
}

#[tokio::test]
async fn rejected_input_does_not_submit_a_batch() {
    let server = MockServer::start().await;
    let mut route = route(&server);
    route.body = BodyTemplate::Json {
        template: r#"[{"url":"https://example.com/"},{"url":"https://example.org/"}]"#.into(),
    };
    let error = adapter(4096)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, FetchError::Config(_)));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn target_error_and_multiple_records_are_not_successful_content() {
    for body in [
        json!([{"page_html":"<html>blocked</html>","error":"target unavailable"}]),
        json!([{"page_html":"<html>one</html>"},{"page_html":"<html>two</html>"}]),
        json!([]),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let response = adapter(4096)
            .execute(
                &route(&server),
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.metadata["content_parse_error"], true);
    }
}

#[tokio::test]
async fn snapshot_body_is_subject_to_the_same_decoded_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":"s_large"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/progress/s_large"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"ready"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/snapshot/s_large"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{"page_html":"x".repeat(2048)}])),
        )
        .mount(&server)
        .await;
    let error = adapter(512)
        .execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, FetchError::Validation(ref message) if message == "response_too_large")
    );
}

#[tokio::test]
async fn retry_after_is_bounded_by_deadline_without_an_early_poll() {
    for retry_after in [
        "1".to_string(),
        httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(60)),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(202)
                    .insert_header("Retry-After", retry_after.as_str())
                    .set_body_json(json!({"snapshot_id":"s_wait"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut request = request();
        request.timeout = Some(Duration::from_millis(60));
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            adapter(4096).execute(
                &route(&server),
                &request,
                &AdapterContext::new(0),
                &CancelToken::new(),
            ),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(FetchError::Timeout(_))));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn cancellation_during_retry_after_never_polls_or_resubmits() {
    let server = MockServer::start().await;
    let submitted = Arc::new(tokio::sync::Notify::new());
    let observed = submitted.clone();
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            observed.notify_one();
            ResponseTemplate::new(202)
                .insert_header("retry-after", "10")
                .set_body_json(json!({"snapshot_id":"s_cancel"}))
        })
        .expect(1)
        .mount(&server)
        .await;
    let cancel = CancelToken::new();
    let signal = cancel.clone();
    let cancellation = tokio::spawn(async move {
        submitted.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        signal.cancel();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        adapter(4096).execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &cancel,
        ),
    )
    .await
    .unwrap();
    cancellation.await.unwrap();
    assert!(matches!(result, Err(FetchError::Cancelled)));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn progress_body_obeys_a_smaller_caller_response_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":"s_progress"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/datasets/v3/progress/s_progress"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status":"running","extra":"x".repeat(1024)})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let result = adapter(512)
        .execute(
            &route(&server),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await;
    assert!(
        matches!(result, Err(FetchError::Validation(ref message)) if message == "response_too_large")
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn failed_provider_account_is_not_a_domain_content_error() {
    for message in [
        "Account is suspended",
        "Account is new, please activate it in account settings. https://private.example/token",
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(202).set_body_json(json!({"snapshot_id":"s_account"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"status":"failed","error_message":message})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let error = adapter(4096)
            .execute(
                &route(&server),
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, FetchError::Auth(_)));
        assert!(!error.to_string().contains("private.example"));
    }
}

#[tokio::test]
async fn record_error_codes_override_html_and_target_limits_are_terminal() {
    for code in ["dead_page", "bucket_rate_limit", "global_rate_limit"] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!([{"page_html":"<html>partial</html>","error_code":code}])),
            )
            .expect(1)
            .mount(&server)
            .await;
        let response = adapter(4096)
            .execute(
                &route(&server),
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.metadata["content_parse_error"], true);
        assert_eq!(
            response
                .metadata
                .get("target_access_denied")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            code != "dead_page"
        );
    }
}
