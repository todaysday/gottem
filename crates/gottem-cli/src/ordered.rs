//! Explicit route lists are constraints, including for legacy ladder/hedge calls.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{bail, Result};
use gottem_core::{
    AttemptOutcome, Capabilities, RetryDirective, RetryStrategy, Route, RouteCatalog,
    RouteCatalogBuilder, Tier,
};

pub(crate) fn filter_catalog(
    catalog: Arc<RouteCatalog>,
    ids: &[String],
) -> Result<Arc<RouteCatalog>> {
    if ids.is_empty() {
        return Ok(catalog);
    }
    let mut builder = RouteCatalogBuilder::new();
    for id in ids {
        let Some(route) = catalog.get(id) else {
            bail!("unknown route in --routes");
        };
        builder = builder.add_arc(route);
    }
    Ok(Arc::new(builder.build()))
}

pub(crate) struct OrderedStrategy {
    routes: Vec<Arc<Route>>,
    max_retries: u32,
}

/// Resolve an explicit candidate set for every mode before any dispatch.
/// Duplicate IDs never create duplicate requests to one billable route.
pub(crate) fn select_routes(
    catalog: &RouteCatalog,
    ids: &[String],
    tier_min: Tier,
    tier_max: Tier,
    caps: Capabilities,
) -> Result<Vec<Arc<Route>>> {
    let mut seen = HashSet::new();
    let mut routes = Vec::new();
    for id in ids {
        let Some(route) = catalog.get(id) else {
            bail!("unknown route in --routes");
        };
        if seen.insert(id.clone())
            && route.tier >= tier_min
            && route.tier <= tier_max
            && !route.adapter.is_crawl()
            && caps.satisfied_by(&route.caps)
        {
            routes.push(route);
        }
    }
    if routes.is_empty() {
        bail!("no selected route satisfies the requested tiers/capabilities");
    }
    Ok(routes)
}

impl OrderedStrategy {
    pub(crate) fn new(
        catalog: &RouteCatalog,
        ids: &[String],
        tier_min: Tier,
        tier_max: Tier,
        caps: Capabilities,
        max_retries: u32,
    ) -> Result<Self> {
        let routes = select_routes(catalog, ids, tier_min, tier_max, caps)?;
        Ok(Self {
            routes,
            max_retries,
        })
    }
}

impl RetryStrategy for OrderedStrategy {
    fn max_retries(&self) -> u32 {
        self.max_retries
            .min(self.routes.len().saturating_sub(1) as u32)
    }

    fn initial(&self) -> Option<Arc<Route>> {
        self.routes.first().cloned()
    }

    fn on_retry(&self, outcome: &AttemptOutcome<'_>) -> RetryDirective {
        let next = outcome.last_route.and_then(|last| {
            self.routes
                .iter()
                .position(|r| r.id == last.id)
                .map(|i| i + 1)
        });
        match next.and_then(|i| self.routes.get(i)) {
            Some(route) => RetryDirective::default().with_route(route.clone()),
            None => RetryDirective::stop(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Arc<RouteCatalog> {
        Arc::new(
            RouteCatalogBuilder::new()
                .add_toml(
                    r#"
[[route]]
id = "first"
adapter = "direct_http"
endpoint = "https://example.com"
tier = 4
[[route]]
id = "second"
adapter = "direct_http"
endpoint = "https://example.com"
tier = 4
[route.caps]
js = true
[[route]]
id = "outside"
adapter = "direct_http"
endpoint = "https://example.com"
tier = 0
"#,
                )
                .unwrap()
                .build(),
        )
    }

    #[test]
    fn explicit_list_is_filtered_and_walked_once_in_its_order() {
        let ids = vec!["second".into(), "first".into(), "second".into()];
        let cat = filter_catalog(catalog(), &ids).unwrap();
        assert_eq!(cat.len(), 2);
        assert!(cat.get("outside").is_none());
        assert!(cat.at_tier(Tier::from_u8(0).unwrap()).is_empty());
        let strategy = OrderedStrategy::new(
            &cat,
            &ids,
            Tier::from_u8(0).unwrap(),
            Tier::from_u8(9).unwrap(),
            Capabilities::default(),
            10,
        )
        .unwrap();
        assert_eq!(strategy.max_retries(), 1);
        let initial = strategy.initial().unwrap();
        assert_eq!(&*initial.id, "second");
        let url = url::Url::parse("https://example.com").unwrap();
        let outcome = AttemptOutcome {
            attempt: 0,
            last_route: Some(&initial),
            last_status: Some(503),
            last_html_length: 0,
            last_error: None,
            url: &url,
            anti_bot: None,
            waf_check: false,
        };
        let first = strategy.on_retry(&outcome).route.unwrap();
        assert_eq!(&*first.id, "first");
        let outcome = AttemptOutcome {
            last_route: Some(&first),
            ..outcome
        };
        assert!(!strategy.on_retry(&outcome).should_retry());
    }

    #[test]
    fn unknown_explicit_route_does_not_fall_back_to_catalog() {
        assert!(filter_catalog(catalog(), &["typo".into()]).is_err());
    }

    #[test]
    fn race_candidates_are_unique_and_respect_tiers_and_js_requirements() {
        let catalog = catalog();
        let ids = vec!["first".into(), "second".into(), "second".into()];
        let caps = Capabilities {
            js: true,
            ..Capabilities::default()
        };
        let selected = select_routes(
            &catalog,
            &ids,
            Tier::from_u8(0).unwrap(),
            Tier::from_u8(9).unwrap(),
            caps,
        )
        .unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(&*selected[0].id, "second");
        assert!(select_routes(
            &catalog,
            &ids,
            Tier::from_u8(0).unwrap(),
            Tier::from_u8(3).unwrap(),
            caps
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nonregular_route_config_is_rejected_without_blocking() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("gottem-routes-fifo-{}-{nonce}", std::process::id()));
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let check = path.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(crate::build_catalog(Some(&check)).is_err());
        });
        let rejected = receiver.recv_timeout(std::time::Duration::from_secs(1));
        std::fs::remove_file(path).unwrap();
        assert!(rejected.unwrap());
    }
}
