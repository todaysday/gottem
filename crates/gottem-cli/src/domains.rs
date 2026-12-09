//! Read/reset domain health without touching providers or consuming quota.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use clap::{Args, Subcommand};
use gottem_core::DomainHealth;

#[derive(Args)]
pub(crate) struct Location {
    #[arg(
        long,
        env = "GOTTEM_DOMAIN_STATE",
        default_value = "/data/gottem/domain-state.json"
    )]
    domain_state: PathBuf,
    #[arg(long, default_value_t = 3)]
    domain_failure_threshold: u32,
}

#[derive(Subcommand)]
pub(crate) enum DomainAction {
    /// Show cumulative stats and recent journal entries (no provider requests).
    Status {
        #[command(flatten)]
        location: Location,
        /// Exact hostname filter.
        #[arg(long)]
        host: Option<String>,
        /// Exact route/mode filter.
        #[arg(long)]
        route: Option<String>,
        /// Number of recent events to print. Full bounded journal stays in JSON.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(0..=20_000))]
        events: u32,
    },
    /// Unblock matching pairs, retaining cumulative counters and journaling reset.
    Reset {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        route: Option<String>,
        /// Explicitly reset every tracked pair. Otherwise a filter is required.
        #[arg(long, conflicts_with_all = ["host", "route"])]
        all: bool,
    },
}

pub(crate) fn run(action: DomainAction) -> Result<()> {
    let result = run_inner(action);
    match result {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err((code, message)) => {
            println!(
                "{}",
                serde_json::json!({
                    "schema_version": 1, "ok": false,
                    "error": {"code": code, "message": message}
                })
            );
            Err(anyhow!("domain history operation failed: {code}"))
        }
    }
}

fn run_inner(
    action: DomainAction,
) -> std::result::Result<serde_json::Value, (&'static str, &'static str)> {
    let location = match &action {
        DomainAction::Status { location, .. } | DomainAction::Reset { location, .. } => location,
    };
    if location.domain_failure_threshold == 0 || location.domain_failure_threshold > 100 {
        return Err((
            "invalid_input",
            "Domain failure threshold must be between 1 and 100.",
        ));
    }
    if matches!(
        &action,
        DomainAction::Reset {
            host: None,
            route: None,
            all: false,
            ..
        }
    ) {
        return Err((
            "invalid_input",
            "Specify --host, --route, or --all for an explicit reset.",
        ));
    }
    let history = DomainHealth::new(
        location.domain_state.clone(),
        location.domain_failure_threshold,
    )
    .map_err(|_| {
        (
            "domain_state_error",
            "Domain/provider history cannot be opened safely.",
        )
    })?;
    match action {
        DomainAction::Status {
            host,
            route,
            events,
            ..
        } => {
            let mut status = history.status().map_err(|_| {
                (
                    "domain_state_error",
                    "Domain/provider history cannot be read safely.",
                )
            })?;
            let matches = |entry_host: &str, entry_route: &str| {
                host.as_ref().map_or(true, |host| {
                    host.trim_end_matches('.').eq_ignore_ascii_case(entry_host)
                }) && route.as_ref().map_or(true, |route| route == entry_route)
            };
            status
                .entries
                .retain(|entry| matches(&entry.host, &entry.route));
            status
                .events
                .retain(|event| matches(&event.host, &event.route));
            let matching_events = status.events.len();
            status
                .events
                .drain(..matching_events.saturating_sub(events as usize));
            Ok(serde_json::json!({
                "schema_version": status.schema_version, "ok": true,
                "failure_threshold": status.threshold,
                "entries": status.entries, "events": status.events,
                "matching_events_retained": matching_events
            }))
        }
        DomainAction::Reset { host, route, .. } => {
            let count = history
                .reset(host.as_deref(), route.as_deref())
                .map_err(|_| {
                    (
                        "domain_state_error",
                        "Domain/provider history could not be reset safely.",
                    )
                })?;
            Ok(serde_json::json!({"schema_version": 1, "ok": true, "reset_pairs": count}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn bare_reset_never_clears_every_domain() {
        let cli = crate::Cli::try_parse_from(["gottem", "domains", "reset"]).unwrap();
        let crate::Cmd::Domains { action } = cli.command else {
            panic!("wrong command")
        };
        assert_eq!(run_inner(action).unwrap_err().0, "invalid_input");
    }

    #[test]
    fn reset_all_cannot_silently_override_a_filter() {
        assert!(crate::Cli::try_parse_from([
            "gottem",
            "domains",
            "reset",
            "--all",
            "--host",
            "example.com",
        ])
        .is_err());
    }

    #[test]
    fn invalid_threshold_cannot_initialize_an_unusable_history_file() {
        let path = std::env::temp_dir().join(format!(
            "gottem-domain-invalid-threshold-{}.json",
            std::process::id()
        ));
        let result = run_inner(DomainAction::Status {
            location: Location {
                domain_state: path.clone(),
                domain_failure_threshold: 101,
            },
            host: None,
            route: None,
            events: 20,
        });
        assert_eq!(result.unwrap_err().0, "invalid_input");
        assert!(!path.exists());
    }
}
