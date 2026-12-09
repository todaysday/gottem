//! Machine-readable, local-only entry point for embedding Gottem in TravelMCP.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use clap::{Args, Subcommand, ValueEnum};
use gottem_core::free_fetch::sensitive_query_key;
use gottem_core::quota::{QuotaConfig, QuotaLedger};
use gottem_core::{
    AdapterRegistry, Budget, ContentFormat, DomainHealth, FreeFetchOptions, FreeFetchReport,
    Orchestrator, ScrapeRequest,
};
use url::{Host, Url};

use crate::{build_catalog, install_signal_handler, FetchArgs, Mode};

#[derive(Args)]
pub(crate) struct FreeArgs {
    /// Free quota configuration. Used only with --free-only.
    #[arg(
        long,
        env = "GOTTEM_QUOTA_CONFIG",
        default_value = "/data/gottem/quotas.toml"
    )]
    pub quota_config: PathBuf,

    /// Durable state path; defaults to quota-state.json beside the quota config.
    #[arg(long, env = "GOTTEM_QUOTA_STATE")]
    pub quota_state: Option<PathBuf>,

    /// Domain/provider JSON history; defaults beside the quota configuration.
    #[arg(long, env = "GOTTEM_DOMAIN_STATE")]
    pub domain_state: Option<PathBuf>,

    /// Consecutive real failures before blocking a domain/route pair.
    #[arg(long, default_value_t = 3)]
    pub domain_failure_threshold: u32,

    /// Exact public source hostnames the caller authorizes (no wildcards).
    #[arg(
        long = "allow-host",
        env = "GOTTEM_ALLOWED_HOSTS",
        value_delimiter = ','
    )]
    pub allowed_hosts: Vec<String>,

    /// Whole-fetch deadline, including preflight; used only with --free-only.
    #[arg(long, default_value_t = 60_000)]
    pub timeout_ms: u64,

    /// Maximum decompressed provider response size (bytes).
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    pub max_response_bytes: usize,

    /// Maximum dispatched providers; skipped routes do not consume an attempt.
    #[arg(long, default_value_t = 6)]
    pub max_attempts: usize,

    /// Required original source representation, without transformation.
    #[arg(long, value_enum, default_value_t = ExpectedFormat::Auto)]
    pub expect: ExpectedFormat,

    /// Required source-content marker. Repeat for multiple markers.
    #[arg(long = "must-contain")]
    pub required_markers: Vec<String>,

    /// Permit provider-reported redirects within the exact HTTPS origin.
    #[arg(long)]
    pub allow_same_origin_redirect: bool,
}

#[derive(ValueEnum, Clone, Copy)]
pub(crate) enum ExpectedFormat {
    Html,
    Json,
    Auto,
}

impl From<ExpectedFormat> for ContentFormat {
    fn from(value: ExpectedFormat) -> Self {
        match value {
            ExpectedFormat::Html => Self::Html,
            ExpectedFormat::Json => Self::Json,
            ExpectedFormat::Auto => Self::Auto,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum QuotaAction {
    /// Show per-account durable usage. Does not call provider APIs.
    Status {
        #[arg(
            long,
            env = "GOTTEM_QUOTA_CONFIG",
            default_value = "/data/gottem/quotas.toml"
        )]
        quota_config: PathBuf,
        #[arg(long, env = "GOTTEM_QUOTA_STATE")]
        quota_state: Option<PathBuf>,
    },
}

fn state_path(config: &Path, explicit: Option<&Path>) -> PathBuf {
    explicit.map(Path::to_path_buf).unwrap_or_else(|| {
        config
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("quota-state.json")
    })
}

pub(crate) fn run_quota_action(action: QuotaAction) -> Result<()> {
    let QuotaAction::Status {
        quota_config,
        quota_state,
    } = action;
    let result = QuotaConfig::from_path(&quota_config)
        .and_then(|config| {
            QuotaLedger::new(config, state_path(&quota_config, quota_state.as_deref()))
        })
        .and_then(|ledger| ledger.status());
    match result {
        Ok(accounts) => {
            println!(
                "{}",
                serde_json::json!({"schema_version": 1, "ok": true, "accounts": accounts})
            );
            Ok(())
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "schema_version": 1, "ok": false,
                    "error": {"code": error.code(), "message": error.to_string()}
                })
            );
            Err(anyhow!("quota status failed: {}", error.code()))
        }
    }
}

pub(crate) async fn run(args: FetchArgs, routes_config: Option<&Path>) -> Result<()> {
    let started = Instant::now();
    // Never echo unvalidated URLs or TOML parser errors: they may contain secrets.
    let result = run_inner(args, routes_config, started).await;
    match result {
        Ok(report) => {
            println!("{}", serde_json::to_string(&report)?);
            if report.ok {
                Ok(())
            } else {
                let code = report
                    .error
                    .as_ref()
                    .map_or("provider_error", |e| e.code.as_str());
                Err(anyhow!("free-only fetch failed: {code}"))
            }
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({
                    "schema_version": 1, "ok": false, "url": "",
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "budget_spent_milli": 0, "attempts": [],
                    "error": {"code": error.code, "message": error.message}
                })
            );
            Err(anyhow!("free-only fetch failed: {}", error.code))
        }
    }
}

#[derive(Debug)]
struct InputError {
    code: &'static str,
    message: &'static str,
}

fn invalid(message: &'static str) -> InputError {
    InputError {
        code: "invalid_input",
        message,
    }
}

async fn run_inner(
    args: FetchArgs,
    routes_config: Option<&Path>,
    started: Instant,
) -> std::result::Result<FreeFetchReport, InputError> {
    if args.remote || !matches!(args.mode, Mode::Ladder) {
        return Err(invalid("Free-only mode requires local sequential execution; remote, race and hedge are unsupported."));
    }
    if args.return_links || !args.content_formats.is_empty() {
        return Err(invalid(
            "Free-only mode preserves source HTML/JSON; hosted transformations are unsupported.",
        ));
    }
    if args.tier_min != 0 || args.tier_max != 9 {
        return Err(invalid("Use the ordered route allowlist to select free-only providers, rather than tier limits."));
    }
    if args.free.timeout_ms == 0
        || args.free.timeout_ms > 300_000
        || args.free.max_response_bytes == 0
        || args.free.max_response_bytes > 64 * 1024 * 1024
        || args.free.max_attempts == 0
        || args.free.max_attempts > 128
        || args.free.domain_failure_threshold == 0
        || args.free.domain_failure_threshold > 100
        || args.free.required_markers.len() > 32
        || args
            .free
            .required_markers
            .iter()
            .any(|marker| marker.is_empty() || marker.len() > 4096)
    {
        return Err(invalid(
            "Timeout, response size, attempts or content markers are outside supported limits.",
        ));
    }
    let url = validate_target_syntax(&args.url, &args.free.allowed_hosts)?;
    let quota = QuotaConfig::from_path(&args.free.quota_config).map_err(|e| InputError {
        code: e.code(),
        message: "Quota configuration is missing, invalid or unreadable.",
    })?;
    let routes = if args.routes.is_empty() {
        quota.route_order.clone()
    } else {
        args.routes.clone()
    };
    if routes.is_empty() || routes.len() > 128 {
        return Err(invalid(
            "Configure an ordered route list containing 1 to 128 routes.",
        ));
    }
    let mut seen = HashSet::new();
    if routes.iter().any(|id| {
        id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            || !seen.insert(id)
    }) {
        return Err(invalid(
            "Route allowlist contains invalid or duplicate identifiers.",
        ));
    }
    let catalog = build_catalog(routes_config).map_err(|_| InputError {
        code: "not_configured",
        message: "Route catalog cannot be loaded.",
    })?;
    // Disabled routes and missing credentials must not cause network work, even
    // target DNS. The core performs the complete preflight again before reserve.
    let credential_request = ScrapeRequest::get(url.clone());
    let may_dispatch = routes.iter().any(|id| {
        let Some(route_quota) = quota.route(id).filter(|r| r.enabled) else {
            return false;
        };
        if !quota
            .account(&route_quota.account)
            .is_some_and(|a| a.enabled)
        {
            return false;
        }
        catalog.get(id).is_some_and(|route| {
            crate::route_env_vars(&route).iter().all(|name| {
                credential_request
                    .resolve_env(name)
                    .is_some_and(|value| !value.trim().is_empty())
            })
        })
    });
    let ledger = QuotaLedger::new(
        quota,
        state_path(&args.free.quota_config, args.free.quota_state.as_deref()),
    )
    .map_err(|e| InputError {
        code: e.code(),
        message: "Persistent quota state cannot be opened safely.",
    })?;
    let domain_state = args.free.domain_state.unwrap_or_else(|| {
        args.free
            .quota_config
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("domain-state.json")
    });
    let domain_health = Arc::new(
        DomainHealth::new(domain_state, args.free.domain_failure_threshold).map_err(|_| {
            InputError {
                code: "domain_state_error",
                message: "Domain/provider history cannot be opened safely.",
            }
        })?,
    );
    let cancel = install_signal_handler();
    let deadline = Duration::from_millis(args.free.timeout_ms);
    if may_dispatch {
        let remaining = deadline.saturating_sub(started.elapsed());
        let dns = tokio::time::timeout(
            remaining.min(Duration::from_secs(5)),
            validate_target_dns(&url),
        );
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(InputError { code: "cancelled", message: "Fetch cancelled before dispatch." }),
            result = dns => match result {
                Ok(result) => result?,
                Err(_) => return Err(InputError { code: "timeout", message: "Source hostname validation timed out." }),
            }
        }
    }
    let remaining = deadline.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return Err(InputError {
            code: "timeout",
            message: "Fetch deadline reached before dispatch.",
        });
    }
    let mut adapters = AdapterRegistry::new();
    gottem_adapters_http::register_strict(&mut adapters, args.free.max_response_bytes).map_err(
        |_| InputError {
            code: "not_configured",
            message: "Strict HTTP client could not be initialized.",
        },
    )?;
    let orch = Orchestrator::new(
        catalog,
        Arc::new(adapters),
        Arc::new(Budget::new(args.budget_mc)),
    );
    let mut request = ScrapeRequest::get(url).with_render_js(args.require_js);
    request.budget_mc = Some(args.budget_mc);
    let options = FreeFetchOptions {
        routes,
        timeout: remaining,
        max_attempts: args.free.max_attempts,
        max_response_bytes: args.free.max_response_bytes,
        content_format: args.free.expect.into(),
        required_markers: args.free.required_markers,
        allow_same_origin_redirect: args.free.allow_same_origin_redirect,
        domain_health: Some(domain_health),
    };
    let mut report = orch.fetch_free(request, options, &ledger, cancel).await;
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(report)
}

fn validate_target_syntax(
    raw: &str,
    allowed_hosts: &[String],
) -> std::result::Result<Url, InputError> {
    if raw.len() > 8192 || raw.chars().any(char::is_control) {
        return Err(invalid(
            "Source URL is too long or contains control characters.",
        ));
    }
    let mut url = Url::parse(raw).map_err(|_| invalid("Source URL is invalid."))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|port| port != 80 && port != 443)
    {
        return Err(invalid(
            "Only public HTTP/HTTPS URLs on standard ports without user credentials are accepted.",
        ));
    }
    let Some(Host::Domain(host)) = url.host() else {
        return Err(invalid(
            "Source must be an explicitly authorized public hostname, not an IP address.",
        ));
    };
    if host.ends_with('.')
        || !host.contains('.')
        || [
            ".localhost",
            ".local",
            ".internal",
            ".home",
            ".lan",
            ".invalid",
            ".test",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
        || host == "metadata.google.internal"
        || host == "metadata.azure.internal"
    {
        return Err(invalid(
            "Local, metadata and special-use source hostnames are forbidden.",
        ));
    }
    if allowed_hosts.is_empty()
        || allowed_hosts.len() > 128
        || allowed_hosts.iter().any(|host| !valid_allowed_host(host))
        || !allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    {
        return Err(invalid(
            "Source hostname is not present in the explicit --allow-host list.",
        ));
    }
    if url.query_pairs().any(|(key, _)| sensitive_query_key(&key)) {
        return Err(invalid(
            "Source URL contains authentication, session or secret query parameters.",
        ));
    }
    url.set_fragment(None);
    Ok(url)
}

fn valid_allowed_host(host: &str) -> bool {
    host.len() <= 253
        && !host.is_empty()
        && !host.ends_with('.')
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

async fn validate_target_dns(url: &Url) -> std::result::Result<(), InputError> {
    let host = url
        .host_str()
        .ok_or_else(|| invalid("Source hostname is absent."))?;
    let addresses = tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
        .await
        .map_err(|_| InputError {
            code: "provider_error",
            message: "Source hostname could not be resolved.",
        })?
        .map(|address| address.ip())
        .collect::<Vec<_>>();
    if addresses.is_empty() || addresses.iter().any(|ip| !public_address(*ip)) {
        return Err(invalid(
            "Source hostname resolves to a nonpublic or reserved network address.",
        ));
    }
    Ok(())
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_documentation()
        && a != 0
        && a < 224
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 192 && b == 0 && c == 0)
        && !(a == 192 && b == 88 && c == 99)
        && !(a == 198 && (b == 18 || b == 19))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let segments = ip.segments();
    // Only current global-unicast space; exclude transition/benchmark/docs nets.
    segments[0] & 0xe000 == 0x2000
        && segments[0] != 0x2002
        && !(segments[0] == 0x2001 && (segments[1] < 0x200 || segments[1] == 0xdb8))
        && !(segments[0] == 0x3fff && segments[1] < 0x1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn authorized(raw: &str) -> bool {
        validate_target_syntax(raw, &["www.hotelscombined.com".into(), "12go.asia".into()]).is_ok()
    }

    #[test]
    fn accepts_only_explicit_public_sources_without_secrets() {
        assert!(authorized(
            "https://www.hotelscombined.com/hotels?checkin=2027-01-21&guests=2"
        ));
        assert!(authorized("https://12go.asia/en/travel/manila/caticlan"));
        for raw in [
            "file:///etc/passwd",
            "http://127.0.0.1",
            "http://2130706433",
            "http://[::1]",
            "https://user:secret@12go.asia/",
            "https://12go.asia:8443/",
            "https://12go.asia.evil.example/",
            "https://12go.asia./",
            "https://localhost/",
            "https://12go.asia/?access_token=private",
            "https://12go.asia/?sid=private",
            "https://12go.asia/?X-Amz-Signature=private",
        ] {
            assert!(!authorized(raw), "unexpectedly authorized {raw}");
        }
        assert!(validate_target_syntax("https://12go.asia/", &["*.asia".into()]).is_err());
    }

    #[test]
    fn resolved_private_and_special_ranges_are_forbidden() {
        for ip in [
            "0.0.0.0",
            "127.0.0.1",
            "10.2.3.4",
            "172.16.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "::",
            "::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
        ] {
            assert!(
                !public_address(ip.parse().unwrap()),
                "unexpectedly public {ip}"
            );
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
        ] {
            assert!(
                public_address(ip.parse().unwrap()),
                "unexpectedly nonpublic {ip}"
            );
        }
    }

    #[tokio::test]
    async fn incompatible_modes_fail_before_any_configuration_or_network() {
        for mode in ["race", "hedge"] {
            let cli = crate::Cli::try_parse_from([
                "gottem",
                "fetch",
                "https://12go.asia/",
                "--free-only",
                "--mode",
                mode,
            ])
            .unwrap();
            let crate::Cmd::Fetch(args) = cli.command else {
                panic!("wrong subcommand");
            };
            let err = run_inner(args, None, Instant::now()).await.unwrap_err();
            assert_eq!(err.code, "invalid_input");
        }
        let cli = crate::Cli::try_parse_from([
            "gottem",
            "fetch",
            "https://12go.asia/",
            "--free-only",
            "--remote",
        ])
        .unwrap();
        let crate::Cmd::Fetch(args) = cli.command else {
            panic!("wrong subcommand");
        };
        let err = run_inner(args, None, Instant::now()).await.unwrap_err();
        assert_eq!(err.code, "invalid_input");
    }

    #[tokio::test]
    async fn malformed_route_list_is_rejected_before_catalog_or_dns_work() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let config = std::env::temp_dir().join(format!(
            "gottem-cli-invalid-routes-{}-{nonce}.toml",
            std::process::id()
        ));
        std::fs::write(&config, "version = 1\n").unwrap();
        for routes in ["decodo.basic,decodo.basic", "decodo.basic,unsafe/id"] {
            let cli = crate::Cli::try_parse_from([
                "gottem",
                "fetch",
                "https://example.com/",
                "--free-only",
                "--allow-host",
                "example.com",
                "--quota-config",
                config.to_str().unwrap(),
                "--routes",
                routes,
            ])
            .unwrap();
            let crate::Cmd::Fetch(args) = cli.command else {
                panic!("wrong subcommand");
            };
            // If catalog loading were reached, this missing file would return
            // not_configured instead. Neither catalog nor DNS is needed here.
            let error = run_inner(
                args,
                Some(Path::new("/nonexistent-gottem-test-catalog")),
                Instant::now(),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, "invalid_input");
        }
        std::fs::remove_file(config).unwrap();
    }
}
