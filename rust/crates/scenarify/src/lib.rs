//! Given/When/Then tests for a service running in its own process or container: HTTP steps, MockServer stubs and
//! subset JSON matching with `{{tokens}}`. A Rust version of [Scenarify for .NET](https://github.com/bklooste/Scenarify);
//! case files, mock files and tokens are the same.
//!
//! Tests are plain `#[test]` functions. See [`Fixture`] for the shared set-up and [`Scenario`] for a test.
//!
//! `cargo nextest` runs every test in its own process, so it would start the fixture once per test. Use `cargo test`.

mod body_check;
mod config;
mod context;
mod error;
pub mod eventually;
mod fixture;
pub mod http;
pub mod json;
pub mod mock;
mod mock_server;
mod runtime;
mod scenario;
pub mod standard_api;

pub use body_check::BodyCheck;
pub use config::Config;
pub use context::{FnStep, GivenStep, HttpResult, ScenarioContext, Step, ThenStep, WhenStep, step};
pub use error::{Error, Outcome, Result};
pub use fixture::{BASE_URL_KEY, Fixture, FixtureFeature, FixtureOptions, MOCK_SERVER_URL_KEY, Readiness};
pub use mock_server::{MockServer, RecordedRequest, RequestFilter};
pub use runtime::block_on;
pub use scenario::Scenario;
