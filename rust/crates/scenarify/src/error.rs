use std::fmt;

/// Why a check or a scenario failed. The message is what a developer reads in the test output.
#[derive(Clone, PartialEq, Eq)]
pub struct Error(String);

/// A result with Scenarify's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// An error with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The whole message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0
    }

    pub(crate) fn from_boxed(error: &(dyn std::error::Error + Send + Sync)) -> Self {
        let mut message = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            let text = cause.to_string();
            if !message.contains(&text) {
                message.push_str(": ");
                message.push_str(&text);
            }
            source = cause.source();
        }
        Self(message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// `unwrap()` in a test prints Debug: show the message as written, not one escaped line.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new(e.to_string())
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::from_boxed(&error)
    }
}

/// What a closure in a scenario may return: nothing, a `bool`, or a `Result` with any error.
pub trait Outcome {
    /// `Err` when the check failed.
    ///
    /// # Errors
    /// When the closure returned an error or `false`.
    fn into_result(self) -> Result<()>;
}

impl Outcome for () {
    fn into_result(self) -> Result<()> {
        Ok(())
    }
}

impl Outcome for bool {
    fn into_result(self) -> Result<()> {
        if self { Ok(()) } else { Err(Error::new("the check returned false")) }
    }
}

impl<E: Into<Box<dyn std::error::Error + Send + Sync>>> Outcome for std::result::Result<(), E> {
    fn into_result(self) -> Result<()> {
        self.map_err(|e| Error::from_boxed(e.into().as_ref()))
    }
}

/// The text of a caught panic, such as a failed `assert_eq!`.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> Error {
    let text = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
    Error::new(text.unwrap_or("panicked"))
}
