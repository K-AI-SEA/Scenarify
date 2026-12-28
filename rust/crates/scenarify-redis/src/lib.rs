#![doc = include_str!("../README.md")]

mod channel;
pub mod data;
mod feature;
pub mod pubsub;
mod recorder;
mod sender;
pub mod streams;

pub use feature::{RedisFeature, RedisOptions, consumer_ready};
pub use recorder::{MAX_AGE, MAX_PER_TOPIC, RecordedMessage, StreamRecorder};
pub use redis;
pub use redisevents::PublishOptions;
pub use sender::StreamSender;

use scenarify::Error;

/// The error with its causes: `redisevents` keeps the Redis failure in the source.
fn error(e: &dyn std::error::Error) -> Error {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.contains(&text) {
            message = format!("{message}: {text}");
        }
        source = cause.source();
    }
    Error::new(message)
}
