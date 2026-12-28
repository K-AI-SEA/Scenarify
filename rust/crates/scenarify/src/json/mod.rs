//! JSON test data: sources, tokens, paths and matching.

pub mod matching;
pub mod paths;
mod source;
mod variables;

pub use matching::{MatchOptions, Mismatch};
pub use source::{JsonSource, array, file, format, from, inline, patch};
pub use variables::Variables;

/// The matcher for a missing or default-valued property.
pub const ABSENT: &str = "{{absent}}";

/// The matcher for any present value.
pub const ANY: &str = "{{any}}";

/// The matcher `{{any:kind}}`; kinds are guid, datetime, number, string, bool, object and array.
#[must_use]
pub fn any(kind: &str) -> String {
    format!("{{{{any:{kind}}}}}")
}

/// The matcher `{{contains:text}}`: a string containing `text`.
#[must_use]
pub fn contains(text: &str) -> String {
    format!("{{{{contains:{text}}}}}")
}

/// The token `{{name}}`, for a name built in code.
#[must_use]
pub fn token(name: &str) -> String {
    format!("{{{{{name}}}}}")
}
