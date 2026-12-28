//! Steps that publish to a stream and check what was published. The fixture needs a [`RedisFeature`].

use std::time::Duration;

use futures_util::future::BoxFuture;
use redisevents::PublishOptions;
use scenarify::json::{JsonSource, MatchOptions, matching, paths};
use scenarify::{Error, GivenStep, Outcome, Result, ScenarioContext, Step, ThenStep, WhenStep};
use serde::de::DeserializeOwned;

use crate::feature::RedisFeature;
use crate::recorder::RecordedMessage;

/// Publishes one message. Tokens expand in everything but the topic.
pub fn publish(topic: impl Into<String>, message_type: impl Into<String>, body: impl Into<JsonSource>) -> Publish {
    Publish {
        topic: topic.into(),
        message_type: message_type.into(),
        body: body.into(),
        key: None,
        correlation_id: None,
        headers: Vec::new(),
    }
}

/// Waits for a message of this type whose body has everything in `expected`. As a Given it waits for the stage to be set.
pub fn published(topic: impl Into<String>, message_type: impl Into<String>, expected: impl Into<JsonSource>) -> Published {
    Published::new(topic.into(), Some(message_type.into()), expected.into())
}

/// As [`published`], for a message of any type.
pub fn published_any_type(topic: impl Into<String>, expected: impl Into<JsonSource>) -> Published {
    Published::new(topic.into(), None, expected.into())
}

/// Checks that no message of this type whose body has everything in `expected` has been recorded.
///
/// It looks once, at that moment. Put a step before it that proves the service has finished.
pub fn not_published(topic: impl Into<String>, message_type: impl Into<String>, expected: impl Into<JsonSource>) -> NotPublished {
    NotPublished { topic: topic.into(), message_type: Some(message_type.into()), expected: expected.into() }
}

/// As [`not_published`], for messages of any type.
pub fn not_published_any_type(topic: impl Into<String>, expected: impl Into<JsonSource>) -> NotPublished {
    NotPublished { topic: topic.into(), message_type: None, expected: expected.into() }
}

fn describe(verb: &str, message_type: Option<&str>, topic: &str) -> String {
    format!("{verb} {} on {topic}", message_type.unwrap_or("any type"))
}

fn expand(context: &ScenarioContext, text: Option<&String>) -> Result<Option<String>> {
    text.map(|text| context.expand(text)).transpose()
}

/// A step that publishes; see [`publish`].
#[must_use = "a step does nothing until it is part of a scenario"]
pub struct Publish {
    topic: String,
    message_type: String,
    body: JsonSource,
    key: Option<String>,
    correlation_id: Option<String>,
    headers: Vec<(String, String)>,
}

impl Publish {
    /// The partition key; a random one when this is not called.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// The correlation id.
    pub fn correlation_id(mut self, id: impl Into<String>) -> Self {
        self.correlation_id = Some(id.into());
        self
    }

    /// Adds a message header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

impl Step for Publish {
    fn describe(&self) -> String {
        format!("publish {} to {}", self.body.describe(), self.topic)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut options = PublishOptions::new();
            options.correlation_id = expand(context, self.correlation_id.as_ref())?;
            for (name, value) in &self.headers {
                options = options.header(context.expand(name)?, context.expand(value)?);
            }
            let key = expand(context, self.key.as_ref())?;
            let message_type = context.expand(&self.message_type)?;
            let body = context.resolve(&self.body)?.to_string();
            let sender = context.fixture().feature::<RedisFeature>()?.sender()?;
            sender.publish(&self.topic, &message_type, key.as_deref(), body, &options).await
        })
    }
}

impl GivenStep for Publish {}
impl WhenStep for Publish {}
impl ThenStep for Publish {}

type Assertion = Box<dyn Fn(&RecordedMessage) -> Result<()> + Send + Sync>;

/// A step that waits for a message; see [`published`].
#[must_use = "a step does nothing until it is part of a scenario"]
pub struct Published {
    topic: String,
    message_type: Option<String>,
    expected: JsonSource,
    options: MatchOptions,
    key: Option<String>,
    correlation_id: Option<String>,
    timeout: Option<Duration>,
    assertions: Vec<Assertion>,
    captures: Vec<(String, String)>,
}

impl Published {
    fn new(topic: String, message_type: Option<String>, expected: JsonSource) -> Self {
        Self {
            topic,
            message_type,
            expected,
            options: MatchOptions::default(),
            key: None,
            correlation_id: None,
            timeout: None,
            assertions: Vec::new(),
            captures: Vec::new(),
        }
    }

    /// Expects the body to equal `expected`, instead of having everything in it.
    pub fn exactly(mut self) -> Self {
        self.options.exact = true;
        self
    }

    /// Compares arrays in any order.
    pub fn unordered_arrays(mut self) -> Self {
        self.options.unordered_arrays = true;
        self
    }

    /// Expects this partition key too.
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Expects this correlation id too.
    pub fn with_correlation_id(mut self, id: impl Into<String>) -> Self {
        self.correlation_id = Some(id.into());
        self
    }

    /// Checks the message that matched, read as a type. The closure may use `assert!`, or return a `bool` or a `Result`.
    pub fn satisfies<T: DeserializeOwned, R: Outcome>(mut self, assertion: impl Fn(T) -> R + Send + Sync + 'static) -> Self {
        self.assertions.push(Box::new(move |message| assertion(message.parse()?).into_result()));
        self
    }

    /// Captures a value from the body of the message that matched into `{{name}}`.
    pub fn capture(mut self, name: impl Into<String>, path: impl Into<String>) -> Self {
        self.captures.push((name.into(), path.into()));
        self
    }

    /// Waits this long, instead of the scenario's timeout.
    pub fn within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

impl Step for Published {
    fn describe(&self) -> String {
        describe("published", self.message_type.as_deref(), &self.topic)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let expected = context.resolve(&self.expected)?;
            let message_type = expand(context, self.message_type.as_ref())?;
            let message_type = message_type.as_deref();
            let key = expand(context, self.key.as_ref())?;
            let correlation_id = expand(context, self.correlation_id.as_ref())?;
            let mut description = expected.to_string();
            for (name, wanted) in [("key", &key), ("correlation id", &correlation_id)] {
                if let Some(wanted) = wanted {
                    description = format!("{description} with {name} '{wanted}'");
                }
            }

            let recorder = context.fixture().feature::<RedisFeature>()?.recorder()?;
            let timeout = self.timeout.unwrap_or_else(|| context.timeout());
            let found = recorder.wait_for(&self.topic, message_type, timeout, &description, |message| {
                Ok(key.as_ref().is_none_or(|key| message.key == *key)
                    && correlation_id.as_ref().is_none_or(|id| message.correlation_id == *id)
                    && matching::is_match(&expected, message.json(), &self.options)?)
            });
            let message = match found.await {
                Ok(message) => message,
                Err(e) => {
                    let nearest = recorder.nearest(&self.topic, message_type, &expected, &self.options)?;
                    return Err(Error::new(format!("{e}{nearest}")));
                }
            };
            for assertion in &self.assertions {
                assertion(&message)?;
            }
            for (name, path) in &self.captures {
                context.set(name, paths::select_single(message.json(), path)?);
            }
            Ok(())
        })
    }
}

impl GivenStep for Published {}
impl ThenStep for Published {}

/// A step that checks a message is absent; see [`not_published`].
#[must_use = "a step does nothing until it is part of a scenario"]
pub struct NotPublished {
    topic: String,
    message_type: Option<String>,
    expected: JsonSource,
}

impl Step for NotPublished {
    fn describe(&self) -> String {
        describe("not published", self.message_type.as_deref(), &self.topic)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let expected = context.resolve(&self.expected)?;
            let message_type = expand(context, self.message_type.as_ref())?;
            let recorder = context.fixture().feature::<RedisFeature>()?.recorder()?;
            let mut hits = Vec::new();
            for message in recorder.messages(&self.topic, message_type.as_deref())? {
                if matching::is_match(&expected, message.json(), &MatchOptions::default())? {
                    hits.push(message.text());
                }
            }
            match hits.first() {
                None => Ok(()),
                Some(first) => Err(Error::new(format!(
                    "{} message(s) on '{}' matched {expected}, expected none. First: {first}",
                    hits.len(),
                    self.topic
                ))),
            }
        })
    }
}

impl ThenStep for NotPublished {}
