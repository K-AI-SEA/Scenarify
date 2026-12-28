use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use redis::aio::ConnectionManager;
use redisevents::Connection;
use redisevents::config::TopicOptions;
use redisevents::connection::stackexchange::to_redis_url;
use redisevents::wire::Keys;
use scenarify::eventually::eventually;
use scenarify::{Error, Fixture, FixtureFeature, Readiness, Result, ScenarioContext};
use tokio::sync::{Mutex, OnceCell};

use crate::channel::Channel;
use crate::error;
use crate::recorder::StreamRecorder;
use crate::sender::StreamSender;

/// What a [`RedisFeature`] connects to.
#[derive(Clone, Debug)]
pub struct RedisOptions {
    /// Topics the tests publish to.
    pub publish: Vec<String>,
    /// Topics the tests check.
    pub record: Vec<String>,
    /// The partition count of each topic that has more than one. It must be the service's.
    pub partitions: HashMap<String, u32>,
    /// `host:port` with the options .NET services use, or a `redis://` URL. Without it, the setting
    /// `Streams:ConnectionString`, then `ConnectionStrings:Redis`, then `test-redis:6379`.
    pub connection_string: Option<String>,
    /// Put in front of every key in [`data`](crate::data) steps; tokens expand.
    pub key_prefix: String,
    /// When data written by a step expires, unless the step says; `None` for never. 10 minutes by default.
    pub seed_ttl: Option<Duration>,
}

impl Default for RedisOptions {
    fn default() -> Self {
        Self {
            publish: Vec::new(),
            record: Vec::new(),
            partitions: HashMap::new(),
            connection_string: None,
            key_prefix: String::new(),
            seed_ttl: Some(Duration::from_secs(600)),
        }
    }
}

/// Redis for a fixture: a sender, a recorder and a connection for the steps in this crate.
pub struct RedisFeature {
    options: RedisOptions,
    started: OnceCell<Started>,
    channels: Mutex<HashMap<String, Arc<Channel>>>,
}

struct Started {
    connection: Connection,
    sender: StreamSender,
    recorder: StreamRecorder,
}

impl RedisFeature {
    /// The feature, to list in `FixtureOptions::features`.
    #[must_use]
    pub fn new(options: RedisOptions) -> Arc<Self> {
        Arc::new(Self { options, started: OnceCell::new(), channels: Mutex::default() })
    }

    /// The options it was built with.
    #[must_use]
    pub fn options(&self) -> &RedisOptions {
        &self.options
    }

    fn started(&self) -> Result<&Started> {
        self.started.get().ok_or_else(|| Error::new("RedisFeature has not started."))
    }

    /// The sender for the `publish` topics.
    ///
    /// # Errors
    /// Before the fixture has started.
    pub fn sender(&self) -> Result<&StreamSender> {
        self.started().map(|started| &started.sender)
    }

    /// The recorder of the `record` topics.
    ///
    /// # Errors
    /// Before the fixture has started.
    pub fn recorder(&self) -> Result<&StreamRecorder> {
        self.started().map(|started| &started.recorder)
    }

    /// A connection for commands the steps do not cover.
    ///
    /// # Errors
    /// Before the fixture has started.
    pub fn connection(&self) -> Result<ConnectionManager> {
        self.started().map(|started| started.connection.shared())
    }

    /// Whether a running instance of this consumer owns a partition of the topic. Give both names in full, as the service
    /// passes them to `redisevents`.
    ///
    /// # Errors
    /// Before the fixture has started, or when Redis fails.
    pub async fn owns_partition(&self, topic: &str, consumer: &str) -> Result<bool> {
        let key = Keys::from_env().ownership(topic, consumer);
        let fields: Vec<String> =
            redis::cmd("HKEYS").arg(key).query_async(&mut self.connection()?).await.map_err(|e| error(&e))?;
        // The other fields, `i:<instance>`, are instances that are running and may own nothing.
        Ok(fields.iter().any(|field| field.parse::<u32>().is_ok()))
    }

    /// A key as the [`data`](crate::data) steps use it: with the prefix, and its tokens expanded.
    ///
    /// # Errors
    /// When a token is unknown.
    pub fn key(&self, context: &ScenarioContext, key: &str) -> Result<String> {
        context.expand(&format!("{}{key}", self.options.key_prefix))
    }

    /// Keeps every message published on a channel from now on. Does nothing when it is subscribed already.
    ///
    /// # Errors
    /// Before the fixture has started, or when Redis fails.
    pub async fn subscribe(&self, channel: &str) -> Result<()> {
        let mut channels = self.channels.lock().await;
        if channels.get(channel).is_none_or(|existing| existing.is_lost()) {
            let subscribed = Channel::subscribe(&self.started()?.connection, channel).await?;
            channels.insert(channel.to_owned(), Arc::new(subscribed));
        }
        Ok(())
    }

    /// The messages received on a channel since it was subscribed.
    ///
    /// # Errors
    /// When it is not subscribed, or the subscription was lost.
    pub async fn channel_messages(&self, channel: &str) -> Result<Vec<String>> {
        let subscribed = self.channels.lock().await.get(channel).cloned().ok_or_else(|| {
            Error::new(format!("Channel '{channel}' is not subscribed: add .given(pubsub::subscribe(...)) first."))
        })?;
        if subscribed.is_lost() {
            return Err(Error::new(format!("Redis closed the subscription to '{channel}', so messages may be missing.")));
        }
        Ok(subscribed.messages())
    }
}

impl FixtureFeature for RedisFeature {
    fn start<'a>(&'a self, fixture: &'a Fixture) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let options = &self.options;
            for topic in options.partitions.keys() {
                if !options.publish.contains(topic) && !options.record.contains(topic) {
                    return Err(Error::new(format!("partitions names '{topic}', which is not a publish or record topic.")));
                }
            }
            let settings = fixture.config();
            let address = options
                .connection_string
                .as_deref()
                .or_else(|| settings.get("Streams:ConnectionString"))
                .or_else(|| settings.get("ConnectionStrings:Redis"))
                .unwrap_or("test-redis:6379");
            let url = if address.contains("://") { address.to_owned() } else { to_redis_url(address).map_err(|e| error(&e))? };
            let client = redis::Client::open(url).map_err(|e| Error::new(format!("the Redis address is not valid: {e}")))?;
            // A plain connection first: the managed one retries for a long time without saying why. Half the start-up time, so
            // that the reason is what gets reported.
            let waiting_for = format!("connecting to Redis at {}", client.get_connection_info().addr());
            eventually(fixture.options().startup_timeout / 2, &waiting_for, || async {
                client.get_multiplexed_async_connection().await.map(drop).map_err(|e| error(&e))
            })
            .await?;
            let connection = Connection::from_client(client).await.map_err(|e| error(&e))?;
            let sender = StreamSender::start(&connection, &options.publish, &options.partitions).await?;
            let recorder = StreamRecorder::start(&connection, &options.record, &options.partitions).await?;
            let started = Started { connection, sender, recorder };
            self.started.set(started).map_err(|_| Error::new("RedisFeature was started twice: give each fixture its own."))
        })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            self.channels.lock().await.clear();
            if let Some(started) = self.started.get() {
                started.recorder.stop().await;
            }
        })
    }
}

/// Ready once this consumer owns a partition of each topic: for a worker with no HTTP listener, in
/// `FixtureOptions::readiness`.
///
/// A consumer that starts at the beginning of a topic misses nothing published after this. Give the names in full. The
/// options need a [`RedisFeature`]. For more than one consumer, call [`RedisFeature::owns_partition`] in a
/// [`Readiness::new`].
#[must_use]
pub fn consumer_ready(consumer: &str, topics: &[&str]) -> Readiness {
    let consumer = consumer.to_owned();
    let topics: Vec<String> = topics.iter().map(|&topic| topic.to_owned()).collect();
    Readiness::new(move |fixture| {
        let (consumer, topics) = (consumer.clone(), topics.clone());
        async move {
            for topic in &topics {
                if !fixture.feature::<RedisFeature>()?.owns_partition(topic, &consumer).await? {
                    return Err(Error::new(format!("consumer '{consumer}' owns no partition of '{topic}'")));
                }
            }
            Ok(())
        }
    })
}

pub(crate) fn topic_options(topic: &str, partitions: &HashMap<String, u32>) -> Result<TopicOptions> {
    let options = TopicOptions::default();
    let partitions = partitions.get(topic).copied().unwrap_or(options.partitions);
    if partitions == 0 {
        return Err(Error::new(format!("Topic '{topic}' needs at least one partition.")));
    }
    Ok(TopicOptions { partitions, ..options })
}
