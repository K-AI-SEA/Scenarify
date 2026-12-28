//! Comparing JSON: subset by default, with matcher values such as `{{any:guid}}` in the expected side.

use std::fmt::{self, Write as _};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime};
use serde_json::Value;

use super::paths;
use super::variables::is_matcher;
use crate::error::{Error, Result};

const MISSING: &str = "(missing)";

/// How two JSON values are compared.
#[derive(Clone, Debug, Default)]
pub struct MatchOptions {
    /// Fail on properties in actual that expected does not mention.
    pub exact: bool,
    /// Match arrays in any order (still the same length).
    pub unordered_arrays: bool,
    /// Paths removed from both sides before comparing; see [`paths`].
    pub ignoring: Vec<String>,
}

/// One difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    /// Where, for example `$.legs[1].odds`.
    pub path: String,
    /// What was expected there.
    pub expected: String,
    /// What was there.
    pub actual: String,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: expected {}, actual {}", self.path, self.expected, self.actual)
    }
}

/// Every difference between expected and actual, by path.
///
/// # Errors
/// When expected holds an unknown matcher, or an ignored path is not valid.
pub fn compare(expected: &Value, actual: &Value, options: &MatchOptions) -> Result<Vec<Mismatch>> {
    let mut found = Vec::new();
    if options.ignoring.is_empty() {
        compare_node(expected, Some(actual), "$", options, &mut found)?;
    } else {
        let (mut expected, mut actual) = (expected.clone(), actual.clone());
        for path in &options.ignoring {
            paths::remove(&mut expected, path)?;
            paths::remove(&mut actual, path)?;
        }
        compare_node(&expected, Some(&actual), "$", options, &mut found)?;
    }
    Ok(found)
}

/// True when actual matches expected.
///
/// # Errors
/// As [`compare`].
pub fn is_match(expected: &Value, actual: &Value, options: &MatchOptions) -> Result<bool> {
    Ok(compare(expected, actual, options)?.is_empty())
}

/// Fails with every difference and the whole actual body.
///
/// # Errors
/// When actual does not match, or as [`compare`].
pub fn check(expected: &Value, actual: &Value, options: &MatchOptions, context: &str) -> Result<()> {
    let found = compare(expected, actual, options)?;
    if found.is_empty() { Ok(()) } else { Err(Error::new(format_failure(&found, actual, context))) }
}

/// The differences, then the whole actual body.
#[must_use]
pub fn format_failure(found: &[Mismatch], actual: &Value, context: &str) -> String {
    let mut text = String::from("JSON did not match");
    if !context.is_empty() {
        let _ = write!(text, " ({context})");
    }
    let _ = writeln!(text, ": {} difference{}", found.len(), if found.len() == 1 { "" } else { "s" });
    for mismatch in found.iter().take(50) {
        let _ = writeln!(text, "  {mismatch}");
    }
    if found.len() > 50 {
        let _ = writeln!(text, "  ... and {} more", found.len() - 50);
    }
    let _ = write!(text, "Actual:\n{actual:#}");
    text
}

/// Parses a body; blank is null, and text that is not JSON is shown in the error.
///
/// # Errors
/// When the text is not JSON.
pub fn parse_actual(body: &str) -> Result<Value> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(body).map_err(|e| Error::new(format!("Actual body is not JSON ({e}):\n{body}")))
}

fn mismatch(path: &str, expected: impl Into<String>, actual: impl Into<String>) -> Mismatch {
    Mismatch { path: path.to_owned(), expected: expected.into(), actual: actual.into() }
}

/// `actual` is `None` when the property is missing, which is not the same as null.
fn compare_node(
    expected: &Value,
    actual: Option<&Value>,
    path: &str,
    options: &MatchOptions,
    found: &mut Vec<Mismatch>,
) -> Result<()> {
    if let Some(matcher) = matcher_name(expected) {
        match actual {
            None if matcher == "absent" => {}
            None => found.push(mismatch(path, show(expected), MISSING)),
            Some(actual) => {
                if !matcher_accepts(matcher, actual)? {
                    found.push(mismatch(path, format!("{{{{{matcher}}}}}"), show(actual)));
                }
            }
        }
        return Ok(());
    }
    let Some(actual) = actual else {
        found.push(mismatch(path, show(expected), MISSING));
        return Ok(());
    };

    match (expected, actual) {
        (Value::Object(wanted), Value::Object(got)) => {
            for (key, value) in wanted {
                compare_node(value, got.get(key), &paths::append_name(path, key), options, found)?;
            }
            if options.exact {
                for (key, value) in got.iter().filter(|(key, _)| !wanted.contains_key(*key)) {
                    found.push(mismatch(&paths::append_name(path, key), MISSING, show(value)));
                }
            }
        }
        (Value::Object(_), _) => found.push(mismatch(path, "an object", show(actual))),
        (Value::Array(wanted), Value::Array(got)) => {
            if wanted.len() != got.len() {
                found.push(mismatch(&format!("{path}.length"), wanted.len().to_string(), got.len().to_string()));
            }
            if options.unordered_arrays {
                compare_unordered(wanted, got, path, options, found)?;
            } else {
                for (i, (wanted, got)) in wanted.iter().zip(got).enumerate() {
                    compare_node(wanted, Some(got), &paths::append_index(path, i), options, found)?;
                }
            }
        }
        (Value::Array(_), _) => found.push(mismatch(path, "an array", show(actual))),
        _ => {
            if !scalars_equal(expected, actual) {
                found.push(mismatch(path, show(expected), show(actual)));
            }
        }
    }
    Ok(())
}

fn compare_unordered(
    wanted: &[Value],
    got: &[Value],
    path: &str,
    options: &MatchOptions,
    found: &mut Vec<Mismatch>,
) -> Result<()> {
    let mut used = vec![false; got.len()];
    for (i, item) in wanted.iter().enumerate() {
        let mut matched = false;
        for (candidate, used) in got.iter().zip(&mut used) {
            if *used {
                continue;
            }
            let mut probe = Vec::new();
            compare_node(item, Some(candidate), path, options, &mut probe)?;
            if probe.is_empty() {
                *used = true;
                matched = true;
                break;
            }
        }
        if !matched {
            found.push(mismatch(
                &paths::append_index(path, i),
                format!("{} somewhere in the array", show(item)),
                "no unmatched element equal to it",
            ));
        }
    }
    Ok(())
}

fn matcher_name(expected: &Value) -> Option<&str> {
    let name = expected.as_str()?.strip_prefix("{{")?.strip_suffix("}}")?.trim();
    is_matcher(name).then_some(name)
}

fn matcher_accepts(matcher: &str, actual: &Value) -> Result<bool> {
    if let Some(text) = matcher.strip_prefix("contains:") {
        return Ok(actual.as_str().is_some_and(|a| a.contains(text)));
    }
    Ok(match matcher {
        "any" => true,
        "absent" => match actual {
            Value::Null | Value::Bool(false) => true,
            Value::Number(n) => Decimal::parse(&n.to_string()).is_some_and(|d| d.digits.is_empty()),
            Value::String(s) => s.is_empty(),
            _ => false,
        },
        "any:string" => actual.is_string(),
        "any:number" => actual.is_number(),
        "any:bool" => actual.is_boolean(),
        "any:object" => actual.is_object(),
        "any:array" => actual.is_array(),
        "any:guid" => actual.as_str().is_some_and(|s| uuid::Uuid::parse_str(s).is_ok()),
        "any:datetime" => actual.as_str().is_some_and(|s| parse_time(s).is_some()),
        _ => {
            return Err(Error::new(format!(
                "Unknown matcher '{{{{{matcher}}}}}'. Use absent, any, any:string, any:number, any:bool, any:object, any:array, any:guid or any:datetime."
            )));
        }
    })
}

fn scalars_equal(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(e), Value::Number(a)) => {
            let (e, a) = (e.to_string(), a.to_string());
            e == a || matches!((Decimal::parse(&e), Decimal::parse(&a)), (Some(e), Some(a)) if e == a)
        }
        (Value::String(e), Value::String(a)) => e == a || same_instant(e, a),
        _ => expected == actual,
    }
}

/// Timestamps are equal when they are the same instant, whatever the fractional digits or offset.
fn same_instant(expected: &str, actual: &str) -> bool {
    expected.contains('T')
        && actual.contains('T')
        && matches!((parse_time(expected), parse_time(actual)), (Some(e), Some(a)) if e == a)
}

/// Reads an ISO 8601 date or time. One with no offset is read as UTC, so a test means the same on every machine.
fn parse_time(text: &str) -> Option<DateTime<FixedOffset>> {
    if text.len() < 10 || !text.starts_with(|c: char| c.is_ascii_digit()) || !text.contains('-') {
        return None;
    }
    let local = || {
        ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
            .iter()
            .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
            .or_else(|| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0))
            .map(|time| time.and_utc().fixed_offset())
    };
    DateTime::parse_from_rfc3339(text).ok().or_else(local)
}

/// A JSON number compared by value with no rounding: `digits * 10^exponent`, with no zeros at either end of `digits`.
#[derive(PartialEq, Eq)]
struct Decimal {
    negative: bool,
    digits: String,
    exponent: i64,
}

impl Decimal {
    fn parse(text: &str) -> Option<Self> {
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
            None => (text, 0),
        };
        let negative = mantissa.starts_with('-');
        let (whole, fraction) =
            mantissa.trim_start_matches(['-', '+']).split_once('.').unwrap_or((mantissa.trim_start_matches(['-', '+']), ""));
        let all = format!("{whole}{fraction}");
        let digits = all.trim_end_matches('0');
        let exponent = exponent
            .checked_sub(i64::try_from(fraction.len()).ok()?)?
            .checked_add(i64::try_from(all.len() - digits.len()).ok()?)?;
        let digits = digits.trim_start_matches('0').to_owned();
        Some(if digits.is_empty() { Self { negative: false, digits, exponent: 0 } } else { Self { negative, digits, exponent } })
    }
}

fn show(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 120 { text.chars().take(117).chain("...".chars()).collect() } else { text }
}
