use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Map, Value};

use super::Variables;
use crate::error::{Error, Result};

/// A piece of JSON test data. Anywhere a body, an expectation or an expected result is accepted, this is too.
///
/// A string converts by its look: text that is JSON (`{`, `[`, `"`, a number, `true`, `false` or `null`) is inline,
/// anything else is a file path. Use [`file()`] or [`inline`] to say which.
#[derive(Clone, Debug)]
pub struct JsonSource(Kind);

#[derive(Clone, Debug)]
enum Kind {
    File(PathBuf),
    Inline(String),
    Value(Value),
    Patched(Box<JsonSource>, Box<JsonSource>),
    Formatted(Box<JsonSource>, Vec<(String, Value)>),
    Array(Vec<JsonSource>),
}

/// A file, relative to the current directory. Under `cargo test` that is the folder of the package's `Cargo.toml`.
pub fn file(path: impl Into<PathBuf>) -> JsonSource {
    JsonSource(Kind::File(path.into()))
}

/// An inline JSON literal. Tokens may be quoted or not.
pub fn inline(json: impl Into<String>) -> JsonSource {
    JsonSource(Kind::Inline(json.into()))
}

/// A typed value; tokens inside its strings expand.
///
/// # Panics
/// When the value cannot be written as JSON.
#[track_caller]
pub fn from(value: impl Serialize) -> JsonSource {
    JsonSource(Kind::Value(to_value(value)))
}

/// An array of sources, each with its tokens expanded.
#[must_use]
pub fn array<S: Into<JsonSource>>(items: impl IntoIterator<Item = S>) -> JsonSource {
    JsonSource(Kind::Array(items.into_iter().map(Into::into).collect()))
}

/// A template whose tokens come from the fields of `values` first, then from the scenario's variables.
///
/// # Panics
/// When `values` is not an object.
#[track_caller]
pub fn format(template: impl Into<JsonSource>, values: impl Serialize) -> JsonSource {
    let Value::Object(values) = to_value(values) else {
        panic!("json::format needs an object of values");
    };
    JsonSource(Kind::Formatted(Box::new(template.into()), values.into_iter().collect()))
}

/// `target` with `patch` merged over it; see [`JsonSource::patch`].
pub fn patch(target: impl Into<JsonSource>, patch: impl Into<JsonSource>) -> JsonSource {
    target.into().patch(patch)
}

#[track_caller]
pub(crate) fn to_value(value: impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_else(|e| panic!("the value cannot be written as JSON: {e}"))
}

impl JsonSource {
    /// This JSON with `patch` merged over it, after tokens expand: objects merge, null removes a property, anything else
    /// replaces. An empty object inside the patch replaces too.
    #[must_use]
    pub fn patch(self, patch: impl Into<JsonSource>) -> Self {
        Self(Kind::Patched(Box::new(self), Box::new(patch.into())))
    }

    /// A short description for failure messages.
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.0 {
            Kind::File(path) => path.display().to_string(),
            Kind::Inline(_) => "inline JSON".to_owned(),
            Kind::Value(_) => "a typed value".to_owned(),
            Kind::Patched(target, patch) => format!("{} patched with {}", target.describe(), patch.describe()),
            Kind::Formatted(template, _) => format!("{} formatted", template.describe()),
            Kind::Array(items) => format!("array of {}", items.len()),
        }
    }

    /// Reads the JSON and expands its tokens.
    ///
    /// # Errors
    /// When a file is missing, the text is not JSON, or a token is unknown.
    pub fn resolve(&self, variables: &Variables) -> Result<Value> {
        let text = match &self.0 {
            Kind::Value(value) => return variables.expand_value(value),
            Kind::Patched(target, patch) => return Ok(merge(target.resolve(variables)?, patch.resolve(variables)?)),
            Kind::Formatted(template, values) => return template.resolve(&variables.with_locals(values.iter().cloned())),
            Kind::Array(items) => return items.iter().map(|item| item.resolve(variables)).collect(),
            Kind::Inline(text) => variables.expand_json(text),
            Kind::File(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| {
                    let from = std::env::current_dir().unwrap_or_default();
                    Error::new(format!("Test data file '{}' cannot be read from {}: {e}", path.display(), from.display()))
                })?;
                variables.expand_json(&text)
            }
        };
        text.map_err(|e| Error::new(format!("Test JSON from {}: {e}", self.describe())))
    }
}

impl From<&str> for JsonSource {
    fn from(text: &str) -> Self {
        let trimmed = text.trim();
        let json = trimmed.starts_with(['{', '[', '"'])
            || matches!(trimmed, "true" | "false" | "null")
            || (trimmed.starts_with(|c: char| c.is_ascii_digit() || c == '-') && trimmed.parse::<f64>().is_ok());
        if json { inline(text) } else { file(text) }
    }
}

impl From<String> for JsonSource {
    fn from(text: String) -> Self {
        text.as_str().into()
    }
}

impl From<&String> for JsonSource {
    fn from(text: &String) -> Self {
        text.as_str().into()
    }
}

impl From<Value> for JsonSource {
    fn from(value: Value) -> Self {
        Self(Kind::Value(value))
    }
}

/// An empty object replaces a nested value, but an empty patch at the root changes nothing.
fn merge(target: Value, patch: Value) -> Value {
    match patch {
        Value::Object(patch) if patch.is_empty() => target,
        patch => merge_inner(target, patch),
    }
}

fn merge_inner(target: Value, patch: Value) -> Value {
    let patch = match patch {
        Value::Object(patch) if !patch.is_empty() => patch,
        other => return other,
    };
    let mut result = match target {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    for (key, value) in patch {
        if value.is_null() {
            result.shift_remove(&key);
        } else {
            let existing = result.get_mut(&key).map(Value::take).unwrap_or_default();
            result.insert(key, merge_inner(existing, value));
        }
    }
    Value::Object(result)
}
