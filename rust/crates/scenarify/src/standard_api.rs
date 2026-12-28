//! Checks every HTTP service should pass.

use crate::error::{Error, Result};
use crate::fixture::Fixture;
use crate::runtime::block_on;

/// The API document path checked by default.
pub const DEFAULT_DOCUMENT: &str = "swagger/v1/swagger.json";

/// The service's health, its API document (`None` to skip it) and any more paths all answer 200. Does nothing for a
/// worker with no HTTP.
///
/// # Panics
/// When one of them does not.
#[track_caller]
pub fn check(fixture: &Fixture, document: Option<&str>, more: &[&str]) {
    let paths: Vec<_> = ["health"].into_iter().chain(document).chain(more.iter().copied()).collect();
    if let Err(e) = block_on(all_ok(fixture, fixture.base_url(), &paths)) {
        panic!("{e}");
    }
}

/// Health and the default API document, for the service and every one named in `FixtureOptions::services`.
///
/// # Panics
/// When one of them does not answer 200.
#[track_caller]
pub fn check_all(fixture: &Fixture) {
    let result = block_on(async {
        all_ok(fixture, fixture.base_url(), &["health", DEFAULT_DOCUMENT]).await?;
        for name in fixture.options().services.keys() {
            all_ok(fixture, fixture.service_url(name)?, &["health", DEFAULT_DOCUMENT]).await?;
        }
        Ok::<_, Error>(())
    });
    if let Err(e) = result {
        panic!("{e}");
    }
}

async fn all_ok(fixture: &Fixture, base: &str, paths: &[&str]) -> Result<()> {
    if !fixture.options().serves_http {
        return Ok(());
    }
    for path in paths {
        let url = format!("{base}{}", path.trim_start_matches('/'));
        let status = fixture.http().get(&url).send().await?.status();
        if status != 200 {
            return Err(Error::new(format!("GET {url} answered {status}, expected 200 OK")));
        }
    }
    Ok(())
}
