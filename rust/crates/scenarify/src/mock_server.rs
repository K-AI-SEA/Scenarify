use std::fmt::Write as _;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use percent_encoding::percent_decode_str;
use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, StatusCode};
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};
use crate::eventually::eventually;
use crate::json::{MatchOptions, matching};

/// A client for MockServer's control API. Nothing here resets it between scenarios: they stay apart by unique ids.
#[derive(Clone, Debug)]
pub struct MockServer {
    http: Client,
    url: String,
}

/// Which recorded requests to look for. Values match literally, except that `*` stands for anything.
#[derive(Clone, Debug, Default)]
pub struct RequestFilter {
    /// The method.
    pub method: Option<String>,
    /// The path.
    pub path: Option<String>,
    /// Query parameters, as `a=1&b=2`.
    pub query: Option<String>,
    /// Headers, in the same form.
    pub headers: Option<String>,
}

/// A request MockServer recorded.
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    /// The method.
    pub method: String,
    /// The path.
    pub path: String,
    /// The body as text.
    pub body: Option<String>,
    /// The body as JSON; null when it is not JSON.
    pub json: Value,
    /// Everything MockServer recorded, such as headers.
    pub raw: Value,
}

impl MockServer {
    pub(crate) fn new(http: Client, url: &str) -> Self {
        Self { http, url: url.trim_end_matches('/').to_owned() }
    }

    /// Waits until it answers.
    ///
    /// # Errors
    /// When it has not answered by the timeout.
    pub async fn wait_until_ready(&self, timeout: Duration) -> Result<()> {
        eventually(timeout, &format!("MockServer at {} ready", self.url), || self.command("status", &Value::Null)).await.map(drop)
    }

    /// Clears every expectation and recorded request.
    ///
    /// # Errors
    /// When MockServer refuses or cannot be reached.
    pub async fn reset(&self) -> Result<()> {
        self.command("reset", &Value::Null).await.map(drop)
    }

    /// Loads expectations in MockServer's own JSON, one or an array.
    ///
    /// # Errors
    /// When MockServer refuses them or cannot be reached.
    pub async fn load_expectations(&self, expectations: &Value) -> Result<()> {
        self.command("expectation", expectations).await.map(drop)
    }

    /// The requests recorded so far that match.
    ///
    /// # Errors
    /// When MockServer refuses or cannot be reached.
    pub async fn recorded_requests(&self, filter: &RequestFilter) -> Result<Vec<RecordedRequest>> {
        let text = self.command("retrieve?type=REQUESTS&format=JSON", &filter.to_matcher()).await?;
        let Value::Array(requests) = matching::parse_actual(&text)? else {
            return Ok(Vec::new());
        };
        Ok(requests.into_iter().map(RecordedRequest::new).collect())
    }

    /// Waits for a matching request, or for exactly `times` of them, with a body that has everything in `body`.
    ///
    /// # Errors
    /// When they have not arrived by the timeout, with the nearest requests that did.
    pub async fn received_eventually(
        &self,
        filter: &RequestFilter,
        body: Option<&Value>,
        times: Option<usize>,
        timeout: Duration,
    ) -> Result<Vec<RecordedRequest>> {
        eventually(timeout, &format!("{} received", filter.describe()), || async {
            let recorded = self.recorded_requests(filter).await?;
            let matching = with_body(&recorded, body)?;
            if times.map_or(!matching.is_empty(), |times| matching.len() == times) {
                return Ok(matching);
            }

            let wanted = times.map_or_else(|| "at least 1".to_owned(), |times| times.to_string());
            let mut text =
                format!("MockServer received {} matching {} request(s), expected {wanted}.", matching.len(), filter.describe());
            if let Some(body) = body {
                let _ = write!(text, "\nExpected body (subset): {body}");
                for request in recorded.iter().take(3) {
                    let found = matching::compare(body, &request.json, &MatchOptions::default())?;
                    let _ = write!(text, "\nNearest recorded request:\n{}", matching::format_failure(&found, &request.json, ""));
                }
            }
            if recorded.is_empty() {
                text.push_str("\nNo request to that method and path was recorded at all.");
            }
            Err(Error::new(text))
        })
        .await
    }

    /// Clears expectations and recorded requests for one path only.
    ///
    /// # Errors
    /// When MockServer refuses or cannot be reached.
    pub async fn clear_path(&self, path: &str) -> Result<()> {
        self.command("clear?type=ALL", &json!({ "path": path })).await.map(drop)
    }

    async fn command(&self, command: &str, body: &Value) -> Result<String> {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let url = format!("{}/mockserver/{command}", self.url);
        let response = self.http.put(url).header(CONTENT_TYPE, "application/json; charset=utf-8").body(body).send().await?;
        let status = response.status();
        let text = response.text().await?;
        // Only a created expectation answers 201; a 200 there means nothing was loaded.
        if status == StatusCode::CREATED || (status.is_success() && command != "expectation") {
            Ok(text)
        } else {
            Err(Error::new(format!("MockServer refused '{command}' ({status}): {text}")))
        }
    }
}

/// The recorded requests whose JSON body has everything in `body`.
pub(crate) fn with_body(recorded: &[RecordedRequest], body: Option<&Value>) -> Result<Vec<RecordedRequest>> {
    let mut matching = Vec::new();
    for request in recorded {
        if body.map_or(Ok(true), |body| matching::is_match(body, &request.json, &MatchOptions::default()))? {
            matching.push(request.clone());
        }
    }
    Ok(matching)
}

impl RequestFilter {
    /// A filter on method and path.
    pub fn new(method: impl Into<String>, path: impl Into<String>) -> Self {
        Self { method: Some(method.into()), path: Some(path.into()), ..Self::default() }
    }

    pub(crate) fn describe(&self) -> String {
        let mut text = [self.method.as_deref(), self.path.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
        if let Some(query) = &self.query {
            let _ = write!(text, "?{query}");
        }
        if let Some(headers) = &self.headers {
            let _ = write!(text, " [headers {headers}]");
        }
        text
    }

    fn to_matcher(&self) -> Value {
        let mut matcher = Map::new();
        if let Some(method) = &self.method {
            matcher.insert("method".into(), method.as_str().into());
        }
        if let Some(path) = &self.path {
            matcher.insert("path".into(), path.as_str().into());
        }
        if let Some(query) = &self.query {
            matcher.insert("queryStringParameters".into(), parse_pairs(query));
        }
        if let Some(headers) = &self.headers {
            matcher.insert("headers".into(), parse_pairs(headers));
        }
        Value::Object(matcher)
    }
}

impl RecordedRequest {
    fn new(raw: Value) -> Self {
        let text = |name: &str| raw[name].as_str().unwrap_or_default().to_owned();
        let body = read_body(&raw["body"]);
        let json = body.as_deref().and_then(|body| serde_json::from_str(body).ok()).unwrap_or_default();
        Self { method: text("method"), path: text("path"), body, json, raw }
    }
}

/// `a=1&b=2` as MockServer's name to values object.
pub(crate) fn parse_pairs(pairs: &str) -> Value {
    let mut result: Map<String, Value> = Map::new();
    let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
    for pair in pairs.trim_start_matches('?').split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = Value::from(literal_regex(&decode(value)));
        match result.entry(decode(name)).or_insert_with(|| json!([])) {
            Value::Array(values) => values.push(value),
            _ => unreachable!("every entry is an array"),
        }
    }
    Value::Object(result)
}

/// MockServer reads these values as regular expressions, so everything but `*` is escaped.
fn literal_regex(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '*' => result.push_str(".*"),
            c => {
                if "\\^$.|?+()[]{}".contains(c) {
                    result.push('\\');
                }
                result.push(c);
            }
        }
    }
    result
}

fn read_body(body: &Value) -> Option<String> {
    let text = |value: &Value| value.as_str().map_or_else(|| value.to_string(), str::to_owned);
    let bytes = |value: &Value| Some(String::from_utf8_lossy(&STANDARD.decode(value.as_str()?).ok()?).into_owned());
    match body {
        Value::Null => None,
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            Some("JSON") => map.get("json").map(text),
            Some("STRING") => map.get("string").map(text),
            Some(_) => map
                .get("rawBytes")
                .and_then(bytes)
                .or_else(|| map.get("base64Bytes").and_then(bytes))
                .or_else(|| Some(text(body))),
            None => Some(text(body)),
        },
        other => Some(text(other)),
    }
}
