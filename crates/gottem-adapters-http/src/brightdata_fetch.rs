//! Bright Data Fetch API: one submission, followed by read-only snapshot polling.
//! The Fetch product has its own recurring quota; Web Unlocker zones are unrelated.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use gottem_core::{
    Adapter, AdapterContext, AdapterKind, CancelToken, FetchError, Route, ScrapeRequest,
    ScrapeResponse,
};
use reqwest::Client;
use url::Url;

use crate::shared::{apply_auth, render_json_body, send_with_cancel, HttpOutcome};

#[derive(Debug, Clone)]
pub struct BrightDataFetchAdapter {
    client: Client,
    max_response_bytes: usize,
}

impl BrightDataFetchAdapter {
    pub fn new(client: Client, max_response_bytes: usize) -> Self {
        Self {
            client,
            max_response_bytes,
        }
    }

    fn remaining(
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
    ) -> Result<Duration, FetchError> {
        let total = req
            .timeout
            .map_or(route.timeout(), |timeout| timeout.min(route.timeout()));
        let remaining = total.saturating_sub(ctx.elapsed());
        if remaining.is_zero() {
            Err(FetchError::Timeout(total))
        } else {
            Ok(remaining)
        }
    }

    async fn wait_before_poll(
        delay: Duration,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
    ) -> Result<(), FetchError> {
        let remaining = Self::remaining(route, req, ctx)?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(FetchError::Cancelled),
            _ = tokio::time::sleep(delay.min(remaining)) => {}
        }
        // A Retry-After beyond our deadline must not result in one last poll.
        Self::remaining(route, req, ctx).map(|_| ())
    }

    async fn get(
        &self,
        url: Url,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
        max_bytes: usize,
    ) -> Result<HttpOutcome, FetchError> {
        let request = self
            .client
            .get(url)
            .header("accept", "application/json")
            .timeout(Self::remaining(route, req, ctx)?);
        send_with_cancel(
            apply_auth(request, &route.auth, req)?,
            cancel,
            Some(max_bytes),
        )
        .await
    }

    fn finish(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        outcome: HttpOutcome,
    ) -> Result<ScrapeResponse, FetchError> {
        let mut response = crate::finish_response(route, req, ctx, outcome, true)?;
        if matches!(response.status, 401 | 403) {
            response
                .metadata
                .insert("provider_auth_error".into(), true.into());
        }
        if response.status == 402 {
            response
                .metadata
                .insert("quota_exhausted".into(), true.into());
        }
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&response.body) {
            if let Some(record) = doc
                .as_array()
                .filter(|rows| rows.len() == 1)
                .and_then(|rows| rows.first())
            {
                if let Some(url) = record
                    .get("final_url")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    response.metadata.insert("final_url".into(), url.into());
                }
                let error_code = record
                    .get("error_code")
                    .and_then(serde_json::Value::as_str)
                    .filter(|code| !code.is_empty());
                // Documented record codes describe a restriction at the target,
                // unlike an HTTP 429 from the provider's job/concurrency API.
                if matches!(error_code, Some("bucket_rate_limit" | "global_rate_limit")) {
                    response
                        .metadata
                        .insert("target_access_denied".into(), true.into());
                }
                if error_code.is_some()
                    || record.get("error").is_some_and(|value| !value.is_null())
                    || !record
                        .get("page_html")
                        .is_some_and(serde_json::Value::is_string)
                {
                    response
                        .metadata
                        .insert("content_parse_error".into(), true.into());
                }
            } else if (200..300).contains(&response.status) {
                response
                    .metadata
                    .insert("content_parse_error".into(), true.into());
            }
        }
        Ok(response)
    }
}

#[async_trait]
impl Adapter for BrightDataFetchAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::Custom(Arc::from("brightdata_fetch"))
    }

    async fn execute(
        &self,
        route: &Route,
        req: &ScrapeRequest,
        ctx: &AdapterContext,
        cancel: &CancelToken,
    ) -> Result<ScrapeResponse, FetchError> {
        let endpoint = route.endpoint.render(req)?;
        let mut submission = self
            .client
            .post(endpoint.clone())
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .timeout(Self::remaining(route, req, ctx)?);
        submission = apply_auth(submission, &route.auth, req)?;
        let body = render_json_body(route, req)?
            .ok_or_else(|| FetchError::Config("Fetch API requires a one-URL JSON body".into()))?;
        // A free-only reservation bounds one record, so route overrides must
        // never turn this adapter into a batch submission with multiple charges.
        let input: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| FetchError::Config("Fetch API input is not valid JSON".into()))?;
        let rows = input
            .as_array()
            .filter(|rows| rows.len() == 1)
            .ok_or_else(|| FetchError::Config("Fetch API accepts exactly one input URL".into()))?;
        if rows[0].get("url").and_then(serde_json::Value::as_str) != Some(req.url.as_str()) {
            return Err(FetchError::Config(
                "Fetch API input must match the requested URL".into(),
            ));
        }
        let outcome =
            send_with_cancel(submission.body(body), cancel, Some(self.max_response_bytes)).await?;
        if outcome.status != 202 {
            return self.finish(route, req, ctx, outcome);
        }
        let initial_delay = retry_after(&outcome.headers).unwrap_or(Duration::ZERO);
        let accepted: serde_json::Value = serde_json::from_slice(&outcome.body)
            .map_err(|_| FetchError::Parse("Fetch API returned an invalid job receipt".into()))?;
        let snapshot = accepted
            .get("snapshot_id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| valid_snapshot_id(id))
            .ok_or_else(|| FetchError::Parse("Fetch API returned no valid snapshot ID".into()))?;
        // Poll only on the original provider origin, never a returned URL.
        // No POST is repeated: the account reservation covers the one submitted record.
        let mut progress = endpoint.clone();
        progress.set_path(&format!("/datasets/v3/progress/{snapshot}"));
        progress.set_query(None);
        progress.set_fragment(None);
        let mut download = endpoint;
        download.set_path(&format!("/datasets/v3/snapshot/{snapshot}"));
        download.set_query(Some("format=json"));
        download.set_fragment(None);
        Self::wait_before_poll(initial_delay, route, req, ctx, cancel).await?;
        for _ in 0..60 {
            let status = self
                .get(
                    progress.clone(),
                    route,
                    req,
                    ctx,
                    cancel,
                    (64 * 1024).min(self.max_response_bytes),
                )
                .await?;
            if !(200..300).contains(&status.status) {
                return self.finish(route, req, ctx, status);
            }
            let state: serde_json::Value = serde_json::from_slice(&status.body)
                .map_err(|_| FetchError::Parse("Fetch API returned invalid progress".into()))?;
            match state.get("status").and_then(serde_json::Value::as_str) {
                Some("ready") => {
                    let result = self
                        .get(
                            download.clone(),
                            route,
                            req,
                            ctx,
                            cancel,
                            self.max_response_bytes,
                        )
                        .await?;
                    if result.status == 202 {
                        return Err(FetchError::Parse("Fetch API snapshot is not ready".into()));
                    }
                    return self.finish(route, req, ctx, result);
                }
                Some("running" | "starting" | "building") => {}
                Some("failed") => {
                    let message = state
                        .get("error_message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    if message == "Account is suspended"
                        || message
                            .starts_with("Account is new, please activate it in account settings.")
                    {
                        return Err(FetchError::Auth("Fetch API account is unavailable".into()));
                    }
                    return Err(FetchError::Parse("Fetch API snapshot failed".into()));
                }
                _ => {
                    return Err(FetchError::Parse(
                        "Fetch API returned an unknown job state".into(),
                    ))
                }
            }
            let delay = retry_after(&status.headers).unwrap_or(Duration::from_secs(1));
            Self::wait_before_poll(delay, route, req, ctx, cancel).await?;
        }
        Err(FetchError::Timeout(
            req.timeout.unwrap_or_else(|| route.timeout()),
        ))
    }
}

fn retry_after(headers: &[(String, String)]) -> Option<Duration> {
    let value = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))?
        .1
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value).ok().map(|date| {
        date.duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO)
    })
}

fn valid_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}
