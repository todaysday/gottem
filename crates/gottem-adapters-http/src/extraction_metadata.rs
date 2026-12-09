//! Protocol checks, output provenance and narrowly identified provider errors.
//!
//! Document APIs return derived content. Their JSON envelopes must not be
//! accepted as original page JSON, and HTTP 200 does not imply URL success.

use gottem_core::{Route, ScrapeResponse};
use serde_json::Value;
use url::Url;

pub(crate) fn add_extraction_metadata(route: &Route, response: &mut ScrapeResponse) {
    // These builtin modes have a fixed, documented representation. A route
    // merely advertising JavaScript capability is insufficient evidence that
    // its particular response was browser-rendered, so do not infer this from
    // caps.js or from an arbitrary user-defined route name suffix.
    let origin = match route.id.as_ref() {
        "browserless.content"
        | "context.html"
        | "firecrawl.raw_html"
        | "hasdata.js"
        | "jina.reader.html.js"
        | "microlink.html"
        | "microlink.html.keyed"
        | "phantomjscloud.html" => Some("rendered_html"),
        "brightdata.fetch" | "hasdata.basic" | "jina.reader.html" => Some("source"),
        _ => None,
    };
    if let Some(origin) = origin {
        response
            .metadata
            .insert("content_origin".into(), origin.into());
    }
    let provider = route.id.split('.').next().unwrap_or_default();
    if provider == "scraperapi" {
        scraperapi_metadata(response);
        return;
    }
    if provider == "zenrows" {
        zenrows_metadata(response);
        return;
    }
    if provider == "scrapingant" {
        if matches!(response.status, 409 | 429) {
            flag(response, "rate_limited");
        }
        if response.status == 422 {
            if let Ok(doc) = serde_json::from_slice::<Value>(&response.body) {
                if doc
                    .get("detail")
                    .and_then(Value::as_str)
                    .is_some_and(|detail| {
                        detail.starts_with("This domain is not allowed for Free subscription plan.")
                    })
                {
                    flag(response, "provider_domain_unsupported");
                }
            }
        }
        return;
    }

    if route.id.as_ref() == "crawl4ai.html" {
        crawl4ai_metadata(response);
        return;
    }

    if !matches!(
        route.id.as_ref(),
        "tavily.document" | "tinyfish.document" | "exa.document"
    ) {
        return;
    }
    response
        .metadata
        .insert("content_origin".into(), "extracted_document".into());
    if response.status == 429 {
        flag(response, "rate_limited");
    }
    if matches!(response.status, 401 | 403) {
        flag(response, "provider_auth_error");
    }
    match provider {
        // Official Tavily client documentation distinguishes the plan and
        // pay-as-you-go usage limits from an ordinary rate limit.
        "tavily" if matches!(response.status, 432 | 433) => flag(response, "quota_exhausted"),
        "tinyfish" | "exa" if response.status == 402 => flag(response, "quota_exhausted"),
        _ => {}
    }

    let Ok(doc) = serde_json::from_slice::<Value>(&response.body) else {
        flag(response, "content_parse_error");
        return;
    };
    match provider {
        "tavily" => tavily_metadata(&doc, response),
        "tinyfish" => tinyfish_metadata(&doc, response),
        "exa" => exa_metadata(&doc, response),
        _ => unreachable!(),
    }
}

fn scraperapi_metadata(response: &mut ScrapeResponse) {
    // These meanings are explicitly documented for the provider endpoint. Do
    // not classify every 403 as provider quota: it can be an actual target denial.
    if response.status == 401 {
        flag(response, "provider_auth_error");
    }
    if response.status == 429 {
        flag(response, "rate_limited");
    }
    if response.status != 403 {
        return;
    }
    let Ok(body) = std::str::from_utf8(&response.body) else {
        return;
    };
    let body = body.trim();
    if body.starts_with("This request exceeds your max_cost.") {
        flag(response, "provider_domain_unsupported");
    } else if body.starts_with("You have exhausted the API Credits") {
        flag(response, "quota_exhausted");
    }
}

fn zenrows_metadata(response: &mut ScrapeResponse) {
    // This header is documented independently of the cost headers. A source
    // redirect must reach the strict caller's exact-URL authorization check.
    if let Some((_, final_url)) = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Zr-Final-Url"))
    {
        response
            .metadata
            .insert("final_url".into(), final_url.clone().into());
    }
    if response.status < 400 {
        return;
    }
    let Ok(doc) = serde_json::from_slice::<Value>(&response.body) else {
        return;
    };
    let code = doc.get("code").and_then(Value::as_str);
    // Match both the structured provider code and its documented HTTP status.
    // A generic 403, or a target JSON object merely containing such a string,
    // must not gain an exemption from terminal access-denial handling.
    match (response.status, code) {
        (401, Some("AUTH001" | "AUTH002" | "AUTH003"))
        | (402, Some("AUTH005" | "AUTH010" | "AUTH011" | "AUTH012"))
        | (403, Some("AUTH009"))
        | (407, Some("AUTH007")) => flag(response, "provider_auth_error"),
        (402, Some("AUTH004" | "AUTH014")) => flag(response, "quota_exhausted"),
        (403, Some("BLK0001")) | (429, Some("AUTH006" | "AUTH008")) => {
            flag(response, "rate_limited")
        }
        (400, Some("REQS001" | "REQS002")) => flag(response, "provider_domain_unsupported"),
        (424, Some("RESP006")) => flag(response, "target_access_denied"),
        _ => {}
    }
}

fn exa_metadata(doc: &Value, response: &mut ScrapeResponse) {
    let result = single_result(doc);
    let statuses = doc.get("statuses").and_then(Value::as_array);
    if let Some(statuses) = statuses {
        for status in statuses {
            if let Some(code) = status
                .pointer("/error/httpStatusCode")
                .and_then(Value::as_u64)
                .filter(|status| (100..=599).contains(status))
            {
                response
                    .metadata
                    .insert("target_http_status".into(), code.into());
            }
        }
    }
    let valid = result.is_some_and(|result| {
        result.is_object()
            && same_requested_url(result.get("url"), &response.url)
            && result
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
            && result.get("summary").map_or(true, empty_value)
            && result.get("highlights").map_or(true, empty_value)
            && result.get("subpages").map_or(true, empty_value)
            && !nonempty_error(result)
            && statuses.is_some_and(|statuses| {
                statuses.len() == 1
                    && statuses[0].get("status").and_then(Value::as_str) == Some("success")
                    && same_requested_url(statuses[0].get("id"), &response.url)
                    && !nonempty_error(&statuses[0])
            })
    }) && !nonempty_error(doc);
    if !valid {
        flag(response, "content_parse_error");
    }
    // costDollars is documented as an estimate, so it never becomes confirmed
    // actual usage. The fixed single-URL text-only reservation remains charged.
}

fn crawl4ai_metadata(response: &mut ScrapeResponse) {
    if response.status == 401 {
        flag(response, "provider_auth_error");
    }
    if response.status == 402 {
        flag(response, "quota_exhausted");
    }
    if response.status == 429 {
        flag(response, "rate_limited");
    }
    let Ok(doc) = serde_json::from_slice::<Value>(&response.body) else {
        flag(response, "content_parse_error");
        return;
    };
    let origin = match doc.pointer("/data/engine").and_then(Value::as_str) {
        Some("http" | "archive") => "source",
        _ => "rendered_html",
    };
    response
        .metadata
        .insert("content_origin".into(), origin.into());
    if let Some(final_url) = doc.pointer("/data/final_url").and_then(Value::as_str) {
        response
            .metadata
            .insert("final_url".into(), final_url.into());
    }
    if let Some(status) = doc
        .pointer("/failure/target_status")
        .or_else(|| doc.get("origin_status"))
        .and_then(Value::as_u64)
        .filter(|status| (100..=599).contains(status))
    {
        response
            .metadata
            .insert("target_http_status".into(), status.into());
    }
    if matches!(
        doc.get("error").and_then(Value::as_str),
        Some("target_blocked" | "target_login_required" | "blocked")
    ) {
        flag(response, "target_access_denied");
    }
    let valid = doc.get("tool").and_then(Value::as_str) == Some("scrape")
        && doc.pointer("/data/ok").and_then(Value::as_bool) == Some(true)
        && doc
            .pointer("/data/html")
            .and_then(Value::as_str)
            .is_some_and(|html| !html.trim().is_empty())
        && doc.pointer("/data/final_url").map_or(true, |value| {
            value.as_str().is_some_and(|url| !url.is_empty())
        })
        && !nonempty_error(&doc)
        && doc.get("data").is_some_and(|data| !nonempty_error(data));
    if !valid {
        flag(response, "content_parse_error");
    }
}

fn tavily_metadata(doc: &Value, response: &mut ScrapeResponse) {
    // We issue exactly one URL. Any missing, extra, or failed result is not a
    // usable document, even when the HTTP request itself was successful.
    let result = single_result(doc);
    let valid = empty_array(doc.get("failed_results"))
        && result.is_some_and(|result| {
            result.is_object()
                && same_requested_url(result.get("url"), &response.url)
                && result
                    .get("raw_content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| !content.trim().is_empty())
                && result
                    .get("format")
                    .map_or(true, |format| format.as_str() == Some("text"))
                && !nonempty_error(result)
        })
        && !nonempty_error(doc);
    if !valid {
        flag(response, "content_parse_error");
    }
    // Tavily documents the source URL, but no separately resolved final URL.
    // Do not synthesize redirect provenance that the provider did not report.
}

fn tinyfish_metadata(doc: &Value, response: &mut ScrapeResponse) {
    if response.status == 429
        && doc.pointer("/error/code").and_then(Value::as_str) == Some("RATE_LIMIT_EXCEEDED")
        && doc.pointer("/error/details/reason").and_then(Value::as_str)
            == Some("free_allowance_exhausted")
    {
        flag(response, "quota_exhausted");
        response.metadata.remove("rate_limited");
    }
    if let Some(errors) = doc.get("errors").and_then(Value::as_array) {
        for error in errors {
            match error.get("error").and_then(Value::as_str) {
                Some("bot_blocked" | "login_required") => flag(response, "target_access_denied"),
                Some("invalid_redirect_url") => flag(response, "redirect_rejected"),
                Some("target_http_error" | "page_not_found") => {
                    if let Some(status) = error
                        .get("status")
                        .and_then(Value::as_u64)
                        .filter(|status| (100..=599).contains(status))
                    {
                        response
                            .metadata
                            .insert("target_http_status".into(), status.into());
                    }
                }
                _ => {}
            }
        }
    }
    let result = single_result(doc);
    if let Some(final_url) = result
        .and_then(|value| value.get("final_url"))
        .and_then(Value::as_str)
    {
        response
            .metadata
            .insert("final_url".into(), final_url.into());
    }
    let valid = empty_array(doc.get("errors"))
        && result.is_some_and(|result| {
            result.is_object()
                && same_requested_url(result.get("url"), &response.url)
                && result.get("format").and_then(Value::as_str) == Some("json")
                && result.get("not_modified").and_then(Value::as_bool) != Some(true)
                && result.get("text").is_some_and(document_has_content)
                && result.get("final_url").map_or(true, |value| {
                    value.as_str().is_some_and(|url| !url.is_empty())
                })
                && !nonempty_error(result)
        })
        && !nonempty_error(doc);
    if !valid {
        flag(response, "content_parse_error");
    }
}

fn single_result(doc: &Value) -> Option<&Value> {
    let results = doc.get("results")?.as_array()?;
    (results.len() == 1).then(|| &results[0])
}

fn empty_array(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(Vec::is_empty)
}

fn same_requested_url(value: Option<&Value>, expected: &Url) -> bool {
    let Some(mut actual) = value
        .and_then(Value::as_str)
        .and_then(|value| Url::parse(value).ok())
    else {
        return false;
    };
    let mut expected = expected.clone();
    actual.set_fragment(None);
    expected.set_fragment(None);
    actual == expected
}

fn nonempty_error(value: &Value) -> bool {
    value.get("success").and_then(Value::as_bool) == Some(false)
        || value.get("ok").and_then(Value::as_bool) == Some(false)
        || value.get("error").is_some_and(|error| !empty_value(error))
}

fn empty_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(value) => value.trim().is_empty(),
        Value::Array(value) => value.is_empty(),
        Value::Object(value) => value.is_empty(),
        _ => false,
    }
}

fn document_has_content(value: &Value) -> bool {
    // The provider promises an object document tree, not a JSON string
    // containing Markdown/HTML/CSV. Do not make undocumented schema assumptions;
    // require some actual text beyond structural node names and attributes.
    if !value.is_object() {
        return false;
    }
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) if !text.trim().is_empty() => return true,
            Value::Array(values) => pending.extend(values),
            Value::Object(values) => pending.extend(values.iter().filter_map(|(key, value)| {
                (!matches!(
                    key.as_str(),
                    "type" | "tag" | "attrs" | "attributes" | "metadata"
                ))
                .then_some(value)
            })),
            _ => {}
        }
    }
    false
}

fn flag(response: &mut ScrapeResponse, name: &str) {
    response.metadata.insert(name.into(), true.into());
}
