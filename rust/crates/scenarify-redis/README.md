# scenarify-redis

Redis steps for [Scenarify](https://github.com/bklooste/Scenarify/tree/main/rust): publish to
[RedisEvents](https://crates.io/crates/redisevents) streams and check what a service published, write and read keys, and
watch pub/sub channels.

```rust,no_run
use std::sync::LazyLock;
use scenarify::{Fixture, FixtureOptions, http};
use scenarify_redis::{RedisFeature, RedisOptions, streams};

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    Fixture::start(FixtureOptions {
        features: vec![RedisFeature::new(RedisOptions {
            publish: vec!["payments".into()],
            record: vec!["orders".into()],
            partitions: [("orders".into(), 2)].into(),
            ..Default::default()
        })],
        ..Default::default()
    })
});

#[test]
fn a_payment_completes_the_order() {
    FIXTURE
        .scenario()
        .given(http::post("v1/orders/{{brand}}", "cases/create.json"))
        .capture("orderId", "$")
        .when(streams::publish("payments", "PaymentTaken", r#"{ "orderId": "{{orderId}}" }"#).key("{{orderId}}"))
        .then(streams::published("orders", "OrderCompleted", r#"{ "orderId": "{{orderId}}" }"#))
        .run();
}
```

- **`partitions` must be the service's own counts.** Otherwise a key goes to a stream the service does not read, or the
  recorder misses some of what it publishes.
- **The recorder sees everything from the fixture's start**, for all tests. Look for an id of your own, such as
  `{{customerId}}`.
- It starts at the end of each stream and saves no positions in Redis. After an error it carries on from the last message
  it saw.
- **A worker with no HTTP listener** is ready once it reads its topic: set `serves_http: false` and
  `readiness: Some(consumer_ready("billing", &["orders"]))`, with the consumer and topic names in full.
- Redis is found through the `Streams:ConnectionString` setting (`Streams__ConnectionString` in the environment).
- Redis 7.4 or later is needed; the `json_*` steps need Redis 8 or the JSON module.

| .NET | Rust |
|---|---|
| `Streams.Publish(topic, body, type)` | `streams::publish(topic, type, body)`; the type is always given |
| `Streams.Published<T>(topic, expected)` | `streams::published(topic, "Full.Type.Name", expected)` |
| `Streams.Published(topic, null, expected)` | `streams::published_any_type(topic, expected)` |
| `headers: "a=1&b=2"` | `.header("a", "1").header("b", "2")` |
| `Redis.Set`, `Redis.Get` and the like | `data::set`, `data::get` |
| `Redis.HashSet` with text that is not JSON | `data::hash_set_text` |
| `Redis.Subscribe`, `Redis.PublishedOn` | `pubsub::subscribe`, `pubsub::published` |
| `Timeout.InfiniteTimeSpan` as the expiry | `.never_expires()` |
| Case records (`PublishThenGet` and similar) | Left out |
