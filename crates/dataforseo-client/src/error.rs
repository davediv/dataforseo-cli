//! The classified error every client call returns.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use crate::Method;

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
    /// The connection could not be made, so nothing was sent.
    connect_failure: bool,
    /// How many times the request was sent, retries included.
    attempts: u32,
    /// The client retried the failure as often as its retry policy allows.
    retries_exhausted: bool,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            api_code: None,
            http_status: None,
            message: message.into(),
            source: None,
            connect_failure: false,
            attempts: 1,
            retries_exhausted: false,
        }
    }

    pub(crate) fn with_api_code(mut self, code: u32) -> Self {
        self.api_code = Some(code);
        self
    }

    pub(crate) fn with_http_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub(crate) fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }

    /// Classifies a failure code the API reported: `40100` is credentials, the rest rejection.
    pub(crate) fn from_api_code(code: u32, message: impl Into<String>) -> Self {
        let kind = if code == CREDENTIALS_CODE {
            ErrorKind::Credentials
        } else {
            ErrorKind::ApiRejection
        };
        Self::new(kind, message).with_api_code(code)
    }

    /// Classifies a transport error from reqwest.
    pub(crate) fn from_transport(err: reqwest::Error) -> Self {
        let kind = if err.is_builder() {
            ErrorKind::Unexpected
        } else {
            ErrorKind::Network
        };
        let connect_failure = err.is_connect();
        let mut error = Self::new(kind, error_chain(&err)).with_source(err);
        error.connect_failure = connect_failure;
        error
    }

    /// Records how many times the request was sent, and whether the client gave up because
    /// its retries ran out.
    pub(crate) fn after_attempts(mut self, attempts: u32, retries_exhausted: bool) -> Self {
        debug_assert!(
            !retries_exhausted || self.is_retryable(),
            "only a retryable failure is retried"
        );
        self.attempts = attempts;
        self.retries_exhausted = retries_exhausted;
        self
    }

    /// Whether the client sends a request with this method again after this failure, before
    /// it gives up: a status code the API documentation says to retry, a rate limit, HTTP
    /// 500, or a connection that could not be made.
    ///
    /// Narrower than [`Error::is_retryable`]. A timeout or a broken body after the request
    /// went out is not sent again, because the API may have run, and charged for, the
    /// request. Neither is any other `4xxxx` code, such as an invalid field: sending the same
    /// request cannot change the answer. Nor, on a `GET`, is a code that tells how a task
    /// ran ([`TASK_OUTCOME_CODES`]): posting the task again may succeed, but asking for its
    /// result again gives the same answer.
    pub(crate) fn is_retried_by_client(&self, method: Method) -> bool {
        match self.kind {
            ErrorKind::Network => return self.connect_failure,
            ErrorKind::Credentials => return false,
            ErrorKind::ApiRejection | ErrorKind::Unexpected => {}
        }
        match self.api_code {
            Some(code) if method == Method::Get && TASK_OUTCOME_CODES.contains(&code) => false,
            Some(code) if TEMPORARY_CODES.contains(&code) || RATE_LIMIT_CODES.contains(&code) => {
                true
            }
            Some(code) if (40000..50000).contains(&code) => false,
            _ => self.http_status == Some(500),
        }
    }

    /// The class of the failure.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The DataForSEO status code (`40100`, `40501`, …), when the API sent one.
    pub fn api_code(&self) -> Option<u32> {
        self.api_code
    }

    /// The HTTP status of the response the failure came with. `None` for a failed task, and
    /// when no whole response arrived.
    pub fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// The human-readable message, without the class prefix that `Display` adds.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether sending the same request again may succeed.
    ///
    /// True for a network failure, an HTTP 5xx answer, a rate limit, and the status codes
    /// the API documents as temporary. False for everything a retry cannot change, such as
    /// rejected credentials or an invalid field.
    ///
    /// The client retries some of these itself before it returns them: see
    /// [`Error::retries_exhausted`].
    pub fn is_retryable(&self) -> bool {
        self.kind == ErrorKind::Network
            || self
                .http_status
                .is_some_and(|status| (500..600).contains(&status))
            || self.is_rate_limit()
            || self
                .api_code
                .is_some_and(|code| TEMPORARY_CODES.contains(&code))
    }

    /// Whether the API refused the request under a rate limit: too many
    /// requests in a minute, or too many at once.
    pub fn is_rate_limit(&self) -> bool {
        self.api_code
            .is_some_and(|code| RATE_LIMIT_CODES.contains(&code))
    }

    /// Whether the client could not connect to the API, so the request was never sent and
    /// nothing was charged for it.
    pub fn is_connect_failure(&self) -> bool {
        self.connect_failure
    }

    /// How many times the client sent the request, the first time and each retry. 1 when it
    /// did not retry, and for a failed task.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Whether the client retried this failure as often as its
    /// [`RetryPolicy`](crate::RetryPolicy) allows, and the last attempt failed too.
    ///
    /// Only a failure the client retries can exhaust its retries: a temporary status code,
    /// a rate limit, HTTP 500, or a connection that could not be made. Waiting before the
    /// next call may help with each of them, so such a failure is always
    /// [retryable](Error::is_retryable).
    pub fn retries_exhausted(&self) -> bool {
        self.retries_exhausted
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
            // The API rejects most requests with HTTP 200, which says nothing next to its code.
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
const CREDENTIALS_CODE: u32 = 40100;

/// The status codes the API documentation says to retry.
const TEMPORARY_CODES: [u32; 5] = [40103, 50000, 50303, 50401, 50402];

/// The temporary codes that tell how a task ran: its execution failed, or it or its target
/// page ran out of time. Posting the task again may succeed.
const TASK_OUTCOME_CODES: [u32; 3] = [40103, 50401, 50402];

/// The status codes of the rate limits: requests per minute, and simultaneous requests.
const RATE_LIMIT_CODES: [u32; 2] = [40202, 40209];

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_may_help_after_a_temporary_failure() {
        for code in [40103, 50000, 50303, 50401, 50402, 40202, 40209] {
            let error = Error::from_api_code(code, "Try again.");
            assert!(error.is_retryable(), "{code}");
        }
        let network = Error::new(ErrorKind::Network, "connection refused");
        assert!(network.is_retryable());
        assert!(!network.is_rate_limit());
        for (code, limited) in [(40202, true), (40209, true), (50000, false)] {
            assert_eq!(
                Error::from_api_code(code, "Later.").is_rate_limit(),
                limited
            );
        }
        for status in [500, 502, 503] {
            let error = Error::new(ErrorKind::Unexpected, "not JSON").with_http_status(status);
            assert!(error.is_retryable(), "HTTP {status}");
        }
    }

    #[test]
    fn a_retry_cannot_help_after_a_rejection() {
        for code in [40100, 40101, 40200, 40400, 40501, 40503] {
            let error = Error::from_api_code(code, "No.").with_http_status(200);
            assert!(!error.is_retryable(), "{code}");
        }
        let credentials = Error::from_api_code(40100, "No.").with_http_status(401);
        assert!(!credentials.is_retryable());
        assert!(!credentials.is_rate_limit());
        let not_found = Error::new(ErrorKind::Unexpected, "not JSON").with_http_status(404);
        assert!(!not_found.is_retryable());
        assert!(!Error::new(ErrorKind::Unexpected, "no envelope").is_retryable());
    }

    #[test]
    fn the_client_resends_only_what_the_docs_call_temporary_and_rate_limits() {
        for code in [40103, 50000, 50303, 50401, 50402, 40202, 40209] {
            let error = Error::from_api_code(code, "Later.").with_http_status(200);
            assert!(error.is_retried_by_client(Method::Post), "{code}");
        }
        let internal = Error::new(ErrorKind::Unexpected, "not JSON").with_http_status(500);
        assert!(internal.is_retried_by_client(Method::Get));
        let odd_success = Error::new(ErrorKind::Unexpected, "success with HTTP 500")
            .with_http_status(500)
            .with_api_code(20000);
        assert!(odd_success.is_retried_by_client(Method::Post));

        let mut connect = Error::new(ErrorKind::Network, "connection refused");
        connect.connect_failure = true;
        assert!(connect.is_retried_by_client(Method::Get));
        assert!(connect.is_connect_failure());
    }

    #[test]
    fn asking_again_for_the_result_of_a_task_that_failed_is_not_retried() {
        for code in [40103, 50401, 50402] {
            let error = Error::from_api_code(code, "Failed.").with_http_status(200);
            assert!(!error.is_retried_by_client(Method::Get), "{code}");
            assert!(error.is_retryable(), "{code}: posting it again may succeed");
        }
        for code in [50000, 50303, 40202, 40209] {
            let error = Error::from_api_code(code, "Later.").with_http_status(200);
            assert!(error.is_retried_by_client(Method::Get), "{code}");
        }
    }

    #[test]
    fn the_client_never_resends_a_rejection_or_a_request_that_went_out() {
        for code in [40100, 40101, 40200, 40400, 40501, 40503] {
            let error = Error::from_api_code(code, "No.").with_http_status(200);
            assert!(!error.is_retried_by_client(Method::Post), "{code}");
            // An invalid field stays invalid, whatever HTTP status it comes with.
            assert!(
                !error
                    .with_http_status(500)
                    .is_retried_by_client(Method::Post),
                "{code}"
            );
        }
        let credentials = Error::from_api_code(40100, "No.").with_http_status(401);
        assert!(!credentials.is_retried_by_client(Method::Get));
        for status in [502, 503, 404] {
            let error = Error::new(ErrorKind::Unexpected, "not JSON").with_http_status(status);
            assert!(!error.is_retried_by_client(Method::Get), "HTTP {status}");
        }
        // A timeout after the request was sent: the API may have run it.
        let timeout = Error::new(ErrorKind::Network, "operation timed out");
        assert!(!timeout.is_connect_failure());
        assert!(!timeout.is_retried_by_client(Method::Post));
        assert!(timeout.is_retryable());
    }

    #[test]
    fn an_error_counts_its_attempts() {
        let error = Error::from_api_code(50000, "Internal Error.");
        assert_eq!((error.attempts(), error.retries_exhausted()), (1, false));
        let error = error.after_attempts(4, true);
        assert_eq!((error.attempts(), error.retries_exhausted()), (4, true));
    }
}
