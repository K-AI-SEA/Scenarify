use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt;
use redisevents::Connection;
use scenarify::Result;
use tokio::task::JoinHandle;

use crate::error;

/// The messages on one pub/sub channel since it was subscribed.
pub(crate) struct Channel {
    received: Arc<Mutex<Vec<String>>>,
    reader: JoinHandle<()>,
}

impl Channel {
    pub(crate) async fn subscribe(connection: &Connection, name: &str) -> Result<Self> {
        let mut subscription = connection.client().get_async_pubsub().await.map_err(|e| error(&e))?;
        subscription.subscribe(name).await.map_err(|e| error(&e))?;
        let received = Arc::<Mutex<Vec<String>>>::default();
        let buffer = received.clone();
        let reader = tokio::spawn(async move {
            let mut messages = subscription.on_message();
            while let Some(message) = messages.next().await {
                let text = String::from_utf8_lossy(message.get_payload_bytes()).into_owned();
                buffer.lock().unwrap_or_else(PoisonError::into_inner).push(text);
            }
        });
        Ok(Self { received, reader })
    }

    pub(crate) fn messages(&self) -> Vec<String> {
        self.received.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// True once Redis has closed the connection.
    pub(crate) fn is_lost(&self) -> bool {
        self.reader.is_finished()
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
