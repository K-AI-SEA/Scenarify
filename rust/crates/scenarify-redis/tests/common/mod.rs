/// Redis's address, or `None` to skip. CI also sets `SCENARIFY_REQUIRE_REDIS` so that a missing one fails.
pub fn address() -> Option<String> {
    let address = std::env::var("SCENARIFY_TEST_REDIS").ok();
    assert!(address.is_some() || std::env::var_os("SCENARIFY_REQUIRE_REDIS").is_none(), "SCENARIFY_TEST_REDIS is not set");
    if address.is_none() {
        eprintln!("skipped: SCENARIFY_TEST_REDIS is not set");
    }
    address
}
