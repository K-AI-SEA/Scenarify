//! HTTP steps against the service under test.

use std::time::Duration;

use futures_util::future::BoxFuture;
use reqwest::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;

use crate::body_check::BodyCheck;
use crate::context::{GivenStep, HttpResult, ScenarioContext, Step, ThenStep, WhenStep};
use crate::error::{Error, Outcome, Result};
use crate::eventually::eventually;
use crate::fixture::Identity;
use crate::json::{JsonSource, paths};

/// A GET request.
pub fn get(path: impl Into<String>) -> HttpStep {
    HttpStep::new(Method::GET, path.into())
}

/// A POST request with a JSON body.
pub fn post(path: impl Into<String>, body: impl Into<JsonSource>) -> HttpStep {
    send(Method::POST, path).body(body)
}

/// A POST request with no body.
pub fn post_empty(path: impl Into<String>) -> HttpStep {
    send(Method::POST, path)
}

/// A PUT request with a JSON body.
pub fn put(path: impl Into<String>, body: impl Into<JsonSource>) -> HttpStep {
    send(Method::PUT, path).body(body)
}

/// A PATCH request with a JSON body.
pub fn patch(path: impl Into<String>, body: impl Into<JsonSource>) -> HttpStep {
    send(Method::PATCH, path).body(body)
}

/// A DELETE request.
pub fn delete(path: impl Into<String>) -> HttpStep {
    send(Method::DELETE, path)
}

/// A request with any method.
pub fn send(method: Method, path: impl Into<String>) -> HttpStep {
    HttpStep::new(method, path.into())
}

/// One HTTP request and the checks on its response, usable anywhere in a scenario. Any 2xx passes unless a status is set.
///
/// It carries the fixture's scopes and brand, and the scenario's `{{customerId}}` as `userId`, unless overridden.
#[must_use]
pub struct HttpStep {
    method: Method,
    path: String,
    body: Option<JsonSource>,
    headers: Vec<(String, String)>,
    scopes: Option<String>,
    user: Option<String>,
    brand: Option<String>,
    service: Option<String>,
    statuses: Vec<u16>,
    any_status: bool,
    expected_headers: Vec<(String, String)>,
    body_contains: Vec<String>,
    check: BodyCheck,
    captures: Vec<(String, String)>,
    eventually: bool,
    timeout: Option<Duration>,
}

impl HttpStep {
    fn new(method: Method, path: String) -> Self {
        Self {
            method,
            path,
            body: None,
            headers: Vec::new(),
            scopes: None,
            user: None,
            brand: None,
            service: None,
            statuses: Vec::new(),
            any_status: false,
            expected_headers: Vec::new(),
            body_contains: Vec::new(),
            check: BodyCheck::default(),
            captures: Vec::new(),
            eventually: false,
            timeout: None,
        }
    }

    /// Sends this JSON body.
    pub fn body(mut self, body: impl Into<JsonSource>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Adds a request header; tokens expand.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sends these scopes instead of the fixture's; `""` sends none.
    pub fn scopes(mut self, scopes: impl Into<String>) -> Self {
        self.scopes = Some(scopes.into());
        self
    }

    /// Sends this user id instead of `{{customerId}}`; `""` sends none.
    pub fn as_user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// Sends this brand instead of the scenario's; `""` sends none.
    pub fn brand(mut self, brand: impl Into<String>) -> Self {
        self.brand = Some(brand.into());
        self
    }

    /// Calls another service, named in `FixtureOptions::services`.
    pub fn on(mut self, service: impl Into<String>) -> Self {
        self.service = Some(service.into());
        self
    }

    /// Expects this status. Call it again to accept another one too.
    pub fn status(mut self, status: u16) -> Self {
        self.statuses.push(status);
        self
    }

    /// Accepts any status.
    pub fn any_status(mut self) -> Self {
        self.any_status = true;
        self
    }

    /// Expects a response header whose value contains this text, ignoring case.
    pub fn has_header(mut self, name: impl Into<String>, contains: impl Into<String>) -> Self {
        self.expected_headers.push((name.into(), contains.into()));
        self
    }

    /// Expects the raw body, of any content type, to contain this text.
    pub fn body_contains(mut self, text: impl Into<String>) -> Self {
        self.body_contains.push(text.into());
        self
    }

    /// Expects the body to have everything in `expected`; it may have more.
    pub fn matches(mut self, expected: impl Into<JsonSource>) -> Self {
        self.check.matches(expected.into(), false);
        self
    }

    /// Expects the body to equal `expected`.
    pub fn matches_exactly(mut self, expected: impl Into<JsonSource>) -> Self {
        self.check.matches(expected.into(), true);
        self
    }

    /// Expects the body to be an array with an element that matches.
    pub fn contains(mut self, element: impl Into<JsonSource>) -> Self {
        self.check.contains(element.into(), None);
        self
    }

    /// Expects an element that matches in the arrays this path selects, such as `markets[*].selections`.
    pub fn contains_within(mut self, path: impl Into<String>, element: impl Into<JsonSource>) -> Self {
        self.check.contains(element.into(), Some(path.into()));
        self
    }

    /// Checks the body, read as a type. The closure may use `assert!`, or return a `bool` or a `Result`.
    pub fn satisfies<T: DeserializeOwned, R: Outcome>(mut self, assertion: impl Fn(T) -> R + Send + Sync + 'static) -> Self {
        self.check.satisfies(assertion);
        self
    }

    /// Removes this path from both sides before every comparison on this step.
    pub fn ignoring(mut self, path: impl Into<String>) -> Self {
        self.check.options.ignoring.push(path.into());
        self
    }

    /// Compares arrays in any order.
    pub fn unordered_arrays(mut self) -> Self {
        self.check.options.unordered_arrays = true;
        self
    }

    /// Captures a value from the response into `{{name}}` once the checks pass.
    pub fn capture(mut self, name: impl Into<String>, path: impl Into<String>) -> Self {
        self.captures.push((name.into(), path.into()));
        self
    }

    /// Repeats the request until the checks pass or the scenario's timeout passes.
    pub fn eventually(mut self) -> Self {
        self.eventually = true;
        self
    }

    /// Repeats the request until the checks pass or this timeout passes.
    pub fn eventually_within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self.eventually()
    }

    pub(crate) fn has_check(&self) -> bool {
        self.any_status
            || !self.statuses.is_empty()
            || !self.expected_headers.is_empty()
            || !self.body_contains.is_empty()
            || self.check.is_set()
    }

    async fn request(&self, context: &ScenarioContext) -> Result<HttpResult> {
        let variables = context.variables();
        let fixture = context.fixture();
        let path = variables.expand_text(&self.path)?;
        let path = path.trim_start_matches('/');
        let identity = Identity {
            scopes: variables
                .expand_text(self.scopes.as_deref().or(fixture.options().default_scopes.as_deref()).unwrap_or(""))?,
            user: variables.expand_text(self.user.as_deref().unwrap_or("{{customerId}}"))?,
            brand: variables.expand_text(self.brand.as_deref().unwrap_or("{{brand}}"))?,
        };
        let mut request = fixture.request(self.service.as_deref(), self.method.clone(), path, &identity)?;
        for (name, value) in &self.headers {
            let value = variables.expand_text(value)?;
            let name = HeaderName::try_from(name).map_err(|e| Error::new(format!("header '{name}': {e}")))?;
            let value = HeaderValue::try_from(value).map_err(|e| Error::new(format!("header '{name}': {e}")))?;
            request.headers_mut().insert(name, value);
        }

        let target = self.service.as_ref().map(|name| format!("[{name}] ")).unwrap_or_default();
        let mut description = format!("{target}{} /{path}", self.method);
        if let Some(body) = &self.body {
            let text = body.resolve(&variables)?.to_string();
            description = format!("{description} {}", truncate(&text));
            request.headers_mut().entry(CONTENT_TYPE).or_insert(HeaderValue::from_static("application/json; charset=utf-8"));
            *request.body_mut() = Some(text.into());
        }

        let fail = |e: reqwest::Error| Error::new(format!("{description}: {}", Error::from(e)));
        let response = fixture.http().execute(request).await.map_err(fail)?;
        let (status, headers) = (response.status(), response.headers().clone());
        let body = response.text().await.map_err(fail)?;
        Ok(HttpResult { request: description, status, headers, body })
    }

    fn verify(&self, result: &HttpResult, context: &ScenarioContext) -> Result<()> {
        let expected_status =
            if self.statuses.is_empty() { result.status.is_success() } else { self.statuses.contains(&result.status.as_u16()) };
        if !self.any_status && !expected_status {
            let expected = if self.statuses.is_empty() {
                "2xx".to_owned()
            } else {
                let name = |s: &u16| StatusCode::from_u16(*s).map_or_else(|_| s.to_string(), |s| s.to_string());
                self.statuses.iter().map(name).collect::<Vec<_>>().join(" or ")
            };
            return Err(Error::new(format!("{}, expected {expected}.\nBody:\n{}", result.describe(), result.body)));
        }

        for (name, text) in &self.expected_headers {
            let expected = context.expand(text)?;
            let values: Vec<_> = result.headers.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes())).collect();
            let actual = values.join(", ");
            if values.is_empty() || !actual.to_lowercase().contains(&expected.to_lowercase()) {
                let actual = if values.is_empty() { "(missing)" } else { &actual };
                return Err(Error::new(format!(
                    "{}: header {name} expected to contain '{expected}', was '{actual}'. Headers: {:?}",
                    result.describe(),
                    result.headers
                )));
            }
        }

        for text in &self.body_contains {
            let expected = context.expand(text)?;
            if !result.body.contains(&expected) {
                return Err(Error::new(format!(
                    "{}: body does not contain '{expected}'.\nBody:\n{}",
                    result.describe(),
                    truncate(&result.body)
                )));
            }
        }

        if self.check.is_set() {
            self.check.verify(&result.json()?, context, &result.describe())?;
        }
        Ok(())
    }

    async fn attempt(&self, context: &ScenarioContext) -> Result<HttpResult> {
        let result = self.request(context).await?;
        self.verify(&result, context)?;
        Ok(result)
    }
}

impl Step for HttpStep {
    fn describe(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let result = if self.eventually {
                let what = format!("{} {}", self.method, context.expand(&self.path)?);
                eventually(self.timeout.unwrap_or(context.timeout()), &what, || self.attempt(context)).await?
            } else {
                self.attempt(context).await?
            };
            for (name, path) in &self.captures {
                let value = result.json().and_then(|body| paths::select_single(&body, path).cloned());
                context.set(name, value.map_err(|e| capture_error(name, &result, &e))?);
            }
            context.set_last_response(Some(result));
            Ok(())
        })
    }
}

impl GivenStep for HttpStep {}
impl WhenStep for HttpStep {}
impl ThenStep for HttpStep {}

pub(crate) fn capture_error(name: &str, result: &HttpResult, error: &Error) -> Error {
    Error::new(format!("Capture '{name}' from {}: {error}", result.describe()))
}

fn truncate(text: &str) -> String {
    if text.chars().count() > 300 { text.chars().take(300).chain("...".chars()).collect() } else { text.to_owned() }
}
