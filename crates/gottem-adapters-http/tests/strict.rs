//! The strict transport must not spend a second unreserved request or collect
//! an unbounded response, and must retain usage even on rejected content.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use gottem_adapters_http::register_strict;
use gottem_core::{
    Adapter, AdapterContext, AdapterKind, AdapterRegistry, CancelToken, CostExtract,
    EndpointTemplate, FetchError, ResponseParse, Route, RouteCatalogBuilder, ScrapeRequest,
};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn route(endpoint: &str) -> Route {
    let catalog = RouteCatalogBuilder::new()
        .add_toml(&format!(
            r#"
[[route]]
id = "test.raw"
adapter = "direct_http"
endpoint = "{endpoint}"
tier = 4
timeout_ms = 5000
[route.parse]
kind = "raw_text"
[route.cost_extract]
kind = "header"
name = "test-credits"
unit = "credits"
"#
        ))
        .unwrap()
        .build();
    catalog.get("test.raw").unwrap().as_ref().clone()
}

fn adapter(kind: AdapterKind, max_bytes: usize) -> Arc<dyn Adapter> {
    let mut registry = AdapterRegistry::new();
    register_strict(&mut registry, max_bytes).unwrap();
    registry.get(&kind).unwrap()
}

fn request() -> ScrapeRequest {
    ScrapeRequest::get(Url::parse("https://example.com/").unwrap())
}

#[tokio::test]
async fn redirect_is_never_followed_and_its_usage_is_retained() {
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&second)
        .await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", second.uri())
                .insert_header("test-credits", "3"),
        )
        .expect(1)
        .mount(&first)
        .await;
    let response = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route(&first.uri()),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 302);
    assert_eq!(response.cost_actual_units, Some(3.0));
    assert_eq!(response.metadata["redirect_rejected"], true);
}

#[tokio::test]
async fn chunked_body_without_content_length_is_bounded() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut input = [0; 4096];
        let _ = socket.read(&mut input);
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n8\r\nabcdefgh\r\n0\r\n\r\n");
    });
    let result = adapter(AdapterKind::DirectHttp, 12)
        .execute(
            &route(&format!("http://{address}/")),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await;
    assert!(matches!(result, Err(FetchError::Validation(ref s)) if s == "response_too_large"));
    server.join().unwrap();
}

#[tokio::test]
async fn gzip_limit_is_checked_after_decompression() {
    let server = MockServer::start().await;
    // 29 compressed bytes expand into 1024 bytes. Content-Length alone is
    // insufficient to enforce the configured 64-byte decoded-body budget.
    let compressed = vec![
        31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 115, 116, 28, 5, 163, 96, 20, 140, 84, 0, 0, 26, 251, 55,
        183, 0, 4, 0, 0,
    ];
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(compressed)
                .insert_header("content-encoding", "gzip"),
        )
        .mount(&server)
        .await;
    let result = adapter(AdapterKind::DirectHttp, 64)
        .execute(
            &route(&server.uri()),
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await;
    assert!(matches!(result, Err(FetchError::Validation(ref s)) if s == "response_too_large"));
}

#[tokio::test]
async fn cancellation_interrupts_a_stream_that_has_started() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut input = [0; 4096];
        let _ = socket.read(&mut input);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n")
            .unwrap();
        let _ = started_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(2));
    });
    let cancel = CancelToken::new();
    let child = cancel.clone();
    let task = tokio::spawn(async move {
        adapter(AdapterKind::DirectHttp, 1024)
            .execute(
                &route(&format!("http://{address}/")),
                &request(),
                &AdapterContext::new(0),
                &child,
            )
            .await
    });
    started_rx.await.unwrap();
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(FetchError::Cancelled)));
    let _ = release_tx.send(());
    server.join().unwrap();
}

#[tokio::test]
async fn request_deadline_overrides_long_route_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(200)))
        .mount(&server)
        .await;
    let mut request = request();
    request.timeout = Some(Duration::from_millis(20));
    let result = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route(&server.uri()),
            &request,
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await;
    assert!(matches!(result, Err(FetchError::Timeout(_))));
}

#[tokio::test]
async fn malformed_success_envelope_preserves_actual_usage() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("not JSON")
                .insert_header("test-credits", "4"),
        )
        .mount(&server)
        .await;
    let mut route = route(&server.uri());
    route.parse = ResponseParse::JsonPath {
        path: "$.html".into(),
    };
    let response = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.cost_actual_units, Some(4.0));
    assert_eq!(response.content_len(), 0);
    assert_eq!(response.metadata["content_parse_error"], true);
}

#[tokio::test]
async fn provider_auth_error_and_actual_usage_survive_non_success_http() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(403)
                .set_body_string("private provider diagnostic")
                .insert_header("test-credits", "2"),
        )
        .mount(&server)
        .await;
    let mut route = route(&server.uri());
    route.id = Arc::from("scrapingant.basic");
    let response = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(response.cost_actual_units, Some(2.0));
    assert_eq!(response.metadata["provider_auth_error"], true);
    assert!(response.content.is_none());
}

#[tokio::test]
async fn nonfinite_or_negative_reported_usage_is_unknown() {
    let server = MockServer::start().await;
    for (i, cost) in ["NaN", "inf", "-1", "0"].iter().enumerate() {
        Mock::given(method("GET"))
            .and(path(format!("/{i}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("[]")
                    .insert_header("test-credits", *cost),
            )
            .mount(&server)
            .await;
        let response = adapter(AdapterKind::DirectHttp, 1024)
            .execute(
                &route(&format!("{}/{i}", server.uri())),
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.cost_actual_units, (i == 3).then_some(0.0));
    }
}

#[tokio::test]
async fn connection_errors_do_not_leak_the_provider_key_or_url() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut route = route("https://example.com/");
    route.endpoint =
        EndpointTemplate::parse(&format!("http://{address}/?token=private-provider-secret"))
            .unwrap();
    let error = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("private-provider-secret"));
    assert!(!error.contains("127.0.0.1"));
}

#[tokio::test]
async fn decodo_target_status_is_distinct_from_provider_http_status() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{"content":"<html>denied</html>", "status_code":403,
                "headers":{"content-type":"text/html"}}]
        })))
        .mount(&server)
        .await;
    let mut route = route(&server.uri());
    route.id = Arc::from("decodo.basic");
    route.parse = ResponseParse::JsonPath {
        path: "$.results[0].content".into(),
    };
    let response = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.metadata["target_http_status"], 403);
    assert_eq!(response.metadata["target_content_type"], "text/html");
}

#[tokio::test]
async fn context_partial_output_failure_cannot_masquerade_as_html_success() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "url":"https://example.com/", "html":{"success":false,"data":null},
            "key_metadata":{"credits_consumed":1}
        })))
        .mount(&server)
        .await;
    let mut route = route(&server.uri());
    route.id = Arc::from("context.html");
    route.parse = ResponseParse::JsonPath {
        path: "$.html.data".into(),
    };
    route.cost_extract = Some(CostExtract::JsonPath {
        path: "$.key_metadata.credits_consumed".into(),
        unit: "credits".into(),
        multiplier: 1.0,
    });
    let response = adapter(AdapterKind::DirectHttp, 1024)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.cost_actual_units, Some(1.0));
    assert_eq!(response.metadata["content_parse_error"], true);
}

#[test]
fn zero_byte_limit_is_rejected_without_constructing_a_transport() {
    assert!(register_strict(&mut AdapterRegistry::new(), 0).is_err());
}

#[tokio::test]
async fn provider_envelope_failures_keep_usage_and_cannot_be_successful_content() {
    let server = MockServer::start().await;
    let cases = [
        (
            "firecrawl.raw_html",
            "$.data.rawHtml",
            serde_json::json!({"success":false,"data":{"rawHtml":"<html>partial</html>"}}),
        ),
        (
            "microlink.html",
            "$.data.html",
            serde_json::json!({"status":"fail","data":{"html":"<html>partial</html>"}}),
        ),
        (
            "jina.reader.html",
            "$.data.content",
            serde_json::json!({"code":500,"data":{"content":"<html>partial</html>"}}),
        ),
        (
            "phantomjscloud.html",
            "$.content.data",
            serde_json::json!({"content":{"encoding":"base64","data":"PGh0bWw+"}}),
        ),
        (
            "hasdata.basic",
            "$.content",
            serde_json::json!({"requestMetadata":{"status":"error"},"content":"<html>partial</html>"}),
        ),
        (
            "scrapfly.basic",
            "$.result.content",
            serde_json::json!({"result":{"success":false,"content":"<html>partial</html>","error":{"code":"ERR::API::INTERNAL_ERROR"}}}),
        ),
    ];
    for (index, (id, json_path, body)) in cases.into_iter().enumerate() {
        Mock::given(method("GET"))
            .and(path(format!("/{index}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(body)
                    .insert_header("test-credits", "2"),
            )
            .mount(&server)
            .await;
        let mut route = route(&format!("{}/{index}", server.uri()));
        route.id = Arc::from(id);
        route.parse = ResponseParse::JsonPath {
            path: json_path.into(),
        };
        let response = adapter(AdapterKind::DirectHttp, 2048)
            .execute(
                &route,
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.metadata["content_parse_error"], true, "{id}");
        assert_eq!(response.cost_actual_units, Some(2.0), "{id}");
    }
}

#[tokio::test]
async fn scrapeninja_preserves_target_status_and_headers_from_its_envelope() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "body":"{\"error\":\"denied\"}",
            "info":{"statusCode":403,"finalUrl":"https://example.com/denied",
                "headers":["cache-control: private", "Content-Type: application/json; charset=utf-8"]}
        })))
        .mount(&server).await;
    let mut route = route(&server.uri());
    route.id = Arc::from("scrapeninja.basic");
    route.parse = ResponseParse::JsonPath {
        path: "$.body".into(),
    };
    let response = adapter(AdapterKind::DirectHttp, 2048)
        .execute(
            &route,
            &request(),
            &AdapterContext::new(0),
            &CancelToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.metadata["target_http_status"], 403);
    assert_eq!(
        response.metadata["target_content_type"],
        "application/json; charset=utf-8"
    );
    assert_eq!(response.metadata["final_url"], "https://example.com/denied");
}

#[tokio::test]
async fn raw_provider_error_envelopes_distinguish_quota_and_target_denial() {
    let server = MockServer::start().await;
    let cases = [
        (
            "scrapestack.basic",
            200,
            serde_json::json!({"success":false,"error":{"code":104,"type":"usage_limit_reached"}}),
            "quota_exhausted",
        ),
        (
            "scrapestack.basic",
            200,
            serde_json::json!({"success":false,"error":{"code":101}}),
            "provider_auth_error",
        ),
        (
            "webscrapingai.basic",
            500,
            serde_json::json!({"error_code":"target_blocked","status_code":403}),
            "target_access_denied",
        ),
        (
            "webscrapingai.basic",
            500,
            serde_json::json!({"error_code":"target_redirect","status_code":302}),
            "redirect_rejected",
        ),
        (
            "webscrapingai.basic",
            402,
            serde_json::json!({"message":"insufficient credits"}),
            "quota_exhausted",
        ),
    ];
    for (index, (id, status, body, flag)) in cases.into_iter().enumerate() {
        Mock::given(method("GET"))
            .and(path(format!("/{index}")))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(body)
                    .insert_header("test-credits", "1"),
            )
            .mount(&server)
            .await;
        let mut route = route(&format!("{}/{index}", server.uri()));
        route.id = Arc::from(id);
        let response = adapter(AdapterKind::DirectHttp, 2048)
            .execute(
                &route,
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.metadata[flag], true, "{id}");
        assert_eq!(response.cost_actual_units, Some(1.0));
    }
}

#[tokio::test]
async fn invalid_cost_multiplier_cannot_convert_negative_or_positive_usage_into_a_refund() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("[]")
                .insert_header("test-credits", "-1"),
        )
        .mount(&server)
        .await;
    for multiplier in [-1.0, 0.0, f64::NAN] {
        let mut route = route(&server.uri());
        route.cost_extract = Some(CostExtract::Header {
            name: "test-credits".into(),
            unit: "credits".into(),
            multiplier,
        });
        let response = adapter(AdapterKind::DirectHttp, 1024)
            .execute(
                &route,
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.cost_actual_units, None);
    }
}

#[tokio::test]
async fn known_html_routes_label_dom_and_source_without_converting_bytes() {
    let html = "<!doctype html><html><body><p>Привет</p></body></html>";
    let cases = [
        (
            "browserless.content",
            include_str!("../../gottem-routes-builtin/routes/browserless_rest.toml"),
            "rendered_html",
            html.to_string(),
        ),
        (
            "jina.reader.html",
            include_str!("../../gottem-routes-builtin/routes/jina.toml"),
            "source",
            serde_json::json!({"code":200,"data":{"content":html}}).to_string(),
        ),
        (
            "jina.reader.html.js",
            include_str!("../../gottem-routes-builtin/routes/jina.toml"),
            "rendered_html",
            serde_json::json!({"code":200,"data":{"content":html}}).to_string(),
        ),
    ];
    for (id, source, origin, body) in cases {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let catalog = RouteCatalogBuilder::new().add_toml(source).unwrap().build();
        let mut route = catalog.get(id).unwrap().as_ref().clone();
        route.endpoint = EndpointTemplate::parse(&server.uri()).unwrap();
        route.auth = gottem_core::AuthSpec::None;
        let response = adapter(route.adapter.clone(), 4096)
            .execute(
                &route,
                &request(),
                &AdapterContext::new(0),
                &CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(response.metadata["content_origin"], origin, "{id}");
        assert_eq!(response.content.as_deref(), Some(html.as_bytes()), "{id}");
        assert!(
            !response.metadata.contains_key("content_parse_error"),
            "{id}"
        );
    }
}
