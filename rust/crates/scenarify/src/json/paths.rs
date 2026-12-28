//! The small path syntax used by captures and `ignoring`: `a.b`, `list[*].x`, `list[0].x` and `['odd name']`,
//! optionally starting with `$`.

use serde_json::{Map, Value};

use super::ANY;
use crate::error::{Error, Result};

#[derive(Clone, Debug)]
enum Segment {
    Name(String),
    Index(usize),
    Wildcard,
}

/// Every node the path selects, with its concrete path (`$.list[2].x`).
///
/// # Errors
/// When the path is not valid.
pub fn select<'a>(root: &'a Value, path: &str) -> Result<Vec<(String, &'a Value)>> {
    let mut hits = Vec::new();
    collect(root, &parse(path)?, "$", &mut hits);
    Ok(hits)
}

/// The one node the path selects.
///
/// # Errors
/// When the path is not valid, or selects nothing or several nodes.
pub fn select_single<'a>(root: &'a Value, path: &str) -> Result<&'a Value> {
    let hits = select(root, path)?;
    let problem = match hits.as_slice() {
        [(_, node)] => return Ok(node),
        [] => "nothing",
        _ => "more than one value",
    };
    let mut body: String = root.to_string();
    if body.chars().count() > 200 {
        body = body.chars().take(200).chain("...".chars()).collect();
    }
    Err(Error::new(format!("Path '{path}' selected {problem} in {body}")))
}

/// Removes every property the path selects. Array elements cannot be removed.
///
/// # Errors
/// When the path is not valid or does not end in a property name.
pub fn remove(root: &mut Value, path: &str) -> Result<()> {
    let segments = parse(path)?;
    match segments.split_last() {
        None => Err(Error::new("Cannot remove the root.")),
        Some((Segment::Name(name), parents)) => {
            remove_at(root, parents, name);
            Ok(())
        }
        Some(_) => Err(Error::new(format!("Path '{path}' must end in a property name to be ignored."))),
    }
}

/// A copy holding only what the paths select, inside the same objects and arrays. Array elements that nothing selects
/// become `{{any}}`, so ordered matching still lines up.
///
/// # Errors
/// When there are no paths or one is not valid.
pub fn project(root: &Value, paths: &[impl AsRef<str>]) -> Result<Value> {
    if paths.is_empty() {
        return Err(Error::new("At least one path is required."));
    }
    let mut result = None;
    for path in paths {
        if let Some(part) = project_at(root, &parse(path.as_ref())?) {
            result = Some(match result {
                None => part,
                Some(so_far) => merge(so_far, part),
            });
        }
    }
    Ok(result.unwrap_or_else(|| Value::Object(Map::new())))
}

pub(crate) fn append_name(parent: &str, name: &str) -> String {
    let simple = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '-'));
    if simple { format!("{parent}.{name}") } else { format!("{parent}['{name}']") }
}

pub(crate) fn append_index(parent: &str, index: usize) -> String {
    format!("{parent}[{index}]")
}

fn collect<'a>(node: &'a Value, segments: &[Segment], at: &str, hits: &mut Vec<(String, &'a Value)>) {
    let Some((first, rest)) = segments.split_first() else {
        hits.push((at.to_owned(), node));
        return;
    };
    match (first, node) {
        (Segment::Name(name), Value::Object(map)) => {
            if let Some(child) = map.get(name) {
                collect(child, rest, &append_name(at, name), hits);
            }
        }
        (Segment::Index(index), Value::Array(items)) => {
            if let Some(child) = items.get(*index) {
                collect(child, rest, &append_index(at, *index), hits);
            }
        }
        (Segment::Wildcard, Value::Array(items)) => {
            for (index, child) in items.iter().enumerate() {
                collect(child, rest, &append_index(at, index), hits);
            }
        }
        (Segment::Wildcard, Value::Object(map)) => {
            for (name, child) in map {
                collect(child, rest, &append_name(at, name), hits);
            }
        }
        _ => {}
    }
}

fn remove_at(node: &mut Value, parents: &[Segment], name: &str) {
    let Some((first, rest)) = parents.split_first() else {
        if let Value::Object(map) = node {
            // `remove` would swap the last property into the gap and reorder every later mismatch.
            map.shift_remove(name);
        }
        return;
    };
    match (first, node) {
        (Segment::Name(key), Value::Object(map)) => {
            if let Some(child) = map.get_mut(key) {
                remove_at(child, rest, name);
            }
        }
        (Segment::Index(index), Value::Array(items)) => {
            if let Some(child) = items.get_mut(*index) {
                remove_at(child, rest, name);
            }
        }
        (Segment::Wildcard, Value::Array(items)) => items.iter_mut().for_each(|child| remove_at(child, rest, name)),
        (Segment::Wildcard, Value::Object(map)) => map.values_mut().for_each(|child| remove_at(child, rest, name)),
        _ => {}
    }
}

fn project_at(node: &Value, segments: &[Segment]) -> Option<Value> {
    let Some((first, rest)) = segments.split_first() else {
        return Some(node.clone());
    };
    match (first, node) {
        (Segment::Name(name), Value::Object(map)) => {
            let child = project_at(map.get(name)?, rest)?;
            Some(Value::Object(Map::from_iter([(name.clone(), child)])))
        }
        (Segment::Index(index), Value::Array(items)) => {
            let mut list = vec![Value::from(ANY); items.len()];
            *list.get_mut(*index)? = project_at(&items[*index], rest)?;
            Some(Value::Array(list))
        }
        (Segment::Wildcard, Value::Array(items)) => {
            Some(items.iter().map(|item| project_at(item, rest).unwrap_or_else(|| Value::from(ANY))).collect())
        }
        (Segment::Wildcard, Value::Object(map)) => {
            Some(Value::Object(map.iter().filter_map(|(name, child)| Some((name.clone(), project_at(child, rest)?))).collect()))
        }
        _ => None,
    }
}

fn merge(left: Value, right: Value) -> Value {
    match (left, right) {
        (left, right) if left == ANY => right,
        (left, right) if right == ANY => left,
        (Value::Object(mut left), Value::Object(right)) => {
            for (name, value) in right {
                let merged = match left.get_mut(&name) {
                    Some(existing) => merge(existing.take(), value),
                    None => value,
                };
                left.insert(name, merged);
            }
            Value::Object(left)
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            left.into_iter().zip(right).map(|(l, r)| merge(l, r)).collect()
        }
        (_, right) => right,
    }
}

fn parse(path: &str) -> Result<Vec<Segment>> {
    let mut segments = Vec::new();
    let mut rest = path.strip_prefix('$').unwrap_or(path);
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            rest = after;
        } else if let Some(after) = rest.strip_prefix('[') {
            let Some((inside, after)) = after.split_once(']') else {
                return Err(Error::new(format!("Unclosed '[' in path '{path}'.")));
            };
            segments.push(parse_brackets(inside.trim(), path)?);
            rest = after;
        } else {
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let (name, after) = rest.split_at(end);
            segments.push(if name == "*" { Segment::Wildcard } else { Segment::Name(name.to_owned()) });
            rest = after;
        }
    }
    Ok(segments)
}

fn parse_brackets(inside: &str, path: &str) -> Result<Segment> {
    if inside == "*" {
        return Ok(Segment::Wildcard);
    }
    for quote in ['\'', '"'] {
        if let Some(name) = inside.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote)) {
            return Ok(Segment::Name(name.to_owned()));
        }
    }
    if inside.bytes().all(|b| b.is_ascii_digit())
        && let Ok(index) = inside.parse()
    {
        return Ok(Segment::Index(index));
    }
    Err(Error::new(format!("Unsupported index '[{inside}]' in path '{path}'. Use [n], [*] or ['name'].")))
}
