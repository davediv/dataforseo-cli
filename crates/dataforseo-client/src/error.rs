//! The classified error every client call returns.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

/// The class of a failure, which the CLI maps to its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The API rejected the credentials: HTTP 401 or status code `40100`.
    Credentials,
    /// The API rejected the request or a task with any other failure code.
    ApiRejection,
    /// The request did not complete: connection failure, timeout, TLS failure or a broken body.
    Network,
    /// A response that cannot be understood, or a client that could not be built.
    Unexpected,
}

/// A failed call or a failed task, with its class, API status code and message.
///
/// Neither `Display` nor `Debug` ever shows the API password or the `Authorization` header.
#[derive(Debug, Clone)]
pub struct Error {
    kind: ErrorKind,
    api_code: Option<u32>,
    http_status: Option<u16>,
    message: String,
    source: Option<Arc<dyn StdError + Send + Sync>>,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            api_code: None,
            http_status: None,
            message: message.into(),
            source: None,
        }
    }

    pub(crate) fn with_api_code(mut self, code: Option<u32>) -> Self {
        self.api_code = code;
        self
    }

    pub(crate) fn with_http_status(mut self, status: Option<u16>) -> Self {
        self.http_status = status;
        self
    }

    pub(crate) fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }

    /// Classifies a failure code the API reported: `40100` is credentials, the rest rejection.
    pub(crate) fn from_api_code(code: u32, message: &str, http_status: Option<u16>) -> Self {
        let kind = if code == CREDENTIALS_CODE {
            ErrorKind::Credentials
        } else {
            ErrorKind::ApiRejection
        };
        Self::new(kind, message)
            .with_api_code(Some(code))
            .with_http_status(http_status)
    }

    /// Classifies a transport error from reqwest.
    pub(crate) fn from_transport(err: reqwest::Error) -> Self {
        let kind = if err.is_builder() {
            ErrorKind::Unexpected
        } else {
            ErrorKind::Network
        };
        Self::new(kind, error_chain(&err)).with_source(err)
    }

    /// The class of the failure.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The DataForSEO status code (`40100`, `40501`, …), when the API sent one.
    pub fn api_code(&self) -> Option<u32> {
        self.api_code
    }

    /// The HTTP status of the response, when one arrived and it says something.
    pub fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// The human-readable message, without the class prefix that `Display` adds.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = match self.kind {
            ErrorKind::Credentials => "credentials rejected",
            ErrorKind::ApiRejection => "request rejected by the API",
            ErrorKind::Network => "network failure",
            ErrorKind::Unexpected => "unexpected failure",
        };
        write!(f, "{prefix}: {}", self.message)?;
        match (self.api_code, self.http_status) {
            (Some(code), Some(status)) if status != 200 => {
                write!(f, " (API code {code}, HTTP {status})")
            }
            (Some(code), _) => write!(f, " (API code {code})"),
            (None, Some(status)) => write!(f, " (HTTP {status})"),
            (None, None) => Ok(()),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

/// The status code DataForSEO uses for rejected credentials.
pub(crate) const CREDENTIALS_CODE: u32 = 40100;

/// Joins an error and its sources into one line, skipping repeated messages.
fn error_chain(err: &(dyn StdError + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = Some(err);
    while let Some(e) = current {
        let text = e.to_string();
        if !parts.iter().any(|p| p.contains(&text)) {
            parts.push(text);
        }
        current = e.source();
    }
    parts.join(": ")
}
