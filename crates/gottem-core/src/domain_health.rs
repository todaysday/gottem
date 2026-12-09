//! Durable per-host, per-route failure history without a database.
//!
//! The JSON state and its `.lock` marker must live on a persistent local
//! filesystem shared by every fetch process. A short OS lock covers only state
//! operations, never provider requests. Three consecutive eligible failures
//! block a pair by default; only an explicit reset removes a persisted block.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::DateTime;
use fs2::FileExt;
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 10_000;
const MAX_EVENTS: usize = 20_000;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const MARKER: &[u8] = b"gottem-domain-health-v1\n";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, thiserror::Error)]
#[error("domain state unavailable: {0}")]
pub struct DomainHealthError(&'static str);

impl DomainHealthError {
    pub fn code(&self) -> &'static str {
        "domain_state_error"
    }
}

#[derive(Debug, Clone)]
pub struct DomainHealth {
    state_path: PathBuf,
    threshold: u32,
}

/// Only dispatched outcomes relevant to this host/route pair belong here.
/// Credential, quota, configuration and user-cancellation failures are excluded
/// by the caller. Status is restricted to safe, documented aliases.
#[derive(Debug, Clone)]
pub struct DomainObservation {
    pub success: bool,
    pub status: String,
    pub http_status: Option<u16>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DomainHealthEntry {
    pub host: String,
    pub route: String,
    pub total_success: u64,
    pub total_failure: u64,
    pub consecutive_failures: u64,
    pub blocked: bool,
    pub last_status: String,
    pub last_http_status: Option<u16>,
    pub last_elapsed_ms: u64,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainHealthEvent {
    pub host: String,
    pub route: String,
    /// None means an explicit administrative reset.
    pub success: Option<bool>,
    pub status: String,
    pub http_status: Option<u16>,
    pub elapsed_ms: u64,
    pub at: String,
    pub consecutive_failures: u64,
    pub blocked: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DomainHealthCheck {
    pub blocked: bool,
    pub consecutive_failures: u64,
    pub failure_threshold: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DomainHealthStatus {
    pub schema_version: u32,
    pub threshold: u32,
    pub entries: Vec<DomainHealthEntry>,
    /// Most recent 20,000 observations/resets, oldest first.
    pub events: Vec<DomainHealthEvent>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema_version: u32,
    threshold: u32,
    entries: BTreeMap<String, DomainHealthEntry>,
    events: VecDeque<DomainHealthEvent>,
}

impl DomainHealth {
    /// Open or initialize durable state. An existing corrupt/missing state or
    /// mismatched threshold is an error; it never becomes an empty history.
    pub fn new(state_path: PathBuf, threshold: u32) -> Result<Self, DomainHealthError> {
        if threshold == 0 || state_path.file_name().is_none() {
            return Err(DomainHealthError("invalid path or failure threshold"));
        }
        let health = Self {
            state_path,
            threshold,
        };
        health.with_state(false, |_| Ok(()))?;
        Ok(health)
    }

    /// Check immediately before quota reservation. A successful check admits
    /// this request; another already admitted request may finish concurrently.
    pub fn check(&self, route: &str, host: &str) -> Result<DomainHealthCheck, DomainHealthError> {
        let host = normalize_host(host)?;
        validate_route(route)?;
        self.with_state(false, |state| {
            match state.entries.get(&entry_key(&host, route)) {
                Some(entry) => Ok(self.summary(entry)),
                None if state.entries.len() >= MAX_ENTRIES => Err(DomainHealthError(
                    "host/route history is full; explicit maintenance is required",
                )),
                None => Ok(DomainHealthCheck {
                    blocked: false,
                    consecutive_failures: 0,
                    failure_threshold: self.threshold,
                }),
            }
        })
    }

    pub fn record(
        &self,
        route: &str,
        host: &str,
        observation: DomainObservation,
    ) -> Result<DomainHealthEntry, DomainHealthError> {
        let host = normalize_host(host)?;
        validate_route(route)?;
        validate_outcome(Some(observation.success), &observation.status)?;
        validate_http_status(observation.http_status)?;
        let now = now_string()?;
        self.with_state(true, |state| {
            let key = entry_key(&host, route);
            if !state.entries.contains_key(&key) && state.entries.len() >= MAX_ENTRIES {
                return Err(DomainHealthError(
                    "host/route history is full; no entry was evicted",
                ));
            }
            let entry = state
                .entries
                .entry(key)
                .or_insert_with(|| DomainHealthEntry {
                    host: host.clone(),
                    route: route.into(),
                    total_success: 0,
                    total_failure: 0,
                    consecutive_failures: 0,
                    blocked: false,
                    last_status: "ok".into(),
                    last_http_status: None,
                    last_elapsed_ms: 0,
                    last_seen_at: now.clone(),
                });
            if observation.success {
                entry.total_success = entry
                    .total_success
                    .checked_add(1)
                    .ok_or(DomainHealthError("success counter overflow"))?;
                entry.consecutive_failures = 0;
                // An in-flight success must not reopen a previously blocked pair.
            } else {
                entry.total_failure = entry
                    .total_failure
                    .checked_add(1)
                    .ok_or(DomainHealthError("failure counter overflow"))?;
                entry.consecutive_failures = entry
                    .consecutive_failures
                    .checked_add(1)
                    .ok_or(DomainHealthError("failure streak overflow"))?;
                entry.blocked |= entry.consecutive_failures >= u64::from(self.threshold);
            }
            entry.last_status = observation.status;
            entry.last_http_status = observation.http_status;
            entry.last_elapsed_ms = observation.elapsed_ms;
            entry.last_seen_at = now;
            let entry = entry.clone();
            append_event(state, &entry, Some(observation.success));
            Ok(entry)
        })
    }

    pub fn status(&self) -> Result<DomainHealthStatus, DomainHealthError> {
        self.with_state(false, |state| {
            Ok(DomainHealthStatus {
                schema_version: SCHEMA_VERSION,
                threshold: self.threshold,
                entries: state.entries.values().cloned().collect(),
                events: state.events.iter().cloned().collect(),
            })
        })
    }

    /// Explicitly unblock matching pairs and reset their streak. Lifetime
    /// counters remain. None/None resets every pair; no wildcard syntax exists.
    /// Reset is journaled and does not silently repair a corrupt file.
    pub fn reset(
        &self,
        host: Option<&str>,
        route: Option<&str>,
    ) -> Result<usize, DomainHealthError> {
        let host = host.map(normalize_host).transpose()?;
        if let Some(route) = route {
            validate_route(route)?;
        }
        let now = now_string()?;
        self.with_state(true, |state| {
            let mut resets = Vec::new();
            for entry in state.entries.values_mut() {
                if host.as_ref().map_or(true, |host| *host == entry.host)
                    && route.map_or(true, |route| route == entry.route)
                {
                    entry.blocked = false;
                    entry.consecutive_failures = 0;
                    entry.last_status = "reset".into();
                    entry.last_http_status = None;
                    entry.last_elapsed_ms = 0;
                    entry.last_seen_at = now.clone();
                    resets.push(entry.clone());
                }
            }
            for entry in &resets {
                append_event(state, entry, None);
            }
            Ok(resets.len())
        })
    }

    pub fn summary(&self, entry: &DomainHealthEntry) -> DomainHealthCheck {
        DomainHealthCheck {
            blocked: entry.blocked,
            consecutive_failures: entry.consecutive_failures,
            failure_threshold: self.threshold,
        }
    }

    fn with_state<T>(
        &self,
        write: bool,
        action: impl FnOnce(&mut State) -> Result<T, DomainHealthError>,
    ) -> Result<T, DomainHealthError> {
        let parent = self
            .state_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|_| DomainHealthError("cannot create state directory"))?;
        let mut lock_name = self.state_path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        regular_or_missing(&lock_path)?;
        let mut options = private_options();
        options.read(true).write(true).create(true).truncate(false);
        let mut lock = options
            .open(lock_path)
            .map_err(|_| DomainHealthError("cannot open state lock"))?;
        let started = Instant::now();
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => break,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && started.elapsed() < LOCK_TIMEOUT =>
                {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(_) => return Err(DomainHealthError("cannot acquire state lock")),
            }
        }
        // The File releases its OS lock on every return. No provider work runs here.
        let mut marker = Vec::new();
        Read::by_ref(&mut lock)
            .take(MARKER.len() as u64 + 1)
            .read_to_end(&mut marker)
            .map_err(|_| DomainHealthError("cannot read state marker"))?;
        if !marker.is_empty() && marker != MARKER {
            return Err(DomainHealthError("invalid state marker"));
        }
        regular_or_missing(&self.state_path)?;
        let mut initialized = false;
        let mut state = match File::open(&self.state_path) {
            Ok(file) => {
                if marker.is_empty() {
                    return Err(DomainHealthError(
                        "existing state has no initialization marker",
                    ));
                }
                if file
                    .metadata()
                    .map_err(|_| DomainHealthError("cannot inspect state"))?
                    .len()
                    > MAX_FILE_BYTES
                {
                    return Err(DomainHealthError("state exceeds size limit"));
                }
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| DomainHealthError("cannot read state"))?;
                if bytes.len() as u64 > MAX_FILE_BYTES {
                    return Err(DomainHealthError("state exceeds size limit"));
                }
                let parsed: State = serde_json::from_slice(&bytes)
                    .map_err(|_| DomainHealthError("state is corrupt"))?;
                validate_state(&parsed, self.threshold)?;
                parsed
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && marker.is_empty() => {
                // Marker first: interrupted initialization cannot forget a block.
                lock.seek(SeekFrom::Start(0))
                    .and_then(|_| lock.write_all(MARKER))
                    .and_then(|_| lock.sync_all())
                    .map_err(|_| DomainHealthError("cannot persist state marker"))?;
                sync_directory(parent)?;
                initialized = true;
                State {
                    schema_version: SCHEMA_VERSION,
                    threshold: self.threshold,
                    entries: BTreeMap::new(),
                    events: VecDeque::new(),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(DomainHealthError("initialized state is missing"))
            }
            Err(_) => return Err(DomainHealthError("cannot open state")),
        };
        let result = action(&mut state);
        if initialized || (write && result.is_ok()) {
            self.save(parent, &state)?;
        }
        result
    }

    fn save(&self, parent: &Path, state: &State) -> Result<(), DomainHealthError> {
        validate_state(state, self.threshold)?;
        let bytes =
            serde_json::to_vec(state).map_err(|_| DomainHealthError("cannot serialize state"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(DomainHealthError("state exceeds size limit"));
        }
        let mut temp_name = self.state_path.as_os_str().to_os_string();
        temp_name.push(format!(
            ".tmp-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let temp_path = PathBuf::from(temp_name);
        let mut options = private_options();
        options.write(true).create_new(true);
        let mut file = options
            .open(&temp_path)
            .map_err(|_| DomainHealthError("cannot create temporary state"))?;
        let result = (|| {
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| DomainHealthError("cannot persist state"))?;
            fs::rename(&temp_path, &self.state_path)
                .map_err(|_| DomainHealthError("cannot replace state"))?;
            sync_directory(parent)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp_path);
        }
        result
    }
}

fn append_event(state: &mut State, entry: &DomainHealthEntry, success: Option<bool>) {
    while state.events.len() >= MAX_EVENTS {
        state.events.pop_front();
    }
    state.events.push_back(DomainHealthEvent {
        host: entry.host.clone(),
        route: entry.route.clone(),
        success,
        status: entry.last_status.clone(),
        http_status: entry.last_http_status,
        elapsed_ms: entry.last_elapsed_ms,
        at: entry.last_seen_at.clone(),
        consecutive_failures: entry.consecutive_failures,
        blocked: entry.blocked,
    });
}

fn normalize_host(host: &str) -> Result<String, DomainHealthError> {
    if host.is_empty() || host.len() > 253 || host != host.trim() {
        return Err(DomainHealthError("invalid hostname"));
    }
    let host = host.trim_end_matches('.');
    let parsed = url::Host::parse(host).map_err(|_| DomainHealthError("invalid hostname"))?;
    let normalized = parsed.to_string().to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.len() > 253
        || !normalized
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    {
        return Err(DomainHealthError("invalid hostname"));
    }
    if normalized.split('.').any(|label| {
        label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
    }) {
        return Err(DomainHealthError("invalid hostname"));
    }
    Ok(normalized)
}

fn validate_route(route: &str) -> Result<(), DomainHealthError> {
    if route.is_empty()
        || route.len() > 128
        || !route
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(DomainHealthError("invalid route identifier"));
    }
    Ok(())
}

fn entry_key(host: &str, route: &str) -> String {
    format!("{host}/{route}")
}

fn validate_outcome(success: Option<bool>, status: &str) -> Result<(), DomainHealthError> {
    if matches!(
        (success, status),
        (Some(true), "ok")
            | (None, "reset")
            | (
                Some(false),
                "timeout"
                    | "provider_error"
                    | "invalid_content"
                    | "access_denied"
                    | "domain_unsupported"
            )
    ) {
        Ok(())
    } else {
        Err(DomainHealthError("unsupported observation status"))
    }
}

fn validate_http_status(status: Option<u16>) -> Result<(), DomainHealthError> {
    if status.is_some_and(|status| !(100..=999).contains(&status)) {
        Err(DomainHealthError("invalid HTTP status"))
    } else {
        Ok(())
    }
}

fn validate_state(state: &State, threshold: u32) -> Result<(), DomainHealthError> {
    if state.schema_version != SCHEMA_VERSION || state.threshold != threshold || threshold == 0 {
        return Err(DomainHealthError(
            "state version or failure threshold does not match",
        ));
    }
    if state.entries.len() > MAX_ENTRIES || state.events.len() > MAX_EVENTS {
        return Err(DomainHealthError("history exceeds its limits"));
    }
    for (key, entry) in &state.entries {
        validate_route(&entry.route)?;
        if normalize_host(&entry.host)? != entry.host
            || *key != entry_key(&entry.host, &entry.route)
            || entry.consecutive_failures > entry.total_failure
            || (!entry.blocked && entry.consecutive_failures >= u64::from(threshold))
        {
            return Err(DomainHealthError(
                "state contains inconsistent counters or identifiers",
            ));
        }
        validate_outcome(
            match entry.last_status.as_str() {
                "ok" => Some(true),
                "reset" => None,
                _ => Some(false),
            },
            &entry.last_status,
        )?;
        validate_http_status(entry.last_http_status)?;
        DateTime::parse_from_rfc3339(&entry.last_seen_at)
            .map_err(|_| DomainHealthError("state timestamp is invalid"))?;
    }
    for event in &state.events {
        validate_route(&event.route)?;
        if normalize_host(&event.host)? != event.host {
            return Err(DomainHealthError("journal hostname is invalid"));
        }
        validate_outcome(event.success, &event.status)?;
        validate_http_status(event.http_status)?;
        DateTime::parse_from_rfc3339(&event.at)
            .map_err(|_| DomainHealthError("journal timestamp is invalid"))?;
    }
    Ok(())
}

fn now_string() -> Result<String, DomainHealthError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DomainHealthError("system clock is invalid"))?
        .as_secs();
    let seconds = i64::try_from(seconds)
        .map_err(|_| DomainHealthError("system clock is outside supported range"))?;
    DateTime::from_timestamp(seconds, 0)
        .map(|time| time.to_rfc3339())
        .ok_or(DomainHealthError("system clock is outside supported range"))
}

fn regular_or_missing(path: &Path) -> Result<(), DomainHealthError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(DomainHealthError("state path is not a regular file")),
    }
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn sync_directory(path: &Path) -> Result<(), DomainHealthError> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|_| DomainHealthError("cannot persist state directory"))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
