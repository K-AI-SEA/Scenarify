//! A service faked inside the test process, for what a stub cannot do: here, refusing a payment it has already taken. It is
//! also the service under test, which keeps the example in one file. The cases of a table are tests of their own.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use futures_util::future::BoxFuture;
use rstest::rstest;
use scenarify::{BASE_URL_KEY, Fixture, FixtureFeature, FixtureOptions, Result, http};
use tokio::net::TcpListener;

type Taken = Arc<Mutex<HashSet<String>>>;

struct FakeBank {
    address: &'static str,
    taken: Taken,
}

impl FixtureFeature for FakeBank {
    fn start<'a>(&'a self, _: &'a Fixture) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let listener = TcpListener::bind(self.address).await?;
            let router = axum::Router::new()
                .route("/health", get(|| async { "ok" }))
                .route("/payments/{id}/{amount}", post(pay))
                .with_state(self.taken.clone());
            // Spawned on Scenarify's runtime, so it goes on running between tests.
            tokio::spawn(async move { axum::serve(listener, router).await });
            Ok(())
        })
    }
}

async fn pay(State(taken): State<Taken>, Path((id, amount)): Path<(String, u32)>) -> StatusCode {
    if amount == 0 {
        StatusCode::BAD_REQUEST
    } else if taken.lock().unwrap().insert(id) {
        StatusCode::CREATED
    } else {
        StatusCode::CONFLICT
    }
}

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let address = "127.0.0.1:53917";
    Fixture::start(FixtureOptions {
        features: vec![Arc::new(FakeBank { address, taken: Taken::default() })],
        config: HashMap::from([(BASE_URL_KEY.into(), format!("http://{address}"))]),
        ..Default::default()
    })
});

#[test]
fn a_payment_is_taken_once() {
    FIXTURE
        .scenario()
        .when(http::post_empty("payments/{{guid}}/5"))
        .then_status(201)
        .then(http::post_empty("payments/{{guid}}/5").status(409))
        .run();
    assert!(!FIXTURE.feature::<FakeBank>().unwrap().taken.lock().unwrap().is_empty());
}

#[rstest]
#[case::smallest("1", 201)]
#[case::zero("0", 400)]
#[case::not_a_number("x", 400)]
fn an_amount_is_checked(#[case] amount: &str, #[case] status: u16) {
    FIXTURE.scenario().when(http::post_empty(format!("payments/{{{{guid}}}}/{amount}"))).then_status(status).run();
}
