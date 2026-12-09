use std::collections::HashMap;
use std::sync::Arc;

use crate::{
    error::FetchError,
    route::{Route, RouteId},
    tier::Tier,
};

/// Immutable, frozen registry of routes. Lookups are lock-free hash reads.
#[derive(Debug)]
pub struct RouteCatalog {
    by_id: HashMap<RouteId, Arc<Route>>,
    by_tier: HashMap<Tier, Vec<Arc<Route>>>,
}

impl RouteCatalog {
    pub fn builder() -> RouteCatalogBuilder {
        RouteCatalogBuilder::default()
    }

    pub fn get(&self, id: &str) -> Option<Arc<Route>> {
        self.by_id.get(id).cloned()
    }

    pub fn at_tier(&self, tier: Tier) -> &[Arc<Route>] {
        self.by_tier.get(&tier).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn all(&self) -> impl Iterator<Item = &Arc<Route>> + '_ {
        self.by_id.values()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

#[derive(Default)]
pub struct RouteCatalogBuilder {
    routes: Vec<Arc<Route>>,
}

impl RouteCatalogBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    // Intentionally named `add` for readable builder chains; the name shadow with
    // `std::ops::Add::add` is harmless because this method takes a `Route`, not Self.
    #[allow(clippy::should_implement_trait)]
    pub fn add(mut self, route: Route) -> Self {
        self.routes.push(Arc::new(route));
        self
    }

    pub fn add_arc(mut self, route: Arc<Route>) -> Self {
        self.routes.push(route);
        self
    }

    /// Parse a TOML document with one or more `[[route]]` tables.
    pub fn add_toml(mut self, toml_str: &str) -> Result<Self, FetchError> {
        #[derive(serde::Deserialize)]
        struct Doc {
            #[serde(default)]
            route: Vec<Route>,
        }
        let doc: Doc =
            toml::from_str(toml_str).map_err(|e| FetchError::Config(format!("toml parse: {e}")))?;
        for r in doc.route {
            self.routes.push(Arc::new(r));
        }
        Ok(self)
    }

    pub fn build(self) -> RouteCatalog {
        let mut by_id = HashMap::new();
        let mut by_tier: HashMap<Tier, Vec<Arc<Route>>> = HashMap::new();
        // Resolve overrides once before building secondary indexes. Otherwise an
        // overridden id remains reachable through its old tier in ladder mode.
        for r in self.routes {
            by_id.insert(r.id.clone(), r);
        }
        for r in by_id.values() {
            by_tier.entry(r.tier).or_default().push(r.clone());
        }
        // Within a tier: lowest cost first, then by priority (Spider's are 0 — wins
        // ties), then by id for a fully deterministic ordering.
        for v in by_tier.values_mut() {
            v.sort_by(|a, b| {
                a.cost
                    .cmp(&b.cost)
                    .then_with(|| a.priority.cmp(&b.priority))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }
        RouteCatalog { by_id, by_tier }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_format_is_optional_but_invalid_contracts_are_rejected() {
        let legacy = r#"
            [[route]]
            id = "legacy"
            adapter = "direct_http"
            endpoint = "https://example.com/"
            tier = 4
        "#;
        let catalog = RouteCatalog::builder().add_toml(legacy).unwrap().build();
        assert_eq!(
            catalog.get("legacy").unwrap().output_format,
            crate::OutputFormat::Auto
        );
        for (name, expected) in [
            ("html", crate::OutputFormat::Html),
            ("json", crate::OutputFormat::Json),
            ("auto", crate::OutputFormat::Auto),
        ] {
            let declared = format!("{legacy}\noutput_format = \"{name}\"\n");
            let catalog = RouteCatalog::builder().add_toml(&declared).unwrap().build();
            let route = catalog.get("legacy").unwrap();
            assert_eq!(route.output_format, expected);
            assert_eq!(
                serde_json::to_value(route.as_ref()).unwrap()["output_format"],
                name
            );
        }
        assert!(RouteCatalog::builder()
            .add_toml(&format!("{legacy}\noutput_format = \"markdown\"\n"))
            .is_err());
    }

    #[test]
    fn override_is_removed_from_every_old_tier_index() {
        let catalog = RouteCatalog::builder()
            .add_toml(
                r#"
                [[route]]
                id = "provider.fetch"
                adapter = "direct_http"
                endpoint = "https://old.example/"
                tier = 1
                cost = 1

                [[route]]
                id = "provider.fetch"
                adapter = "http_json"
                endpoint = "https://new.example/"
                tier = 4
                cost = 99
            "#,
            )
            .unwrap()
            .build();
        assert_eq!(catalog.len(), 1);
        assert!(catalog.at_tier(Tier::from_u8(1).unwrap()).is_empty());
        let route = catalog.get("provider.fetch").unwrap();
        assert_eq!(route.endpoint.as_str(), "https://new.example/");
        assert_eq!(catalog.at_tier(Tier::from_u8(4).unwrap()).len(), 1);
        assert!(Arc::ptr_eq(
            &route,
            &catalog.at_tier(Tier::from_u8(4).unwrap())[0]
        ));
    }

    #[test]
    fn override_same_tier_is_unique_and_sorted_at_its_new_cost() {
        let catalog = RouteCatalog::builder()
            .add_toml(
                r#"
                [[route]]
                id = "a"
                adapter = "direct_http"
                endpoint = "https://a.example/"
                tier = 4
                cost = 1

                [[route]]
                id = "b"
                adapter = "direct_http"
                endpoint = "https://b.example/"
                tier = 4
                cost = 10

                [[route]]
                id = "a"
                adapter = "direct_http"
                endpoint = "https://override.example/"
                tier = 4
                cost = 20
            "#,
            )
            .unwrap()
            .build();
        let ids: Vec<_> = catalog
            .at_tier(Tier::from_u8(4).unwrap())
            .iter()
            .map(|r| r.id.as_ref())
            .collect();
        assert_eq!(ids, ["b", "a"]);
    }
}
