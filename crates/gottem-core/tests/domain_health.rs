//! Durable domain suppression survives process restart and concurrent writers.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gottem_core::{DomainHealth, DomainObservation};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gottem-domain-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> PathBuf {
        self.0.join("domains.json")
    }
    fn health(&self) -> DomainHealth {
        DomainHealth::new(self.path(), 3).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn failure() -> DomainObservation {
    DomainObservation {
        success: false,
        status: "invalid_content".into(),
        http_status: Some(200),
        elapsed_ms: 17,
    }
}

fn success() -> DomainObservation {
    DomainObservation {
        success: true,
        status: "ok".into(),
        http_status: Some(200),
        elapsed_ms: 9,
    }
}

#[test]
fn three_failures_persist_and_only_explicit_reset_reopens_pair() {
    let fixture = Fixture::new();
    let health = fixture.health();
    for streak in 1..=3 {
        let entry = health
            .record("vendor.basic", "EXAMPLE.com.", failure())
            .unwrap();
        assert_eq!(entry.host, "example.com");
        assert_eq!(entry.consecutive_failures, streak);
        assert_eq!(entry.blocked, streak == 3);
    }
    drop(health);
    let reopened = fixture.health();
    assert!(
        reopened
            .check("vendor.basic", "example.com")
            .unwrap()
            .blocked
    );
    assert!(!reopened.check("vendor.js", "example.com").unwrap().blocked);
    assert!(
        !reopened
            .check("vendor.basic", "other.example.com")
            .unwrap()
            .blocked
    );

    // An already admitted concurrent request may succeed after the block.
    let entry = reopened
        .record("vendor.basic", "example.com", success())
        .unwrap();
    assert!(entry.blocked);
    assert_eq!(entry.consecutive_failures, 0);
    assert_eq!(
        reopened
            .reset(Some("EXAMPLE.COM"), Some("vendor.basic"))
            .unwrap(),
        1
    );
    assert!(
        !reopened
            .check("vendor.basic", "example.com")
            .unwrap()
            .blocked
    );
    let status = reopened.status().unwrap();
    assert_eq!(status.entries[0].total_failure, 3);
    assert_eq!(status.entries[0].total_success, 1);
    assert_eq!(status.events.last().unwrap().status, "reset");
    assert_eq!(status.events.len(), 5);
}

#[test]
fn success_resets_failure_streak_before_threshold() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health
        .record("provider.basic", "example.com", failure())
        .unwrap();
    health
        .record("provider.basic", "example.com", failure())
        .unwrap();
    health
        .record("provider.basic", "example.com", success())
        .unwrap();
    health
        .record("provider.basic", "example.com", failure())
        .unwrap();
    let entry = health.status().unwrap().entries.remove(0);
    assert_eq!(
        (
            entry.total_success,
            entry.total_failure,
            entry.consecutive_failures
        ),
        (1, 3, 1)
    );
    assert!(!entry.blocked);
}

#[test]
fn invalid_or_missing_state_is_not_reset_and_errors_are_sanitized() {
    let fixture = Fixture::new();
    let health = fixture.health();
    health
        .record("provider.basic", "example.com", failure())
        .unwrap();
    std::fs::write(fixture.path(), b"{secret: PRIVATE_TOKEN}").unwrap();
    let error = health.check("provider.basic", "example.com").unwrap_err();
    assert_eq!(error.code(), "domain_state_error");
    assert!(!error.to_string().contains("PRIVATE_TOKEN"));
    assert!(DomainHealth::new(fixture.path(), 3).is_err());
    assert_eq!(
        std::fs::read(fixture.path()).unwrap(),
        b"{secret: PRIVATE_TOKEN}"
    );
    std::fs::remove_file(fixture.path()).unwrap();
    assert!(health.check("provider.basic", "example.com").is_err());
    assert!(DomainHealth::new(fixture.path(), 3).is_err());
    assert!(!fixture.path().exists());
}

#[test]
fn unsafe_identifiers_and_non_domain_observations_never_enter_journal() {
    let fixture = Fixture::new();
    let health = fixture.health();
    let before = std::fs::read(fixture.path()).unwrap();
    assert!(health
        .record("route?key=SECRET", "example.com", failure())
        .is_err());
    assert!(health
        .record(
            "provider.basic",
            "https://example.com/?key=SECRET",
            failure()
        )
        .is_err());
    for status in [
        "cancelled",
        "not_configured",
        "quota_exhausted",
        "unsupported",
        "rate_limited",
    ] {
        assert!(health
            .record(
                "provider.basic",
                "example.com",
                DomainObservation {
                    status: status.into(),
                    ..failure()
                }
            )
            .is_err());
    }
    assert_eq!(std::fs::read(fixture.path()).unwrap(), before);
    assert!(health.status().unwrap().events.is_empty());
}

#[test]
fn independent_processes_preserve_all_updates() {
    let fixture = Fixture::new();
    let health = fixture.health();
    let binary = std::env::current_exe().unwrap();
    let mut children = Vec::new();
    for _ in 0..4 {
        children.push(
            Command::new(&binary)
                .args(["--exact", "domain_worker_process", "--nocapture"])
                .env("GOTTEM_DOMAIN_WORKER_STATE", fixture.path())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let status = health.status().unwrap();
    assert_eq!(status.entries.len(), 1);
    assert_eq!(status.entries[0].total_failure, 24);
    assert_eq!(status.entries[0].consecutive_failures, 24);
    assert_eq!(status.events.len(), 24);
    assert!(health.check("vendor.basic", "example.com").unwrap().blocked);
}

#[test]
fn domain_worker_process() {
    let Some(path) = std::env::var_os("GOTTEM_DOMAIN_WORKER_STATE") else {
        return;
    };
    fn retry_lock<T, E: std::fmt::Display>(
        deadline: Instant,
        mut operation: impl FnMut() -> Result<T, E>,
    ) -> T {
        loop {
            assert!(
                Instant::now() < deadline,
                "worker exceeded its contention retry deadline"
            );
            match operation() {
                Ok(value) => return value,
                Err(error)
                    if error.to_string()
                        == "domain state unavailable: cannot acquire state lock" =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("unexpected domain worker failure: {error}"),
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let path = PathBuf::from(path);
    // Constructor and records share the same bounded lock acquisition policy.
    let health = retry_lock(deadline, || DomainHealth::new(path.clone(), 3));
    // These represent requests already admitted before any block persisted.
    for _ in 0..6 {
        retry_lock(deadline, || {
            health.record("vendor.basic", "example.com", failure())
        });
    }
}

#[test]
fn threshold_changes_cannot_silently_reinterpret_existing_state() {
    let fixture = Fixture::new();
    let _ = fixture.health();
    assert!(DomainHealth::new(fixture.path(), 2).is_err());
    assert!(DomainHealth::new(fixture.path(), 0).is_err());
}
