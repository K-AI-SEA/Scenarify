//! Runs the language-neutral cases in `conformance/` at the top of the repository; see the README there for the format.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use scenarify::json::{self, MatchOptions, Variables, matching, paths};
use scenarify::{Error, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MatchCase {
    name: String,
    expected: Value,
    actual: Value,
    #[serde(default)]
    options: Options,
    mismatches: Option<Vec<Difference>>,
    error_contains: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
struct Options {
    exact: bool,
    unordered_arrays: bool,
    ignoring: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Difference {
    path: String,
    expected: Option<String>,
    actual: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ExpandCase {
    name: String,
    json: Option<String>,
    text: Option<String>,
    #[serde(default)]
    variables: Map<String, Value>,
    #[serde(default)]
    sources: BTreeMap<String, String>,
    #[serde(default)]
    locals: Map<String, Value>,
    #[serde(default)]
    result: Value,
    error_contains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PathCase {
    name: String,
    operation: String,
    root: Value,
    paths: Vec<String>,
    #[serde(default)]
    result: Value,
    error_contains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchCase {
    name: String,
    target: String,
    patch: String,
    #[serde(default)]
    variables: Map<String, Value>,
    #[serde(default)]
    locals: Map<String, Value>,
    result: Value,
}

/// Runs every case and reports all the failures, not just the first.
fn run<T: DeserializeOwned>(file: &str, name: fn(&T) -> &str, check: fn(&T) -> std::result::Result<(), String>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../conformance").join(file);
    let cases: Vec<T> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(!cases.is_empty(), "{file} has no cases");
    let names: HashSet<_> = cases.iter().map(name).collect();
    assert_eq!(names.len(), cases.len(), "{file} repeats a case name");
    let failures: Vec<_> = cases.iter().filter_map(|case| Some(format!("{}: {}", name(case), check(case).err()?))).collect();
    assert!(failures.is_empty(), "{} of {} cases in {file} failed:\n{}", failures.len(), cases.len(), failures.join("\n"));
    println!("{file}: {} cases", cases.len());
}

fn expect_error(texts: &[String], error: &Error) -> std::result::Result<(), String> {
    match texts.iter().find(|text| !error.message().contains(*text)) {
        None => Ok(()),
        Some(text) => Err(format!("the error does not contain '{text}': {error}")),
    }
}

fn expect(result: Result<Value>, wanted: &Value, error: Option<&Vec<String>>) -> std::result::Result<(), String> {
    match (result, error) {
        (Err(e), Some(texts)) => expect_error(texts, &e),
        (Err(e), None) => Err(e.to_string()),
        (Ok(value), Some(_)) => Err(format!("expected an error, got {value}")),
        (Ok(value), None) if same(wanted, &value) => Ok(()),
        (Ok(value), None) => Err(format!("expected {wanted}, got {value}")),
    }
}

/// Equal as JSON, with numbers by value. Strings that look like matchers are plain text here.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Number(_), Value::Number(_)) => matching::is_match(a, b, &MatchOptions::default()).unwrap(),
        _ => a == b,
    }
}

fn variables(values: &Map<String, Value>, sources: &BTreeMap<String, String>, locals: &Map<String, Value>) -> Variables {
    let mut variables = Variables::at("sbx", "c1", "2026-09-15T10:00:00Z".parse().unwrap());
    for (name, value) in values {
        variables.set(name, value);
    }
    for (name, source) in sources {
        variables.set_source(name, json::inline(source));
    }
    if locals.is_empty() { variables } else { variables.with_locals(locals.clone()) }
}

#[test]
fn match_cases() {
    run::<MatchCase>(
        "match.json",
        |c| &c.name,
        |case| {
            let options = MatchOptions {
                exact: case.options.exact,
                unordered_arrays: case.options.unordered_arrays,
                ignoring: case.options.ignoring.clone(),
            };
            let found = match (matching::compare(&case.expected, &case.actual, &options), &case.error_contains) {
                (Err(e), Some(texts)) => return expect_error(texts, &e),
                (Err(e), None) => return Err(e.to_string()),
                (Ok(_), Some(_)) => return Err("expected an error".into()),
                (Ok(found), None) => found,
            };
            let wanted = case.mismatches.as_ref().ok_or("the case has no mismatches")?;
            let agrees = found.len() == wanted.len()
                && found.iter().zip(wanted).all(|(found, wanted)| {
                    found.path == wanted.path
                        && wanted.expected.as_ref().is_none_or(|text| *text == found.expected)
                        && wanted.actual.as_ref().is_none_or(|text| *text == found.actual)
                });
            if agrees { Ok(()) } else { Err(format!("found {found:?}")) }
        },
    );
}

#[test]
fn expand_cases() {
    run::<ExpandCase>(
        "expand.json",
        |c| &c.name,
        |case| {
            let variables = variables(&case.variables, &case.sources, &case.locals);
            let result = match (&case.json, &case.text) {
                (Some(json), None) => variables.expand_json(json),
                (None, Some(text)) => variables.expand_text(text).map(Value::from),
                _ => return Err("a case has either json or text".into()),
            };
            expect(result, &case.result, case.error_contains.as_ref())
        },
    );
}

#[test]
fn path_cases() {
    run::<PathCase>(
        "paths.json",
        |c| &c.name,
        |case| {
            let single = || match case.paths.as_slice() {
                [path] => path.as_str(),
                _ => panic!("'{}' takes one path", case.name),
            };
            let result = match case.operation.as_str() {
                "single" => paths::select_single(&case.root, single()).cloned(),
                "select" => paths::select(&case.root, single()).map(|hits| {
                    hits.into_iter().map(|(path, value)| serde_json::json!({ "path": path, "value": value })).collect()
                }),
                "project" => paths::project(&case.root, &case.paths),
                "remove" => {
                    let mut copy = case.root.clone();
                    paths::remove(&mut copy, single()).map(|()| copy)
                }
                other => return Err(format!("unknown operation {other}")),
            };
            expect(result, &case.result, case.error_contains.as_ref())
        },
    );
}

#[test]
fn patch_cases() {
    run::<PatchCase>(
        "patch.json",
        |c| &c.name,
        |case| {
            let variables = variables(&case.variables, &BTreeMap::new(), &case.locals);
            expect(json::patch(json::inline(&case.target), json::inline(&case.patch)).resolve(&variables), &case.result, None)
        },
    );
}
