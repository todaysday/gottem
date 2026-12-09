use std::collections::{HashMap, HashSet};
use std::time::Duration;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::capabilities::Capabilities;

/// Output format the caller wants for a scraped page. Multi-format requests
/// supply a set; gottem-cloud's transform pipeline produces one byte payload
/// per requested format. Each variant maps 1:1 onto a
/// `spider_transformations::transformation::content::ReturnFormat` — the
/// same enum spider_service uses — so behavior matches the upstream
/// transform pipeline exactly.
///
/// Note: link extraction is **not** a format here, mirroring spider_service.
/// Use [`ScrapeRequest::return_links`] for that — it's a separate flag and
/// produces a separate `links` field on the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// GFM-flavoured markdown — `spider_transformations::ReturnFormat::Markdown`.
    Markdown,
    /// HTML source passthrough — `spider_transformations::ReturnFormat::Raw`.
    Html,
    /// Plain text from HTML — `spider_transformations::ReturnFormat::Html2Text`.
    Text,
    /// Base64-encoded PNG rendered from the HTML by a headless browser —
    /// `spider_transformations::ReturnFormat::Screenshot`. Source must be
    /// HTML; text-already payloads have nothing to render. Decode client-
    /// side with `atob` or `Buffer.from(b64, "base64")`.
    Screenshot,
}

#[derive(Debug, Clone)]
pub struct ScrapeRequest {
    pub url: Url,
    pub method: HttpMethod,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
    pub timeout: Option<Duration>,
    pub render_js: bool,
    pub render_wait_ms: Option<u32>,
    pub geo: Option<String>,
    /// Caps the orchestrator must guarantee. Routes whose own caps don't satisfy
    /// this set are skipped during ladder/race selection.
    pub required_caps: Capabilities,
    /// Free-form per-request hints passed through to adapters (e.g. chrome args).
    pub extra: HashMap<String, serde_json::Value>,
    /// Per-vendor passthrough options merged verbatim into the outbound vendor
    /// request body. Keyed by vendor (the route-id prefix, e.g. `"firecrawl"`);
    /// each value is a JSON object whose keys are layered over the route's
    /// rendered JSON body, letting callers set a vendor's native API options
    /// without a per-route template change. Only the bucket matching the route
    /// that actually runs is applied, so a vendor-specific option never leaks
    /// to a different vendor when the ladder fails over.
    pub provider_options: HashMap<String, serde_json::Value>,
    /// Per-request credential overrides keyed by env-var name (e.g.
    /// `"SPIDER_API_KEY" → "sk-..."`). When an adapter resolves an
    /// [`crate::AuthSpec`] env var or a `{{env:NAME}}` template, it consults
    /// this map first and only falls back to [`std::env::var`] if the name
    /// isn't present. This is how BYOK injects a user-supplied vendor key
    /// without mutating the process environment (which would leak across
    /// concurrent requests). Empty by default; populated by callers that
    /// thread per-request credentials in (e.g. gottem-cloud's BYOK path).
    pub credentials: HashMap<String, String>,
    /// Output formats the caller wants. Empty = "whatever the route returns
    /// natively" (legacy single-format behavior). Non-empty = gottem-cloud's
    /// transform pipeline produces one payload per format from the vendor
    /// response. See [`Format`].
    pub formats: HashSet<Format>,
    /// Populate the response's `links` field with absolute URLs scraped
    /// from the page's `<a href>` anchors. Mirrors spider_service's
    /// `return_page_links` flag — links live alongside the content
    /// payloads, not inside them.
    pub return_links: bool,
    /// Per-request vendor-spend ceiling in **milli-cents** (1 = $0.0001). The
    /// orchestrator funds a *fresh* [`crate::Budget`] of this size for each
    /// `fetch`/`fetch_hedge`/`fetch_race` call, so the ladder for this one
    /// request can spend up to this much across all tier attempts. `None`
    /// falls back to the orchestrator's configured default
    /// (`GOTTEM_BUDGET_MC`). This is per-request, not process-global —
    /// exhausting it fails only this request, never the next one.
    pub budget_mc: Option<u64>,
}

impl ScrapeRequest {
    pub fn get(url: Url) -> Self {
        Self {
            url,
            method: HttpMethod::Get,
            headers: Vec::new(),
            body: None,
            timeout: None,
            render_js: false,
            render_wait_ms: None,
            geo: None,
            required_caps: Capabilities::default(),
            extra: HashMap::new(),
            provider_options: HashMap::new(),
            credentials: HashMap::new(),
            formats: HashSet::new(),
            return_links: false,
            budget_mc: None,
        }
    }

    /// Builder-style: attach a set of requested output formats. The orchestrator
    /// passes this through unchanged; gottem-cloud's transform pipeline
    /// consumes it after the orchestrator returns.
    pub fn with_formats(mut self, formats: HashSet<Format>) -> Self {
        self.formats = formats;
        self
    }

    /// Builder-style: enable link extraction on the response. Spider_service-
    /// style: links sit beside the content payloads, not inside the format map.
    pub fn with_return_links(mut self, on: bool) -> Self {
        self.return_links = on;
        self
    }

    /// Look up an env-var name, preferring this request's [`credentials`]
    /// override over the process environment. Used by every adapter's auth
    /// resolver so BYOK keys scope to a single request.
    ///
    /// [`credentials`]: ScrapeRequest::credentials
    pub fn resolve_env(&self, name: &str) -> Option<String> {
        self.credentials
            .get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok())
            .or_else(|| {
                // Docker/Kubernetes secret files are optional, bounded and
                // never copied to configuration, diagnostics or ledger state.
                // An explicitly present (even empty) key above takes priority.
                let path = std::env::var(format!("{name}_FILE")).ok()?;
                read_credential_file(std::path::Path::new(&path))
            })
    }

    /// Builder-style: attach a credential override map. Consumes and returns
    /// `self` so it composes with the other `with_*` builders.
    pub fn with_credentials(mut self, creds: HashMap<String, String>) -> Self {
        self.credentials = creds;
        self
    }

    /// Builder-style: attach per-vendor passthrough options. See
    /// [`provider_options`](ScrapeRequest::provider_options).
    pub fn with_provider_options(mut self, opts: HashMap<String, serde_json::Value>) -> Self {
        self.provider_options = opts;
        self
    }

    pub fn with_required_caps(mut self, caps: Capabilities) -> Self {
        self.required_caps = caps;
        self
    }

    pub fn with_render_js(mut self, render: bool) -> Self {
        self.render_js = render;
        if render {
            self.required_caps.js = true;
        }
        self
    }
}

fn read_credential_file(path: &std::path::Path) -> Option<String> {
    use std::io::Read;

    // Inspect before opening: opening a FIFO for reading can block forever,
    // bypassing the asynchronous fetch deadline. Follow regular-file symlinks
    // because Docker/Kubernetes secret mounts commonly use them.
    let allowed = |metadata: &std::fs::Metadata| metadata.is_file() && metadata.len() <= 16_384;
    if !allowed(&std::fs::metadata(path).ok()?) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if !allowed(&file.metadata().ok()?) {
        return None;
    }
    let mut value = String::new();
    file.take(16_385).read_to_string(&mut value).ok()?;
    if value.len() > 16_384 {
        return None;
    }
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Patch,
    Head,
}

impl HttpMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Head => "HEAD",
        }
    }
}

#[cfg(test)]
mod credential_file_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "gottem-secret-test-{}-{nonce}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn secret_files_are_regular_bounded_and_nonempty_utf8() {
        let dir = Directory::new();
        let path = dir.0.join("credential");
        std::fs::write(&path, "  test-key\n").unwrap();
        assert_eq!(read_credential_file(&path).as_deref(), Some("test-key"));
        for invalid in [vec![b' '; 10], vec![0xff], vec![b'k'; 16_385]] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(read_credential_file(&path), None);
        }
        assert_eq!(read_credential_file(&dir.0), None);
        assert_eq!(read_credential_file(&dir.0.join("missing")), None);
        let mut request = ScrapeRequest::get(Url::parse("https://example.com/").unwrap());
        request
            .credentials
            .insert("GOTTEM_TEST_EXPLICIT_EMPTY".into(), String::new());
        assert_eq!(
            request.resolve_env("GOTTEM_TEST_EXPLICIT_EMPTY"),
            Some(String::new())
        );
    }

    #[cfg(unix)]
    #[test]
    fn mounted_regular_file_symlinks_work_and_fifo_is_rejected_without_opening() {
        let dir = Directory::new();
        let target = dir.0.join("target");
        let link = dir.0.join("credential");
        std::fs::write(&target, "test-key\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(read_credential_file(&link).as_deref(), Some("test-key"));
        let fifo = dir.0.join("fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read_credential_file(&fifo));
        });
        assert_eq!(receiver.recv_timeout(Duration::from_secs(1)).unwrap(), None);
    }
}
