//! Steps for Redis pub/sub channels. Tokens expand in a channel's name; the key prefix is not added.

use scenarify::eventually::eventually;
use scenarify::json::{JsonSource, MatchOptions, matching};
use scenarify::{Error, FnStep, step};
use serde_json::Value;

use crate::feature::RedisFeature;

/// Starts keeping what is published on a channel. Use it as a Given, before the trigger.
pub fn subscribe(channel: impl Into<String>) -> FnStep {
    let channel = channel.into();
    step(format!("subscribe to {channel}"), move |context| {
        let channel = context.expand(&channel);
        async move { context.fixture().feature::<RedisFeature>()?.subscribe(&channel?).await }
    })
}

/// Waits for a message on a subscribed channel that has everything in `expected`.
pub fn published(channel: impl Into<String>, expected: impl Into<JsonSource>) -> FnStep {
    let (channel, expected) = (channel.into(), expected.into());
    step(format!("published on channel {channel}"), move |context| {
        let (channel, expected) = (context.expand(&channel), context.resolve(&expected));
        async move {
            let (channel, expected) = (channel?, expected?);
            let feature = context.fixture().feature::<RedisFeature>()?;
            eventually(context.timeout(), &format!("published on {channel}"), || async {
                let messages = feature.channel_messages(&channel).await?;
                for text in &messages {
                    let actual = serde_json::from_str(text).unwrap_or_else(|_| Value::from(text.as_str()));
                    if matching::is_match(&expected, &actual, &MatchOptions::default())? {
                        return Ok(());
                    }
                }
                let shown: Vec<_> = messages.iter().take(5).map(String::as_str).collect();
                Err(Error::new(format!("No message matched {expected}. Received {}: {}", messages.len(), shown.join(" | "))))
            })
            .await
        }
    })
}
