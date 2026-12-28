use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::context::ScenarioContext;
use crate::error::{Error, Outcome, Result, panic_message};
use crate::json::{JsonSource, MatchOptions, matching, paths};

type Assertion = Box<dyn Fn(&Value) -> Result<()> + Send + Sync>;

enum Check {
    Matches { expected: JsonSource, exact: bool },
    Contains { element: JsonSource, within: Option<String> },
    Satisfies(Assertion),
}

/// The checks a step applies to a JSON body, for crates that add steps of their own.
#[derive(Default)]
pub struct BodyCheck {
    checks: Vec<Check>,
    /// How every comparison is made, except for `exact`, which each check sets itself.
    pub options: MatchOptions,
}

impl BodyCheck {
    /// True once there is something to check.
    #[must_use]
    pub fn is_set(&self) -> bool {
        !self.checks.is_empty()
    }

    /// The body has everything in `expected`, or equals it when `exact`.
    pub fn matches(&mut self, expected: JsonSource, exact: bool) {
        self.checks.push(Check::Matches { expected, exact });
    }

    /// The body, or the arrays that `within` selects, has an element that matches.
    pub fn contains(&mut self, element: JsonSource, within: Option<String>) {
        self.checks.push(Check::Contains { element, within });
    }

    /// The body, read as a type, passes this check.
    pub fn satisfies<T: DeserializeOwned, R: Outcome>(&mut self, assertion: impl Fn(T) -> R + Send + Sync + 'static) {
        self.checks.push(Check::Satisfies(Box::new(move |actual| {
            // Parsed from text: with every digit kept, some types do not read back from a `Value`.
            let value = serde_json::from_str(&actual.to_string())
                .map_err(|e| Error::new(format!("the body is not a {}: {e}", std::any::type_name::<T>())))?;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assertion(value).into_result()))
                .unwrap_or_else(|payload| Err(panic_message(payload.as_ref())))
        })));
    }

    /// Runs the checks in the order they were added.
    ///
    /// # Errors
    /// At the first check that fails; `description` says what was being checked.
    pub fn verify(&self, actual: &Value, context: &ScenarioContext, description: &str) -> Result<()> {
        for check in &self.checks {
            match check {
                Check::Matches { expected, exact } => {
                    let options = MatchOptions { exact: *exact, ..self.options.clone() };
                    matching::check(
                        &context.resolve(expected)?,
                        actual,
                        &options,
                        &format!("{description} vs {}", expected.describe()),
                    )?;
                }
                Check::Contains { element, within } => {
                    self.verify_contains(&context.resolve(element)?, within.as_deref(), actual, description)?;
                }
                Check::Satisfies(assertion) => {
                    assertion(actual).map_err(|e| Error::new(format!("{description}: {e}\nActual:\n{actual:#}")))?;
                }
            }
        }
        Ok(())
    }

    fn verify_contains(&self, expected: &Value, within: Option<&str>, actual: &Value, description: &str) -> Result<()> {
        let candidates: Vec<&Value> = match (within, actual) {
            (Some(path), _) => paths::select(actual, path)?
                .into_iter()
                .flat_map(|(_, node)| node.as_array().map_or_else(|| vec![node], |items| items.iter().collect()))
                .collect(),
            (None, Value::Array(items)) => items.iter().collect(),
            (None, _) => {
                return Err(Error::new(format!("{description}: expected an array containing {expected}, got:\n{actual:#}")));
            }
        };

        let mut nearest: Option<(Vec<_>, &Value)> = None;
        for candidate in &candidates {
            let found = matching::compare(expected, candidate, &self.options)?;
            if found.is_empty() {
                return Ok(());
            }
            if nearest.as_ref().is_none_or(|(best, _)| found.len() < best.len()) {
                nearest = Some((found, candidate));
            }
        }
        let place = within.map(|path| format!(" within {path}")).unwrap_or_default();
        let detail = match nearest {
            Some((found, element)) => format!("Nearest element:\n{}", matching::format_failure(&found, element, "")),
            None => format!("Nothing to search{place}. Body:\n{actual:#}"),
        };
        Err(Error::new(format!("{description}: no element of {}{place} matched {expected}.\n{detail}", candidates.len())))
    }
}
