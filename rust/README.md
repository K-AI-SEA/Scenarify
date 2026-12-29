# Scenarify for Rust

Given/When/Then tests for a service that runs in its own process or container: HTTP steps, MockServer stubs, and JSON
matching that lists every difference. It is a Rust version of [Scenarify for .NET](../README.md),
and uses the same case files, mock files and `{{tokens}}`.

**Status:** early. HTTP, mocks, matching and the fixture work. Redis steps are in a second crate,
[`scenarify-redis`](crates/scenarify-redis/README.md). Not on crates.io yet.

```rust
use std::sync::LazyLock;
use scenarify::{Fixture, FixtureOptions, http, mock};

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    Fixture::start(FixtureOptions {
        mock_server: true,
        mock_server_files: vec!["mockserver/pricing.json".into()],
        default_scopes: Some("orders-r:{{brand}} orders-w".into()),
        ..Default::default()
    })
});

#[test]
fn order_created_then_listed() {
    FIXTURE
        .scenario()
        .given(mock::post("/notify/{{customerId}}"))
        .when(http::post("v1/orders/{{brand}}", "cases/create.json"))
        .capture("orderId", "$")
        .then(http::get("v1/orders/{{brand}}/{{orderId}}").matches(r#"{ "status": "Pending" }"#))
        .then(mock::received("POST", "/notify/{{customerId}}").times(1))
        .run();
}
```

- The service's address comes from `SvcHttpUrl` and MockServer's from `MockServerBaseUri`, as in .NET.
- Tests are plain `#[test]` functions. Scenarify runs its own runtime, so a shared fixture keeps working between tests. In an
  async test, use `.run_async().await`.
- For anything the steps do not cover, use `.given_fn`, `.when_fn` or `.then_fn` with an async closure. `assert!` works there.

## Tables of cases and fake services

Give each case of a table a test of its own, so that every failing one is reported. [`rstest`](https://crates.io/crates/rstest)
does this and works with the shared fixture; turn its default features off, since Scenarify's tests are not async:

```rust
#[rstest]
#[case::smallest("1", 201)]
#[case::zero("0", 400)]
fn an_amount_is_checked(#[case] amount: &str, #[case] status: u16) {
    FIXTURE.scenario().when(http::post_empty(format!("payments/{{{{guid}}}}/{amount}"))).then_status(status).run();
}
```

Where a stub is not enough because the other service must remember something, run a fake one inside the test process, as a
`FixtureFeature`: it is then up before the service is waited for, and lives as long as the fixture.
[`fake_service.rs`](crates/scenarify/tests/fake_service.rs) shows both, with an `axum` server.

## Know before you use it

- **Use `cargo test`, not `cargo nextest`.** Nextest runs each test in its own process, so the fixture would start every time.
- **Nothing stops the fixture at the end.** Rust never drops a static. Call `Fixture::stop` where that matters.
- **It turns on two `serde_json` features**, `arbitrary_precision` and `preserve_order`. Cargo applies them to everything built
  together with your tests, so keep these tests in a package of their own, away from the service's code.
- It calls `http://` addresses only, unless you turn on its `https` feature. That is for tests against a deployed environment; it
  makes the first build slower.
- **Do not optimise the tests.** They wait on the service and use almost no CPU, so all that matters is how soon they are
  built. Run them without `--release`, and turn off what slows the build in the test package's `Cargo.toml`:

  ```toml
  [profile.dev]
  opt-level = 0        # the default; never raise it, for dependencies either
  debug = false        # a panic still names its file and line
  incremental = false  # for an image build, which starts clean
  ```

## Not the same as .NET

| .NET | Rust |
|---|---|
| Snapshots, case records | Left out |
| `Http.Post(path)` with no body | `http::post_empty(path)` |
| `Mock.Get(path, body, status)` | `mock::get(path).responds(body).status(404)` |
| `.When(first, second)` | `.when_in_order([first, second])` |
| `.Eventually(timeout)` on a step | `.eventually_within(timeout)` |
| A timestamp with no offset is in the machine's time zone | It is in UTC |

## Working on it

Both versions run the cases in [`conformance/`](../conformance/README.md). Change a shared behaviour there first.

```bash
docker run -d -p 1080:1080 mockserver/mockserver:5.15.0
docker run -d -p 6379:6379 redis:8-alpine
cd rust && SCENARIFY_TEST_MOCKSERVER=http://localhost:1080 SCENARIFY_TEST_REDIS=localhost:6379 cargo test
```

The tests that need a server are skipped when its variable is not set.
