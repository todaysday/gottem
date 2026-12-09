use gottem_core::free_fetch::sensitive_query_key;
use gottem_core::FreeFetchReport;
use url::Url;

#[test]
fn public_query_parameters_and_their_raw_encoding_survive_failure_reports() {
    let original = "https://example.com/search?keyword=beach%20hotel&author=Ana+Reyes&session_count=2&monkey=1&keynote=travel";
    let url = Url::parse(original).unwrap();
    let report = FreeFetchReport::failure(&url, "provider_error", "Controlled failure.");
    assert_eq!(report.url, original);
    for key in ["keyword", "author", "session_count", "monkey", "keynote"] {
        assert!(!sensitive_query_key(key));
    }
}

#[test]
fn failure_report_redacts_exact_secret_names_and_cloud_signature_parameters() {
    let url = Url::parse("https://user:credential-password@example.com/search?keyword=beach%20hotel&api_key=credential-api&SID=credential-session&x-amz-token=credential-amazon&X-Goog-Signature=credential-google&sig=credential-signature#credential-fragment").unwrap();
    let report = FreeFetchReport::failure(&url, "provider_error", "Controlled failure.");
    let encoded = serde_json::to_string(&report).unwrap();
    for secret in [
        "credential-password",
        "credential-api",
        "credential-session",
        "credential-amazon",
        "credential-google",
        "credential-signature",
        "credential-fragment",
    ] {
        assert!(!encoded.contains(secret));
    }
    let safe = Url::parse(&report.url).unwrap();
    assert!(safe.username().is_empty());
    assert!(safe.password().is_none());
    assert!(safe.fragment().is_none());
    for (key, value) in safe.query_pairs() {
        if key == "keyword" {
            assert_eq!(value, "beach hotel");
        } else {
            assert_eq!(value, "REDACTED");
        }
    }
    for key in [
        "api_key",
        "API-KEY",
        "sid",
        "x-amz-token",
        "X-Goog-Signature",
        "sig",
    ] {
        assert!(sensitive_query_key(key));
    }
}
