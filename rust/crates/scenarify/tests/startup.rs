//! Start-up order and the reset. Alone in this binary because a reset would wipe what other tests set up.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering::SeqCst};

use futures_util::future::BoxFuture;
use scenarify::{Fixture, FixtureFeature, FixtureOptions, Result, http, mock};

#[derive(Default)]
struct Probe(AtomicU16);

impl FixtureFeature for Probe {
    fn start<'a>(&'a self, fixture: &'a Fixture) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let status = fixture.http().get(format!("{}startup-order", fixture.base_url())).send().await?.status();
            self.0.store(status.as_u16(), SeqCst);
            Ok(())
        })
    }
}

#[test]
fn reset_happens_first_and_mock_files_load_after_the_features() {
    let Some(url) = common::mock_url() else { return };
    let before = Fixture::start(common::options(&url));
    before.scenario().given(mock::get("/startup-order")).when(http::get("startup-order")).then_status(200).run();

    let options = FixtureOptions {
        reset_mock_server: true,
        mock_server_files: vec!["tests/mockserver/startup-order.json".into()],
        features: vec![Arc::new(Probe::default())],
        serves_http: false,
        ..common::options(&url)
    };
    let after = Fixture::start(options);

    assert_eq!(
        after.feature::<Probe>().unwrap().0.load(SeqCst),
        404,
        "the reset cleared the stub and the file was not loaded yet"
    );
    after.scenario().when(http::get("startup-order")).then_status(200).run();
}

#[test]
#[should_panic(expected = "nope.json")]
fn a_missing_mock_file_fails_the_start_and_names_it() {
    let url = common::mock_url().unwrap_or_else(|| panic!("nope.json (skipped)"));
    let _ = Fixture::start(FixtureOptions {
        mock_server_files: vec!["nope.json".into()],
        serves_http: false,
        ..common::options(&url)
    });
}
