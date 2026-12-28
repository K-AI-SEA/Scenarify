use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::{Future, ready};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use redisevents::config::{ConsumerOptions, InstanceMode, InstanceOptions, StartFrom};
use redisevents::consumer::host::{Streams, StreamsHost};
use redisevents::wire::Keys;
use redisevents::{BatchHandler, Connection, HandleResult, PartitionContext, PositionStore, StreamId, StreamMsg};
use scenarify::json::{MatchOptions, matching};
use scenarify::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::watch;
use uuid::Uuid;

use crate::error;
use crate::feature::topic_options;

/// Messages older than this are dropped.
pub const MAX_AGE: Duration = Duration::from_mins(15);
/// At most this many messages are kept for each topic.
pub const MAX_PER_TOPIC: usize = 20_000;

/// A message a [`StreamRecorder`] saw.
#[derive(Debug)]
pub struct RecordedMessage {
    /// The message type.
    pub message_type: String,
    /// The partition key.
    pub key: String,
    /// The correlation id; empty when there is none.
    pub correlation_id: String,
    /// The headers.
    pub headers: HashMap<String, String>,
    /// The body.
    pub body: Bytes,
    recorded_at: Instant,
    json: OnceLock<Value>,
}

impl RecordedMessage {
    fn new(message: &StreamMsg) -> redisevents::Result<Self> {
        Ok(Self {
            message_type: message.msg_type().to_owned(),
            key: message.partition_key().to_owned(),
            correlation_id: message.correlation_id().to_owned(),
            headers: message.headers().to_vec()?.into_iter().collect(),
            body: message.body().clone(),
            recorded_at: Instant::now(),
            json: OnceLock::new(),
        })
    }

    /// The body as text.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body as JSON; null when it is not JSON.
    pub fn json(&self) -> &Value {
        self.json.get_or_init(|| serde_json::from_slice(&self.body).unwrap_or_default())
    }

    /// The body as a type.
    ///
    /// # Errors
    /// When the body is not JSON of that shape.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| Error::new(format!("the message is not a {}: {e}. Body:\n{}", std::any::type_name::<T>(), self.text())))
    }
}

/// Records every message published to some topics from the moment it starts, so that tests can wait for theirs.
///
/// Messages that do not match a wait stay for the other tests, so a test must look for an id of its own. It starts at the
/// end of each stream and writes no positions to Redis: it never sees an earlier run and leaves nothing for a later one.
pub struct StreamRecorder {
    topics: BTreeMap<String, Arc<Topic>>,
    host: Mutex<Option<StreamsHost>>,
}

/// One topic's messages, and how far each of its partitions has been read.
struct Topic {
    messages: Mutex<VecDeque<Arc<RecordedMessage>>>,
    positions: Mutex<BTreeMap<u32, StreamId>>,
    changed: watch::Sender<()>,
}

/// A panic while holding a lock fails its own test; the data is still good.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Topic {
    fn record(&self, batch: &[StreamMsg]) -> HandleResult {
        let recorded = batch.iter().map(RecordedMessage::new).collect::<redisevents::Result<Vec<_>>>()?;
        {
            let mut messages = lock(&self.messages);
            messages.extend(recorded.into_iter().map(Arc::new));
            while messages.len() > MAX_PER_TOPIC || messages.front().is_some_and(|m| m.recorded_at.elapsed() > MAX_AGE) {
                messages.pop_front();
            }
            lock(&self.positions).extend(batch.iter().map(|message| (message.partition(), message.id())));
        }
        self.changed.send_replace(());
        Ok(())
    }
}

struct Handler(Arc<Topic>);

impl BatchHandler for Handler {
    fn handle_batch(&self, batch: &[StreamMsg], _: &PartitionContext) -> impl Future<Output = HandleResult> + Send {
        ready(self.0.record(batch))
    }
}

/// Keeps positions in memory. With none kept, a consumer that starts from "now" would look for the end of the stream again
/// when an error makes it start over, and miss what was published in between.
struct InMemory(Arc<Topic>);

impl PositionStore for InMemory {
    fn load(&self, _: &str, _: &str) -> impl Future<Output = redisevents::Result<BTreeMap<u32, StreamId>>> + Send {
        ready(Ok(lock(&self.0.positions).clone()))
    }

    /// The handler has recorded them already, together with the messages.
    fn save(&self, _: &str, _: &str, _: &[(u32, StreamId)]) -> impl Future<Output = redisevents::Result<()>> + Send {
        ready(Ok(()))
    }

    fn reset(&self, _: &str, _: &str, _: StreamId, _: Option<u32>) -> impl Future<Output = redisevents::Result<()>> + Send {
        ready(Ok(()))
    }
}

/// The last id a stream has given out, or the start when it does not exist.
async fn tail(connection: &Connection, stream: &str) -> Result<StreamId> {
    let mut redis = connection.shared();
    let exists: bool = redis::cmd("EXISTS").arg(stream).query_async(&mut redis).await.map_err(|e| error(&e))?;
    if !exists {
        return Ok(StreamId::MIN);
    }
    let info: redis::streams::StreamInfoStreamReply =
        redis::cmd("XINFO").arg("STREAM").arg(stream).query_async(&mut redis).await.map_err(|e| error(&e))?;
    StreamId::parse(&info.last_generated_id).map_err(|e| error(&e))
}

impl StreamRecorder {
    /// Starts recording these topics; anything published after this returns is seen. `partitions` names the topics that have
    /// more than one.
    ///
    /// # Errors
    /// When Redis fails, or a topic already has more partitions than given here.
    pub async fn start(connection: &Connection, topics: &[String], partitions: &HashMap<String, u32>) -> Result<Self> {
        let keys = Keys::from_env();
        let consumer = format!("test-recorder-{}", Uuid::new_v4().simple());
        let mut recorded = BTreeMap::new();
        let mut builder = Streams::builder(connection.clone()).keys(keys.clone());
        for name in topics {
            let options = topic_options(name, partitions)?;
            let mut positions = BTreeMap::new();
            for partition in 0..options.partitions {
                let stream = keys.stream(name, partition, options.co_locate_partitions);
                positions.insert(partition, tail(connection, &stream).await?);
            }
            let topic =
                Arc::new(Topic { messages: Mutex::default(), positions: Mutex::new(positions), changed: watch::Sender::new(()) });
            builder = builder
                .topic_options(name, options)
                .topic(name)
                .options(ConsumerOptions {
                    consumer: Some(consumer.clone()),
                    start_from: StartFrom::Stored,
                    // No other consumer has its name, so it needs no leases, and cannot lose one.
                    instances: Some(InstanceOptions {
                        mode: InstanceMode::Static,
                        count: Some(1),
                        index: Some(0),
                        ..InstanceOptions::default()
                    }),
                    ..ConsumerOptions::default()
                })
                .position_store(InMemory(topic.clone()))
                .handler(Handler(topic.clone()));
            recorded.insert(name.clone(), topic);
        }
        let host = builder.spawn().await.map_err(|e| error(&e))?;
        Ok(Self { topics: recorded, host: Mutex::new(Some(host)) })
    }

    /// Stops recording. What was recorded stays.
    pub async fn stop(&self) {
        let host = lock(&self.host).take();
        if let Some(host) = host {
            // A failure that stopped it earlier has been reported by the waits.
            let _ = host.shutdown().await;
        }
    }

    fn topic(&self, name: &str) -> Result<&Topic> {
        self.topics.get(name).map(|topic| &**topic).ok_or_else(|| {
            let known: Vec<_> = self.topics.keys().map(String::as_str).collect();
            Error::new(format!("Topic '{name}' is not recorded. Recorded: {}.", known.join(", ")))
        })
    }

    /// What has been recorded on a topic so far, of one type when given.
    ///
    /// # Errors
    /// When the topic is not recorded.
    pub fn messages(&self, topic: &str, message_type: Option<&str>) -> Result<Vec<Arc<RecordedMessage>>> {
        let messages = lock(&self.topic(topic)?.messages);
        Ok(messages.iter().filter(|m| message_type.is_none_or(|wanted| m.message_type == wanted)).cloned().collect())
    }

    /// Waits for a message that passes `matches`. `description` names it in the failure message.
    ///
    /// # Errors
    /// When none does in time, the topic is not recorded, or `matches` fails.
    pub async fn wait_for(
        &self,
        topic: &str,
        message_type: Option<&str>,
        timeout: Duration,
        description: &str,
        matches: impl Fn(&RecordedMessage) -> Result<bool>,
    ) -> Result<Arc<RecordedMessage>> {
        let mut changed = self.topic(topic)?.changed.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            changed.mark_unchanged();
            for message in self.messages(topic, message_type)? {
                if matches(&message)? {
                    return Ok(message);
                }
            }
            if !matches!(tokio::time::timeout_at(deadline, changed.changed()).await, Ok(Ok(()))) {
                break;
            }
        }
        let of_type = message_type.map(|name| format!(" of type {name}")).unwrap_or_default();
        let count = self.messages(topic, message_type)?.len();
        let stopped = if lock(&self.host).as_ref().is_some_and(StreamsHost::is_running) {
            ""
        } else {
            "\nThe recorder is not running, so it saw nothing new."
        };
        Err(Error::new(format!(
            "No message on '{topic}'{of_type} matched {description} within {}s.\n{count} candidate(s) recorded; types seen on \
             the topic: {}.{stopped}",
            timeout.as_secs_f64(),
            self.types(topic)?
        )))
    }

    fn types(&self, topic: &str) -> Result<String> {
        let mut counts = BTreeMap::<String, usize>::new();
        for message in self.messages(topic, None)? {
            *counts.entry(message.message_type.clone()).or_default() += 1;
        }
        let counts: Vec<_> = counts.iter().map(|(name, count)| format!("{name} x{count}")).collect();
        Ok(if counts.is_empty() { "none".to_owned() } else { counts.join(", ") })
    }

    /// The three messages closest to `expected`, with their differences.
    pub(crate) fn nearest(
        &self,
        topic: &str,
        message_type: Option<&str>,
        expected: &Value,
        options: &MatchOptions,
    ) -> Result<String> {
        let mut nearest = Vec::new();
        for message in self.messages(topic, message_type)? {
            nearest.push((matching::compare(expected, message.json(), options)?, message));
        }
        nearest.sort_by_key(|(found, _)| found.len());
        let shown: Vec<_> = nearest
            .iter()
            .take(3)
            .map(|(found, message)| {
                if found.is_empty() {
                    format!("Same body, but key '{}' and correlation id '{}'", message.key, message.correlation_id)
                } else {
                    matching::format_failure(found, message.json(), &format!("key {}", message.key))
                }
            })
            .collect();
        Ok(if shown.is_empty() { String::new() } else { format!("\nNearest candidates:\n{}", shown.join("\n")) })
    }
}
