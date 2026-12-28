//! Steps that write and read keys directly.
//!
//! Prefer the service's API or events: a test that writes the service's keys depends on how it stores them. Tokens expand in
//! keys, fields and values, and [`RedisOptions::key_prefix`](crate::RedisOptions::key_prefix) goes in front of every key.

use std::time::Duration;

use futures_util::future::BoxFuture;
use redis::Cmd;
use scenarify::eventually::eventually;
use scenarify::json::{JsonSource, matching};
use scenarify::{BodyCheck, Error, GivenStep, Result, ScenarioContext, Step, ThenStep, WhenStep};

use crate::error;
use crate::feature::RedisFeature;

/// `SET key json`.
pub fn set(key: impl Into<String>, value: impl Into<JsonSource>) -> Write {
    Write::new("SET", key.into(), vec![Argument::Json(value.into())])
}

/// `SET key text`, for a value that is not JSON.
pub fn set_text(key: impl Into<String>, text: impl Into<String>) -> Write {
    Write::new("SET", key.into(), vec![Argument::Text(text.into())])
}

/// `HSET key field json`.
pub fn hash_set(key: impl Into<String>, field: impl Into<String>, value: impl Into<JsonSource>) -> Write {
    Write::new("HSET", key.into(), vec![Argument::Text(field.into()), Argument::Json(value.into())])
}

/// `HSET key field text`, for a value that is not JSON, such as a time.
pub fn hash_set_text(key: impl Into<String>, field: impl Into<String>, text: impl Into<String>) -> Write {
    Write::new("HSET", key.into(), vec![Argument::Text(field.into()), Argument::Text(text.into())])
}

/// `ZADD key score member`.
pub fn sorted_set_add(key: impl Into<String>, member: impl Into<String>, score: f64) -> Write {
    Write::new("ZADD", key.into(), vec![Argument::Text(score.to_string()), Argument::Text(member.into())])
}

/// `JSON.SET key $ json`. Needs Redis 8 or the JSON module.
pub fn json_set(key: impl Into<String>, value: impl Into<JsonSource>) -> Write {
    json_set_at(key, "$", value)
}

/// `JSON.SET key path json`.
pub fn json_set_at(key: impl Into<String>, path: impl Into<String>, value: impl Into<JsonSource>) -> Write {
    Write::new("JSON.SET", key.into(), vec![Argument::Text(path.into()), Argument::Json(value.into())])
}

/// `GET key`, to check as JSON.
pub fn get(key: impl Into<String>) -> Read {
    Read::new("GET", key.into(), None)
}

/// `HGET key field`, to check as JSON.
pub fn hash_get(key: impl Into<String>, field: impl Into<String>) -> Read {
    Read::new("HGET", key.into(), Some(field.into()))
}

/// `JSON.GET key`, to check as JSON.
pub fn json_get(key: impl Into<String>) -> Read {
    Read::new("JSON.GET", key.into(), None)
}

enum Argument {
    Text(String),
    Json(JsonSource),
}

enum Expiry {
    Default,
    Never,
    In(Duration),
}

/// A step that writes a key, which expires after [`RedisOptions::seed_ttl`](crate::RedisOptions::seed_ttl) unless told
/// otherwise.
#[must_use = "a step does nothing until it is part of a scenario"]
pub struct Write {
    command: &'static str,
    key: String,
    arguments: Vec<Argument>,
    expiry: Expiry,
}

impl Write {
    fn new(command: &'static str, key: String, arguments: Vec<Argument>) -> Self {
        Self { command, key, arguments, expiry: Expiry::Default }
    }

    /// Expires after this long.
    pub fn expires_in(mut self, time: Duration) -> Self {
        self.expiry = Expiry::In(time);
        self
    }

    /// Does not set an expiry.
    pub fn never_expires(mut self) -> Self {
        self.expiry = Expiry::Never;
        self
    }
}

impl Step for Write {
    fn describe(&self) -> String {
        format!("redis {} {}", self.command, self.key)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let feature = context.fixture().feature::<RedisFeature>()?;
            let key = feature.key(context, &self.key)?;
            let mut command = redis::cmd(self.command);
            command.arg(&key);
            for argument in &self.arguments {
                command.arg(match argument {
                    Argument::Text(text) => context.expand(text)?,
                    Argument::Json(source) => context.resolve(source)?.to_string(),
                });
            }
            let mut transaction = redis::pipe();
            transaction.atomic().add_command(command);
            let expiry = match self.expiry {
                Expiry::Default => feature.options().seed_ttl,
                Expiry::Never => None,
                Expiry::In(time) => Some(time),
            };
            if let Some(time) = expiry {
                transaction.cmd("PEXPIRE").arg(&key).arg(u64::try_from(time.as_millis()).unwrap_or(u64::MAX));
            }
            transaction.exec_async(&mut feature.connection()?).await.map_err(|e| error(&e))
        })
    }
}

impl GivenStep for Write {}
impl WhenStep for Write {}
impl ThenStep for Write {}

/// A step that reads a key and checks it as JSON.
#[must_use = "a step does nothing until it is part of a scenario"]
pub struct Read {
    command: &'static str,
    key: String,
    field: Option<String>,
    check: BodyCheck,
    eventually: bool,
    timeout: Option<Duration>,
}

impl Read {
    fn new(command: &'static str, key: String, field: Option<String>) -> Self {
        Self { command, key, field, check: BodyCheck::default(), eventually: false, timeout: None }
    }

    /// Expects the value to have everything in `expected`; it may have more.
    pub fn matches(mut self, expected: impl Into<JsonSource>) -> Self {
        self.check.matches(expected.into(), false);
        self
    }

    /// Expects the value to equal `expected`.
    pub fn matches_exactly(mut self, expected: impl Into<JsonSource>) -> Self {
        self.check.matches(expected.into(), true);
        self
    }

    /// Expects the value to be an array with an element that matches.
    pub fn contains(mut self, element: impl Into<JsonSource>) -> Self {
        self.check.contains(element.into(), None);
        self
    }

    /// Expects an element that matches in the arrays this path selects.
    pub fn contains_within(mut self, path: impl Into<String>, element: impl Into<JsonSource>) -> Self {
        self.check.contains(element.into(), Some(path.into()));
        self
    }

    /// Reads again until the checks pass or the scenario's timeout passes.
    pub fn eventually(mut self) -> Self {
        self.eventually = true;
        self
    }

    /// Reads again until the checks pass or this timeout passes.
    pub fn eventually_within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self.eventually()
    }

    async fn verify(&self, feature: &RedisFeature, command: &Cmd, key: &str, context: &ScenarioContext) -> Result<()> {
        let text: Option<String> = command.query_async(&mut feature.connection()?).await.map_err(|e| error(&e))?;
        let text = text.ok_or_else(|| Error::new(format!("{}: nothing found at {key}", self.describe())))?;
        self.check.verify(&matching::parse_actual(&text)?, context, &format!("{} ({key})", self.describe()))
    }
}

impl Step for Read {
    fn describe(&self) -> String {
        let field = self.field.as_ref().map(|field| format!(" {field}")).unwrap_or_default();
        format!("redis {} {}{field}", self.command, self.key)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if !self.check.is_set() {
                return Err(Error::new(format!("{} needs matches, matches_exactly or contains.", self.describe())));
            }
            let feature = context.fixture().feature::<RedisFeature>()?;
            let key = feature.key(context, &self.key)?;
            let mut command = redis::cmd(self.command);
            command.arg(&key);
            if let Some(field) = &self.field {
                command.arg(context.expand(field)?);
            }
            if !self.eventually {
                return self.verify(feature, &command, &key, context).await;
            }
            let timeout = self.timeout.unwrap_or_else(|| context.timeout());
            eventually(timeout, &self.describe(), || self.verify(feature, &command, &key, context)).await
        })
    }
}

impl GivenStep for Read {}
impl ThenStep for Read {}
