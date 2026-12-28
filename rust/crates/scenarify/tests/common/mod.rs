//! MockServer is both the mock and "the service under test", so steps, headers and the health wait meet a real server.

use std::collections::HashMap;

use scenarify::{BASE_URL_KEY, FixtureOptions, MOCK_SERVER_URL_KEY};

/// MockServer's address, or `None` to skip: set `SCENARIFY_TEST_MOCKSERVER`. CI also sets `SCENARIFY_REQUIRE_MOCKSERVER`
/// so that a missing one fails.
pub fn mock_url() -> Option<String> {
    let url = std::env::var("SCENARIFY_TEST_MOCKSERVER").ok();
    assert!(url.is_some() || std::env::var_os("SCENARIFY_REQUIRE_MOCKSERVER").is_none(), "SCENARIFY_TEST_MOCKSERVER is not set");
    if url.is_none() {
        eprintln!("skipped: SCENARIFY_TEST_MOCKSERVER is not set");
    }
    url
}

pub fn options(url: &str) -> FixtureOptions {
    FixtureOptions {
        mock_server: true,
        reset_mock_server: false,
        startup_timeout: std::time::Duration::from_secs(15),
        mock_server_files: vec!["tests/mockserver/health.json".into()],
        config: HashMap::from([(BASE_URL_KEY.into(), url.into()), (MOCK_SERVER_URL_KEY.into(), url.into())]),
        ..Default::default()
    }
}
