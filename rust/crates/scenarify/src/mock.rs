//! MockServer steps: stubs for the services the one under test calls, and checks on what it sent them.

use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::context::{FnStep, GivenStep, ScenarioContext, Step, ThenStep, step};
use crate::error::{Error, Result};
use crate::json::JsonSource;
use crate::mock_server::{RequestFilter, parse_pairs, with_body};

/// Loads expectations in MockServer's own JSON, from a file or inline.
pub fn expectations(source: impl Into<JsonSource>) -> FnStep {
    let source = source.into();
    step(format!("mock expectations {}", source.describe()), move |context| {
        let source = source.clone();
        async move { context.fixture().mock_server()?.load_expectations(&context.resolve(&source)?).await }
    })
}

/// A GET stub that answers 200.
pub fn get(path: impl Into<String>) -> Stub {
    stub("GET", path)
}

/// A POST stub that answers 200.
pub fn post(path: impl Into<String>) -> Stub {
    stub("POST", path)
}

/// A PUT stub that answers 200.
pub fn put(path: impl Into<String>) -> Stub {
    stub("PUT", path)
}

/// A DELETE stub that answers 200.
pub fn delete(path: impl Into<String>) -> Stub {
    stub("DELETE", path)
}

/// A stub for any method that answers 200.
pub fn stub(method: impl Into<String>, path: impl Into<String>) -> Stub {
    Stub {
        method: method.into(),
        path: path.into(),
        status: 200,
        body: None,
        request_body: None,
        request_headers: None,
        query: None,
    }
}

/// One MockServer expectation, usable as a Given. Tokens expand everywhere.
#[must_use]
pub struct Stub {
    method: String,
    path: String,
    status: u16,
    body: Option<JsonSource>,
    request_body: Option<JsonSource>,
    request_headers: Option<String>,
    query: Option<String>,
}

impl Stub {
    /// Answers with this JSON body.
    pub fn responds(mut self, body: impl Into<JsonSource>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Answers with this status.
    pub fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    /// Answers only requests whose JSON body has these fields.
    pub fn when_body(mut self, body: impl Into<JsonSource>) -> Self {
        self.request_body = Some(body.into());
        self
    }

    /// Answers only requests with these headers, as `Name=value&Other=value`; `*` stands for anything.
    pub fn when_headers(mut self, headers: impl Into<String>) -> Self {
        self.request_headers = Some(headers.into());
        self
    }

    /// Answers only requests with these query parameters, in the same form.
    pub fn when_query(mut self, query: impl Into<String>) -> Self {
        self.query = Some(query.into());
        self
    }

    fn to_expectation(&self, context: &ScenarioContext) -> Result<Value> {
        let mut request = Map::from_iter([
            ("method".to_owned(), Value::from(self.method.as_str())),
            ("path".to_owned(), Value::from(context.expand(&self.path)?)),
        ]);
        if let Some(headers) = &self.request_headers {
            request.insert("headers".into(), parse_pairs(&context.expand(headers)?));
        }
        if let Some(query) = &self.query {
            request.insert("queryStringParameters".into(), parse_pairs(&context.expand(query)?));
        }
        if let Some(body) = &self.request_body {
            request.insert(
                "body".into(),
                json!({ "type": "JSON", "json": context.resolve(body)?, "matchType": "ONLY_MATCHING_FIELDS" }),
            );
        }

        let mut response = json!({ "statusCode": self.status });
        if let Some(body) = &self.body {
            let body = context.resolve(body)?;
            response["headers"] = json!({ "Content-Type": ["application/json"] });
            // MockServer's JSON body only takes objects and arrays, so a bare string or number goes as text.
            response["body"] = if body.is_object() || body.is_array() {
                json!({ "type": "JSON", "json": body })
            } else {
                json!({ "type": "STRING", "string": body.to_string() })
            };
        }
        Ok(json!({ "httpRequest": request, "httpResponse": response }))
    }
}

impl Step for Stub {
    fn describe(&self) -> String {
        format!("mock {} {}", self.method, self.path)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { context.fixture().mock_server()?.load_expectations(&self.to_expectation(context)?).await })
    }
}

impl GivenStep for Stub {}

/// MockServer receives this request, sooner or later. Also works as a Given that waits.
pub fn received(method: impl Into<String>, path: impl Into<String>) -> Received {
    Received { method: method.into(), path: path.into(), body: None, query: None, headers: None, times: None, timeout: None }
}

/// MockServer has not received this request. Checked once, at once: put a step before it that proves the service has
/// finished its work.
pub fn not_received(method: impl Into<String>, path: impl Into<String>) -> NotReceived {
    NotReceived { method: method.into(), path: path.into(), body: None }
}

/// A wait for a request to MockServer.
#[must_use]
pub struct Received {
    method: String,
    path: String,
    body: Option<JsonSource>,
    query: Option<String>,
    headers: Option<String>,
    times: Option<usize>,
    timeout: Option<Duration>,
}

impl Received {
    /// With a JSON body that has everything in `body`.
    pub fn body(mut self, body: impl Into<JsonSource>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// With these query parameters, as `a=1&b=2`; `*` stands for anything.
    pub fn query(mut self, query: impl Into<String>) -> Self {
        self.query = Some(query.into());
        self
    }

    /// With these headers, in the same form.
    pub fn headers(mut self, headers: impl Into<String>) -> Self {
        self.headers = Some(headers.into());
        self
    }

    /// Exactly this many times, instead of at least once.
    pub fn times(mut self, times: usize) -> Self {
        self.times = Some(times);
        self
    }

    /// Waits this long instead of the scenario's timeout.
    pub fn within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

impl Step for Received {
    fn describe(&self) -> String {
        format!("mock received {} {}", self.method, self.path)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let expand = |text: &Option<String>| text.as_deref().map(|text| context.expand(text)).transpose();
            let filter = RequestFilter {
                query: expand(&self.query)?,
                headers: expand(&self.headers)?,
                ..RequestFilter::new(&self.method, context.expand(&self.path)?)
            };
            let body = self.body.as_ref().map(|body| context.resolve(body)).transpose()?;
            let timeout = self.timeout.unwrap_or(context.timeout());
            context.fixture().mock_server()?.received_eventually(&filter, body.as_ref(), self.times, timeout).await.map(drop)
        })
    }
}

impl GivenStep for Received {}
impl ThenStep for Received {}

/// A check that a request never reached MockServer.
#[must_use]
pub struct NotReceived {
    method: String,
    path: String,
    body: Option<JsonSource>,
}

impl NotReceived {
    /// With a JSON body that has everything in `body`; other bodies are allowed.
    pub fn body(mut self, body: impl Into<JsonSource>) -> Self {
        self.body = Some(body.into());
        self
    }
}

impl Step for NotReceived {
    fn describe(&self) -> String {
        format!("mock not received {} {}", self.method, self.path)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let filter = RequestFilter::new(&self.method, context.expand(&self.path)?);
            let body = self.body.as_ref().map(|body| context.resolve(body)).transpose()?;
            let recorded = context.fixture().mock_server()?.recorded_requests(&filter).await?;
            match with_body(&recorded, body.as_ref())?.as_slice() {
                [] => Ok(()),
                found @ [first, ..] => Err(Error::new(format!(
                    "MockServer received {} {} request(s), expected none. First body: {}",
                    found.len(),
                    filter.describe(),
                    first.body.as_deref().unwrap_or("(none)")
                ))),
            }
        })
    }
}

impl ThenStep for NotReceived {}
