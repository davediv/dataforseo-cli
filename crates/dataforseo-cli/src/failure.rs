//! A failed command: what stderr says about it, and the code the process exits with.

use std::any::Any;
use std::fmt::{self, Write as _};

use serde_json::{Map, Value};

use crate::exit::FailureKind;
use crate::output::counted;

/// The DataForSEO status code of a request refused because the account's own cost limit,
/// set in the DataForSEO dashboard, was reached. It is the limit across runs; the CLI keeps
/// none of its own.
pub const ACCOUNT_COST_LIMIT: u32 = 40203;

/// Why a command failed.
///
/// It is printed once, on stderr: as one JSON object for a script ([`Failure::to_json`]),
/// or as readable text for a person (`Display`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    kind: FailureKind,
    api_code: Option<u32>,
    message: String,
    hint: Option<String>,
    retryable: bool,
}

impl Failure {
    /// A failure of this class. A retry is taken not to help until [`Failure::with_retryable`]
    /// says otherwise.
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            api_code: None,
            message: message.into(),
            hint: None,
            retryable: false,
        }
    }

    /// A mistake in how the command was written.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Usage, message)
    }

    /// Something the CLI did not expect.
    pub fn unexpected(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Unexpected, message)
    }

    /// What a panic becomes: an unexpected failure that asks for a bug report.
    pub fn from_panic(panic: &(dyn Any + Send), location: Option<&str>) -> Self {
        let cause = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("no message");
        let mut message = format!("dfs stopped on an internal error: {cause}");
        if let Some(location) = location {
            // Writing to a String cannot fail.
            let _ = write!(message, " (at {location})");
        }
        Self::unexpected(message).with_hint(concat!(
            "This is a bug. Please report it at ",
            env!("CARGO_PKG_REPOSITORY"),
            "/issues"
        ))
    }

    /// Adds the DataForSEO status code that came with the failure. The code of the
    /// account's own cost limit ([`ACCOUNT_COST_LIMIT`]) also says what it means and what
    /// to do.
    pub fn with_api_code(mut self, code: u32) -> Self {
        self.api_code = Some(code);
        if code == ACCOUNT_COST_LIMIT {
            self.message = format!(
                "the account's own cost limit, set in the DataForSEO dashboard, was reached: {}",
                self.message
            );
            self.hint = Some(
                "Raise or remove the limit in the DataForSEO dashboard, or wait until the \
                 period it counts is over. It is separate from the cost cap of a run."
                    .to_owned(),
            );
        }
        self
    }

    /// Adds what to do about the failure. Blank text adds nothing.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        self.hint = (!hint.trim().is_empty()).then_some(hint);
        self
    }

    /// Says whether running the same command again may succeed.
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// What `failed` of a call's `tasks` failing makes of the call, when this is the first
    /// one's failure: this failure when every task failed, a partial failure otherwise.
    pub fn of_tasks(self, failed: usize, tasks: usize) -> Self {
        if failed == tasks {
            return self;
        }
        let partial = Self::new(
            FailureKind::PartialFailure,
            format!(
                "{failed} of {tasks} tasks failed; the first: {}",
                self.message
            ),
        );
        match self.api_code {
            Some(code) => partial.with_api_code(code),
            None => partial,
        }
    }

    /// The class of the failure.
    pub fn kind(&self) -> FailureKind {
        self.kind
    }

    /// The code the process exits with.
    pub fn exit_code(&self) -> u8 {
        self.kind.exit_code()
    }

    /// The DataForSEO status code, when the API sent one.
    pub fn api_code(&self) -> Option<u32> {
        self.api_code
    }

    /// What went wrong, in one line.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// What to do about it, when there is something to say.
    pub fn hint(&self) -> Option<&str> {
        self.hint.as_deref()
    }

    /// Whether running the same command again may succeed.
    pub fn is_retryable(&self) -> bool {
        self.retryable
    }

    /// The structured error: one JSON object on one line.
    ///
    /// `kind`, `message` and `retryable` are always there; `api_code` and `hint` only when
    /// the failure has them.
    pub fn to_json(&self) -> String {
        let mut object = Map::new();
        object.insert("kind".to_owned(), self.kind.name().into());
        if let Some(code) = self.api_code {
            object.insert("api_code".to_owned(), code.into());
        }
        object.insert("message".to_owned(), self.message.as_str().into());
        if let Some(hint) = &self.hint {
            object.insert("hint".to_owned(), hint.as_str().into());
        }
        object.insert("retryable".to_owned(), self.retryable.into());
        Value::Object(object).to_string()
    }
}

/// The readable form: the message with its API code, then the hint on its own lines.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(code) = self.api_code {
            write!(f, " (API code {code})")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, "\n{hint}")?;
        }
        Ok(())
    }
}

/// A failure the client reported keeps its API code and its retry hint, and has the
/// class [`FailureKind`] gives its error. When the client's own retries ran out, the hint
/// says how often it tried, and that retrying later may help.
impl From<&dataforseo_client::Error> for Failure {
    fn from(error: &dataforseo_client::Error) -> Self {
        let failure = Self {
            kind: error.into(),
            api_code: None,
            message: error.message().to_owned(),
            hint: retries_hint(error),
            retryable: error.is_retryable(),
        };
        match error.api_code() {
            Some(code) => failure.with_api_code(code),
            None => failure,
        }
    }
}

/// What to say about a failure the client retried until its retries ran out.
fn retries_hint(error: &dataforseo_client::Error) -> Option<String> {
    if !error.retries_exhausted() {
        return None;
    }
    let attempts = counted(error.attempts() as usize, "attempt");
    let what = if error.is_rate_limit() {
        "DataForSEO's rate limit was still reached"
    } else {
        "The request still failed"
    };
    Some(format!("{what} after {attempts}. Retrying later may help."))
}

impl From<dataforseo_client::Error> for Failure {
    fn from(error: dataforseo_client::Error) -> Self {
        Self::from(&error)
    }
}

/// Arguments clap refused are a usage error. clap writes what is wrong first and, after an
/// empty line, how to put it right (a tip, the usage line, a pointer to `--help`): the
/// first part is the message and the rest is the hint.
impl From<&clap::Error> for Failure {
    fn from(error: &clap::Error) -> Self {
        let text = error.render().to_string();
        let mut lines = text.lines().map(str::trim);
        let problem: Vec<&str> = lines.by_ref().take_while(|line| !line.is_empty()).collect();
        let advice: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
        let message = problem.join(" ");
        let message = message.strip_prefix("error: ").unwrap_or(&message);
        Self::usage(message).with_hint(advice.join("\n"))
    }
}
