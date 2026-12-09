//! Conservative, process-safe accounting for verified free provider quotas.
//!
//! Reservations are durable before dispatch and count as spent until a matching,
//! confirmed actual charge settles them. Dropping a receipt never refunds money.
//! Billing windows are explicit operator-confirmed intervals or verified UTC
//! schedules anchored to such an interval. No reset date is guessed from a
//! provider's name. One-off trials are never eligible for this mode.
//! Keep the state AND its `.lock` marker
//! on the same persistent, local filesystem shared by every caller of an account.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, NaiveDate};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

const SCALE: f64 = 1_000_000.0;
const MAX_VALUE: f64 = 1_000_000_000.0;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 256;
const MAX_ROUTES: usize = 2048;
const MAX_PENDING: usize = 4096;
const MAX_INTERVAL_SECONDS: i64 = 366 * 86_400;
const LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const MARKER: &[u8] = b"gottem-quota-ledger-v1\n";

fn version_one() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaConfig {
    #[serde(default = "version_one")]
    pub version: u32,
    /// Reserved for future non-free modes. It NEVER enables payment here.
    #[serde(default)]
    pub allow_paid: bool,
    #[serde(default)]
    pub route_order: Vec<String>,
    #[serde(default)]
    pub accounts: Vec<QuotaAccount>,
    #[serde(default)]
    pub routes: Vec<QuotaRoute>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QuotaKind {
    #[default]
    Unknown,
    FreeRecurring,
    Trial,
    Paid,
}

/// An operator-verified reset schedule. The original `period_start` fixes its
/// UTC time and, for monthly resets, its day of month. Short months clamp that
/// day without changing the original anchor for subsequent months.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResetPolicy {
    #[default]
    Manual,
    DailyUtc,
    MonthlyUtc,
    /// Fixed duration from the initial UTC period start/reset timestamps.
    FixedInterval,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaAccount {
    pub id: String,
    pub provider: String,
    pub product: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub kind: QuotaKind,
    #[serde(default)]
    pub unit: String,
    pub limit: Option<f64>,
    /// Confirmed available free balance when initializing this billing window.
    /// Ignored after initialization: editing this value cannot refund usage.
    pub initial_remaining: Option<f64>,
    #[serde(default)]
    pub hard_cap_verified: bool,
    pub verified_at: Option<String>,
    pub billing_timezone: Option<String>,
    pub period_start: Option<String>,
    pub reset_at: Option<String>,
    /// Automatic renewal is opt-in and requires a verified UTC schedule.
    #[serde(default)]
    pub reset_policy: ResetPolicy,
    /// Retained for configuration compatibility; never enables a one-off trial.
    #[serde(default)]
    pub trial_approved: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaRoute {
    pub id: String,
    pub account: String,
    #[serde(default)]
    pub enabled: bool,
    pub max_units: Option<f64>,
}

#[derive(Debug, thiserror::Error)]
pub enum QuotaError {
    #[error("quota route or account is not configured or enabled")]
    NotConfigured,
    #[error("free-only mode requires a verified recurring free plan; trials and paid plans are disabled")]
    PaidDisabled,
    #[error("free quota is exhausted for account {0}")]
    Exhausted(String),
    #[error("free quota account is already in use by another request")]
    AccountBusy,
    // Messages are deliberately controlled here: never expose file contents,
    // arbitrary TOML values, provider error bodies, or filesystem paths.
    #[error("quota state is unknown: {0}")]
    Unknown(&'static str),
    #[error("invalid quota configuration: {0}")]
    Config(&'static str),
}

impl QuotaError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::PaidDisabled => "paid_disabled",
            Self::Exhausted(_) => "quota_exhausted",
            Self::AccountBusy => "account_busy",
            Self::Unknown(_) | Self::Config(_) => "quota_unknown",
        }
    }
}

impl QuotaConfig {
    pub fn from_path(path: &Path) -> Result<Self, QuotaError> {
        // Inspect before open: opening a FIFO read-only can wait forever and
        // bypass the caller's fetch deadline. Mounted regular-file symlinks
        // are allowed for configuration; state files remain stricter.
        let metadata =
            fs::metadata(path).map_err(|_| QuotaError::Config("cannot inspect quota file"))?;
        if !metadata.is_file() {
            return Err(QuotaError::Config(
                "quota configuration must be a regular file",
            ));
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(QuotaError::Config("quota file exceeds size limit"));
        }
        let mut file =
            File::open(path).map_err(|_| QuotaError::Config("cannot read quota file"))?;
        if file
            .metadata()
            .map_err(|_| QuotaError::Config("cannot inspect quota file"))?
            .len()
            > MAX_FILE_BYTES
        {
            return Err(QuotaError::Config("quota file exceeds size limit"));
        }
        let mut text = String::new();
        Read::by_ref(&mut file)
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|_| QuotaError::Config("quota file is not readable UTF-8"))?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(QuotaError::Config("quota file exceeds size limit"));
        }
        Self::from_toml(&text)
    }

    pub fn from_toml(text: &str) -> Result<Self, QuotaError> {
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err(QuotaError::Config("quota file exceeds size limit"));
        }
        let config: Self = toml::from_str(text)
            .map_err(|_| QuotaError::Config("invalid TOML or unsupported fields"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn route(&self, id: &str) -> Option<&QuotaRoute> {
        self.routes.iter().find(|route| route.id == id)
    }

    pub fn account(&self, id: &str) -> Option<&QuotaAccount> {
        self.accounts.iter().find(|account| account.id == id)
    }

    fn validate(&self) -> Result<(), QuotaError> {
        if self.version != 1 {
            return Err(QuotaError::Config("unsupported version"));
        }
        if self.accounts.len() > MAX_ACCOUNTS
            || self.routes.len() > MAX_ROUTES
            || self.route_order.len() > MAX_ROUTES
        {
            return Err(QuotaError::Config("too many accounts or routes"));
        }
        let mut ids = BTreeSet::new();
        for account in &self.accounts {
            if !identifier(&account.id)
                || !identifier(&account.provider)
                || !identifier(&account.product)
            {
                return Err(QuotaError::Config(
                    "invalid account, provider, or product identifier",
                ));
            }
            if !ids.insert(&account.id) {
                return Err(QuotaError::Config("duplicate account identifier"));
            }
            if !account.unit.is_empty() && !identifier(&account.unit) {
                return Err(QuotaError::Config("invalid quota unit"));
            }
            for value in [account.limit, account.initial_remaining]
                .into_iter()
                .flatten()
            {
                fixed(value, false)?;
            }
            for value in [
                &account.period_start,
                &account.reset_at,
                &account.verified_at,
            ]
            .into_iter()
            .flatten()
            {
                timestamp(value)?;
            }
            if let Some(zone) = &account.billing_timezone {
                if zone.is_empty()
                    || zone.len() > 100
                    || !zone
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/_-+:".contains(&b))
                {
                    return Err(QuotaError::Config("invalid billing timezone label"));
                }
            }
            reset_schedule(account)?;
        }
        let mut route_ids = BTreeSet::new();
        for route in &self.routes {
            if !identifier(&route.id) || !identifier(&route.account) {
                return Err(QuotaError::Config("invalid route or account identifier"));
            }
            if !route_ids.insert(&route.id) {
                return Err(QuotaError::Config("duplicate route identifier"));
            }
            if !ids.contains(&route.account) {
                return Err(QuotaError::Config("route references an unknown account"));
            }
            if let Some(value) = route.max_units {
                fixed(value, true)?;
            }
        }
        let mut ordered = BTreeSet::new();
        for id in &self.route_order {
            if !route_ids.contains(id) || !ordered.insert(id) {
                return Err(QuotaError::Config(
                    "route order contains an unknown or duplicate route",
                ));
            }
        }
        Ok(())
    }
}

/// Receipt issued only after the reservation has reached durable storage.
#[derive(Debug, Clone)]
pub struct Reservation {
    pub route: String,
    pub account: String,
    pub provider: String,
    pub unit: String,
    pub reserved: f64,
    pub remaining: f64,
    pub reset_at: Option<String>,
    id: u64,
    period_start: i64,
    reserved_micros: u64,
}

#[derive(Debug, Clone)]
pub struct ActualUsage {
    pub amount: f64,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaUsage {
    pub account: String,
    pub provider: String,
    /// Actual charge if confirmed; otherwise the full conservative reservation.
    pub amount: f64,
    pub unit: String,
    pub confirmed: bool,
    pub reserved: f64,
    pub remaining: f64,
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaStatus {
    pub account: String,
    pub provider: String,
    pub product: String,
    pub unit: String,
    pub status: String,
    pub limit: Option<f64>,
    pub spent_or_reserved: Option<f64>,
    pub remaining: Option<f64>,
    pub pending_reservations: usize,
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QuotaLedger {
    config: QuotaConfig,
    state_path: PathBuf,
}

/// Nonblocking process-wide exclusivity for one configured account. Hold this
/// guard from before reservation through dispatch and settlement. Dropping the
/// guard explicitly unlocks it; process exit also closes its descriptor. The
/// lease path must not be removed.
#[derive(Debug)]
pub struct AccountLease {
    _file: File,
}

impl Drop for AccountLease {
    fn drop(&mut self) {
        // A concurrent fork can temporarily inherit this open file description
        // before exec closes it. Closing only our descriptor would leave flock
        // held until that copy closes, falsely reporting a completed attempt as
        // busy. Explicit unlock ends the lease when this guard ends instead.
        let _ = FileExt::unlock(&self._file);
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerState {
    version: u32,
    next_receipt: u64,
    last_seen_at: i64,
    accounts: BTreeMap<String, AccountState>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountState {
    provider: String,
    product: String,
    unit: String,
    kind: QuotaKind,
    limit_micros: u64,
    spent_micros: u64,
    period_start: i64,
    reset_at: Option<i64>,
    /// Persisted to prevent config edits from changing an automatic schedule.
    /// Old ledgers without this field retain the manual-window behavior.
    #[serde(default)]
    schedule: Option<ResetSchedule>,
    /// Compact tombstone for receipts retired from definitively ended windows.
    /// Their late responses may be acknowledged but can never refund credits.
    #[serde(default)]
    retired_before: i64,
    #[serde(default)]
    retired_receipt_max: u64,
    blocked: bool,
    pending: BTreeMap<u64, Pending>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    route: String,
    reserved_micros: u64,
    period_start: i64,
}

struct Window {
    start: i64,
    reset: Option<i64>,
    limit: u64,
    remaining: u64,
    schedule: Option<ResetSchedule>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ResetSchedule {
    policy: ResetPolicy,
    anchor: i64,
    #[serde(default)]
    interval_seconds: Option<i64>,
}

impl QuotaLedger {
    /// Construct a handle without sending requests. Ledger files are created on
    /// the first eligible reservation/status operation, under an OS file lock.
    pub fn new(config: QuotaConfig, state_path: PathBuf) -> Result<Self, QuotaError> {
        config.validate()?;
        if state_path.file_name().is_none() {
            return Err(QuotaError::Config("state path must name a file"));
        }
        Ok(Self { config, state_path })
    }

    pub fn config(&self) -> &QuotaConfig {
        &self.config
    }

    /// Try once to acquire an account lease. A busy account is skipped without
    /// reserving quota or waiting for another caller. Every route variant that
    /// shares an account and durable state path shares this same lease.
    pub fn try_account_lease(&self, route_id: &str) -> Result<AccountLease, QuotaError> {
        let route = self
            .config
            .route(route_id)
            .filter(|route| route.enabled)
            .ok_or(QuotaError::NotConfigured)?;
        let account = self
            .config
            .account(&route.account)
            .ok_or(QuotaError::NotConfigured)?;
        account_window(account, unix_now()?)?;
        let maximum = fixed(
            route
                .max_units
                .ok_or(QuotaError::Unknown("attempt cost ceiling is unverified"))?,
            true,
        )?;
        if maximum == 0 {
            return Err(QuotaError::Unknown("attempt cost ceiling must be positive"));
        }
        let parent = self
            .state_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|_| QuotaError::Unknown("cannot create account lease directory"))?;
        let mut name = self.state_path.as_os_str().to_os_string();
        // Account identifiers contain no path separators. A prefix/suffix also
        // makes even an identifier such as '..' an ordinary filename component.
        name.push(format!(".account-{}.lease", account.id));
        let path = PathBuf::from(name);
        reject_symlink(&path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .map_err(|_| QuotaError::Unknown("cannot open account lease"))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(AccountLease { _file: file }),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                Err(QuotaError::AccountBusy)
            }
            Err(_) => Err(QuotaError::Unknown("cannot acquire account lease")),
        }
    }

    pub fn reserve(&self, route_id: &str) -> Result<Reservation, QuotaError> {
        self.reserve_at(route_id, unix_now()?)
    }

    fn reserve_at(&self, route_id: &str, now: i64) -> Result<Reservation, QuotaError> {
        let route = self
            .config
            .route(route_id)
            .filter(|r| r.enabled)
            .ok_or(QuotaError::NotConfigured)?;
        let account = self
            .config
            .account(&route.account)
            .ok_or(QuotaError::NotConfigured)?;
        let maximum = fixed(
            route
                .max_units
                .ok_or(QuotaError::Unknown("attempt cost ceiling is unverified"))?,
            true,
        )?;
        if maximum == 0 {
            return Err(QuotaError::Unknown("attempt cost ceiling must be positive"));
        }
        // Perform all cheap policy checks before even creating a ledger.
        account_window(account, now)?;
        self.with_state(now, |state| {
            let now = state.last_seen_at;
            let window = account_window(account, now)?;
            ensure_account(state, account, &window)?;
            let total_pending: usize = state.accounts.values().map(|a| a.pending.len()).sum();
            if total_pending >= MAX_PENDING {
                return Err(QuotaError::Unknown(
                    "too many unresolved reservations; reconcile the account",
                ));
            }
            let receipt = state.next_receipt;
            state.next_receipt = receipt
                .checked_add(1)
                .ok_or(QuotaError::Unknown("receipt counter is exhausted"))?;
            let pool = state
                .accounts
                .get_mut(&account.id)
                .ok_or(QuotaError::Unknown("account state is missing"))?;
            if pool.blocked {
                return Err(QuotaError::Unknown("account requires reconciliation"));
            }
            if maximum > pool.limit_micros.saturating_sub(pool.spent_micros) {
                return Err(QuotaError::Exhausted(account.id.clone()));
            }
            pool.spent_micros = pool
                .spent_micros
                .checked_add(maximum)
                .ok_or(QuotaError::Unknown("quota counter overflow"))?;
            pool.pending.insert(
                receipt,
                Pending {
                    route: route.id.clone(),
                    reserved_micros: maximum,
                    period_start: window.start,
                },
            );
            Ok(Reservation {
                route: route.id.clone(),
                account: account.id.clone(),
                provider: account.provider.clone(),
                unit: account.unit.clone(),
                reserved: units(maximum),
                remaining: units(pool.limit_micros.saturating_sub(pool.spent_micros)),
                reset_at: pool.reset_at.and_then(format_timestamp),
                id: receipt,
                period_start: window.start,
                reserved_micros: maximum,
            })
        })
    }

    /// Settle a dispatch. `None` means its billing is unknown: the full reserve
    /// remains charged. Invalid/mismatched usage blocks this account persistently.
    /// Calling this twice with one receipt can never refund twice.
    pub fn settle(
        &self,
        receipt: &Reservation,
        actual: Option<ActualUsage>,
    ) -> Result<QuotaUsage, QuotaError> {
        self.settle_at(receipt, actual, unix_now()?)
    }

    fn settle_at(
        &self,
        receipt: &Reservation,
        actual: Option<ActualUsage>,
        now: i64,
    ) -> Result<QuotaUsage, QuotaError> {
        self.with_state(now, |state| {
            let pool = state
                .accounts
                .get_mut(&receipt.account)
                .ok_or(QuotaError::Unknown("reservation account is missing"))?;
            if pool.provider != receipt.provider
                || pool.unit != receipt.unit
                || receipt.id == 0
                || receipt.id >= state.next_receipt
                || receipt.period_start < 0
                || receipt.reserved_micros == 0
                || receipt.reserved_micros > (MAX_VALUE * SCALE) as u64
                || !identifier(&receipt.route)
            {
                return Err(QuotaError::Unknown("reservation does not match ledger"));
            }
            let retired = match pool.pending.get(&receipt.id) {
                Some(pending)
                    if pending.route == receipt.route
                        && pending.period_start == receipt.period_start
                        && pending.reserved_micros == receipt.reserved_micros =>
                {
                    false
                }
                Some(_) => return Err(QuotaError::Unknown("reservation does not match ledger")),
                None if receipt.id <= pool.retired_receipt_max
                    && receipt.period_start < pool.retired_before =>
                {
                    true
                }
                None => {
                    return Err(QuotaError::Unknown(
                        "reservation was already settled or is unknown",
                    ))
                }
            };
            let mut charged = receipt.reserved_micros;
            let mut confirmed = false;
            let mut invalid = false;
            if let Some(actual) = actual {
                match fixed(actual.amount, true) {
                    Ok(value) if actual.unit == pool.unit && value <= receipt.reserved_micros => {
                        if !retired {
                            charged = value;
                            confirmed = true;
                        }
                    }
                    _ => invalid = true,
                }
            }
            pool.pending.remove(&receipt.id);
            if invalid {
                pool.blocked = true;
                // Persist this state even though an error is returned.
                return Err(QuotaError::Unknown(
                    "reported usage exceeds its ceiling or has invalid units; reconcile account",
                ));
            }
            // A request finishing across a window transition cannot refund the
            // new period. Retired receipts retain their whole conservative
            // charge even if repeated; invalid late usage still blocks above.
            if confirmed && pool.period_start == receipt.period_start {
                pool.spent_micros = pool
                    .spent_micros
                    .checked_sub(receipt.reserved_micros - charged)
                    .ok_or(QuotaError::Unknown("quota counter is inconsistent"))?;
            }
            Ok(QuotaUsage {
                account: receipt.account.clone(),
                provider: receipt.provider.clone(),
                amount: units(charged),
                unit: receipt.unit.clone(),
                confirmed,
                reserved: units(receipt.reserved_micros),
                remaining: units(pool.limit_micros.saturating_sub(pool.spent_micros)),
                reset_at: pool.reset_at.and_then(format_timestamp),
            })
        })
    }

    /// Conservatively disable an account when the provider reports exhausted or
    /// unknown balance. Automatic renewals do not clear this uncertainty; an
    /// explicitly verified later manual window is required for reconciliation.
    pub fn mark_unknown(&self, account_id: &str) -> Result<(), QuotaError> {
        self.with_state(unix_now()?, |state| {
            let pool = state
                .accounts
                .get_mut(account_id)
                .ok_or(QuotaError::NotConfigured)?;
            pool.blocked = true;
            Ok(())
        })
    }

    pub fn status(&self) -> Result<Vec<QuotaStatus>, QuotaError> {
        self.status_at(unix_now()?)
    }

    fn status_at(&self, now: i64) -> Result<Vec<QuotaStatus>, QuotaError> {
        self.with_state(now, |state| {
            let mut result = Vec::with_capacity(self.config.accounts.len());
            for account in &self.config.accounts {
                let eligibility = account_window(account, state.last_seen_at)
                    .and_then(|window| ensure_account(state, account, &window));
                let pool = state.accounts.get(&account.id);
                let status = match eligibility {
                    Err(error) => error.code(),
                    Ok(()) if pool.is_some_and(|p| p.blocked) => "quota_unknown",
                    Ok(()) if pool.is_some_and(|p| p.spent_micros >= p.limit_micros) => {
                        "quota_exhausted"
                    }
                    Ok(()) => "available",
                };
                result.push(QuotaStatus {
                    account: account.id.clone(),
                    provider: account.provider.clone(),
                    product: account.product.clone(),
                    unit: account.unit.clone(),
                    status: status.into(),
                    limit: pool.map(|p| units(p.limit_micros)),
                    spent_or_reserved: pool.map(|p| units(p.spent_micros)),
                    remaining: pool
                        .filter(|p| !p.blocked && matches!(status, "available" | "quota_exhausted"))
                        .map(|p| units(p.limit_micros.saturating_sub(p.spent_micros))),
                    pending_reservations: pool.map_or(0, |p| p.pending.len()),
                    reset_at: pool
                        .and_then(|p| p.reset_at)
                        .and_then(format_timestamp)
                        .or_else(|| account.reset_at.clone()),
                });
            }
            Ok(result)
        })
    }

    fn with_state<T>(
        &self,
        now: i64,
        action: impl FnOnce(&mut LedgerState) -> Result<T, QuotaError>,
    ) -> Result<T, QuotaError> {
        let parent = self
            .state_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|_| QuotaError::Unknown("cannot create state directory"))?;
        let mut lock_name = self.state_path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        reject_symlink(&lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut lock = options
            .open(&lock_path)
            .map_err(|_| QuotaError::Unknown("cannot open ledger lock"))?;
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
                Err(_) => return Err(QuotaError::Unknown("cannot acquire ledger lock")),
            }
        }
        // The locked File is dropped on every return, releasing the OS lock.
        let mut marker = Vec::new();
        Read::by_ref(&mut lock)
            .take(MARKER.len() as u64 + 1)
            .read_to_end(&mut marker)
            .map_err(|_| QuotaError::Unknown("cannot read ledger marker"))?;
        if !marker.is_empty() && marker != MARKER {
            return Err(QuotaError::Unknown("invalid ledger marker"));
        }
        reject_symlink(&self.state_path)?;
        let mut state = match File::open(&self.state_path) {
            Ok(file) => {
                if marker.is_empty() {
                    return Err(QuotaError::Unknown(
                        "existing ledger has no initialization marker",
                    ));
                }
                if file
                    .metadata()
                    .map_err(|_| QuotaError::Unknown("cannot inspect ledger"))?
                    .len()
                    > MAX_FILE_BYTES
                {
                    return Err(QuotaError::Unknown("ledger exceeds size limit"));
                }
                let mut bytes = Vec::new();
                file.take(MAX_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| QuotaError::Unknown("cannot read ledger"))?;
                if bytes.len() as u64 > MAX_FILE_BYTES {
                    return Err(QuotaError::Unknown("ledger exceeds size limit"));
                }
                let parsed: LedgerState = serde_json::from_slice(&bytes)
                    .map_err(|_| QuotaError::Unknown("ledger is corrupt"))?;
                validate_state(&parsed)?;
                parsed
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && marker.is_empty() => {
                // Marker FIRST. A crash while initializing causes a missing-ledger
                // error next time, never a fresh credit balance.
                lock.seek(SeekFrom::Start(0))
                    .and_then(|_| lock.write_all(MARKER))
                    .and_then(|_| lock.sync_all())
                    .map_err(|_| QuotaError::Unknown("cannot persist ledger marker"))?;
                sync_directory(parent)?;
                LedgerState {
                    version: 1,
                    next_receipt: 1,
                    last_seen_at: now,
                    accounts: BTreeMap::new(),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(QuotaError::Unknown("initialized ledger is missing"))
            }
            Err(_) => return Err(QuotaError::Unknown("cannot open ledger")),
        };
        state.last_seen_at = state.last_seen_at.max(now);
        retire_expired_receipts(&mut state);
        let result = action(&mut state);
        // Persist even on failure: blocking an account or lowering a limit is a
        // safety decision that must survive the process returning an error.
        self.persist(parent, &state)?;
        result
    }

    fn persist(&self, parent: &Path, state: &LedgerState) -> Result<(), QuotaError> {
        validate_state(state)?;
        let bytes =
            serde_json::to_vec(state).map_err(|_| QuotaError::Unknown("cannot encode ledger"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(QuotaError::Unknown("ledger exceeds size limit"));
        }
        let mut temp_name = self.state_path.as_os_str().to_os_string();
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = PathBuf::from(temp_name);
        // An old temp file is uncommitted state. Never read it as available quota.
        if temp.exists() {
            reject_symlink(&temp)?;
            fs::remove_file(&temp)
                .map_err(|_| QuotaError::Unknown("cannot remove stale ledger temporary file"))?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|_| QuotaError::Unknown("cannot create ledger temporary file"))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| QuotaError::Unknown("cannot persist ledger"))?;
        drop(file);
        fs::rename(&temp, &self.state_path)
            .map_err(|_| QuotaError::Unknown("cannot commit ledger"))?;
        sync_directory(parent)
    }
}

fn reset_schedule(account: &QuotaAccount) -> Result<Option<ResetSchedule>, QuotaError> {
    if account.reset_policy == ResetPolicy::Manual {
        return Ok(None);
    }
    if !matches!(account.billing_timezone.as_deref(), Some("UTC" | "Etc/UTC")) {
        return Err(QuotaError::Config(
            "automatic reset requires a verified UTC billing timezone",
        ));
    }
    let anchor = utc_timestamp(account.period_start.as_deref().ok_or(QuotaError::Config(
        "automatic reset requires an initial period start",
    ))?)?;
    let reset = utc_timestamp(account.reset_at.as_deref().ok_or(QuotaError::Config(
        "automatic reset requires the initial reset time",
    ))?)?;
    let interval_seconds = if account.reset_policy == ResetPolicy::FixedInterval {
        let interval = reset
            .checked_sub(anchor)
            .ok_or(QuotaError::Config("fixed reset interval overflow"))?;
        if !(1..=MAX_INTERVAL_SECONDS).contains(&interval) {
            return Err(QuotaError::Config(
                "fixed reset interval must be between one second and 366 days",
            ));
        }
        Some(interval)
    } else {
        None
    };
    let schedule = ResetSchedule {
        policy: account.reset_policy,
        anchor,
        interval_seconds,
    };
    if schedule.boundary(1)? != reset {
        return Err(QuotaError::Config(
            "initial billing window does not match the reset schedule",
        ));
    }
    Ok(Some(schedule))
}

impl ResetSchedule {
    fn fixed_seconds(self) -> Result<Option<i64>, QuotaError> {
        match (self.policy, self.interval_seconds) {
            (ResetPolicy::FixedInterval, Some(seconds))
                if (1..=MAX_INTERVAL_SECONDS).contains(&seconds) =>
            {
                Ok(Some(seconds))
            }
            (ResetPolicy::FixedInterval, _) => {
                Err(QuotaError::Config("fixed reset interval is invalid"))
            }
            (ResetPolicy::DailyUtc, None) => Ok(Some(86_400)),
            (_, None) => Ok(None),
            _ => Err(QuotaError::Config("unexpected fixed reset interval")),
        }
    }

    /// Compute every boundary from the original anchor, never from a previously
    /// clamped date. This keeps January 31 -> February 28 -> March 31.
    fn boundary(self, index: i64) -> Result<i64, QuotaError> {
        if self.anchor < 0 || index < 0 {
            return Err(QuotaError::Config(
                "reset schedule is outside the supported date range",
            ));
        }
        let anchor = DateTime::from_timestamp(self.anchor, 0).ok_or(QuotaError::Config(
            "reset anchor is outside the supported date range",
        ))?;
        let fixed_seconds = self.fixed_seconds()?;
        let result = match self.policy {
            ResetPolicy::Manual => {
                return Err(QuotaError::Config(
                    "manual policy has no automatic schedule",
                ))
            }
            ResetPolicy::DailyUtc | ResetPolicy::FixedInterval => self
                .anchor
                .checked_add(
                    index
                        .checked_mul(
                            fixed_seconds
                                .ok_or(QuotaError::Config("fixed reset interval is missing"))?,
                        )
                        .ok_or(QuotaError::Config("fixed reset date overflow"))?,
                )
                .ok_or(QuotaError::Config("fixed reset date overflow"))?,
            ResetPolicy::MonthlyUtc => {
                let month_index = i64::from(anchor.year())
                    .checked_mul(12)
                    .and_then(|year| year.checked_add(i64::from(anchor.month0())))
                    .and_then(|month| month.checked_add(index))
                    .ok_or(QuotaError::Config("monthly reset date overflow"))?;
                let year = i32::try_from(month_index.div_euclid(12))
                    .map_err(|_| QuotaError::Config("monthly reset date overflow"))?;
                let month = (month_index.rem_euclid(12) + 1) as u32;
                let date = (1..=anchor.day())
                    .rev()
                    .find_map(|day| NaiveDate::from_ymd_opt(year, month, day))
                    .ok_or(QuotaError::Config(
                        "monthly reset date is outside the supported range",
                    ))?;
                date.and_time(anchor.time()).and_utc().timestamp()
            }
        };
        DateTime::from_timestamp(result, 0).ok_or(QuotaError::Config(
            "reset date is outside the supported range",
        ))?;
        Ok(result)
    }

    fn window_at(self, now: i64) -> Result<(i64, i64), QuotaError> {
        if self.anchor < 0 {
            return Err(QuotaError::Config(
                "reset anchor is outside the supported date range",
            ));
        }
        if now < self.anchor {
            return Err(QuotaError::Unknown("billing schedule has not started"));
        }
        let fixed_seconds = self.fixed_seconds()?;
        let index = match self.policy {
            ResetPolicy::Manual => {
                return Err(QuotaError::Config(
                    "manual policy has no automatic schedule",
                ))
            }
            ResetPolicy::DailyUtc | ResetPolicy::FixedInterval => {
                (now - self.anchor)
                    / fixed_seconds.ok_or(QuotaError::Config("fixed reset interval is missing"))?
            }
            ResetPolicy::MonthlyUtc => {
                let current = DateTime::from_timestamp(now, 0).ok_or(QuotaError::Config(
                    "current date is outside the supported range",
                ))?;
                let anchor = DateTime::from_timestamp(self.anchor, 0).ok_or(QuotaError::Config(
                    "reset anchor is outside the supported range",
                ))?;
                let mut index = (i64::from(current.year()) - i64::from(anchor.year())) * 12
                    + i64::from(current.month0())
                    - i64::from(anchor.month0());
                if self.boundary(index)? > now {
                    index -= 1;
                }
                index
            }
        };
        Ok((
            self.boundary(index)?,
            self.boundary(
                index
                    .checked_add(1)
                    .ok_or(QuotaError::Config("reset index overflow"))?,
            )?,
        ))
    }
}

fn account_window(account: &QuotaAccount, now: i64) -> Result<Window, QuotaError> {
    if !account.enabled {
        return Err(QuotaError::NotConfigured);
    }
    if account.kind != QuotaKind::FreeRecurring {
        return Err(QuotaError::PaidDisabled);
    }
    if !account.hard_cap_verified {
        return Err(QuotaError::Unknown(
            "provider hard cap or zero paid overage is unverified",
        ));
    }
    if account.unit.is_empty() || account.billing_timezone.is_none() {
        return Err(QuotaError::Unknown(
            "quota unit or billing timezone is unverified",
        ));
    }
    let initial_start = timestamp(
        account
            .period_start
            .as_deref()
            .ok_or(QuotaError::Unknown("billing window is unverified"))?,
    )?;
    let initial_reset = timestamp(
        account
            .reset_at
            .as_deref()
            .ok_or(QuotaError::Unknown("recurring quota reset is unverified"))?,
    )?;
    if initial_reset <= initial_start {
        return Err(QuotaError::Config("reset must follow period start"));
    }
    let schedule = reset_schedule(account)?;
    let (start, reset) = match schedule {
        Some(schedule) => schedule.window_at(now)?,
        None => {
            if now < initial_start || now >= initial_reset {
                return Err(QuotaError::Unknown(
                    "billing window is not current; verify a new period",
                ));
            }
            (initial_start, initial_reset)
        }
    };
    let verified = timestamp(
        account
            .verified_at
            .as_deref()
            .ok_or(QuotaError::Unknown("free balance is unverified"))?,
    )?;
    if verified < initial_start || verified >= initial_reset || verified > now {
        return Err(QuotaError::Unknown(
            "balance verification is outside the initial billing window",
        ));
    }
    let limit = fixed(
        account
            .limit
            .ok_or(QuotaError::Unknown("free quota limit is unverified"))?,
        false,
    )?;
    let mut remaining = fixed(
        account
            .initial_remaining
            .ok_or(QuotaError::Unknown("current free balance is unverified"))?,
        false,
    )?;
    if remaining > limit {
        return Err(QuotaError::Config("available balance exceeds its limit"));
    }
    // A verified recurring hard cap replenishes at each explicitly configured
    // boundary. Initial remaining is a snapshot of the first period only.
    if start != initial_start {
        remaining = limit;
    }
    Ok(Window {
        start,
        reset: Some(reset),
        limit,
        remaining,
        schedule,
    })
}

fn ensure_account(
    state: &mut LedgerState,
    account: &QuotaAccount,
    window: &Window,
) -> Result<(), QuotaError> {
    if let Some(pool) = state.accounts.get_mut(&account.id) {
        if pool.provider != account.provider
            || pool.product != account.product
            || pool.unit != account.unit
            || pool.kind != account.kind
        {
            return Err(QuotaError::Unknown(
                "account identity or quota unit changed",
            ));
        }
        if pool.schedule != window.schedule {
            let enabling_on_same_window = pool.schedule.is_none()
                && window.schedule.is_some()
                && pool.period_start == window.start
                && pool.reset_at == window.reset;
            let explicit_manual_reconciliation = pool.schedule.is_some()
                && window.schedule.is_none()
                && pool.reset_at.is_some_and(|end| window.start >= end);
            if !enabling_on_same_window && !explicit_manual_reconciliation {
                return Err(QuotaError::Unknown(
                    "automatic reset schedule changed; verify a manual billing window",
                ));
            }
        }
        if window.start != pool.period_start {
            if pool.kind != QuotaKind::FreeRecurring
                || pool.reset_at.map_or(true, |end| window.start < end)
            {
                return Err(QuotaError::Unknown(
                    "overlapping or backward billing reset is forbidden",
                ));
            }
            pool.period_start = window.start;
            pool.reset_at = window.reset;
            pool.limit_micros = window.limit;
            pool.spent_micros = window.limit - window.remaining;
            // Schedule arithmetic cannot reconcile unknown billing or a cost
            // ceiling violation. Only a newly verified manual window can.
            if window.schedule.is_none() {
                pool.blocked = false;
            }
            // Keep in-flight receipts so old settlements cannot refund this window.
        } else {
            if pool.reset_at != window.reset {
                return Err(QuotaError::Unknown("billing reset changed within a period"));
            }
            // Lowering a limit takes effect; increasing or reseeding it never
            // silently restores consumed credits in an already tracked period.
            pool.limit_micros = pool.limit_micros.min(window.limit);
        }
        pool.schedule = window.schedule;
    } else {
        if state.accounts.len() >= MAX_ACCOUNTS {
            return Err(QuotaError::Unknown("ledger account limit reached"));
        }
        state.accounts.insert(
            account.id.clone(),
            AccountState {
                provider: account.provider.clone(),
                product: account.product.clone(),
                unit: account.unit.clone(),
                kind: account.kind,
                limit_micros: window.limit,
                spent_micros: window.limit - window.remaining,
                period_start: window.start,
                reset_at: window.reset,
                schedule: window.schedule,
                retired_before: 0,
                retired_receipt_max: 0,
                blocked: false,
                pending: BTreeMap::new(),
            },
        );
    }
    Ok(())
}

/// Reclaim obsolete receipt records across *all* persisted accounts, including
/// disabled or removed ones. This never grants credits or clears a block. Only
/// a known period end may retire its own current receipts; older windows have
/// already ended before the currently persisted start.
fn retire_expired_receipts(state: &mut LedgerState) {
    for pool in state.accounts.values_mut() {
        let cutoff = pool
            .reset_at
            .filter(|end| *end <= state.last_seen_at)
            .unwrap_or(pool.period_start);
        let mut retired_max = pool.retired_receipt_max;
        let mut retired_any = false;
        pool.pending.retain(|id, pending| {
            if pending.period_start < cutoff {
                retired_max = retired_max.max(*id);
                retired_any = true;
                false
            } else {
                true
            }
        });
        if retired_any {
            pool.retired_before = pool.retired_before.max(cutoff);
            pool.retired_receipt_max = retired_max;
        }
    }
}

fn validate_state(state: &LedgerState) -> Result<(), QuotaError> {
    if state.version != 1
        || state.next_receipt == 0
        || state.accounts.len() > MAX_ACCOUNTS
        || state.last_seen_at < 0
    {
        return Err(QuotaError::Unknown("ledger has invalid structure"));
    }
    let mut pending_count = 0usize;
    let mut receipt_ids = BTreeSet::new();
    for (id, account) in &state.accounts {
        if !identifier(id)
            || !identifier(&account.provider)
            || !identifier(&account.product)
            || !identifier(&account.unit)
            || account.period_start < 0
            || account.limit_micros > (MAX_VALUE * SCALE) as u64
            || account.spent_micros > (MAX_VALUE * SCALE) as u64
            || account
                .reset_at
                .is_some_and(|end| end <= account.period_start)
        {
            return Err(QuotaError::Unknown("ledger account is invalid"));
        }
        if account.retired_before < 0
            || account.retired_before > account.reset_at.unwrap_or(account.period_start)
            || account.retired_receipt_max >= state.next_receipt
            || (account.retired_receipt_max == 0) != (account.retired_before == 0)
        {
            return Err(QuotaError::Unknown(
                "ledger retired-receipt marker is invalid",
            ));
        }
        if let Some(schedule) = account.schedule {
            let (start, reset) = schedule
                .window_at(account.period_start)
                .map_err(|_| QuotaError::Unknown("ledger reset schedule is invalid"))?;
            if account.kind != QuotaKind::FreeRecurring
                || start != account.period_start
                || Some(reset) != account.reset_at
            {
                return Err(QuotaError::Unknown(
                    "ledger window does not match its reset schedule",
                ));
            }
        }
        let mut current_pending = 0u64;
        for (id, pending) in &account.pending {
            pending_count += 1;
            if *id == 0
                || *id >= state.next_receipt
                || *id <= account.retired_receipt_max
                || !receipt_ids.insert(*id)
                || !identifier(&pending.route)
                || pending.period_start > account.period_start
                || pending.reserved_micros == 0
                || pending.reserved_micros > (MAX_VALUE * SCALE) as u64
            {
                return Err(QuotaError::Unknown("ledger reservation is invalid"));
            }
            if pending.period_start == account.period_start {
                current_pending = current_pending
                    .checked_add(pending.reserved_micros)
                    .ok_or(QuotaError::Unknown("ledger reservation overflow"))?;
            }
        }
        if current_pending > account.spent_micros {
            return Err(QuotaError::Unknown(
                "ledger reservation exceeds recorded spending",
            ));
        }
    }
    if pending_count > MAX_PENDING {
        return Err(QuotaError::Unknown(
            "ledger has too many unresolved reservations",
        ));
    }
    Ok(())
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn fixed(value: f64, round_up: bool) -> Result<u64, QuotaError> {
    if !value.is_finite() || value < 0.0 || value > MAX_VALUE {
        return Err(QuotaError::Config(
            "quota numbers must be finite and nonnegative within supported range",
        ));
    }
    let scaled = value * SCALE;
    Ok(if round_up {
        scaled.ceil()
    } else {
        scaled.floor()
    } as u64)
}

fn units(value: u64) -> f64 {
    value as f64 / SCALE
}

fn timestamp(value: &str) -> Result<i64, QuotaError> {
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|_| QuotaError::Config("dates must include an explicit RFC3339 UTC offset"))?;
    if parsed.timestamp_subsec_nanos() != 0 {
        return Err(QuotaError::Config(
            "billing timestamps must have whole-second precision",
        ));
    }
    let timestamp = parsed.timestamp();
    if timestamp < 0 {
        return Err(QuotaError::Config("dates must not precede the Unix epoch"));
    }
    Ok(timestamp)
}

fn utc_timestamp(value: &str) -> Result<i64, QuotaError> {
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|_| QuotaError::Config("dates must include an explicit RFC3339 UTC offset"))?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(QuotaError::Config(
            "automatic reset timestamps must use UTC",
        ));
    }
    timestamp(value)
}

fn format_timestamp(value: i64) -> Option<String> {
    DateTime::from_timestamp(value, 0).map(|v| v.to_rfc3339())
}

fn unix_now() -> Result<i64, QuotaError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .map_err(|_| QuotaError::Unknown("system clock is invalid"))
}

fn reject_symlink(path: &Path) -> Result<(), QuotaError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(QuotaError::Unknown("ledger files must be regular files"))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(QuotaError::Unknown("cannot inspect ledger file")),
    }
}

fn sync_directory(path: &Path) -> Result<(), QuotaError> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|file| file.sync_all())
            .map_err(|_| QuotaError::Unknown("cannot persist ledger directory"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SERIAL: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);
    impl TempDirectory {
        fn new() -> Self {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "gottem-quota-test-{}-{}-{}",
                std::process::id(),
                suffix,
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn state(&self) -> PathBuf {
            self.0.join("quota-state.json")
        }
    }
    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn config() -> QuotaConfig {
        QuotaConfig::from_toml(
            r#"
version = 1
route_order = ["test.basic", "test.js"]
[[accounts]]
id = "test-main"
provider = "test"
product = "web-api"
enabled = true
kind = "free_recurring"
unit = "credits"
limit = 100.0
initial_remaining = 100.0
hard_cap_verified = true
verified_at = "2020-01-01T00:00:00Z"
billing_timezone = "UTC"
period_start = "2020-01-01T00:00:00Z"
reset_at = "2099-01-01T00:00:00Z"
[[routes]]
id = "test.basic"
account = "test-main"
enabled = true
max_units = 30.0
[[routes]]
id = "test.js"
account = "test-main"
enabled = true
max_units = 60.0
"#,
        )
        .unwrap()
    }

    fn new_ledger(dir: &TempDirectory) -> QuotaLedger {
        QuotaLedger::new(config(), dir.state()).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn fifo_quota_config_and_state_are_rejected_without_blocking() {
        let dir = TempDirectory::new();
        let path = dir.0.join("configuration.fifo");
        assert!(Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(QuotaConfig::from_path(&path).is_err());
        });
        assert!(receiver.recv_timeout(Duration::from_secs(1)).unwrap());

        assert!(Command::new("mkfifo")
            .arg(dir.state())
            .status()
            .unwrap()
            .success());
        let started = Instant::now();
        assert_eq!(
            new_ledger(&dir).reserve("test.basic").unwrap_err().code(),
            "quota_unknown"
        );
        assert!(started.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn account_lease_is_nonblocking_and_shared_by_all_account_routes() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        let mut other = cfg.accounts[0].clone();
        other.id = "other-main".into();
        other.provider = "other".into();
        cfg.accounts.push(other);
        cfg.routes.push(QuotaRoute {
            id: "other.basic".into(),
            account: "other-main".into(),
            enabled: true,
            max_units: Some(1.0),
        });
        let first = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        let second = QuotaLedger::new(cfg, dir.state()).unwrap();
        let held = first.try_account_lease("test.basic").unwrap();
        let started = Instant::now();
        assert_eq!(
            second.try_account_lease("test.js").unwrap_err().code(),
            "account_busy"
        );
        assert!(started.elapsed() < Duration::from_millis(250));
        assert!(
            !dir.state().exists(),
            "a lease must not reserve or seed quota"
        );
        let independent = second.try_account_lease("other.basic").unwrap();
        drop(independent);
        drop(held);
        assert!(second.try_account_lease("test.js").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn dropping_account_lease_unlocks_even_if_a_descriptor_copy_is_still_open() {
        let dir = TempDirectory::new();
        let ledger = new_ledger(&dir);
        let held = ledger.try_account_lease("test.basic").unwrap();
        // A descriptor copied by a concurrent fork has the same flock lifetime
        // as try_clone: closing only the original cannot release that lock.
        let inherited = held._file.try_clone().unwrap();
        assert_eq!(
            ledger.try_account_lease("test.js").unwrap_err().code(),
            "account_busy"
        );
        drop(held);
        let reacquired = ledger
            .try_account_lease("test.js")
            .expect("dropping the guard must unlock before descriptor copies close");
        // A stale inherited descriptor closing later must not unlock the new
        // owner's separately opened file description.
        drop(inherited);
        assert_eq!(
            ledger.try_account_lease("test.basic").unwrap_err().code(),
            "account_busy"
        );
        drop(reacquired);
        assert!(ledger.try_account_lease("test.basic").is_ok());
    }

    #[test]
    fn account_lease_excludes_other_processes_and_is_released_on_process_exit() {
        let dir = TempDirectory::new();
        let ledger = new_ledger(&dir);
        let held = ledger.try_account_lease("test.basic").unwrap();
        let worker = |busy: bool| {
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "quota::tests::account_lease_subprocess_worker",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("GOTTEM_QUOTA_LEASE_TEST_STATE", dir.state())
                .env(
                    "GOTTEM_QUOTA_LEASE_EXPECT_BUSY",
                    if busy { "1" } else { "0" },
                )
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
        };
        assert!(worker(true).success());
        drop(held);
        assert!(worker(false).success());
        assert!(ledger.try_account_lease("test.js").is_ok());
    }

    #[test]
    fn account_lease_subprocess_worker() {
        let Some(path) = std::env::var_os("GOTTEM_QUOTA_LEASE_TEST_STATE") else {
            return;
        };
        let ledger = QuotaLedger::new(config(), PathBuf::from(path)).unwrap();
        if std::env::var("GOTTEM_QUOTA_LEASE_EXPECT_BUSY").unwrap() == "1" {
            assert_eq!(
                ledger.try_account_lease("test.js").unwrap_err().code(),
                "account_busy"
            );
        } else {
            let _held = ledger.try_account_lease("test.basic").unwrap();
            // Exit without running Rust destructors, as after an abrupt worker
            // termination. The OS must release its account lock independently.
            std::process::exit(0);
        }
    }

    #[test]
    fn expired_orphans_in_dormant_accounts_do_not_fill_the_global_pending_cap() {
        for remove_account in [false, true] {
            let dir = TempDirectory::new();
            let mut old_config = scheduled_config(
                ResetPolicy::Manual,
                "2026-12-08T00:00:00Z",
                "2026-12-09T00:00:00Z",
            );
            old_config.accounts[0].limit = Some(10_000.0);
            old_config.accounts[0].initial_remaining = Some(10_000.0);
            old_config.routes[0].max_units = Some(1.0);
            let old = QuotaLedger::new(old_config.clone(), dir.state()).unwrap();
            let now = timestamp("2026-12-08T00:00:00Z").unwrap();
            let receipt = old.reserve_at("test.basic", now).unwrap();
            // Simulate a fully populated, internally consistent backlog of
            // crash-lost receipt handles without thousands of redundant fsyncs.
            old.with_state(now, |state| {
                let pool = state.accounts.get_mut("test-main").unwrap();
                for id in 2..=MAX_PENDING as u64 {
                    pool.pending.insert(
                        id,
                        Pending {
                            route: "test.basic".into(),
                            reserved_micros: 1_000_000,
                            period_start: now,
                        },
                    );
                }
                pool.spent_micros = MAX_PENDING as u64 * 1_000_000;
                state.next_receipt = MAX_PENDING as u64 + 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(
                old.reserve_at("test.basic", now).unwrap_err().code(),
                "quota_unknown"
            );

            let mut current = config();
            current.accounts[0].id = "other-main".into();
            current.accounts[0].provider = "other".into();
            current.routes.truncate(1);
            current.routes[0].id = "other.basic".into();
            current.routes[0].account = "other-main".into();
            current.route_order = vec!["other.basic".into()];
            if !remove_account {
                old_config.accounts[0].enabled = false;
                current.accounts.push(old_config.accounts[0].clone());
            }
            let current = QuotaLedger::new(current, dir.state()).unwrap();
            let later = timestamp("2026-12-09T00:00:00Z").unwrap();
            assert_eq!(
                current.reserve_at("other.basic", later).unwrap().remaining,
                70.0
            );
            let late = current
                .settle_at(
                    &receipt,
                    Some(ActualUsage {
                        amount: 0.0,
                        unit: "credits".into(),
                    }),
                    later,
                )
                .unwrap();
            assert!(!late.confirmed);
            assert_eq!(
                late.amount, 1.0,
                "retired receipts retain their conservative charge"
            );
            // Repeating a stale settlement also cannot restore any credits.
            let again = current
                .settle_at(
                    &receipt,
                    Some(ActualUsage {
                        amount: 0.0,
                        unit: "credits".into(),
                    }),
                    later,
                )
                .unwrap();
            assert_eq!(again.remaining, late.remaining);
            assert!(current
                .settle_at(
                    &receipt,
                    Some(ActualUsage {
                        amount: 2.0,
                        unit: "credits".into()
                    }),
                    later
                )
                .is_err());
            current
                .with_state(later, |state| {
                    let dormant = &state.accounts["test-main"];
                    assert!(dormant.pending.is_empty());
                    assert_eq!(dormant.spent_micros, MAX_PENDING as u64 * 1_000_000);
                    assert!(
                        dormant.blocked,
                        "invalid late usage must still block the account"
                    );
                    assert_eq!(state.accounts["other-main"].spent_micros, 30_000_000);
                    Ok(())
                })
                .unwrap();
        }
    }

    fn scheduled_config(policy: ResetPolicy, start: &str, reset: &str) -> QuotaConfig {
        let mut cfg = config();
        cfg.accounts[0].reset_policy = policy;
        cfg.accounts[0].period_start = Some(start.into());
        cfg.accounts[0].reset_at = Some(reset.into());
        cfg.accounts[0].verified_at = Some(start.into());
        cfg
    }

    #[test]
    fn daily_schedule_renews_exactly_at_the_verified_utc_time() {
        let dir = TempDirectory::new();
        let cfg = scheduled_config(
            ResetPolicy::DailyUtc,
            "2026-12-08T09:17:03Z",
            "2026-12-09T09:17:03Z",
        );
        let ledger = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        let old = ledger
            .reserve_at("test.js", timestamp("2026-12-08T09:17:03Z").unwrap())
            .unwrap();
        ledger
            .reserve_at("test.basic", timestamp("2026-12-09T09:17:02Z").unwrap())
            .unwrap();
        assert_eq!(
            ledger
                .reserve_at("test.basic", timestamp("2026-12-09T09:17:02Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_exhausted"
        );
        let renewed = ledger
            .reserve_at("test.basic", timestamp("2026-12-09T09:17:03Z").unwrap())
            .unwrap();
        assert_eq!(renewed.remaining, 70.0);
        assert_eq!(
            renewed.reset_at.as_deref(),
            Some("2026-12-10T09:17:03+00:00")
        );
        let late = ledger
            .settle_at(
                &old,
                Some(ActualUsage {
                    amount: 1.0,
                    unit: "credits".into(),
                }),
                timestamp("2026-12-09T09:18:00Z").unwrap(),
            )
            .unwrap();
        assert_eq!(
            late.remaining, 70.0,
            "old receipts must not refund the new daily window"
        );
        let restarted = QuotaLedger::new(cfg, dir.state()).unwrap();
        let last = restarted
            .reserve_at("test.js", timestamp("2026-12-09T09:18:01Z").unwrap())
            .unwrap();
        assert_eq!(last.remaining, 10.0);
    }

    #[test]
    fn fixed_interval_renews_at_its_anchor_and_skips_elapsed_intervals() {
        let dir = TempDirectory::new();
        let cfg = scheduled_config(
            ResetPolicy::FixedInterval,
            "2026-12-09T12:00:17Z",
            "2026-12-09T12:01:17Z",
        );
        let ledger = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        let old = ledger
            .reserve_at("test.js", timestamp("2026-12-09T12:00:17Z").unwrap())
            .unwrap();
        ledger
            .reserve_at("test.basic", timestamp("2026-12-09T12:01:16Z").unwrap())
            .unwrap();
        assert_eq!(
            ledger
                .reserve_at("test.basic", timestamp("2026-12-09T12:01:16Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_exhausted"
        );
        let current = ledger
            .reserve_at("test.basic", timestamp("2026-12-09T12:01:17Z").unwrap())
            .unwrap();
        assert_eq!(current.remaining, 70.0);
        assert_eq!(
            current.reset_at.as_deref(),
            Some("2026-12-09T12:02:17+00:00")
        );
        let after_pause = timestamp("2026-12-10T12:01:17Z").unwrap();
        let restarted = QuotaLedger::new(cfg, dir.state()).unwrap();
        let current = restarted.reserve_at("test.js", after_pause).unwrap();
        assert_eq!(current.remaining, 40.0);
        assert_eq!(
            current.reset_at.as_deref(),
            Some("2026-12-10T12:02:17+00:00")
        );
        assert_eq!(
            restarted
                .settle_at(
                    &old,
                    Some(ActualUsage {
                        amount: 0.0,
                        unit: "credits".into()
                    }),
                    after_pause
                )
                .unwrap()
                .remaining,
            40.0
        );
    }

    #[test]
    fn fixed_interval_is_bounded_and_cannot_be_edited_to_refill() {
        let dir = TempDirectory::new();
        for reset in [
            "2026-12-09T12:00:17Z",
            "2026-12-09T12:00:16Z",
            "2027-12-11T12:00:17Z",
        ] {
            let cfg = scheduled_config(ResetPolicy::FixedInterval, "2026-12-09T12:00:17Z", reset);
            assert!(QuotaLedger::new(cfg, dir.state()).is_err());
        }
        let cfg = scheduled_config(
            ResetPolicy::FixedInterval,
            "2026-12-09T12:00:17Z",
            "2026-12-09T12:01:17Z",
        );
        let now = timestamp("2026-12-09T12:00:18Z").unwrap();
        QuotaLedger::new(cfg.clone(), dir.state())
            .unwrap()
            .reserve_at("test.js", now)
            .unwrap();
        let mut edited = cfg;
        edited.accounts[0].reset_at = Some("2026-12-09T12:00:18Z".into());
        let edited = QuotaLedger::new(edited, dir.state()).unwrap();
        assert_eq!(
            edited.reserve_at("test.basic", now).unwrap_err().code(),
            "quota_unknown"
        );
    }

    #[test]
    fn monthly_schedule_clamps_short_months_without_anchor_drift() {
        for (start, reset, expected) in [
            (
                "2027-01-31T12:34:56Z",
                "2027-02-28T12:34:56Z",
                [
                    "2027-02-28T12:34:56Z",
                    "2027-03-31T12:34:56Z",
                    "2027-04-30T12:34:56Z",
                    "2027-05-31T12:34:56Z",
                ],
            ),
            (
                "2028-01-31T12:34:56Z",
                "2028-02-29T12:34:56Z",
                [
                    "2028-02-29T12:34:56Z",
                    "2028-03-31T12:34:56Z",
                    "2028-04-30T12:34:56Z",
                    "2028-05-31T12:34:56Z",
                ],
            ),
        ] {
            let cfg = scheduled_config(ResetPolicy::MonthlyUtc, start, reset);
            let schedule = reset_schedule(&cfg.accounts[0]).unwrap().unwrap();
            let mut previous = timestamp(start).unwrap();
            for (index, expected) in expected.into_iter().enumerate() {
                let boundary = timestamp(expected).unwrap();
                assert_eq!(schedule.boundary(index as i64 + 1).unwrap(), boundary);
                assert_eq!(
                    schedule.window_at(boundary - 1).unwrap(),
                    (previous, boundary)
                );
                assert_eq!(schedule.window_at(boundary).unwrap().0, boundary);
                previous = boundary;
            }
        }
    }

    #[test]
    fn monthly_ledger_skips_elapsed_periods_and_restarts_without_refilling_twice() {
        let dir = TempDirectory::new();
        let mut cfg = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2020-01-31T12:34:56Z",
            "2020-02-29T12:34:56Z",
        );
        cfg.accounts[0].initial_remaining = Some(30.0);
        let ledger = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        let first = ledger
            .reserve_at("test.basic", timestamp("2020-02-01T00:00:00Z").unwrap())
            .unwrap();
        assert_eq!(first.remaining, 0.0);
        let after_pause = timestamp("2032-03-31T12:34:56Z").unwrap();
        let current = ledger.reserve_at("test.basic", after_pause).unwrap();
        assert_eq!(current.remaining, 70.0);
        assert_eq!(
            current.reset_at.as_deref(),
            Some("2032-04-30T12:34:56+00:00")
        );
        let restarted = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            restarted
                .reserve_at("test.js", after_pause)
                .unwrap()
                .remaining,
            10.0
        );
        assert_eq!(
            restarted
                .settle_at(
                    &first,
                    Some(ActualUsage {
                        amount: 0.0,
                        unit: "credits".into()
                    }),
                    after_pause
                )
                .unwrap()
                .remaining,
            10.0
        );
        assert_eq!(
            restarted
                .reserve_at("test.basic", after_pause)
                .unwrap_err()
                .code(),
            "quota_exhausted"
        );
    }

    #[test]
    fn old_initial_balance_does_not_seed_a_later_verified_automatic_period() {
        let dir = TempDirectory::new();
        let mut cfg = scheduled_config(
            ResetPolicy::DailyUtc,
            "2026-12-01T08:00:00Z",
            "2026-12-02T08:00:00Z",
        );
        cfg.accounts[0].initial_remaining = Some(1.0);
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        let current = ledger
            .reserve_at("test.basic", timestamp("2026-12-09T08:00:00Z").unwrap())
            .unwrap();
        assert_eq!(current.remaining, 70.0);
        assert_eq!(
            current.reset_at.as_deref(),
            Some("2026-12-10T08:00:00+00:00")
        );
    }

    #[test]
    fn automatic_reset_requires_exact_initial_schedule_and_utc() {
        let cfg = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2027-01-31T12:34:56Z",
            "2027-02-28T12:34:56Z",
        );
        for (timezone, start, reset) in [
            (
                "America/New_York",
                "2027-01-31T12:34:56Z",
                "2027-02-28T12:34:56Z",
            ),
            (
                "UTC",
                "2027-01-31T12:34:56+08:00",
                "2027-02-28T12:34:56+08:00",
            ),
            ("UTC", "2027-01-31T12:34:56Z", "2027-03-01T12:34:56Z"),
            ("UTC", "2027-01-31T12:34:56Z", "2027-02-28T00:00:00Z"),
        ] {
            let mut bad = cfg.clone();
            bad.accounts[0].billing_timezone = Some(timezone.into());
            bad.accounts[0].period_start = Some(start.into());
            bad.accounts[0].reset_at = Some(reset.into());
            assert!(matches!(
                QuotaLedger::new(bad, PathBuf::from("unused.json")),
                Err(QuotaError::Config(_))
            ));
        }
        let mut bad = scheduled_config(
            ResetPolicy::DailyUtc,
            "2027-01-01T00:00:00Z",
            "2027-01-03T00:00:00Z",
        );
        assert!(QuotaLedger::new(bad.clone(), PathBuf::from("unused.json")).is_err());
        bad.accounts[0].reset_at = None;
        assert!(QuotaLedger::new(bad, PathBuf::from("unused.json")).is_err());
        assert_eq!(config().accounts[0].reset_policy, ResetPolicy::Manual);
    }

    #[test]
    fn automatic_schedule_and_balance_edits_cannot_refill_an_active_period() {
        let dir = TempDirectory::new();
        let cfg = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2026-12-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
        );
        let now = timestamp("2026-12-15T00:00:00Z").unwrap();
        let ledger = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        ledger.reserve_at("test.js", now).unwrap();
        let mut bigger = cfg.clone();
        bigger.accounts[0].limit = Some(1000.0);
        bigger.accounts[0].initial_remaining = Some(1000.0);
        let edited = QuotaLedger::new(bigger, dir.state()).unwrap();
        assert_eq!(edited.status_at(now).unwrap()[0].remaining, Some(40.0));
        assert_eq!(
            edited.reserve_at("test.js", now).unwrap_err().code(),
            "quota_exhausted"
        );
        let shifted = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2026-12-02T00:00:00Z",
            "2027-01-02T00:00:00Z",
        );
        let shifted = QuotaLedger::new(shifted, dir.state()).unwrap();
        assert_eq!(
            shifted.reserve_at("test.basic", now).unwrap_err().code(),
            "quota_unknown"
        );
        // A future, nonoverlapping replacement is also an unverified schedule
        // edit; only the pinned monthly boundaries may replenish automatically.
        let future = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2027-01-02T00:00:00Z",
            "2027-02-02T00:00:00Z",
        );
        let future = QuotaLedger::new(future, dir.state()).unwrap();
        assert_eq!(
            future
                .reserve_at("test.basic", timestamp("2027-01-02T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_unknown"
        );
    }

    #[test]
    fn enabling_auto_on_existing_manual_window_preserves_spending() {
        let dir = TempDirectory::new();
        let auto = scheduled_config(
            ResetPolicy::MonthlyUtc,
            "2026-12-01T00:00:00Z",
            "2027-01-01T00:00:00Z",
        );
        let mut manual = auto.clone();
        manual.accounts[0].reset_policy = ResetPolicy::Manual;
        let now = timestamp("2026-12-15T00:00:00Z").unwrap();
        QuotaLedger::new(manual, dir.state())
            .unwrap()
            .reserve_at("test.js", now)
            .unwrap();
        let ledger = QuotaLedger::new(auto, dir.state()).unwrap();
        assert_eq!(ledger.status_at(now).unwrap()[0].remaining, Some(40.0));
        assert_eq!(
            ledger.reserve_at("test.basic", now).unwrap().remaining,
            10.0
        );
        assert_eq!(
            ledger
                .reserve_at("test.basic", timestamp("2027-01-01T00:00:00Z").unwrap())
                .unwrap()
                .remaining,
            70.0
        );
    }

    #[test]
    fn clock_rollback_cannot_rewind_an_automatic_window() {
        let dir = TempDirectory::new();
        let cfg = scheduled_config(
            ResetPolicy::DailyUtc,
            "2026-12-08T00:00:00Z",
            "2026-12-09T00:00:00Z",
        );
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        ledger
            .reserve_at("test.js", timestamp("2026-12-09T00:00:00Z").unwrap())
            .unwrap();
        let second = ledger
            .reserve_at("test.basic", timestamp("2026-12-08T00:00:00Z").unwrap())
            .unwrap();
        assert_eq!(second.remaining, 10.0);
        assert_eq!(
            second.reset_at.as_deref(),
            Some("2026-12-10T00:00:00+00:00")
        );
        assert_eq!(
            ledger
                .reserve_at("test.basic", timestamp("2026-12-09T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_exhausted"
        );
    }

    #[test]
    fn auto_renewal_cannot_clear_unknown_usage_but_manual_verification_can() {
        let dir = TempDirectory::new();
        let cfg = scheduled_config(
            ResetPolicy::DailyUtc,
            "2026-12-08T00:00:00Z",
            "2026-12-09T00:00:00Z",
        );
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        let now = timestamp("2026-12-08T00:00:00Z").unwrap();
        let receipt = ledger.reserve_at("test.basic", now).unwrap();
        assert!(ledger
            .settle_at(
                &receipt,
                Some(ActualUsage {
                    amount: 31.0,
                    unit: "credits".into()
                }),
                now
            )
            .is_err());
        let next = timestamp("2026-12-09T00:00:00Z").unwrap();
        assert_eq!(
            ledger.reserve_at("test.basic", next).unwrap_err().code(),
            "quota_unknown"
        );
        assert_eq!(ledger.status_at(next).unwrap()[0].remaining, None);
        let manual = scheduled_config(
            ResetPolicy::Manual,
            "2026-12-10T00:00:00Z",
            "2026-12-11T00:00:00Z",
        );
        let reconciled = QuotaLedger::new(manual, dir.state()).unwrap();
        assert_eq!(
            reconciled
                .reserve_at("test.basic", timestamp("2026-12-10T00:00:00Z").unwrap())
                .unwrap()
                .remaining,
            70.0
        );
    }

    #[test]
    fn automatic_reset_does_not_enable_trials_paid_or_unverified_hard_caps() {
        for kind in [QuotaKind::Trial, QuotaKind::Paid, QuotaKind::Unknown] {
            let dir = TempDirectory::new();
            let mut cfg = scheduled_config(
                ResetPolicy::DailyUtc,
                "2026-12-08T00:00:00Z",
                "2026-12-09T00:00:00Z",
            );
            cfg.accounts[0].kind = kind;
            cfg.accounts[0].trial_approved = true;
            cfg.allow_paid = true;
            let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
            assert_eq!(
                ledger
                    .reserve_at("test.basic", timestamp("2026-12-10T00:00:00Z").unwrap())
                    .unwrap_err()
                    .code(),
                "paid_disabled"
            );
            assert!(!dir.state().exists());
        }
        let dir = TempDirectory::new();
        let mut cfg = scheduled_config(
            ResetPolicy::DailyUtc,
            "2026-12-08T00:00:00Z",
            "2026-12-09T00:00:00Z",
        );
        cfg.accounts[0].hard_cap_verified = false;
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            ledger
                .reserve_at("test.basic", timestamp("2026-12-10T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_unknown"
        );
        assert!(!dir.state().exists());
    }

    #[test]
    fn routes_share_a_pool_and_only_confirmed_usage_refunds() {
        let dir = TempDirectory::new();
        let ledger = new_ledger(&dir);
        let basic = ledger.reserve("test.basic").unwrap();
        let js = ledger.reserve("test.js").unwrap();
        assert_eq!(js.remaining, 10.0);
        assert!(matches!(
            ledger.reserve("test.basic"),
            Err(QuotaError::Exhausted(_))
        ));
        let usage = ledger
            .settle(
                &basic,
                Some(ActualUsage {
                    amount: 10.0,
                    unit: "credits".into(),
                }),
            )
            .unwrap();
        assert!(usage.confirmed);
        assert_eq!(usage.remaining, 30.0);
        let usage = ledger.settle(&js, None).unwrap();
        assert!(!usage.confirmed);
        assert_eq!(usage.amount, 60.0);
        assert_eq!(usage.remaining, 30.0);
        assert_eq!(ledger.reserve("test.basic").unwrap().remaining, 0.0);
        assert_eq!(ledger.status().unwrap()[0].status, "quota_exhausted");
        assert!(ledger
            .settle(
                &basic,
                Some(ActualUsage {
                    amount: 0.0,
                    unit: "credits".into()
                })
            )
            .is_err());
        assert_eq!(ledger.status().unwrap()[0].remaining, Some(0.0));
    }

    #[test]
    fn incomplete_policy_is_rejected_before_state_is_created() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        cfg.accounts[0].hard_cap_verified = false;
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "quota_unknown"
        );
        assert!(!dir.state().exists());
        let mut cfg = config();
        cfg.accounts[0].enabled = false;
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "not_configured"
        );
        assert!(!dir.state().exists());
        let mut cfg = config();
        cfg.routes[0].max_units = None;
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "quota_unknown"
        );
        assert!(!dir.state().exists());
        assert_eq!(
            ledger.reserve("missing").unwrap_err().code(),
            "not_configured"
        );
    }

    #[test]
    fn paid_flag_never_enables_a_paid_account_in_free_mode() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        cfg.allow_paid = true;
        cfg.accounts[0].kind = QuotaKind::Paid;
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "paid_disabled"
        );
        assert!(!dir.state().exists());
    }

    #[test]
    fn reservations_survive_restart_and_dropping_a_receipt() {
        let dir = TempDirectory::new();
        {
            let ledger = new_ledger(&dir);
            let _crashed = ledger.reserve("test.js").unwrap();
        }
        let restarted = new_ledger(&dir);
        assert_eq!(restarted.status().unwrap()[0].spent_or_reserved, Some(60.0));
        assert!(matches!(
            restarted.reserve("test.js"),
            Err(QuotaError::Exhausted(_))
        ));
        assert_eq!(restarted.reserve("test.basic").unwrap().remaining, 10.0);
    }

    #[test]
    fn invalid_or_excess_actual_usage_persistently_blocks_the_account() {
        for (amount, unit) in [
            (31.0, "credits"),
            (1.0, "dollars"),
            (f64::NAN, "credits"),
            (-1.0, "credits"),
        ] {
            let dir = TempDirectory::new();
            let ledger = new_ledger(&dir);
            let receipt = ledger.reserve("test.basic").unwrap();
            assert_eq!(
                ledger
                    .settle(
                        &receipt,
                        Some(ActualUsage {
                            amount,
                            unit: unit.into()
                        })
                    )
                    .unwrap_err()
                    .code(),
                "quota_unknown"
            );
            let restarted = new_ledger(&dir);
            assert_eq!(
                restarted.reserve("test.basic").unwrap_err().code(),
                "quota_unknown"
            );
            assert_eq!(restarted.status().unwrap()[0].remaining, None);
        }
    }

    #[test]
    fn corrupt_or_missing_initialized_state_never_replenishes_quota() {
        for replacement in [Some("{"), Some(r#"{"version":1}"#), None] {
            let dir = TempDirectory::new();
            let ledger = new_ledger(&dir);
            ledger.reserve("test.basic").unwrap();
            match replacement {
                Some(bytes) => fs::write(dir.state(), bytes).unwrap(),
                None => fs::remove_file(dir.state()).unwrap(),
            }
            assert_eq!(
                ledger.reserve("test.basic").unwrap_err().code(),
                "quota_unknown"
            );
            if let Some(expected) = replacement {
                assert_eq!(fs::read_to_string(dir.state()).unwrap(), expected);
            }
        }
    }

    #[test]
    fn deleting_only_the_marker_is_also_fail_closed() {
        let dir = TempDirectory::new();
        let ledger = new_ledger(&dir);
        ledger.reserve("test.basic").unwrap();
        fs::remove_file(dir.0.join("quota-state.json.lock")).unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "quota_unknown"
        );
    }

    #[test]
    fn editing_balance_or_raising_a_limit_does_not_refund_a_window() {
        let dir = TempDirectory::new();
        new_ledger(&dir).reserve("test.js").unwrap();
        let mut cfg = config();
        cfg.accounts[0].limit = Some(1000.0);
        cfg.accounts[0].initial_remaining = Some(1000.0);
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(ledger.status().unwrap()[0].remaining, Some(40.0));
        assert!(matches!(
            ledger.reserve("test.js"),
            Err(QuotaError::Exhausted(_))
        ));
        let mut cfg = config();
        cfg.accounts[0].limit = Some(50.0);
        cfg.accounts[0].initial_remaining = Some(50.0);
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(ledger.status().unwrap()[0].remaining, Some(0.0));
    }

    #[test]
    fn explicit_reset_changes_window_without_refunding_old_inflight_work() {
        let dir = TempDirectory::new();
        let mut first = config();
        first.accounts[0].period_start = Some("2026-12-01T00:00:00Z".into());
        first.accounts[0].verified_at = Some("2026-12-01T00:00:00Z".into());
        first.accounts[0].reset_at = Some("2027-01-01T00:00:00Z".into());
        let december = QuotaLedger::new(first.clone(), dir.state()).unwrap();
        let old = december
            .reserve_at("test.js", timestamp("2026-12-15T00:00:00Z").unwrap())
            .unwrap();
        assert_eq!(
            december
                .reserve_at("test.basic", timestamp("2027-01-01T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_unknown"
        );
        let mut next = first;
        next.accounts[0].period_start = Some("2027-01-01T00:00:00Z".into());
        next.accounts[0].verified_at = Some("2027-01-01T00:00:00Z".into());
        next.accounts[0].reset_at = Some("2027-02-01T00:00:00Z".into());
        let january = QuotaLedger::new(next, dir.state()).unwrap();
        let now = timestamp("2027-01-01T00:00:00Z").unwrap();
        assert_eq!(
            january.reserve_at("test.basic", now).unwrap().remaining,
            70.0
        );
        let settled = january
            .settle_at(
                &old,
                Some(ActualUsage {
                    amount: 1.0,
                    unit: "credits".into(),
                }),
                now,
            )
            .unwrap();
        assert_eq!(settled.remaining, 70.0);
        // A still-running process with the old config cannot roll the ledger back.
        assert_eq!(
            december
                .reserve_at("test.basic", timestamp("2026-12-31T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "quota_unknown"
        );
    }

    #[test]
    fn one_off_trials_are_rejected_even_when_explicitly_approved() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        cfg.accounts[0].kind = QuotaKind::Trial;
        cfg.accounts[0].trial_approved = true;
        cfg.accounts[0].reset_at = Some("2027-01-01T00:00:00Z".into());
        let first = QuotaLedger::new(cfg.clone(), dir.state()).unwrap();
        assert_eq!(
            first
                .reserve_at("test.basic", timestamp("2026-12-01T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "paid_disabled"
        );
        assert!(!dir.state().exists());
        cfg.accounts[0].period_start = Some("2027-01-01T00:00:00Z".into());
        cfg.accounts[0].verified_at = Some("2027-01-01T00:00:00Z".into());
        cfg.accounts[0].reset_at = Some("2028-01-01T00:00:00Z".into());
        let restarted = QuotaLedger::new(cfg, dir.state()).unwrap();
        assert_eq!(
            restarted
                .reserve_at("test.basic", timestamp("2027-01-01T00:00:00Z").unwrap())
                .unwrap_err()
                .code(),
            "paid_disabled"
        );
        assert!(!dir.state().exists());
    }

    #[test]
    fn fractional_units_are_conservative_and_independent_between_accounts() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        cfg.accounts[0].unit = "dollars".into();
        cfg.accounts[0].limit = Some(0.000005);
        cfg.accounts[0].initial_remaining = Some(0.000005);
        cfg.routes[0].max_units = Some(0.0000011); // Round UP to two micro-units.
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        let first = ledger.reserve("test.basic").unwrap();
        assert_eq!(first.reserved, 0.000002);
        ledger
            .settle(
                &first,
                Some(ActualUsage {
                    amount: 0.0000001,
                    unit: "dollars".into(),
                }),
            )
            .unwrap();
        assert_eq!(ledger.status().unwrap()[0].remaining, Some(0.000004));
        ledger.reserve("test.basic").unwrap();
        ledger.reserve("test.basic").unwrap();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "quota_exhausted"
        );
    }

    #[test]
    fn configuration_rejects_duplicates_unknown_fields_and_nonfinite_numbers() {
        let mut cfg = config();
        cfg.accounts.push(cfg.accounts[0].clone());
        assert!(QuotaLedger::new(cfg, PathBuf::from("unused.json")).is_err());
        let mut cfg = config();
        cfg.routes[0].max_units = Some(f64::INFINITY);
        assert!(QuotaLedger::new(cfg, PathBuf::from("unused.json")).is_err());
        assert!(QuotaConfig::from_toml("version = 1\napi_key = 'do-not-print-this'\n").is_err());
        let error = QuotaConfig::from_toml("secret = 'sensitive-token'")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("sensitive-token"));
    }

    #[test]
    fn interprocess_reservations_do_not_overspend_after_workers_exit() {
        let dir = TempDirectory::new();
        let mut cfg = config();
        cfg.accounts[0].limit = Some(37.0);
        cfg.accounts[0].initial_remaining = Some(37.0);
        cfg.routes[0].max_units = Some(1.0);
        let ledger = QuotaLedger::new(cfg, dir.state()).unwrap();
        // Initialize before spawning, including a persistent zero-spend state.
        ledger.status().unwrap();
        let mut children = Vec::new();
        for _ in 0..8 {
            children.push(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "quota::tests::subprocess_worker",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env("GOTTEM_QUOTA_TEST_STATE", dir.state())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
        }
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let status = ledger.status().unwrap().remove(0);
        assert_eq!(status.remaining, Some(0.0));
        assert_eq!(status.spent_or_reserved, Some(37.0));
        assert_eq!(status.pending_reservations, 37);
    }

    #[test]
    fn subprocess_worker() {
        let Some(path) = std::env::var_os("GOTTEM_QUOTA_TEST_STATE") else {
            return;
        };
        let mut cfg = config();
        cfg.accounts[0].limit = Some(37.0);
        cfg.accounts[0].initial_remaining = Some(37.0);
        cfg.routes[0].max_units = Some(1.0);
        let ledger = QuotaLedger::new(cfg, PathBuf::from(path)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        for _ in 0..20 {
            loop {
                assert!(
                    Instant::now() < deadline,
                    "worker exceeded its contention retry deadline"
                );
                match ledger.reserve("test.basic") {
                    Ok(_) | Err(QuotaError::Exhausted(_)) => break,
                    // Production intentionally bounds lock acquisition. Under
                    // CI contention, retry only that specific outcome without
                    // counting it as one of the 20 terminal quota attempts.
                    Err(QuotaError::Unknown("cannot acquire ledger lock")) => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("unexpected worker failure: {error}"),
                }
            }
        }
        // Exit with outstanding receipts, equivalent to a crash after dispatch.
    }

    #[test]
    fn held_os_lock_times_out_without_mutating_the_ledger() {
        let dir = TempDirectory::new();
        let ledger = new_ledger(&dir);
        ledger.reserve("test.basic").unwrap();
        let before = fs::read(dir.state()).unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.0.join("quota-state.json.lock"))
            .unwrap();
        lock.lock_exclusive().unwrap();
        let started = Instant::now();
        assert_eq!(
            ledger.reserve("test.basic").unwrap_err().code(),
            "quota_unknown"
        );
        assert!(started.elapsed() >= LOCK_TIMEOUT);
        assert_eq!(fs::read(dir.state()).unwrap(), before);
    }
}
