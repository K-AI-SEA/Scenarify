use std::any::Any;
use std::future::Future;
use std::time::Duration;

use futures_util::future::try_join_all;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::context::{GivenStep, ScenarioContext, Step, ThenStep, WhenStep, step};
use crate::error::{Error, Outcome, Result};
use crate::eventually::default_timeout;
use crate::fixture::Fixture;
use crate::http::{HttpStep, capture_error};
use crate::json::{JsonSource, Variables, paths};
use crate::runtime::{block_on, catch, on_runtime};

/// A test as Given, When, Then: any number of Givens, exactly one When, then the checks.
///
/// ```no_run
/// # use scenarify::{Fixture, http};
/// # fn example(fixture: &Fixture) {
/// fixture
///     .scenario()
///     .when(http::post("v1/orders/{{brand}}", "cases/orders/create.json"))
///     .capture("orderId", "$")
///     .then(http::get("v1/orders/{{brand}}/{{orderId}}").matches(r#"{ "status": "Pending" }"#))
///     .run();
/// # }
/// ```
///
/// Putting the steps in the wrong order panics where the mistake is.
#[must_use = "a scenario does nothing until .run()"]
pub struct Scenario {
    fixture: Fixture,
    variables: Variables,
    name: Option<String>,
    timeout: Option<Duration>,
    givens: Vec<Arrange<dyn GivenStep>>,
    when: Option<Arrange<dyn WhenStep>>,
    thens: Vec<Box<dyn ThenStep>>,
}

struct Arrange<S: ?Sized> {
    captures: Vec<Capture>,
    step: Box<S>,
}

struct Capture {
    name: String,
    path: String,
    fallback: Option<Value>,
}

impl Scenario {
    pub(crate) fn new(fixture: Fixture) -> Self {
        let variables = fixture.new_variables();
        Self { fixture, variables, name: None, timeout: None, givens: Vec::new(), when: None, thens: Vec::new() }
    }

    /// The variables it starts with.
    #[must_use]
    pub fn variables(&self) -> &Variables {
        &self.variables
    }

    /// Names it in failure messages, for tests that run several.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the variable `{{name}}`.
    ///
    /// # Panics
    /// As [`Variables::set`].
    #[track_caller]
    pub fn with(mut self, name: &str, value: impl Serialize) -> Self {
        self.variables.set(name, value);
        self
    }

    /// Sets `{{name}}` to JSON test data, such as a file, that is read each time it is used.
    ///
    /// # Panics
    /// As [`Variables::set_source`].
    #[track_caller]
    pub fn with_source(mut self, name: &str, source: impl Into<JsonSource>) -> Self {
        self.variables.set_source(name, source);
        self
    }

    /// How long eventual checks wait.
    pub fn within(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Sets the stage; runs before the When, in the order added.
    ///
    /// # Panics
    /// After the When.
    #[track_caller]
    pub fn given(mut self, step: impl GivenStep) -> Self {
        assert!(self.when.is_none(), "Given steps must come before the When.");
        self.givens.push(Arrange { captures: Vec::new(), step: Box::new(step) });
        self
    }

    /// Sets the stage with an async closure; see [`step`].
    ///
    /// # Panics
    /// After the When.
    #[track_caller]
    pub fn given_fn<F, R>(self, run: impl Fn(ScenarioContext) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = R> + Send + 'static,
        R: Outcome,
    {
        self.given(step("given", run))
    }

    /// The trigger under test.
    ///
    /// # Panics
    /// When there is one already.
    #[track_caller]
    pub fn when(mut self, step: impl WhenStep) -> Self {
        assert!(
            self.when.is_none(),
            "A scenario has exactly one When (the trigger under test). Move earlier steps to .given(...), or pass a run of \
             actions as one trigger with .when_in_order([first, second])."
        );
        self.when = Some(Arrange { captures: Vec::new(), step: Box::new(step) });
        self
    }

    /// An async closure as the trigger; see [`step`].
    ///
    /// # Panics
    /// When there is a When already.
    #[track_caller]
    pub fn when_fn<F, R>(self, run: impl Fn(ScenarioContext) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = R> + Send + 'static,
        R: Outcome,
    {
        self.when(step("when", run))
    }

    /// A trigger that is several actions, one after the other. Box them when their types differ.
    ///
    /// # Panics
    /// When there is a When already.
    #[track_caller]
    pub fn when_in_order<S: WhenStep>(self, steps: impl IntoIterator<Item = S>) -> Self {
        self.when(Several { steps: steps.into_iter().collect(), concurrent: false })
    }

    /// A trigger that is several actions at the same time.
    ///
    /// # Panics
    /// When there is a When already, or fewer than two steps.
    #[track_caller]
    pub fn when_concurrently<S: WhenStep>(self, steps: impl IntoIterator<Item = S>) -> Self {
        let steps: Vec<S> = steps.into_iter().collect();
        assert!(steps.len() > 1, "when_concurrently needs at least two steps.");
        self.when(Several { steps, concurrent: true })
    }

    /// A check; checks run after the When, in the order added.
    ///
    /// # Panics
    /// Before the When.
    #[track_caller]
    pub fn then(mut self, step: impl ThenStep) -> Self {
        assert!(self.when.is_some(), "Then must come after the When.");
        self.thens.push(Box::new(step));
        self
    }

    /// An async closure as a check; see [`step`].
    ///
    /// # Panics
    /// Before the When.
    #[track_caller]
    pub fn then_fn<F, R>(self, run: impl Fn(ScenarioContext) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = R> + Send + 'static,
        R: Outcome,
    {
        self.then(step("then", run))
    }

    /// The When's response has this status, instead of any 2xx.
    ///
    /// # Panics
    /// When the When is not an HTTP step.
    #[track_caller]
    pub fn then_status(self, status: u16) -> Self {
        self.change_when("then_status", |http| http.status(status))
    }

    /// The When's response body has everything in `expected`.
    ///
    /// # Panics
    /// When the When is not an HTTP step.
    #[track_caller]
    pub fn then_body(self, expected: impl Into<JsonSource>) -> Self {
        self.change_when("then_body", |http| http.matches(expected))
    }

    /// The When's response body equals `expected`.
    ///
    /// # Panics
    /// When the When is not an HTTP step.
    #[track_caller]
    pub fn then_body_exactly(self, expected: impl Into<JsonSource>) -> Self {
        self.change_when("then_body_exactly", |http| http.matches_exactly(expected))
    }

    /// The When's response body, read as a type, passes this check.
    ///
    /// # Panics
    /// When the When is not an HTTP step.
    #[track_caller]
    pub fn then_body_satisfies<T: DeserializeOwned, R: Outcome>(
        self,
        assertion: impl Fn(T) -> R + Send + Sync + 'static,
    ) -> Self {
        self.change_when("then_body_satisfies", |http| http.satisfies(assertion))
    }

    #[track_caller]
    fn change_when(mut self, method: &str, change: impl FnOnce(HttpStep) -> HttpStep) -> Self {
        let http = self.when.as_mut().and_then(|when| (&mut *when.step as &mut dyn Any).downcast_mut::<HttpStep>());
        let Some(http) = http else {
            panic!("{method} must come after an HTTP When.");
        };
        let taken = std::mem::replace(http, crate::http::get(""));
        *http = change(taken);
        self
    }

    /// Captures a value from the response of the Given or When just added into `{{name}}`, with its JSON type.
    ///
    /// # Panics
    /// When there is no Given or When yet.
    #[track_caller]
    pub fn capture(self, name: impl Into<String>, path: impl Into<String>) -> Self {
        self.add_capture(Capture { name: name.into(), path: path.into(), fallback: None })
    }

    /// Like [`Scenario::capture`], with a value to use when the path is absent.
    ///
    /// # Panics
    /// When there is no Given or When yet, or the value cannot be written as JSON.
    #[track_caller]
    pub fn capture_or(self, name: impl Into<String>, path: impl Into<String>, fallback: impl Serialize) -> Self {
        let fallback = serde_json::to_value(fallback).expect("the fallback can be written as JSON");
        self.add_capture(Capture { name: name.into(), path: path.into(), fallback: Some(fallback) })
    }

    #[track_caller]
    fn add_capture(mut self, capture: Capture) -> Self {
        let captures = match (&mut self.when, self.givens.last_mut()) {
            (Some(when), _) => &mut when.captures,
            (None, Some(given)) => &mut given.captures,
            (None, None) => panic!("capture must follow a Given or When HTTP step."),
        };
        captures.push(capture);
        self
    }

    /// Runs the scenario.
    ///
    /// # Panics
    /// When a step fails, naming the step; or when called from async code.
    #[track_caller]
    pub fn run(self) {
        if let Err(e) = self.try_run() {
            panic!("{e}");
        }
    }

    /// Runs the scenario and returns the failure instead of panicking.
    ///
    /// # Errors
    /// When a step fails or the scenario checks nothing.
    ///
    /// # Panics
    /// When called from async code; use [`Scenario::run_async`] there.
    #[track_caller]
    pub fn try_run(self) -> Result<()> {
        block_on(self.execute())
    }

    /// Runs the scenario from async code, on Scenarify's own runtime.
    ///
    /// # Errors
    /// As [`Scenario::try_run`].
    pub async fn run_async(self) -> Result<()> {
        on_runtime(self.execute()).await
    }

    async fn execute(self) -> Result<()> {
        let Some(when) = self.when else {
            return Err(Error::new("A scenario needs a When."));
        };
        let checks_response = (&*when.step as &dyn Any).downcast_ref::<HttpStep>().is_none_or(HttpStep::has_check);
        if self.thens.is_empty() && !checks_response {
            return Err(Error::new("A scenario needs at least one Then (or then_status/then_body)."));
        }

        let context = ScenarioContext::new(self.fixture, self.variables, self.timeout.unwrap_or_else(default_timeout));
        let name = self.name.map_or_else(|| "Scenario".to_owned(), |name| format!("Scenario '{name}'"));
        let failed = |phase: &str, index: usize, step: String, e: Error| {
            Error::new(format!("{name} failed at {phase} #{} ({step}).\n{e}", index + 1))
        };
        for (index, given) in self.givens.iter().enumerate() {
            arrange(&*given.step, &given.captures, &context)
                .await
                .map_err(|e| failed("Given", index, given.step.describe(), e))?;
        }
        arrange(&*when.step, &when.captures, &context).await.map_err(|e| failed("When", 0, when.step.describe(), e))?;
        for (index, then) in self.thens.iter().enumerate() {
            catch(then.run(&context)).await.map_err(|e| failed("Then", index, then.describe(), e))?;
        }
        Ok(())
    }
}

async fn arrange<S: Step + ?Sized>(step: &S, captures: &[Capture], context: &ScenarioContext) -> Result<()> {
    context.set_last_response(None);
    catch(step.run(context)).await?;
    if captures.is_empty() {
        return Ok(());
    }
    let response = context
        .last_response()
        .ok_or_else(|| Error::new(format!("capture needs an HTTP response, but {} did not produce one.", step.describe())))?;
    for capture in captures {
        let value = response.json().and_then(|body| match &capture.fallback {
            Some(fallback) if paths::select(&body, &capture.path)?.is_empty() => Ok(fallback.clone()),
            _ => paths::select_single(&body, &capture.path).cloned(),
        });
        context.set(&capture.name, value.map_err(|e| capture_error(&capture.name, &response, &e))?);
    }
    Ok(())
}

struct Several<S> {
    steps: Vec<S>,
    concurrent: bool,
}

impl<S: WhenStep> Step for Several<S> {
    fn describe(&self) -> String {
        let names: Vec<_> = self.steps.iter().map(Step::describe).collect();
        if self.concurrent { format!("concurrently: {}", names.join(", ")) } else { names.join(" then ") }
    }

    fn run<'a>(&'a self, context: &'a ScenarioContext) -> futures_util::future::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if self.concurrent {
                return try_join_all(self.steps.iter().map(|step| step.run(context))).await.map(drop);
            }
            for step in &self.steps {
                step.run(context).await?;
            }
            Ok(())
        })
    }
}

impl<S: WhenStep> WhenStep for Several<S> {}
