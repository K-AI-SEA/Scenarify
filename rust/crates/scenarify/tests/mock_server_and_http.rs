//! The C# `MockServerAndHttpTests`, without the snapshot and case-record ones that are out of scope.

mod common;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::LazyLock;
use std::time::Duration;

use scenarify::{BASE_URL_KEY, Fixture, FixtureOptions, RequestFilter, block_on, http, json, mock, standard_api};
use serde::Deserialize;
use serde_json::{Value, json as value};

static FIXTURE: LazyLock<Option<Fixture>> = LazyLock::new(|| {
    let url = common::mock_url()?;
    let mut options = FixtureOptions {
        default_scopes: Some("orders-r orders-w:{{brand}}".into()),
        brand: "sbx".into(),
        services: HashMap::from([("other".into(), "OtherHttpUrl".into())]),
        ..common::options(&url)
    };
    options.config.insert("OtherHttpUrl".into(), format!("{url}/other"));
    Some(Fixture::start(options))
});

macro_rules! fixture {
    () => {
        match &*FIXTURE {
            Some(fixture) => fixture,
            None => return,
        }
    };
}

fn assert_contains(error: &scenarify::Error, texts: &[&str]) {
    for text in texts {
        assert!(error.message().contains(text), "'{text}' is not in:\n{error}");
    }
}

#[derive(Deserialize)]
struct Thing {
    count: i32,
    price: f64,
}

#[test]
fn http_steps_send_fixture_headers_and_match_bodies() {
    fixture!()
        .scenario()
        .given(
            mock::get("/things/{{customerId}}")
                .responds(r#"{ "id": "{{customerId}}", "brand": "{{brand}}", "count": 2, "price": 1.5, "at": "{{now}}" }"#),
        )
        .when(http::get("things/{{customerId}}"))
        .then_body(r#"{ "id": "{{customerId}}", "count": 2, "at": "{{any:datetime}}" }"#)
        .capture("count", "count")
        .then(http::get("things/{{customerId}}").satisfies(|thing: Thing| {
            assert_eq!(thing.count, 2);
            assert!((thing.price - 1.5).abs() < f64::EPSILON);
        }))
        .then_fn(|ctx| async move {
            assert_eq!(ctx.text("count")?, "2");
            let filter = RequestFilter::new("GET", ctx.expand("/things/{{customerId}}")?);
            let recorded = ctx.fixture().mock_server()?.recorded_requests(&filter).await?;
            let headers = recorded[0].raw["headers"].to_string();
            for text in [&ctx.text("customerId")?, "orders-r orders-w:sbx", "\"sbx\""] {
                assert!(headers.contains(text), "'{text}' is not in {headers}");
            }
            assert!(headers.to_lowercase().contains("request-id"), "{headers}");
            scenarify::Result::Ok(())
        })
        .run();
}

#[test]
fn expectations_with_tokens_load_in_native_format() {
    fixture!()
        .scenario()
        .given(mock::expectations(
            r#"[{ "httpRequest": { "method": "GET", "path": "/native/{{customerId}}" },
                 "httpResponse": { "statusCode": 202, "body": { "type": "JSON", "json": { "who": "{{customerId}}" } } } }]"#,
        ))
        .when(http::get("native/{{customerId}}"))
        .then_status(202)
        .then_body_exactly(r#"{ "who": "{{customerId}}" }"#)
        .run();
}

#[test]
fn wrong_status_shows_the_body() {
    let error = fixture!()
        .scenario()
        .named("bad")
        .given(mock::get("/fail/{{customerId}}").responds(r#"{ "title": "nope" }"#).status(400))
        .when(http::get("fail/{{customerId}}"))
        .then_status(200)
        .try_run()
        .unwrap_err();
    assert_contains(
        &error,
        &["Scenario 'bad' failed at When #1 (GET fail/{{customerId}})", "400 Bad Request, expected 200 OK", "nope"],
    );
}

#[test]
fn received_matches_json_body_subset_and_counts() {
    fixture!()
        .scenario()
        .given(mock::post("/deposits/{{customerId}}"))
        .given(http::post("deposits/{{customerId}}", "tests/cases/deposit.json"))
        .when(http::post("deposits/{{customerId}}", r#"{ "amount": 1, "currency": "AUD" }"#))
        .then(mock::received("POST", "/deposits/{{customerId}}").body(r#"{ "amount": 99, "ref": "{{guid}}" }"#).times(1))
        .then(mock::received("POST", "/deposits/{{customerId}}").body(r#"{ "currency": "AUD" }"#).times(2))
        .run();
}

#[test]
fn received_more_often_than_times_fails() {
    let error = fixture!()
        .scenario()
        .given(mock::post("/twice/{{customerId}}"))
        .when_in_order([http::post_empty("twice/{{customerId}}"), http::post_empty("twice/{{customerId}}")])
        .then(mock::received("POST", "/twice/{{customerId}}").times(1).within(Duration::from_millis(300)))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["received 2 matching", "expected 1"]);
}

#[test]
fn a_dot_in_a_query_value_is_not_a_wildcard() {
    fixture!()
        .scenario()
        .given(mock::post("/dot/{{customerId}}"))
        .when(http::post_empty("dot/{{customerId}}?host=aXb"))
        .then(mock::received("POST", "/dot/{{customerId}}").times(1).query("host=aXb"))
        .then(mock::received("POST", "/dot/{{customerId}}").times(0).query("host=a.b"))
        .run();
}

#[test]
fn received_matches_query_parameters() {
    let fixture = fixture!();
    fixture
        .scenario()
        .given(mock::post("/q/{{customerId}}"))
        .when(http::post_empty("q/{{customerId}}?customerId={{customerId}}&brand={{brand}}"))
        .then(mock::received("POST", "/q/{{customerId}}").times(1).query("customerId={{customerId}}&brand={{brand}}"))
        .run();

    let error = fixture
        .scenario()
        .given(mock::post("/q2/{{customerId}}"))
        .when(http::post_empty("q2/{{customerId}}?brand=other"))
        .then(mock::received("POST", "/q2/{{customerId}}").query("brand={{brand}}").within(Duration::from_secs(1)))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["Then #1", "?brand=sbx"]);
}

#[test]
fn one_step_takes_several_checks_contains_and_capture() {
    let fixture = fixture!();
    fixture
        .scenario()
        .given(mock::get("/list/{{customerId}}").responds(r#"[{ "id": "a", "on": false }, { "id": "{{customerId}}", "n": 3 }]"#))
        .when(
            http::get("list/{{customerId}}")
                .contains(r#"{ "id": "{{customerId}}" }"#)
                .matches(r#"[{ "id": "a", "on": "{{absent}}", "n": "{{absent}}" }, { "n": 3 }]"#)
                .satisfies(|items: Vec<Value>| items.len() == 2)
                .capture("first", "$[0].id"),
        )
        .then(http::get("list/{{first}}").status(404).status(405))
        .run();

    let error = fixture
        .scenario()
        .given(mock::get("/list2/{{customerId}}").responds(r#"[{ "id": "a" }]"#))
        .when(http::get("list2/{{customerId}}").contains(r#"{ "id": "b" }"#))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["no element of 1 matched", "$.id: expected \"b\", actual \"a\""]);
}

#[test]
fn contains_within_searches_the_arrays_a_path_selects() {
    let build = |wanted: &str| {
        FIXTURE.as_ref().map(|fixture| {
            fixture
                .scenario()
                .given(
                    mock::get("/m/{{customerId}}")
                        .responds(r#"{ "markets": [{ "s": [{ "id": 1 }] }, { "s": [{ "id": 2 }, { "id": 3 }] }] }"#),
                )
                .when(http::get("m/{{customerId}}").contains_within("markets[*].s", wanted))
        })
    };
    let (Some(found), Some(missing)) = (build(r#"{ "id": 3 }"#), build(r#"{ "id": 9 }"#)) else { return };
    found.run();
    assert_contains(&missing.try_run().unwrap_err(), &["no element of 3 within markets[*].s matched"]);
}

#[test]
fn ignoring_and_unordered_arrays_apply_to_every_comparison() {
    fixture!()
        .scenario()
        .given(mock::get("/o/{{customerId}}").responds(r#"{ "id": 7, "tags": ["b", "a"] }"#))
        .when(
            http::get("o/{{customerId}}").ignoring("id").unordered_arrays().matches_exactly(r#"{ "id": 1, "tags": ["a", "b"] }"#),
        )
        .run();
}

#[test]
fn waiting_given_several_whens_and_eventual_then_capture() {
    let fixture = fixture!();
    let scenario = fixture.scenario();
    let path = scenario.variables().expand_text("/ready/{{customerId}}").unwrap();
    let stub_later = std::thread::spawn({
        let (fixture, path) = (fixture.clone(), path.clone());
        move || {
            std::thread::sleep(Duration::from_millis(500));
            fixture.scenario().when_fn(|_| async {}).then_fn(move |ctx| {
                let path = path.clone();
                async move {
                    let stub = value!({ "httpRequest": { "method": "GET", "path": path }, "httpResponse": { "body": "{\"token\":\"t-1\"}" } });
                    ctx.fixture().mock_server()?.load_expectations(&stub).await
                }
            }).run();
        }
    });

    scenario
        .given(http::get(&path).eventually_within(Duration::from_secs(10)))
        .given(mock::post("/a/{{customerId}}"))
        .given(mock::post("/b/{{customerId}}"))
        .when_in_order([http::post_empty("a/{{customerId}}"), http::post_empty("b/{{customerId}}")])
        .then(mock::received("POST", "/b/{{customerId}}").times(1))
        .then(http::get(&path).eventually().matches(r#"{ "token": "{{any:string}}" }"#).capture("token", "token"))
        .then_fn(|ctx| async move { ctx.text("token").unwrap() == "t-1" })
        .run();
    stub_later.join().unwrap();
}

#[test]
fn received_matches_headers_and_stub_matches_request_body() {
    fixture!()
        .scenario()
        .given(mock::post("/hb/{{customerId}}").responds(r#"{ "kind": "gold" }"#).when_body(r#"{ "tier": "gold" }"#))
        .given(mock::post("/hb/{{customerId}}").responds(r#"{ "kind": "other" }"#))
        .when(http::post("hb/{{customerId}}", r#"{ "tier": "gold", "x": 1 }"#).matches(r#"{ "kind": "gold" }"#))
        .then(http::post("hb/{{customerId}}", r#"{ "tier": "silver" }"#).matches(r#"{ "kind": "other" }"#))
        .then(mock::received("POST", "/hb/{{customerId}}").times(2).headers("userId={{customerId}}&brand={{brand}}"))
        .then(mock::received("POST", "/hb/{{customerId}}").times(0).headers("userId=someone-else"))
        .run();
}

#[test]
fn stubs_match_request_headers_return_scalars_and_steps_check_response_headers() {
    let fixture = fixture!();
    fixture
        .scenario()
        .with("requestId", "trace-1")
        .given(mock::post("/rh/{{customerId}}").responds("\"{{guid}}\"").when_headers("X-Trace={{requestId}}"))
        .given(mock::post("/rh/{{customerId}}").responds("42"))
        .when(
            http::post_empty("rh/{{customerId}}")
                .header("X-Trace", "{{requestId}}")
                .matches("\"{{guid}}\"")
                .has_header("Content-Type", "application/json"),
        )
        .then(http::post_empty("rh/{{customerId}}").matches("42"))
        .run();

    let error = fixture
        .scenario()
        .given(mock::get("/rh2/{{customerId}}").responds("{}"))
        .when(http::get("rh2/{{customerId}}").has_header("X-Missing", "x"))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["header X-Missing expected to contain 'x', was '(missing)'"]);
}

#[test]
fn a_step_can_replace_or_drop_the_identity_headers() {
    fixture!()
        .scenario()
        .given(mock::get("/id/{{customerId}}"))
        .when(http::get("id/{{customerId}}").as_user("u-{{brand}}").scopes("").brand("other"))
        .then(mock::received("GET", "/id/{{customerId}}").times(1).headers("userId=u-sbx&brand=other"))
        .then(mock::received("GET", "/id/{{customerId}}").times(0).headers("auth-claim-scopes=*"))
        .run();
}

#[test]
fn steps_can_call_another_named_service() {
    let fixture = fixture!();
    let expected = value!({ "detail": json::contains("enough funds"), "amount": json::ABSENT });
    fixture
        .scenario()
        .given(mock::get("/other/items/{{customerId}}").responds(r#"{ "detail": "Not enough funds in wallet" }"#))
        .when(http::get("items/{{customerId}}").on("other").matches(expected))
        .run();
    assert!(fixture.service_url("nope").is_err());
}

#[test]
fn standard_api_checks_cover_named_services() {
    let fixture = fixture!();
    standard_api::check_all(fixture);
    standard_api::check(fixture, None, &["other/health"]);
    let missing = std::panic::catch_unwind(|| standard_api::check(fixture, None, &["not-there"]));
    assert!(missing.is_err());
}

#[test]
fn query_values_match_literally_with_star_wildcard_and_body_contains_checks_text() {
    fixture!()
        .scenario()
        .given(mock::get("/lit/{{customerId}}").responds("\"brand-match\"").when_query("brand={{brand}}"))
        .given(mock::get("/lit/{{customerId}}").responds("\"other\""))
        .when(http::get("lit/{{customerId}}?brand={{brand}}").body_contains("brand-match"))
        .then(http::post_empty("lit2/{{customerId}}?url=http://x/a.b?c=1").any_status())
        .then(mock::received("POST", "/lit2/{{customerId}}").times(1).query("url=http://x/a.b?c=1"))
        .then(mock::received("POST", "/lit2/{{customerId}}").times(1).query("url=http://x/*"))
        .then(mock::received("POST", "/lit2/{{customerId}}").times(0).query("url=http://x/aXb?c=1"))
        .run();
}

#[test]
fn gateway_style_fixture_sends_bearer_and_no_identity_headers() {
    let Some(url) = common::mock_url() else { return };
    let gateway = Fixture::start(FixtureOptions {
        default_scopes: Some("ignored-scope".into()),
        default_headers: HashMap::from([("Authorization".into(), "Bearer e2e-token".into())]),
        send_identity_headers: false,
        ..common::options(&url)
    });
    gateway
        .scenario()
        .given(mock::get("/gw/{{customerId}}").responds("{}").when_headers("Authorization=Bearer e2e-token"))
        .when(http::get("gw/{{customerId}}"))
        .then(mock::received("GET", "/gw/{{customerId}}").times(1).headers("Authorization=Bearer e2e-token"))
        .then_fn(|ctx| async move {
            let filter = RequestFilter::new("GET", ctx.expand("/gw/{{customerId}}")?);
            let recorded = ctx.fixture().mock_server()?.recorded_requests(&filter).await?;
            let headers = recorded[0].raw["headers"].to_string().to_lowercase();
            assert!(!headers.contains("auth-claim-scopes") && !headers.contains("\"userid\""), "{headers}");
            scenarify::Result::Ok(())
        })
        .run();
}

#[test]
fn when_concurrently_sends_all_steps() {
    fixture!()
        .scenario()
        .given(mock::post("/cc/{{customerId}}"))
        .when_concurrently((0..3).map(|_| http::post_empty("cc/{{customerId}}")))
        .then(mock::received("POST", "/cc/{{customerId}}").times(3))
        .run();
}

#[test]
fn received_failure_shows_the_nearest_request_diff() {
    let error = fixture!()
        .scenario()
        .given(mock::post("/near/{{customerId}}"))
        .when(http::post("near/{{customerId}}", r#"{ "amount": 5 }"#))
        .then(mock::received("POST", "/near/{{customerId}}").body(r#"{ "amount": 6 }"#).within(Duration::from_secs(1)))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["$.amount: expected 6, actual 5"]);
}

#[test]
fn not_received_passes_for_other_bodies_and_fails_for_a_match() {
    let fixture = fixture!();
    fixture
        .scenario()
        .given(mock::post("/nr/{{customerId}}"))
        .when(http::post("nr/{{customerId}}", r#"{ "amount": 5 }"#))
        .then(mock::received("POST", "/nr/{{customerId}}"))
        .then(mock::not_received("POST", "/nr/{{customerId}}").body(r#"{ "amount": 6 }"#))
        .then(mock::not_received("GET", "/nr/{{customerId}}"))
        .run();

    let error = fixture
        .scenario()
        .given(mock::post("/nr2/{{customerId}}"))
        .when(http::post("nr2/{{customerId}}", r#"{ "amount": 5 }"#))
        .then(mock::received("POST", "/nr2/{{customerId}}"))
        .then(mock::not_received("POST", "/nr2/{{customerId}}"))
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["expected none"]);
}

#[test]
fn clear_path_only_clears_that_path() {
    fixture!()
        .scenario()
        .given(mock::get("/keep/{{customerId}}"))
        .given(mock::get("/drop/{{customerId}}"))
        .when_fn(|ctx| async move { ctx.fixture().mock_server()?.clear_path(&ctx.expand("/drop/{{customerId}}")?).await })
        .then(http::get("keep/{{customerId}}").status(200))
        .then(http::get("drop/{{customerId}}").status(404))
        .run();
}

#[test]
fn capture_keeps_types_and_uses_the_fallback_only_when_absent() {
    let fixture = fixture!();
    fixture
        .scenario()
        .given(mock::get("/cap/{{customerId}}").responds(r#"{ "n": 5 }"#))
        .given(http::get("cap/{{customerId}}"))
        .capture("n", "n")
        .capture_or("m", "m", 0)
        .capture_or("still", "n", 0)
        .given(mock::post("/cap/{{customerId}}"))
        .when(http::post("cap/{{customerId}}", r#"{ "n": "{{n}}", "m": "{{m}}", "still": "{{still}}" }"#))
        .then(mock::received("POST", "/cap/{{customerId}}").body(r#"{ "n": 5, "m": 0, "still": 5 }"#))
        .run();

    let error = fixture
        .scenario()
        .given(mock::get("/cap2/{{customerId}}").responds("{}"))
        .when(http::get("cap2/{{customerId}}").status(200))
        .capture("id", "id")
        .try_run()
        .unwrap_err();
    assert_contains(&error, &["Capture 'id'", "selected nothing"]);
}

/// Reads the raw bytes: some MockServer versions round long numbers before they record them.
#[test]
fn numbers_keep_every_digit_on_the_way_out() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (mut text, mut buffer) = (String::new(), [0; 4096]);
        while !text.ends_with('}') {
            let read = stream.read(&mut buffer).unwrap();
            assert!(read > 0, "the request ended early: {text}");
            text.push_str(std::str::from_utf8(&buffer[..read]).unwrap());
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
        text
    });
    let config = HashMap::from([(BASE_URL_KEY.into(), url)]);
    let fixture = Fixture::unstarted(FixtureOptions { config, ..Default::default() }).unwrap();
    fixture
        .scenario()
        .with("big", value!([12]))
        .when(http::post("numbers", r#"{ "n": 0.1234567890123456789012345678, "list": {{big}} }"#).status(200))
        .run();
    let request = received.join().unwrap();
    assert!(request.contains(r#"{"n":0.1234567890123456789012345678,"list":[12]}"#), "{request}");
}

#[test]
fn block_on_reaches_the_plain_client() {
    let fixture = fixture!();
    let status = block_on(async { fixture.http().get(format!("{}health", fixture.base_url())).send().await.unwrap().status() });
    assert_eq!(status, 200);
}
