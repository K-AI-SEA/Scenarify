//! The C# `StreamTests`, plus what is particular to this version. Needs a real Redis: set `SCENARIFY_TEST_REDIS`.

mod common;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use common::address;
use redisevents::config::{ConsumerOptions, StartFrom, TopicOptions};
use redisevents::consumer::host::Streams;
use redisevents::{Connection, StreamMsg};
use scenarify::eventually::eventually;
use scenarify::{Error, Fixture, FixtureOptions, Result, block_on, json};
use scenarify_redis::{
    PublishOptions, RedisFeature, RedisOptions, StreamRecorder, StreamSender, consumer_ready, data, pubsub, redis, streams,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(10);
const ORDERS: &str = "orders";
const TWO_PARTITIONS: &str = "orders-2p";
const ORDER_PLACED: &str = "Tests.OrderPlaced";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderPlaced {
    order_id: String,
    customer_id: String,
    amount: f64,
    items: Vec<String>,
}

fn order(id: &str, amount: f64) -> OrderPlaced {
    OrderPlaced { order_id: id.into(), customer_id: "c-1".into(), amount, items: vec!["a".into()] }
}

fn start(options: RedisOptions) -> Fixture {
    Fixture::start(worker(options))
}

fn worker(options: RedisOptions) -> FixtureOptions {
    FixtureOptions {
        serves_http: false,
        brand: "sbx".into(),
        startup_timeout: Duration::from_secs(15),
        features: vec![RedisFeature::new(options)],
        ..Default::default()
    }
}

static FIXTURE: LazyLock<Option<Fixture>> = LazyLock::new(|| {
    let topics = vec![ORDERS.to_owned(), TWO_PARTITIONS.to_owned()];
    Some(start(RedisOptions {
        publish: topics.clone(),
        record: topics,
        partitions: [(TWO_PARTITIONS.to_owned(), 2)].into(),
        connection_string: Some(address()?),
        ..Default::default()
    }))
});

macro_rules! fixture {
    () => {
        match &*FIXTURE {
            Some(fixture) => fixture,
            None => return,
        }
    };
}

fn feature(fixture: &Fixture) -> &RedisFeature {
    fixture.feature().unwrap()
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

async fn connect() -> Connection {
    Connection::connect(&format!("redis://{}", address().unwrap())).await.unwrap()
}

async fn send(sender: &StreamSender, topic: &str, order: &OrderPlaced, options: &PublishOptions) {
    let body = serde_json::to_vec(order).unwrap();
    sender.publish(topic, ORDER_PLACED, Some(&order.order_id), body, options).await.unwrap();
}

fn place(fixture: &Fixture, order: &OrderPlaced, options: &PublishOptions) {
    block_on(send(feature(fixture).sender().unwrap(), ORDERS, order, options));
}

async fn wait_for(recorder: &StreamRecorder, topic: &str, order_id: &str) -> OrderPlaced {
    let matches = |m: &scenarify_redis::RecordedMessage| Ok(m.parse::<OrderPlaced>().is_ok_and(|o| o.order_id == order_id));
    recorder.wait_for(topic, Some(ORDER_PLACED), WAIT, "the order", matches).await.unwrap().parse().unwrap()
}

#[test]
fn a_typed_message_goes_through_the_sender_and_the_recorder() {
    let fixture = fixture!();
    let sent = order(&id(), 12.5);
    place(fixture, &sent, &PublishOptions::new().correlation_id("corr-1"));
    let recorder = feature(fixture).recorder().unwrap();
    let received = block_on(wait_for(recorder, ORDERS, &sent.order_id));
    assert!((received.amount - 12.5).abs() < f64::EPSILON);
    let messages = recorder.messages(ORDERS, Some(ORDER_PLACED)).unwrap();
    let message = messages.iter().find(|m| m.key == sent.order_id).unwrap();
    assert_eq!(message.correlation_id, "corr-1");
}

#[test]
fn messages_that_do_not_match_stay_for_later_waits() {
    let fixture = fixture!();
    let (first, second) = (id(), id());
    place(fixture, &order(&first, 1.0), &PublishOptions::new());
    place(fixture, &order(&second, 2.0), &PublishOptions::new());
    let recorder = feature(fixture).recorder().unwrap();
    block_on(wait_for(recorder, ORDERS, &second));
    block_on(wait_for(recorder, ORDERS, &first));
}

async fn keys(connection: &Connection, pattern: &str) -> BTreeSet<String> {
    redis::cmd("KEYS").arg(pattern).query_async(&mut connection.shared()).await.unwrap()
}

#[test]
fn the_recorder_starts_at_the_end_and_saves_no_positions() {
    if address().is_none() {
        return;
    }
    block_on(async {
        let connection = connect().await;
        let topic = format!("tail-{}", id());
        let (topics, partitions) = ([topic.clone()], HashMap::from([(topic.clone(), 2)]));
        let sender = StreamSender::start(&connection, &topics, &partitions).await.unwrap();
        for _ in 0..20 {
            send(&sender, &topic, &order(&id(), 1.0), &PublishOptions::new()).await;
        }
        let recorder = StreamRecorder::start(&connection, &topics, &partitions).await.unwrap();
        let after: BTreeSet<_> = (0..20).map(|_| id()).collect();
        for id in &after {
            send(&sender, &topic, &order(id, 1.0), &PublishOptions::new()).await;
        }
        for id in &after {
            wait_for(&recorder, &topic, id).await;
        }
        // Longer than the interval at which a consumer writes its positions.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        recorder.stop().await;
        assert_eq!(recorder.messages(&topic, None).unwrap().iter().map(|m| m.key.clone()).collect::<BTreeSet<_>>(), after);

        let wire = redisevents::wire::Keys::from_env();
        let positions = keys(&connection, &format!("*{topic}*")).await;
        assert!(positions.iter().all(|key| !key.starts_with(&format!("{}p", wire.prefix()))), "{positions:?}");
        assert!(positions.contains(&wire.topic_meta(&topic)), "{positions:?}");
    });
}

fn check(passed: bool, message: &str) -> Result<()> {
    if passed { Ok(()) } else { Err(Error::new(message)) }
}

#[test]
fn the_sender_partitions_as_a_consumer_expects() {
    if address().is_none() {
        return;
    }
    for partitions in [None, Some(2)] {
        block_on(async {
            let connection = connect().await;
            let topic = format!("parity-{}", id());
            let seen = Arc::new(Mutex::new(BTreeSet::new()));
            let into = seen.clone();
            let consumer = Streams::builder(connection.clone())
                .topic_options(&topic, TopicOptions { partitions: partitions.unwrap_or(1), ..Default::default() })
                .topic(&topic)
                .options(ConsumerOptions { start_from_when_missing: StartFrom::Now, ..Default::default() })
                .message_fn(move |message: StreamMsg, _| {
                    into.lock().unwrap().insert(message.body().to_vec());
                    async { Ok(()) }
                })
                .spawn()
                .await
                .unwrap();
            let counts = partitions.map(|count| (topic.clone(), count)).into_iter().collect();
            let sender = StreamSender::start(&connection, std::slice::from_ref(&topic), &counts).await.unwrap();
            for n in 0..20 {
                sender.publish(&topic, "Parity", None, format!("{{\"n\":{n}}}"), &PublishOptions::new()).await.unwrap();
            }
            eventually(WAIT, "all consumed", || async { check(seen.lock().unwrap().len() == 20, "still missing some") })
                .await
                .unwrap();
            consumer.shutdown().await.unwrap();
        });
    }
}

#[test]
fn a_topic_with_a_colon_uses_all_its_partitions() {
    if address().is_none() {
        return;
    }
    block_on(async {
        let connection = connect().await;
        let topic = format!("scenarify:colon-{}", id());
        let (topics, partitions) = ([topic.clone()], HashMap::from([(topic.clone(), 3)]));
        let recorder = StreamRecorder::start(&connection, &topics, &partitions).await.unwrap();
        let sender = StreamSender::start(&connection, &topics, &partitions).await.unwrap();
        for _ in 0..30 {
            send(&sender, &topic, &order(&id(), 1.0), &PublishOptions::new()).await;
        }
        assert_eq!(keys(&connection, &format!("*s:{{{topic}}}:*")).await.len(), 3);
        eventually(WAIT, "all recorded", || async { check(recorder.messages(&topic, None)?.len() == 30, "still missing some") })
            .await
            .unwrap();
        recorder.stop().await;
    });
}

#[test]
fn publish_then_published_with_a_key_and_a_capture() {
    let body = r#"{ "orderId": "{{orderId}}", "customerId": "{{customerId}}", "amount": 12.5, "items": ["x", "y"] }"#;
    fixture!()
        .scenario()
        .with("orderId", id())
        .when(streams::publish(TWO_PARTITIONS, ORDER_PLACED, body).key("{{customerId}}"))
        .then(
            streams::published(TWO_PARTITIONS, ORDER_PLACED, r#"{ "orderId": "{{orderId}}", "items": ["x", "y"] }"#)
                .with_key("{{customerId}}")
                .satisfies(|order: OrderPlaced| assert!((order.amount - 12.5).abs() < f64::EPSILON))
                .capture("amount", "amount"),
        )
        .then_fn(|context| async move { context.text("amount").unwrap() == "12.5" })
        .run();
}

#[test]
fn a_failed_satisfies_fails_the_step() {
    let error = fixture!()
        .scenario()
        .when(streams::publish(ORDERS, "Any", r#"{ "id": "{{guid}}" }"#))
        .then(streams::published(ORDERS, "Any", r#"{ "id": "{{guid}}" }"#).satisfies(|_: serde_json::Value| false))
        .try_run()
        .unwrap_err();
    assert!(error.message().contains("Then #1 (published Any on orders)"), "{error}");
}

#[test]
fn a_typed_source_is_published_and_matched() {
    let sent = order(&id(), 3.0);
    let expected = serde_json::json!({ "orderId": sent.order_id });
    fixture!()
        .scenario()
        .when(streams::publish(ORDERS, ORDER_PLACED, json::from(&sent)))
        .then(streams::published(ORDERS, ORDER_PLACED, expected))
        .run();
}

#[test]
fn exactly_and_unordered_arrays_change_the_comparison() {
    let run = |step: fn() -> streams::Published| {
        FIXTURE
            .as_ref()
            .unwrap()
            .scenario()
            .when(streams::publish(ORDERS, "Compare", r#"{ "id": "{{guid}}", "items": [1, 2] }"#))
            .then(step().within(Duration::from_millis(300)))
            .try_run()
    };
    fixture!();
    run(|| streams::published(ORDERS, "Compare", r#"{ "id": "{{guid}}", "items": [2, 1] }"#).unordered_arrays()).unwrap();
    run(|| streams::published(ORDERS, "Compare", r#"{ "id": "{{guid}}", "items": [2, 1] }"#)).unwrap_err();
    run(|| streams::published(ORDERS, "Compare", r#"{ "id": "{{guid}}", "items": [1, 2] }"#).exactly()).unwrap();
    run(|| streams::published(ORDERS, "Compare", r#"{ "id": "{{guid}}" }"#).exactly()).unwrap_err();
}

#[test]
fn a_timeout_shows_the_nearest_messages() {
    let fixture = fixture!();
    let sent = order(&id(), 5.0);
    place(fixture, &sent, &PublishOptions::new());
    block_on(wait_for(feature(fixture).recorder().unwrap(), ORDERS, &sent.order_id));
    let published = |expected: &str| {
        streams::published(ORDERS, ORDER_PLACED, expected).with_key("{{key}}").within(Duration::from_millis(300))
    };
    let run = |key: &str, step| {
        let scenario = fixture.scenario().with("orderId", &sent.order_id).with("key", key);
        scenario.when_fn(|_| async {}).then(step).try_run().unwrap_err().to_string()
    };
    let text = run(&sent.order_id, published(r#"{ "orderId": "{{orderId}}", "amount": 6 }"#));
    assert!(text.contains("Nearest candidates") && text.contains("$.amount: expected 6, actual 5"), "{text}");
    assert!(text.contains(&format!("{ORDER_PLACED} x")), "{text}");
    let text = run("other", published(r#"{ "orderId": "{{orderId}}" }"#));
    assert!(text.contains(&format!("Same body, but key '{}'", sent.order_id)), "{text}");
}

#[test]
fn publish_sends_headers() {
    fixture!()
        .scenario()
        .when(
            streams::publish(ORDERS, "WithHeaders", r#"{ "id": "{{guid}}" }"#)
                .header("CustomDelay", "10")
                .header("CustomJobName", "job-{{guid}}"),
        )
        .then(streams::published(ORDERS, "WithHeaders", r#"{ "id": "{{guid}}" }"#))
        .then_fn(|context| async move {
            let id = context.text("guid").unwrap();
            let messages = feature(context.fixture()).recorder().unwrap().messages(ORDERS, Some("WithHeaders")).unwrap();
            let message = messages.iter().find(|m| m.text().contains(&id)).unwrap();
            assert_eq!(message.headers["CustomDelay"], "10");
            assert_eq!(message.headers["CustomJobName"], format!("job-{id}"));
        })
        .run();
}

#[test]
fn published_can_ask_for_a_correlation_id() {
    let fixture = fixture!();
    let order_id = id();
    place(fixture, &order(&order_id, 1.0), &PublishOptions::new().correlation_id("other"));
    fixture
        .scenario()
        .with("orderId", &order_id)
        .when(streams::publish(ORDERS, ORDER_PLACED, json::from(order(&order_id, 2.0))).correlation_id("{{orderId}}-close"))
        .then(
            streams::published(ORDERS, ORDER_PLACED, r#"{ "orderId": "{{orderId}}" }"#)
                .with_correlation_id("{{orderId}}-close")
                .satisfies(|order: OrderPlaced| (order.amount - 2.0).abs() < f64::EPSILON),
        )
        .run();
}

#[test]
fn not_published_passes_for_other_bodies_and_fails_for_a_match() {
    let scenario = || {
        fixture_or_panic()
            .scenario()
            .when(streams::publish(ORDERS, "Absent", r#"{ "id": "{{guid}}", "amount": 1 }"#))
            .then(streams::published_any_type(ORDERS, r#"{ "id": "{{guid}}" }"#))
    };
    fixture!();
    scenario()
        .then(streams::not_published(ORDERS, "Absent", r#"{ "id": "{{guid}}", "amount": 2 }"#))
        .then(streams::not_published(ORDERS, "Other", r#"{ "id": "{{guid}}" }"#))
        .run();
    for step in [
        streams::not_published(ORDERS, "Absent", r#"{ "id": "{{guid}}" }"#),
        streams::not_published_any_type(ORDERS, r#"{ "id": "{{guid}}" }"#),
    ] {
        let error = scenario().then(step).try_run().unwrap_err();
        assert!(error.message().contains("expected none"), "{error}");
    }
}

fn fixture_or_panic() -> &'static Fixture {
    FIXTURE.as_ref().unwrap()
}

#[test]
fn published_works_as_a_given() {
    let fixture = fixture!();
    let sent = order(&id(), 1.0);
    place(fixture, &sent, &PublishOptions::new());
    fixture
        .scenario()
        .with("orderId", &sent.order_id)
        .given(streams::published(ORDERS, ORDER_PLACED, r#"{ "orderId": "{{orderId}}" }"#))
        .given(data::sorted_set_add("zs:{{customerId}}", "{{orderId}}", 5.0))
        .when_fn(|_| async {})
        .then_fn(|context| async move {
            let (key, member) = (context.expand("zs:{{customerId}}").unwrap(), context.text("orderId").unwrap());
            let score: f64 = command(&context, &["ZSCORE", &key, &member]).await;
            assert!((score - 5.0).abs() < f64::EPSILON);
        })
        .run();
}

async fn command<T: redis::FromRedisValue>(context: &scenarify::ScenarioContext, words: &[&str]) -> T {
    let mut command = redis::cmd(words[0]);
    for word in &words[1..] {
        command.arg(word);
    }
    command.query_async(&mut feature(context.fixture()).connection().unwrap()).await.unwrap()
}

#[test]
fn written_keys_expire_unless_told_otherwise() {
    fixture!()
        .scenario()
        .given(data::set("ttl:{{customerId}}", r#"{ "a": 1 }"#))
        .given(data::sorted_set_add("ttl-z:{{customerId}}", "m", 1.0).expires_in(Duration::from_secs(60)))
        .given(data::hash_set("ttl-h:{{customerId}}", "f", "{}").never_expires())
        .when_fn(|_| async {})
        .then(data::set("ttl:{{customerId}}", r#"{ "a": 2 }"#))
        .then(data::get("ttl:{{customerId}}").matches(r#"{ "a": 2 }"#))
        .then_fn(|context| async move {
            for (key, expected) in [("ttl", 540..=600), ("ttl-z", 1..=60), ("ttl-h", -1..=-1)] {
                let key = context.expand(&format!("{key}:{{{{customerId}}}}")).unwrap();
                let ttl: i64 = command(&context, &["TTL", &key]).await;
                assert!(expected.contains(&ttl), "{key}: {ttl}");
            }
        })
        .then_fn(|context| async move {
            let key = context.expand("ttl-h:{{customerId}}").unwrap();
            command::<i64>(&context, &["DEL", &key]).await == 1
        })
        .run();
}

#[test]
fn the_key_prefix_applies_to_writes_and_reads() {
    let Some(address) = address() else { return };
    let options = RedisOptions { connection_string: Some(address), key_prefix: "test:{{brand}}:".into(), ..Default::default() };
    let fixture = start(options);
    fixture
        .scenario()
        .given(data::json_set("doc:{{customerId}}", r#"{ "items": [{ "id": 1 }, { "id": 2 }] }"#))
        .when_fn(|_| async {})
        .then(data::json_get("doc:{{customerId}}").contains_within("items", r#"{ "id": 2 }"#))
        .then_fn(|context| async move {
            for (key, exists) in [("test:sbx:doc:{{customerId}}", 1), ("doc:{{customerId}}", 0)] {
                let key = context.expand(key).unwrap();
                assert_eq!(command::<i64>(&context, &["EXISTS", &key]).await, exists, "{key}");
            }
        })
        .run();
    block_on(fixture.stop());
}

#[test]
fn a_channel_message_is_seen_after_subscribing() {
    let channel = "test:{{brand}}:wallet:{{customerId}}";
    fixture!()
        .scenario()
        .given(pubsub::subscribe(channel))
        .when_fn(move |context| async move {
            let (channel, body) = (context.expand(channel).unwrap(), context.expand(r#"{"id":"{{guid}}","amount":5}"#).unwrap());
            command::<i64>(&context, &["PUBLISH", &channel, &body]).await == 1
        })
        .then(pubsub::published(channel, r#"{ "amount": 5 }"#))
        .run();
    let error = fixture_or_panic()
        .scenario()
        .within(Duration::from_millis(200))
        .when_fn(|_| async {})
        .then(pubsub::published(channel, "{}"))
        .try_run()
        .unwrap_err();
    assert!(error.message().contains("is not subscribed"), "{error}");
}

#[test]
fn keys_are_written_and_read() {
    fixture!()
        .scenario()
        .given(data::set("unit:{{customerId}}", r#"{ "customerId": "{{customerId}}", "limit": 10 }"#))
        .given(data::hash_set("unit-hash:{{customerId}}", "{{brand}}", r#"{ "tier": "gold" }"#))
        .given(data::hash_set("unit-file:{{customerId}}", "f", "tests/cases/tier.json"))
        .given(data::set_text("unit-text:{{customerId}}", "\"{{brand}}\""))
        .when_fn(|_| async {})
        .then(data::get("unit:{{customerId}}").matches_exactly(r#"{ "customerId": "{{customerId}}", "limit": 10 }"#))
        .then(data::hash_get("unit-hash:{{customerId}}", "{{brand}}").eventually().matches(r#"{ "tier": "gold" }"#))
        .then(data::hash_get("unit-file:{{customerId}}", "f").matches_exactly(r#"{ "tier": "silver" }"#))
        .then(data::get("unit-text:{{customerId}}").matches_exactly(r#""sbx""#))
        .run();
}

#[test]
fn a_missing_key_and_a_read_that_checks_nothing_fail() {
    let run = |step| fixture_or_panic().scenario().when_fn(|_| async {}).then(step).try_run().unwrap_err().to_string();
    fixture!();
    let text = run(data::get("missing:{{guid}}").matches("{}"));
    assert!(text.contains("nothing found at missing:"), "{text}");
    let text = run(data::get("missing:{{guid}}"));
    assert!(text.contains("needs matches"), "{text}");
}

#[test]
fn plain_text_in_a_hash_is_stored_as_it_is() {
    for text in ["2026-01-02T03:04:05.0000000Z", "a:b:c", "1.2.3"] {
        fixture!()
            .scenario()
            .given(data::hash_set_text("unit-plain:{{customerId}}", "f", text))
            .when_fn(|_| async {})
            .then_fn(move |context| async move {
                let key = context.expand("unit-plain:{{customerId}}").unwrap();
                assert_eq!(command::<String>(&context, &["HGET", &key, "f"]).await, text);
            })
            .run();
    }
}

#[test]
fn mistakes_in_the_options_are_named() {
    let Some(address) = address() else { return };
    let start = |options: RedisOptions| {
        let fixture = Fixture::unstarted(worker(RedisOptions { connection_string: Some(address.clone()), ..options })).unwrap();
        block_on(fixture.initialize()).unwrap_err().to_string()
    };
    let text = start(RedisOptions { partitions: [("typo".to_owned(), 2)].into(), ..Default::default() });
    assert!(text.contains("'typo'"), "{text}");
    let text =
        start(RedisOptions { record: vec!["none".into()], partitions: [("none".to_owned(), 0)].into(), ..Default::default() });
    assert!(text.contains("at least one partition"), "{text}");
    let fixture = fixture!();
    let error = fixture.scenario().when(streams::publish("unknown", "T", "{}")).then_fn(|_| async {}).try_run().unwrap_err();
    assert!(error.message().contains("not configured for publishing"), "{error}");
    assert!(feature(fixture).recorder().unwrap().messages("unknown", None).is_err());
}

#[test]
fn an_unreachable_redis_is_named_in_the_failure() {
    let options = RedisOptions { connection_string: Some("localhost:1".into()), ..Default::default() };
    let fixture = Fixture::unstarted(FixtureOptions { startup_timeout: Duration::from_secs(2), ..worker(options) }).unwrap();
    let error = block_on(fixture.initialize()).unwrap_err();
    assert!(error.message().contains("localhost:1"), "{error}");
}

#[test]
fn a_worker_is_ready_once_it_owns_a_partition_of_every_topic() {
    let Some(address) = address() else { return };
    let (topic, already_read) = (format!("ready-{}", id()), format!("ready-{}", id()));
    let options = |startup_timeout| FixtureOptions {
        readiness: Some(consumer_ready("billing", &[&already_read, &topic])),
        startup_timeout,
        ..worker(RedisOptions { connection_string: Some(address.clone()), ..Default::default() })
    };
    let consume = |connection: Connection, topic: &str, name: &'static str| {
        Streams::builder(connection)
            .topic(topic)
            .options(ConsumerOptions { start_from_when_missing: StartFrom::Beginning, ..Default::default() })
            .consumer(name)
            .message_fn(|_: StreamMsg, _| async { Ok(()) })
            .spawn()
    };
    let first = block_on(async { consume(connect().await, &already_read, "billing").await.unwrap() });
    let too_early = Fixture::unstarted(options(Duration::from_secs(2))).unwrap();
    let error = block_on(too_early.initialize()).unwrap_err();
    assert!(error.message().contains(&format!("'billing' owns no partition of '{topic}'")), "{error}");
    block_on(async {
        let connection = connect().await;
        let other = consume(connection.clone(), &topic, "other").await.unwrap();
        let fixture = Fixture::unstarted(options(Duration::from_secs(15))).unwrap();
        let ready = fixture.initialize();
        let late = async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert!(!feature(&fixture).owns_partition(&topic, "billing").await.unwrap(), "another consumer's claim counted");
            consume(connection.clone(), &topic, "billing").await.unwrap()
        };
        let (ready, billing) = futures_util::future::join(ready, late).await;
        ready.unwrap();
        assert!(feature(&fixture).owns_partition(&topic, "billing").await.unwrap());
        billing.shutdown().await.unwrap();
        other.shutdown().await.unwrap();
        first.shutdown().await.unwrap();
        fixture.stop().await;
    });
}
