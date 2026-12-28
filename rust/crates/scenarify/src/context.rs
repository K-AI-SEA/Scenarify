use std::any::Any;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{Error, Outcome, Result};
use crate::fixture::Fixture;
use crate::json::{JsonSource, Variables, matching};

/// Something a scenario does or checks.
pub trait Step: Any + Send + Sync {
    /// A short description for failure messages.
    fn describe(&self) -> String;

    /// Does it.
    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>>;
}

/// A step that may set the stage, before the When.
pub trait GivenStep: Step {}

/// A step that may be the trigger.
pub trait WhenStep: Step {}

/// A step that may check the result, after the When.
pub trait ThenStep: Step {}

impl<S: Step + ?Sized> Step for Box<S> {
    fn describe(&self) -> String {
        (**self).describe()
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        (**self).run(context)
    }
}

impl GivenStep for Box<dyn GivenStep> {}
impl WhenStep for Box<dyn WhenStep> {}
impl ThenStep for Box<dyn ThenStep> {}

/// A step made from a closure; see [`step`].
pub struct FnStep {
    description: String,
    run: Box<dyn Fn(ScenarioContext) -> BoxFuture<'static, Result<()>> + Send + Sync>,
}

/// A step made from an async closure, usable anywhere in a scenario. It may use `assert!`, or return a `bool` or a
/// `Result` with any error.
pub fn step<F, R>(description: impl Into<String>, run: impl Fn(ScenarioContext) -> F + Send + Sync + 'static) -> FnStep
where
    F: Future<Output = R> + Send + 'static,
    R: Outcome,
{
    FnStep {
        description: description.into(),
        run: Box::new(move |context| {
            let future = run(context);
            Box::pin(async move { future.await.into_result() })
        }),
    }
}

impl Step for FnStep {
    fn describe(&self) -> String {
        self.description.clone()
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> BoxFuture<'a, Result<()>> {
        (self.run)(context.clone())
    }
}

impl GivenStep for FnStep {}
impl WhenStep for FnStep {}
impl ThenStep for FnStep {}

/// An HTTP response as a scenario sees it.
#[derive(Clone, Debug)]
pub struct HttpResult {
    /// The request, for failure messages.
    pub request: String,
    /// The status.
    pub status: StatusCode,
    /// The headers.
    pub headers: HeaderMap,
    /// The body as text.
    pub body: String,
}

impl HttpResult {
    /// The body as JSON; null when it is blank.
    ///
    /// # Errors
    /// When the body is not JSON.
    pub fn json(&self) -> Result<Value> {
        matching::parse_actual(&self.body)
    }

    /// The body as a type.
    ///
    /// # Errors
    /// When the body is not JSON of that shape.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_str(&self.body).map_err(|e| Error::new(format!("{}: {e}. Body:\n{}", self.describe(), self.body)))
    }

    /// One line for failure messages.
    #[must_use]
    pub fn describe(&self) -> String {
        format!("{} -> {}", self.request, self.status)
    }
}

/// What the steps of one running scenario share. Cloning it gives another handle to the same scenario.
#[derive(Clone)]
pub struct ScenarioContext(Arc<Shared>);

struct Shared {
    fixture: Fixture,
    timeout: Duration,
    variables: Mutex<Variables>,
    last_response: Mutex<Option<HttpResult>>,
}

/// A closure that panics while holding a lock fails its own scenario; the data is still good.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ScenarioContext {
    pub(crate) fn new(fixture: Fixture, variables: Variables, timeout: Duration) -> Self {
        Self(Arc::new(Shared { fixture, timeout, variables: Mutex::new(variables), last_response: Mutex::new(None) }))
    }

    /// The fixture the scenario runs against.
    #[must_use]
    pub fn fixture(&self) -> &Fixture {
        &self.0.fixture
    }

    /// How long eventual checks wait.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.0.timeout
    }

    /// A copy of the variables as they are now.
    #[must_use]
    pub fn variables(&self) -> Variables {
        lock(&self.0.variables).clone()
    }

    /// Sets a variable for the steps that follow.
    ///
    /// # Panics
    /// As [`Variables::set`].
    #[track_caller]
    pub fn set(&self, name: &str, value: impl Serialize) {
        lock(&self.0.variables).set(name, value);
    }

    /// A variable as text.
    ///
    /// # Errors
    /// When it is not set.
    pub fn text(&self, name: &str) -> Result<String> {
        self.variables().text(name)
    }

    /// Expands the tokens in text such as a path.
    ///
    /// # Errors
    /// When a token is unknown.
    pub fn expand(&self, text: &str) -> Result<String> {
        self.variables().expand_text(text)
    }

    /// Reads JSON test data with its tokens expanded.
    ///
    /// # Errors
    /// As [`JsonSource::resolve`].
    pub fn resolve(&self, source: &JsonSource) -> Result<Value> {
        source.resolve(&self.variables())
    }

    /// The response of the step that ran last, when it was an HTTP step.
    #[must_use]
    pub fn last_response(&self) -> Option<HttpResult> {
        lock(&self.0.last_response).clone()
    }

    pub(crate) fn set_last_response(&self, response: Option<HttpResult>) {
        *lock(&self.0.last_response) = response;
    }
}
