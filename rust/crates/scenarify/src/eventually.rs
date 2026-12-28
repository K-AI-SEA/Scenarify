//! Polling until a check passes, reporting the last real failure when it never does.
//!
//! After several waits in a row have each used up their whole timeout, the environment is broken rather than slow, so the
//! waits after them fail at once. A success clears the count.

use std::future::Future;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::time::Duration;

use tokio::time::Instant;

use crate::error::{Error, Result};
use crate::runtime::catch;

static CONSECUTIVE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static TIMEOUT_LIMIT: LazyLock<AtomicU32> = LazyLock::new(|| AtomicU32::new(env("EVENTUALLY_TIMEOUT_LIMIT").unwrap_or(3)));
static MINIMUM_COUNTED_MS: AtomicU64 = AtomicU64::new(5_000);
static DEFAULT_TIMEOUT: LazyLock<Duration> = LazyLock::new(|| {
    env::<f64>("EVENTUALLY_TIMEOUT_SECONDS")
        .filter(|seconds| *seconds > 0.0)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .unwrap_or(Duration::from_secs(30))
});

fn env<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// How long a wait lasts when none is given: `EVENTUALLY_TIMEOUT_SECONDS`, or 30 seconds.
#[must_use]
pub fn default_timeout() -> Duration {
    *DEFAULT_TIMEOUT
}

/// After this many timeouts in a row, later waits fail without polling. 0 turns this off. The default is
/// `EVENTUALLY_TIMEOUT_LIMIT`, or 3.
pub fn set_consecutive_timeout_limit(limit: u32) {
    TIMEOUT_LIMIT.store(limit, SeqCst);
}

/// Waits shorter than this do not count towards the limit, so a quick negative test cannot trip it. 5 seconds by default.
pub fn set_minimum_counted_timeout(minimum: Duration) {
    MINIMUM_COUNTED_MS.store(u64::try_from(minimum.as_millis()).unwrap_or(u64::MAX), SeqCst);
}

/// Forgets the timeouts so far.
pub fn reset_failure_count() {
    CONSECUTIVE_TIMEOUTS.store(0, SeqCst);
}

/// Runs `check` until it returns `Ok` or the timeout passes. `what` names the wait in the failure message.
///
/// # Errors
/// When the check is still failing at the end, with its last failure, or when the wait is skipped.
pub async fn eventually<T, F: Future<Output = Result<T>>>(
    timeout: Duration,
    what: &str,
    mut check: impl FnMut() -> F,
) -> Result<T> {
    let limit = TIMEOUT_LIMIT.load(SeqCst);
    if limit > 0 && CONSECUTIVE_TIMEOUTS.load(SeqCst) >= limit {
        return Err(Error::new(format!(
            "'{what}' was not evaluated: the previous {limit} waits each timed out, so the environment is being treated as \
             broken rather than slow, and this wait was skipped instead of spending another {}s learning the same thing. \
             Fix the earlier failure: that one is real. (EVENTUALLY_TIMEOUT_LIMIT tunes this; 0 disables it.)",
            timeout.as_secs_f64()
        )));
    }

    let started = Instant::now();
    let mut delay = Duration::from_millis(50);
    let mut attempts = 0;
    loop {
        attempts += 1;
        match catch(check()).await {
            Ok(value) => {
                reset_failure_count();
                return Ok(value);
            }
            Err(last) if started.elapsed() + delay >= timeout => {
                if timeout.as_millis() >= u128::from(MINIMUM_COUNTED_MS.load(SeqCst)) {
                    CONSECUTIVE_TIMEOUTS.fetch_add(1, SeqCst);
                }
                return Err(Error::new(format!(
                    "'{what}' still failing after {attempts} attempts over {:.1}s. Last failure:\n{last}",
                    started.elapsed().as_secs_f64()
                )));
            }
            Err(_) => {}
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 3 / 2).min(Duration::from_millis(500));
    }
}
