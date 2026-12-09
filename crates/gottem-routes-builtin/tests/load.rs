//! Tests that each vendor's embedded TOML loads cleanly into a [`RouteCatalog`]
//! and produces the expected route IDs / tiers / adapter kinds.

use gottem_core::{AdapterKind, RouteCatalogBuilder, Tier};

#[cfg(all(
    feature = "decodo",
    feature = "scrapingant",
    feature = "scrapedo",
    feature = "scrapeops",
    feature = "context"
))]
#[test]
fn renewable_provider_routes_render_without_exposing_target_query_as_options() {
    use gottem_core::{AuthSpec, ScrapeRequest};
    let catalog = gottem_routes_builtin::register_all(RouteCatalogBuilder::new())
        .unwrap()
        .build();
    let mut request = ScrapeRequest::get(
        "https://example.com/search?query=two+adults&render=true"
            .parse()
            .unwrap(),
    );
    request.credentials.insert(
        "SCRAPEDO_API_KEY".into(),
        "test-key-with-&-separator".into(),
    );
    request.credentials.insert(
        "SCRAPEOPS_API_KEY".into(),
        "test-key-with-&-separator".into(),
    );
    for id in [
        "decodo.basic",
        "decodo.js",
        "scrapingant.basic",
        "scrapingant.js",
        "scrapedo.basic",
        "scrapedo.js",
        "scrapeops.basic",
        "scrapeops.js",
        "context.html",
    ] {
        let route = catalog.get(id).unwrap_or_else(|| panic!("missing {id}"));
        assert!(matches!(
            route.adapter,
            AdapterKind::DirectHttp | AdapterKind::HttpJson
        ));
        let endpoint = route.endpoint.render(&request).unwrap();
        assert_eq!(endpoint.scheme(), "https");
        if route.adapter == AdapterKind::DirectHttp {
            let targets: Vec<_> = endpoint.query_pairs().filter(|(k, _)| k == "url").collect();
            assert_eq!(targets.len(), 1);
            assert_eq!(targets[0].1, request.url.as_str());
        }
        assert!(
            route.validate.is_empty(),
            "fixed min_bytes must not reject small JSON"
        );
    }
    // New Decodo credentials must never be sent to the legacy Basic-auth product.
    let decodo = catalog.get("decodo.basic").unwrap();
    assert_eq!(
        decodo.endpoint.as_str(),
        "https://data.decodo.com/v1/scrape"
    );
    assert!(matches!(&decodo.auth, AuthSpec::Bearer { env } if env == "DECODO_API_KEY"));
    let ant = catalog.get("scrapingant.basic").unwrap();
    assert!(
        matches!(&ant.auth, AuthSpec::ApiKey { header, env, .. } if header == "x-api-key" && env == "SCRAPINGANT_API_KEY")
    );
    assert!(!ant.endpoint.as_str().contains("{{env:"));
    let scrapeops = catalog.get("scrapeops.basic").unwrap();
    assert!(scrapeops
        .endpoint
        .as_str()
        .contains("follow_redirects=false"));
    let scrapedo = catalog.get("scrapedo.basic").unwrap();
    assert!(scrapedo
        .endpoint
        .as_str()
        .contains("disableRedirection=true"));
}

#[cfg(feature = "spider-cloud")]
#[test]
fn spider_cloud_loads_5_routes_tiers_4_through_7() {
    let catalog = gottem_routes_builtin::add_spider_cloud(RouteCatalogBuilder::new())
        .expect("spider_cloud.toml parses")
        .build();
    // 4 scrape routes + 1 crawl route (spider.crawl).
    assert_eq!(catalog.len(), 5);
    for id in [
        "spider.http",
        "spider.chrome",
        "spider.chrome.residential",
        "spider.smart",
    ] {
        let route = catalog
            .get(id)
            .unwrap_or_else(|| panic!("missing route {id}"));
        assert_eq!(
            route.adapter,
            AdapterKind::HttpJsonlStream,
            "{id} should use jsonl stream"
        );
    }
    assert_eq!(catalog.get("spider.http").unwrap().tier, Tier::T4);
    assert_eq!(catalog.get("spider.smart").unwrap().tier, Tier::T7);
    // T7 smart should declare residential + stealth caps.
    let smart = catalog.get("spider.smart").unwrap();
    assert!(smart.caps.js);
    assert!(smart.caps.residential);
    assert!(smart.caps.stealth);
    // Crawl route is a separate adapter family.
    let crawl = catalog
        .get("spider.crawl")
        .expect("spider.crawl route loaded");
    assert_eq!(crawl.adapter, AdapterKind::HttpJsonlStreamMany);
    assert_eq!(crawl.tier, Tier::T4);
}

#[cfg(feature = "firecrawl")]
#[test]
fn firecrawl_loads_2_routes_with_js_tier_marked() {
    let catalog = gottem_routes_builtin::add_firecrawl(RouteCatalogBuilder::new())
        .expect("firecrawl.toml parses")
        .build();
    assert_eq!(catalog.len(), 2);
    let scrape = catalog.get("firecrawl.scrape").unwrap();
    let scrape_js = catalog.get("firecrawl.scrape.js").unwrap();
    assert_eq!(scrape.tier, Tier::T4);
    assert_eq!(scrape_js.tier, Tier::T5);
    assert!(!scrape.caps.js, "T4 should not require js");
    assert!(scrape_js.caps.js, "T5 should require js");
    assert_eq!(scrape.adapter, AdapterKind::HttpJson);
}

#[cfg(feature = "brightdata")]
#[test]
fn brightdata_unlocker_loads_at_t7() {
    let catalog = gottem_routes_builtin::add_brightdata(RouteCatalogBuilder::new())
        .expect("brightdata.toml parses")
        .build();
    assert_eq!(catalog.len(), 1);
    let r = catalog.get("brightdata.unlocker").unwrap();
    assert_eq!(r.tier, Tier::T7);
    assert_eq!(r.adapter, AdapterKind::HttpJson);
    assert!(r.caps.residential);
    assert!(r.caps.stealth);
}

#[cfg(feature = "zenrows")]
#[test]
fn zenrows_loads_with_endpoint_template() {
    let catalog = gottem_routes_builtin::add_zenrows(RouteCatalogBuilder::new())
        .expect("zenrows.toml parses")
        .build();
    assert_eq!(catalog.len(), 3);
    let basic = catalog.get("zenrows.basic").unwrap();
    assert!(
        basic.endpoint.is_template(),
        "zenrows endpoint must be a template"
    );
    assert!(basic.endpoint.as_str().contains("{{env:ZENROWS_API_KEY}}"));
    assert!(basic.endpoint.as_str().contains("{{url}}"));
    assert_eq!(basic.tier, Tier::T4);
    assert_eq!(catalog.get("zenrows.premium").unwrap().tier, Tier::T6);
}

#[cfg(feature = "scrapingbee")]
#[test]
fn scrapingbee_loads_with_endpoint_template() {
    let catalog = gottem_routes_builtin::add_scrapingbee(RouteCatalogBuilder::new())
        .expect("scrapingbee.toml parses")
        .build();
    assert_eq!(catalog.len(), 3);
    let basic = catalog.get("scrapingbee.basic").unwrap();
    assert!(basic.endpoint.is_template());
    assert!(basic
        .endpoint
        .as_str()
        .contains("{{env:SCRAPINGBEE_API_KEY}}"));
    let premium = catalog.get("scrapingbee.premium").unwrap();
    assert!(premium.caps.js && premium.caps.residential);
}

#[cfg(feature = "zyte")]
#[test]
fn zyte_loads_with_basic_auth_no_password() {
    use gottem_core::AuthSpec;
    let catalog = gottem_routes_builtin::add_zyte(RouteCatalogBuilder::new())
        .expect("zyte.toml parses")
        .build();
    let r = catalog.get("zyte.api").unwrap();
    assert_eq!(r.tier, Tier::T7);
    match &r.auth {
        AuthSpec::Basic { user_env, pass_env } => {
            assert_eq!(user_env, "ZYTE_API_KEY");
            assert!(pass_env.is_none(), "Zyte uses key-as-user without password");
        }
        other => panic!("expected Basic auth for Zyte, got {other:?}"),
    }
}

#[test]
fn register_all_succeeds_with_default_features() {
    // Every enabled provider contributes its full catalog, plus local.crawl.
    let catalog = gottem_routes_builtin::register_all(RouteCatalogBuilder::new())
        .expect("all builtin routes load")
        .build();

    // local.crawl is always present.
    let mut expected = 1usize;
    if cfg!(feature = "spider-cloud") {
        // 4 scrape routes + 1 crawl route (spider.crawl).
        expected += 5;
    }
    if cfg!(feature = "firecrawl") {
        expected += 2;
    }
    if cfg!(feature = "brightdata") {
        expected += 1;
    }
    if cfg!(feature = "zyte") {
        expected += 1;
    }
    if cfg!(feature = "zenrows") {
        expected += 3;
    }
    if cfg!(feature = "scrapingbee") {
        expected += 3;
    }
    if cfg!(feature = "scraperapi") {
        expected += 4;
    }
    if cfg!(feature = "brightdata-browser") {
        expected += 1;
    }
    if cfg!(feature = "browserless") {
        expected += 1;
    }
    if cfg!(feature = "spider-browser") {
        expected += 1;
    }
    if cfg!(feature = "apify") {
        expected += 1;
    }
    if cfg!(feature = "oxylabs") {
        expected += 1;
    }
    if cfg!(feature = "two-captcha") {
        expected += 1;
    }
    if cfg!(feature = "browserbase") {
        expected += 1;
    }
    if cfg!(feature = "browser-use") {
        expected += 1;
    }
    if cfg!(feature = "crawlbase") {
        expected += 1;
    }
    if cfg!(feature = "diffbot") {
        expected += 1;
    }
    if cfg!(feature = "dataforseo") {
        expected += 1;
    }
    if cfg!(feature = "kernel") {
        expected += 1;
    }
    if cfg!(feature = "decodo") {
        expected += 2;
    }
    if cfg!(feature = "scrapingant") {
        expected += 2;
    }
    if cfg!(feature = "scrapedo") {
        expected += 2;
    }
    if cfg!(feature = "scrapeops") {
        expected += 2;
    }
    if cfg!(feature = "context") {
        expected += 1;
    }

    if cfg!(feature = "scrapfly") {
        expected += 2;
    }
    if cfg!(feature = "hasdata") {
        expected += 2;
    }
    if cfg!(feature = "scrapingdog") {
        expected += 2;
    }
    if cfg!(feature = "scrapeninja") {
        expected += 2;
    }
    if cfg!(feature = "webscrapingai") {
        expected += 2;
    }
    if cfg!(feature = "zenscrape") {
        expected += 1;
    }
    if cfg!(feature = "scrapestack") {
        expected += 1;
    }
    if cfg!(feature = "firecrawl-free") {
        expected += 1;
    }
    if cfg!(feature = "browserless-rest") {
        expected += 1;
    }
    if cfg!(feature = "jina") {
        expected += 2;
    }
    if cfg!(feature = "microlink") {
        expected += 2;
    }
    if cfg!(feature = "phantomjscloud") {
        expected += 1;
    }
    if cfg!(feature = "brightdata-fetch") {
        expected += 1;
    }
    if cfg!(feature = "tavily") {
        expected += 1;
    }
    if cfg!(feature = "tinyfish") {
        expected += 1;
    }
    if cfg!(feature = "exa") {
        expected += 1;
    }
    if cfg!(feature = "crawl4ai") {
        expected += 1;
    }

    if cfg!(feature = "scraperapi-free") {
        expected += 2;
    }
    assert_eq!(catalog.len(), expected, "route count mismatch");
}

#[cfg(feature = "all")]
#[test]
fn free_configuration_contains_only_disabled_known_recurring_routes() {
    use gottem_core::quota::{QuotaConfig, QuotaKind};
    let config = QuotaConfig::from_toml(include_str!("../../../examples/free-only/quotas.toml"))
        .expect("shipped configuration uses the supported schema");
    let catalog = gottem_routes_builtin::register_all(RouteCatalogBuilder::new())
        .unwrap()
        .build();
    assert!(!config.allow_paid);
    for account in &config.accounts {
        assert!(!account.enabled && !account.hard_cap_verified);
        assert_eq!(account.kind, QuotaKind::FreeRecurring);
        assert!(
            account.initial_remaining.is_none(),
            "no invented live balance"
        );
    }
    for route in &config.routes {
        assert!(!route.enabled);
        assert!(
            catalog.get(&route.id).is_some(),
            "unknown configured route {}",
            route.id
        );
        assert!(!route.id.starts_with("apify."));
    }
    assert!(
        config
            .route_order
            .iter()
            .all(|id| !id.ends_with(".document")),
        "extracted documents must be an explicit parser-aware selection"
    );
}

#[cfg(all(feature = "browserbase", feature = "browser-use"))]
#[test]
fn browserbase_and_browser_use_load_at_t9() {
    use gottem_core::{AdapterKind, AuthSpec};
    let catalog = gottem_routes_builtin::add_browserbase(RouteCatalogBuilder::new())
        .unwrap()
        .add_toml(gottem_routes_builtin::embedded::BROWSER_USE)
        .unwrap()
        .build();

    let bb = catalog.get("browserbase.cdp").unwrap();
    assert_eq!(bb.tier, Tier::T9);
    assert_eq!(bb.adapter, AdapterKind::ChromeCdp);
    assert!(
        bb.endpoint.is_template(),
        "browserbase auth is in URL template"
    );
    assert!(bb.endpoint.as_str().contains("{{env:BROWSERBASE_API_KEY}}"));
    assert!(bb
        .endpoint
        .as_str()
        .contains("{{env:BROWSERBASE_PROJECT_ID}}"));

    let bu = catalog.get("browseruse.cloud").unwrap();
    assert_eq!(bu.tier, Tier::T9);
    match &bu.adapter {
        AdapterKind::Custom(name) => assert_eq!(name.as_ref(), "browser_use"),
        other => panic!("expected Custom(browser_use), got {other:?}"),
    }
    assert!(bu.caps.captcha, "browser-use's AI can solve captchas");
    match &bu.auth {
        AuthSpec::Bearer { env } => assert_eq!(env, "BROWSER_USE_API_KEY"),
        other => panic!("expected Bearer for browser-use, got {other:?}"),
    }
}

#[cfg(feature = "kernel")]
#[test]
fn kernel_loads_at_t8_with_custom_adapter_and_bearer_auth() {
    use gottem_core::{AdapterKind, AuthSpec};
    let catalog = gottem_routes_builtin::add_kernel(RouteCatalogBuilder::new())
        .expect("kernel.toml parses")
        .build();
    assert_eq!(catalog.len(), 1);
    let r = catalog.get("kernel.cdp").unwrap();
    assert_eq!(r.tier, Tier::T8);
    // Dispatches to the gottem-adapters-chrome KernelCdpAdapter (Custom kind),
    // not the static-endpoint ChromeCdp adapter.
    match &r.adapter {
        AdapterKind::Custom(name) => assert_eq!(name.as_ref(), "kernel_cdp"),
        other => panic!("expected Custom(kernel_cdp), got {other:?}"),
    }
    match &r.auth {
        AuthSpec::Bearer { env } => assert_eq!(env, "KERNEL_API_KEY"),
        other => panic!("expected Bearer auth for Kernel, got {other:?}"),
    }
    // Create endpoint is the REST mint URL, not a wss:// connect string.
    assert!(r.endpoint.as_str().starts_with("https://api.onkernel.com"));
    assert!(r.caps.js && r.caps.stealth);
}

#[cfg(feature = "two-captcha")]
#[test]
fn two_captcha_loads_with_custom_adapter_and_captcha_caps() {
    use gottem_core::{AdapterKind, AuthSpec};
    let catalog = gottem_routes_builtin::add_two_captcha(RouteCatalogBuilder::new())
        .expect("two_captcha.toml parses")
        .build();
    let r = catalog.get("captcha.2captcha").unwrap();
    assert_eq!(r.tier, Tier::T9);
    match &r.adapter {
        AdapterKind::Custom(name) => assert_eq!(name.as_ref(), "captcha_2captcha"),
        other => panic!("expected Custom(captcha_2captcha), got {other:?}"),
    }
    match &r.auth {
        AuthSpec::Bearer { env } => assert_eq!(env, "2CAPTCHA_API_KEY"),
        other => panic!("expected Bearer auth, got {other:?}"),
    }
    assert!(
        r.caps.captcha,
        "captcha route must advertise captcha capability"
    );
}

#[cfg(feature = "apify")]
#[test]
fn apify_loads_with_bearer_and_first_item_jsonpath() {
    use gottem_core::{AdapterKind, AuthSpec, ResponseParse};
    let catalog = gottem_routes_builtin::add_apify(RouteCatalogBuilder::new())
        .expect("apify.toml parses")
        .build();
    let r = catalog.get("apify.web_scraper").unwrap();
    assert_eq!(r.tier, Tier::T9);
    assert_eq!(r.adapter, AdapterKind::HttpJson);
    match &r.auth {
        AuthSpec::Bearer { env } => assert_eq!(env, "APIFY_API_TOKEN"),
        other => panic!("expected Bearer for Apify, got {other:?}"),
    }
    match &r.parse {
        ResponseParse::JsonPath { path } => assert_eq!(path, "$[0].markdown"),
        other => panic!("expected JsonPath for Apify, got {other:?}"),
    }
    assert!(r
        .endpoint
        .as_str()
        .contains("apify~website-content-crawler"));
}

#[cfg(feature = "oxylabs")]
#[test]
fn oxylabs_loads_with_basic_auth_and_results_jsonpath() {
    use gottem_core::{AdapterKind, AuthSpec, ResponseParse};
    let catalog = gottem_routes_builtin::add_oxylabs(RouteCatalogBuilder::new())
        .expect("oxylabs.toml parses")
        .build();
    let r = catalog.get("oxylabs.scraper").unwrap();
    assert_eq!(r.tier, Tier::T9);
    assert_eq!(r.adapter, AdapterKind::HttpJson);
    match &r.auth {
        AuthSpec::Basic { user_env, pass_env } => {
            assert_eq!(user_env, "OXYLABS_USER");
            assert_eq!(pass_env.as_deref(), Some("OXYLABS_PASS"));
        }
        other => panic!("expected Basic for Oxylabs, got {other:?}"),
    }
    match &r.parse {
        ResponseParse::JsonPath { path } => assert_eq!(path, "$.results[0].content"),
        other => panic!("expected JsonPath for Oxylabs, got {other:?}"),
    }
}

#[cfg(all(
    feature = "brightdata-browser",
    feature = "browserless",
    feature = "spider-browser"
))]
#[test]
fn chrome_routes_load_at_t8_with_ws_endpoints() {
    use gottem_core::{AdapterKind, AuthSpec, RouteCatalogBuilder, Tier};
    let catalog = RouteCatalogBuilder::new()
        .add_toml(gottem_routes_builtin::embedded::BRIGHTDATA_BROWSER)
        .unwrap()
        .add_toml(gottem_routes_builtin::embedded::BROWSERLESS)
        .unwrap()
        .add_toml(gottem_routes_builtin::embedded::SPIDER_BROWSER)
        .unwrap()
        .build();

    let brd = catalog.get("brightdata.scraping_browser").unwrap();
    assert_eq!(brd.adapter, AdapterKind::ChromeCdp);
    assert_eq!(brd.tier, Tier::T8);
    assert!(brd.endpoint.as_str().starts_with("wss://"));
    match &brd.auth {
        AuthSpec::WsUserinfo { env } => assert_eq!(env, "BRIGHTDATA_BROWSER"),
        other => panic!("expected WsUserinfo for brightdata, got {other:?}"),
    }

    let bless = catalog.get("browserless.cdp").unwrap();
    assert!(
        bless.endpoint.is_template(),
        "browserless uses query-template auth"
    );
    assert!(bless
        .endpoint
        .as_str()
        .contains("{{env:BROWSERLESS_TOKEN}}"));

    let sbc = catalog.get("spider.browser").unwrap();
    assert!(sbc.endpoint.as_str().contains("{{env:SPIDER_API_KEY}}"));
    assert!(
        sbc.caps.fingerprint,
        "spider browser cloud advertises fingerprinting"
    );
}

#[test]
fn routes_are_ordered_by_cost_within_each_tier() {
    // Tiers describe capabilities, not a global price floor. For example,
    // anonymous rendered APIs can cost less than a basic paid provider.
    let catalog = gottem_routes_builtin::register_all(RouteCatalogBuilder::new())
        .expect("load")
        .build();
    for tier in [Tier::T4, Tier::T5, Tier::T6, Tier::T7, Tier::T8, Tier::T9] {
        assert!(
            catalog
                .at_tier(tier)
                .windows(2)
                .all(|pair| pair[0].cost <= pair[1].cost),
            "routes at {tier:?} must be sorted by estimated cost"
        );
    }
}

#[cfg(feature = "scraperapi")]
#[test]
fn scraperapi_loads_4_routes_tiers_4_through_7() {
    let catalog = gottem_routes_builtin::add_scraperapi(RouteCatalogBuilder::new())
        .expect("scraperapi.toml parses")
        .build();
    assert_eq!(catalog.len(), 4);
    let basic = catalog.get("scraperapi.basic").unwrap();
    assert_eq!(basic.tier, Tier::T4);
    assert_eq!(basic.adapter, AdapterKind::DirectHttp);
    assert!(basic.caps.datacenter_proxy);
    assert!(basic.endpoint.as_str().contains("{{env:SCRAPERAPI_KEY}}"));
    let js = catalog.get("scraperapi.js").unwrap();
    assert_eq!(js.tier, Tier::T5);
    assert!(js.caps.js);
    let premium = catalog.get("scraperapi.premium").unwrap();
    assert_eq!(premium.tier, Tier::T6);
    assert!(premium.caps.residential);
    assert!(premium.caps.geo);
    assert!(premium.geo_map.is_some(), "premium declares a geo mapping");
    let ultra = catalog.get("scraperapi.ultra").unwrap();
    assert_eq!(ultra.tier, Tier::T7);
    assert!(ultra.caps.stealth);
}

#[test]
fn every_geo_mapped_route_advertises_geo_cap() {
    // Loader-level invariant: a [route.geo] mapping without caps.geo = true
    // would let the ladder skip the route when geo is required (silent gap),
    // and caps.geo without a mapping would admit a route that silently drops
    // the caller's country. The two must always travel together.
    let catalog = gottem_routes_builtin::register_all(RouteCatalogBuilder::new())
        .expect("load")
        .build();
    for route in catalog.all() {
        assert_eq!(
            route.geo_map.is_some(),
            route.caps.geo,
            "route {} has geo mapping/cap mismatch (geo_map: {}, caps.geo: {})",
            route.id,
            route.geo_map.is_some(),
            route.caps.geo,
        );
    }
}

#[test]
fn geo_query_mapping_deserializes() {
    use gottem_core::{GeoCase, GeoParamKind};
    let toml = r#"
[[route]]
id       = "test.geo"
adapter  = "direct_http"
endpoint = "https://api.example.com/?url={{url}}"
tier     = 4

[route.caps]
geo = true

[route.geo]
kind  = "query"
param = "proxy_country"
"#;
    let catalog = RouteCatalogBuilder::new()
        .add_toml(toml)
        .expect("parses")
        .build();
    let route = catalog.get("test.geo").unwrap();
    let spec = route.geo_map.as_ref().expect("geo mapping present");
    assert_eq!(spec.kind, GeoParamKind::Query);
    assert_eq!(spec.param, "proxy_country");
    assert_eq!(spec.case, GeoCase::Lower);
    assert_eq!(spec.format_value("DE"), "de");
}
