use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use regex::{Captures, Regex};
use serde::Serialize;
use serde_json::{Map, Value};

use super::JsonSource;
use super::source::to_value;
use crate::error::{Error, Result};

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z0-9_.:+\-]+)\s*\}\}").expect("valid pattern"));
static NOW_OFFSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^now([+-][0-9]+)([smhd])$").expect("valid pattern"));

const MAX_DEPTH: u32 = 16;

thread_local! {
    /// How many variables are being expanded inside each other. Expansion never awaits, so it stays on one thread.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// The values a scenario puts in place of `{{name}}` tokens.
///
/// Built in: `brand`, `customerId`, `guid`, `now` (fixed for the scenario) and offsets such as `now+1d` or `now-30m`.
/// A token that is a whole string value takes the variable's own JSON type; inside a longer string it becomes text.
/// Tokens inside a variable expand when it is used, so the order variables are set in does not matter.
#[derive(Clone, Debug)]
pub struct Variables {
    held: BTreeMap<String, Held>,
    parent: Option<Box<Variables>>,
    now: DateTime<Utc>,
}

#[derive(Clone, Debug)]
enum Held {
    Value(Value),
    Source(JsonSource),
}

/// True for the names that are matchers, which stay in place for the comparison.
pub(crate) fn is_matcher(name: &str) -> bool {
    name == "any" || name == "absent" || name.starts_with("any:") || name.starts_with("contains:")
}

impl Variables {
    /// Variables with the built-ins set.
    #[must_use]
    pub fn new(brand: &str, customer_id: &str) -> Self {
        Self::at(brand, customer_id, Utc::now())
    }

    /// Variables whose `now` is this time.
    #[must_use]
    pub fn at(brand: &str, customer_id: &str, now: DateTime<Utc>) -> Self {
        let mut variables = Self { held: BTreeMap::new(), parent: None, now };
        variables.set("brand", brand);
        variables.set("customerId", customer_id);
        variables.set("guid", uuid::Uuid::new_v4().to_string());
        variables.set("now", format_time(now));
        variables
    }

    /// Sets a variable, stored as JSON.
    ///
    /// # Panics
    /// When the name is empty or a matcher's, or the value cannot be written as JSON.
    #[track_caller]
    pub fn set(&mut self, name: &str, value: impl Serialize) {
        self.hold(name, Held::Value(to_value(value)));
    }

    /// Sets a variable to a source that is read, with its tokens expanded, each time it is used.
    ///
    /// # Panics
    /// When the name is empty or a matcher's.
    #[track_caller]
    pub fn set_source(&mut self, name: &str, source: impl Into<JsonSource>) {
        self.hold(name, Held::Source(source.into()));
    }

    #[track_caller]
    fn hold(&mut self, name: &str, held: Held) {
        assert!(!name.trim().is_empty(), "a variable needs a name");
        assert!(!is_matcher(name), "'{name}' is reserved for matchers");
        self.held.insert(name.to_owned(), held);
    }

    /// A child scope with these values on top. Stored variables still expand in their own scope.
    #[must_use]
    pub fn with_locals(&self, locals: impl IntoIterator<Item = (String, Value)>) -> Self {
        let held = locals.into_iter().map(|(name, value)| (name, Held::Value(value))).collect();
        Self { held, parent: Some(Box::new(self.clone())), now: self.now }
    }

    /// The scenario's fixed time.
    #[must_use]
    pub fn now(&self) -> DateTime<Utc> {
        self.now
    }

    /// A variable's value with its tokens expanded; `None` when it is not set.
    ///
    /// # Errors
    /// When a token inside the value is unknown or refers back to it.
    pub fn try_get(&self, name: &str) -> Result<Option<Value>> {
        match self.held.get(name) {
            Some(Held::Value(value)) => return self.nested(name, || self.expand_value(value)).map(Some),
            Some(Held::Source(source)) => return self.nested(name, || source.resolve(self)).map(Some),
            None => {}
        }
        if let Some(parent) = &self.parent {
            return parent.try_get(name);
        }
        Ok(self.now_offset(name)?.map(|time| Value::from(format_time(time))))
    }

    /// A variable's value.
    ///
    /// # Errors
    /// When it is not set, or as [`Variables::try_get`].
    pub fn get(&self, name: &str) -> Result<Value> {
        self.try_get(name)?.ok_or_else(|| {
            Error::new(format!(
                "Unknown scenario variable '{{{{{name}}}}}'. Known: {}, now±<n><s|m|h|d>. Set it with .with(name, value) or .capture(name, path).",
                self.names().into_iter().collect::<Vec<_>>().join(", ")
            ))
        })
    }

    /// A variable as text: a string without its quotes, anything else as JSON.
    ///
    /// # Errors
    /// As [`Variables::get`].
    pub fn text(&self, name: &str) -> Result<String> {
        self.get(name).map(as_text)
    }

    /// Expands the tokens in plain text such as a path.
    ///
    /// # Errors
    /// When a token is unknown or a matcher.
    pub fn expand_text(&self, text: &str) -> Result<String> {
        self.replace(text, |name| format!("Matcher token '{{{{{name}}}}}' can only be used in expected JSON, not in '{text}'."))
    }

    /// Expands the tokens in JSON text, quoted or not, and parses it.
    ///
    /// # Errors
    /// When a token is unknown or the text is not JSON.
    pub fn expand_json(&self, json: &str) -> Result<Value> {
        let text = self.replace_unquoted(json)?;
        let value = serde_json::from_str(&text).map_err(|e| Error::new(format!("not valid JSON: {e}")))?;
        self.expand_value(&value)
    }

    /// Expands the tokens in every string and property name of a value.
    ///
    /// # Errors
    /// When a token is unknown, or a matcher is only part of a string.
    pub fn expand_value(&self, value: &Value) -> Result<Value> {
        match value {
            Value::Object(map) => {
                let mut result = Map::new();
                for (key, child) in map {
                    result.insert(self.expand_text(key)?, self.expand_value(child)?);
                }
                Ok(Value::Object(result))
            }
            Value::Array(items) => items.iter().map(|item| self.expand_value(item)).collect(),
            Value::String(text) => {
                if let Some(token) = TOKEN.captures(text).filter(|token| token[0].len() == text.len()) {
                    return if is_matcher(&token[1]) { Ok(value.clone()) } else { self.get(&token[1]) };
                }
                self.replace(text, |name| {
                    format!("Matcher token '{{{{{name}}}}}' must be the whole JSON value, not part of \"{text}\".")
                })
                .map(Value::String)
            }
            other => Ok(other.clone()),
        }
    }

    fn names(&self) -> BTreeSet<&str> {
        let mut names = self.parent.as_ref().map(|parent| parent.names()).unwrap_or_default();
        names.extend(self.held.keys().map(String::as_str));
        names
    }

    fn replace(&self, text: &str, matcher_error: impl Fn(&str) -> String) -> Result<String> {
        let mut failure = None;
        let replaced = TOKEN.replace_all(text, |token: &Captures<'_>| {
            let name = &token[1];
            let value = if is_matcher(name) { Err(Error::new(matcher_error(name))) } else { self.text(name) };
            value.unwrap_or_else(|e| {
                failure.get_or_insert(e);
                String::new()
            })
        });
        match failure {
            None => Ok(replaced.into_owned()),
            Some(e) => Err(e),
        }
    }

    fn replace_unquoted(&self, json: &str) -> Result<String> {
        let mut result = String::with_capacity(json.len());
        let mut rest = json;
        let mut in_string = false;
        while let Some(c) = rest.chars().next() {
            if !in_string
                && let Some(after) = rest.strip_prefix("{{")
                && let Some((name, after)) = after.split_once("}}")
            {
                let name = name.trim();
                let value = if is_matcher(name) { Value::from(super::token(name)) } else { self.get(name)? };
                result.push_str(&value.to_string());
                rest = after;
                continue;
            }
            let mut taken = c.len_utf8();
            if in_string && c == '\\' {
                taken += rest[taken..].chars().next().map_or(0, char::len_utf8);
            } else if c == '"' {
                in_string = !in_string;
            }
            result.push_str(&rest[..taken]);
            rest = &rest[taken..];
        }
        Ok(result)
    }

    #[expect(clippy::unused_self, reason = "reads as an operation on the scope being expanded")]
    fn nested(&self, name: &str, expand: impl FnOnce() -> Result<Value>) -> Result<Value> {
        struct Leave;
        impl Drop for Leave {
            fn drop(&mut self) {
                DEPTH.set(DEPTH.get() - 1);
            }
        }
        DEPTH.set(DEPTH.get() + 1);
        let _leave = Leave;
        if DEPTH.get() > MAX_DEPTH {
            return Err(Error::new(format!(
                "Scenario variable '{name}' refers to itself through other variables (more than {MAX_DEPTH} levels deep)."
            )));
        }
        expand()
    }

    fn now_offset(&self, name: &str) -> Result<Option<DateTime<Utc>>> {
        let Some(offset) = NOW_OFFSET.captures(name) else {
            return Ok(None);
        };
        let seconds = match &offset[2] {
            "s" => 1,
            "m" => 60,
            "h" => 3_600,
            _ => 86_400,
        };
        offset[1]
            .parse::<i64>()
            .ok()
            .and_then(|amount| TimeDelta::try_seconds(amount.checked_mul(seconds)?))
            .and_then(|delta| self.now.checked_add_signed(delta))
            .map(Some)
            .ok_or_else(|| Error::new(format!("'{{{{{name}}}}}' is out of range.")))
    }
}

/// ISO 8601 in UTC with seven fractional digits, the form `{{now}}` has.
fn format_time(time: DateTime<Utc>) -> String {
    format!("{}.{:07}Z", time.format("%Y-%m-%dT%H:%M:%S"), time.nanosecond() % 1_000_000_000 / 100)
}

fn as_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        other => other.to_string(),
    }
}
