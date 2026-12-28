use std::collections::HashMap;

use bytes::Bytes;
use redisevents::producer::StreamPublisher;
use redisevents::wire::Keys;
use redisevents::{Connection, PublishOptions, Publisher};
use scenarify::{Error, Result};
use uuid::Uuid;

use crate::error;
use crate::feature::topic_options;

/// Publishes real messages from a test, in place of an upstream service.
///
/// The partition count must be the one the service uses, or a key goes to a stream the service does not read.
pub struct StreamSender(HashMap<String, StreamPublisher>);

impl StreamSender {
    /// A sender for these topics. `partitions` names the topics that have more than one.
    ///
    /// # Errors
    /// When Redis fails, or a topic already has more partitions than given here.
    pub async fn start(connection: &Connection, topics: &[String], partitions: &HashMap<String, u32>) -> Result<Self> {
        let mut publishers = HashMap::new();
        for topic in topics {
            let options = topic_options(topic, partitions)?;
            let publisher = StreamPublisher::new(connection.clone(), Keys::from_env(), topic, options).await;
            publishers.insert(topic.clone(), publisher.map_err(|e| error(&e))?);
        }
        Ok(Self(publishers))
    }

    /// Publishes one message. Without a key it gets a random one.
    ///
    /// # Errors
    /// When the topic is not one of this sender's, the message type is blank, or Redis fails.
    pub async fn publish(
        &self,
        topic: &str,
        message_type: &str,
        key: Option<&str>,
        body: impl Into<Bytes>,
        options: &PublishOptions,
    ) -> Result<()> {
        if message_type.trim().is_empty() {
            return Err(Error::new(format!("Publishing to '{topic}' needs a message type.")));
        }
        let publisher = self.0.get(topic).ok_or_else(|| {
            let known: Vec<_> = self.0.keys().map(String::as_str).collect();
            Error::new(format!("Topic '{topic}' is not configured for publishing. Configured: {}.", known.join(", ")))
        })?;
        let key = key.map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
        publisher.publish(&key, body.into(), message_type, options).await.map(drop).map_err(|e| error(&e))
    }
}
