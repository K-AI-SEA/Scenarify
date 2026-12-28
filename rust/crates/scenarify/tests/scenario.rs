//! Scenarios, fixtures and sources that need no server.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use scenarify::json::{self, JsonSource, Variables};
use scenarify::{Error, Fixture, FixtureFeature, FixtureOptions, Readiness, Result, WhenStep, block_on, http, step};
use serde_json::json as value;

fn worker(readiness: Option<Readiness>, startup_timeout: Duration) -> FixtureOptions {
    FixtureOptions { serves_http: false, readiness, startup_timeout, ..Default::default() }
}

fn unstarted() -> Fixture {
    Fixture::unstarted(FixtureOptions::default()).unwrap()
}

fn panic_text(run: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(run)).expect_err("it should panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string)).unwrap()
}

type Log = Arc<Mutex<Vec<String>>>;

fn logs(name: &'static str, log: &Log) -> scenarify::FnStep {
    let log = log.clone();
    step(name, move |ctx| {
        let text = ctx.expand("{{x}}").map(|x| format!("{name}:{x}"));
        let log = log.clone();
        async move {
            log.lock().unwrap().push(text?);
            Ok::<_, Error>(())
        }
    })
}

#[test]
fn steps_run_in_order_and_share_variables() {
    let log = Log::default();
    unstarted()
        .scenario()
        .with("x", "v1")
        .given(logs("given", &log))
        .when_in_order([logs("a", &log), step("set", |ctx| async move { ctx.set("x", "v2") }), logs("b", &log)])
        .then(logs("then", &log))
        .run();
    assert_eq!(*log.lock().unwrap(), ["given:v1", "a:v1", "b:v2", "then:v2"]);
}

#[test]
fn a_failing_step_is_named_and_stops_the_rest() {
    let log = Log::default();
    let steps: [Box<dyn WhenStep>; 3] =
        [Box::new(logs("a", &log)), Box::new(step("b", |_| async { Err::<(), _>("b broke") })), Box::new(logs("c", &log))];
    let error = unstarted().scenario().with("x", 1).when_in_order(steps).then(logs("then", &log)).try_run().unwrap_err();
    assert!(error.message().starts_with("Scenario failed at When #1 (a then b then c).\nb broke"), "{error}");
    assert_eq!(*log.lock().unwrap(), ["a:1"]);
}

#[test]
fn a_failed_assert_and_a_false_are_reported_with_their_step() {
    let error = unstarted()
        .scenario()
        .when_fn(|_| async {})
        .then_fn(|_| async { true })
        .then_fn(|_| async { assert_eq!(1, 2, "one is two") })
        .try_run()
        .unwrap_err();
    assert!(error.message().contains("Then #2") && error.message().contains("one is two"), "{error}");
    assert!(unstarted().scenario().when_fn(|_| async { false }).try_run().is_err());
}

#[test]
fn the_builder_rejects_misuse_where_it_happens() {
    let misuse: [(&str, fn()); 6] = [
        ("must come after the When", || drop(unstarted().scenario().then(http::get("x")))),
        ("exactly one When", || drop(unstarted().scenario().when(http::get("x")).when(http::get("y")))),
        ("before the When", || drop(unstarted().scenario().when(http::get("x")).given(http::get("y")))),
        ("must follow a Given or When", || drop(unstarted().scenario().capture("id", "$.id"))),
        ("then_status must come after an HTTP When", || drop(unstarted().scenario().when_fn(|_| async {}).then_status(200))),
        ("reserved for matchers", || drop(unstarted().scenario().with("any:guid", "x"))),
    ];
    for (expected, run) in misuse {
        let text = panic_text(run);
        assert!(text.contains(expected), "'{expected}' is not in '{text}'");
    }
}

#[test]
fn a_scenario_that_checks_nothing_is_rejected() {
    assert!(unstarted().scenario().when(http::post_empty("x")).try_run().unwrap_err().message().contains("at least one Then"));
    assert!(unstarted().scenario().try_run().unwrap_err().message().contains("needs a When"));
}

#[test]
fn capture_needs_an_http_step() {
    let error = unstarted().scenario().when_fn(|_| async {}).capture("id", "id").try_run().unwrap_err();
    assert!(error.message().contains("did not produce one"), "{error}");
}

#[tokio::test]
async fn async_tests_use_run_async_and_run_says_so() {
    unstarted().scenario().when_fn(|_| async { true }).run_async().await.unwrap();
    assert!(panic_text(|| unstarted().scenario().when_fn(|_| async {}).run()).contains("run_async"));
}

/// Counts in the background from the moment the fixture starts.
#[derive(Default)]
struct Ticker(Arc<AtomicU32>);

impl FixtureFeature for Ticker {
    fn start<'a>(&'a self, _: &'a Fixture) -> BoxFuture<'a, Result<()>> {
        let count = self.0.clone();
        Box::pin(async move {
            tokio::spawn(async move {
                loop {
                    count.fetch_add(1, SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            Ok(())
        })
    }
}

static SHARED: LazyLock<Fixture> = LazyLock::new(|| {
    Fixture::start(FixtureOptions { features: vec![Arc::new(Ticker::default())], ..worker(None, Duration::from_secs(5)) })
});

fn still_ticking() {
    let count = || SHARED.feature::<Ticker>().unwrap().0.load(SeqCst);
    let before = count();
    std::thread::sleep(Duration::from_millis(200));
    assert!(count() > before, "the background task stopped at {before}");
}

// Whichever runs second proves that the background task outlived the test that started the fixture.
#[test]
fn background_work_outlives_the_test_that_started_it_1() {
    still_ticking();
}

#[test]
fn background_work_outlives_the_test_that_started_it_2() {
    still_ticking();
}

#[test]
fn a_readiness_check_replaces_the_health_poll_and_is_retried() {
    let calls = Arc::new(AtomicU32::new(0));
    let seen = calls.clone();
    let readiness = Readiness::new(move |_| {
        let call = seen.fetch_add(1, SeqCst) + 1;
        async move { call >= 3 }
    });
    let _ = Fixture::start(FixtureOptions { serves_http: true, ..worker(Some(readiness), Duration::from_secs(10)) });
    assert_eq!(calls.load(SeqCst), 3);

    let _ = Fixture::start(FixtureOptions { serves_http: true, ..worker(Some(Readiness::none()), Duration::from_secs(10)) });
    let never = worker(Some(Readiness::new(|_| async { false })), Duration::from_millis(300));
    assert!(panic_text(|| drop(Fixture::start(never))).contains("still failing"));
}

struct Stuck;

impl FixtureFeature for Stuck {
    fn start<'a>(&'a self, _: &'a Fixture) -> BoxFuture<'a, Result<()>> {
        Box::pin(std::future::pending())
    }
}

#[test]
fn a_feature_that_never_starts_fails_the_start() {
    let options = FixtureOptions { features: vec![Arc::new(Stuck)], ..worker(None, Duration::from_millis(100)) };
    assert!(panic_text(|| drop(Fixture::start(options))).contains("feature #1 did not start"));
}

#[test]
fn ensure_once_runs_the_setup_once_and_keeps_a_failure() {
    let fixture = unstarted();
    let runs = AtomicU32::new(0);
    block_on(async {
        let setup = || async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(runs.fetch_add(1, SeqCst))
        };
        let all = futures_util::future::join_all((0..10).map(|_| fixture.ensure_once("k", setup))).await;
        assert!(all.iter().all(|result| *result == Ok(0)), "{all:?}");
        assert!(fixture.ensure_once("k", || async { Ok("other type") }).await.is_err());

        let failures = AtomicU32::new(0);
        for _ in 0..2 {
            let failing = || async {
                failures.fetch_add(1, SeqCst);
                Err::<(), _>(Error::new("seed failed"))
            };
            assert_eq!(fixture.ensure_once("bad", failing).await.unwrap_err().message(), "seed failed");
        }
        assert_eq!(failures.load(SeqCst), 1);
    });
}

#[test]
fn unique_brand_and_ids_are_fresh_per_scenario() {
    let fixture =
        Fixture::unstarted(FixtureOptions { brand: "sbx".into(), unique_brand_per_scenario: true, ..Default::default() })
            .unwrap();
    let (a, b) = (fixture.new_variables(), fixture.new_variables());
    for name in ["brand", "customerId", "guid"] {
        assert_ne!(a.text(name).unwrap(), b.text(name).unwrap(), "{name}");
    }
    assert!(a.text("brand").unwrap().starts_with("sbx-"));
}

#[test]
fn a_service_without_its_setting_is_named() {
    let services = [("commands".to_owned(), "CommandsHttpUrl".to_owned())].into();
    let error = Fixture::unstarted(FixtureOptions { services, ..Default::default() }).err().unwrap();
    assert!(error.message().contains("commands") && error.message().contains("CommandsHttpUrl"), "{error}");
}

#[test]
fn strings_are_inline_json_or_a_file_by_their_look() {
    for inline in [r#"{ "a": 1 }"#, "  [1]", "\"bare\"", "1", " 3.5 ", "-2e3", "true", "null"] {
        assert_eq!(JsonSource::from(inline).describe(), "inline JSON", "{inline}");
    }
    for file in ["cases/x.json", "2026/x.json", "infinity"] {
        assert_eq!(JsonSource::from(file).describe(), file);
    }
}

#[test]
fn typed_values_arrays_and_missing_files() {
    #[derive(serde::Serialize)]
    struct Order<'a> {
        id: &'a str,
        amount: i32,
    }
    let variables = Variables::new("sbx", "c1");
    let order = json::from(Order { id: "{{customerId}}", amount: 3 });
    assert_eq!(json::array([order, "[1]".into()]).resolve(&variables).unwrap(), value!([{ "id": "c1", "amount": 3 }, [1]]));
    assert_eq!(json::file("tests/cases/deposit.json").resolve(&variables).unwrap()["ref"], variables.text("guid").unwrap());

    let error = json::file("cases/nope.json").resolve(&variables).unwrap_err();
    assert!(error.message().contains("cases/nope.json"), "{error}");
    let error = json::inline("{ nope").resolve(&variables).unwrap_err();
    assert!(error.message().contains("inline JSON"), "{error}");
}

#[test]
fn unwrapping_an_error_prints_it_as_written() {
    assert_eq!(format!("{:?}", Error::new("line 1\nline 2")), "line 1\nline 2");
}
