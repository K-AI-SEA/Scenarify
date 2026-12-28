//! `eventually` counts timeouts for the whole process, so these tests have their own binary and take turns.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use scenarify::eventually::{eventually, reset_failure_count, set_consecutive_timeout_limit, set_minimum_counted_timeout};
use scenarify::{Error, Result, block_on};

static TURN: Mutex<()> = Mutex::new(());
const SHORT: Duration = Duration::from_millis(120);

fn settings(limit: u32, minimum: Duration) -> MutexGuard<'static, ()> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    set_consecutive_timeout_limit(limit);
    set_minimum_counted_timeout(minimum);
    reset_failure_count();
    turn
}

fn fails(timeout: Duration) -> String {
    let result: Result<()> = block_on(eventually(timeout, "a wait", || async { Err(Error::new("dependency is down")) }));
    result.unwrap_err().message().to_owned()
}

#[test]
fn returns_once_the_check_passes_and_reports_the_last_failure() {
    let _turn = settings(3, Duration::from_secs(5));
    let calls = AtomicU32::new(0);
    let check = |enough: u32| {
        let call = calls.fetch_add(1, SeqCst) + 1;
        async move { if call >= enough { Ok(call) } else { Err(Error::new(format!("attempt {call} failed"))) } }
    };
    assert_eq!(block_on(eventually(Duration::from_secs(5), "three", || check(3))), Ok(3));

    let error = block_on(eventually(Duration::from_millis(300), "balance updated", || check(u32::MAX))).unwrap_err();
    assert!(error.message().contains("'balance updated' still failing"), "{error}");
    assert!(error.message().contains(&format!("attempt {} failed", calls.load(SeqCst))), "{error}");
}

#[test]
fn a_panicking_check_is_retried_like_any_failure() {
    let _turn = settings(3, Duration::from_secs(5));
    let calls = AtomicU32::new(0);
    let check = || async {
        assert!(calls.fetch_add(1, SeqCst) >= 2, "too soon");
        Ok(())
    };
    block_on(eventually(Duration::from_secs(5), "no panic", check)).unwrap();
    assert_eq!(calls.load(SeqCst), 3);
}

#[test]
fn waits_after_the_limit_fail_at_once_without_checking() {
    let _turn = settings(2, Duration::ZERO);
    assert!(fails(SHORT).contains("dependency is down"));
    assert!(fails(SHORT).contains("dependency is down"));

    let started = Instant::now();
    let skipped = fails(Duration::from_secs(10));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(skipped.contains("not evaluated") && skipped.contains("EVENTUALLY_TIMEOUT_LIMIT"), "{skipped}");
    assert!(!skipped.contains("dependency is down"), "{skipped}");
}

#[test]
fn a_success_clears_the_count() {
    let _turn = settings(2, Duration::ZERO);
    fails(SHORT);
    block_on(eventually(SHORT, "passes", || async { Ok(()) })).unwrap();
    fails(SHORT);
    assert!(fails(SHORT).contains("dependency is down"));
}

#[test]
fn zero_turns_it_off_and_cheap_timeouts_do_not_count() {
    let turn = settings(0, Duration::ZERO);
    assert!((0..4).all(|_| fails(SHORT).contains("dependency is down")));
    drop(turn);

    let _turn = settings(2, Duration::from_secs(5));
    assert!((0..4).all(|_| fails(SHORT).contains("dependency is down")));
}
