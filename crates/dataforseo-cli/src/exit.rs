//! The exit codes of `dfs`. They are defined here and nowhere else.
//!
//! | Code | Meaning |
//! |---|---|
//! | 0 | Success, including zero rows |
//! | 1 | Unexpected failure |
//! | 2 | Usage error |
//! | 3 | Credentials missing or rejected |
//! | 4 | Request rejected by the API |
//! | 5 | Partial failure in a batch |
//! | 6 | Wait limit reached; tasks still pending |
//! | 7 | Cost cap reached |
//! | 8 | Network failure, or rate limit or temporary failure still hit after retries |

use dataforseo_client::{Error, ErrorKind};

/// The exit code of a command that succeeded, including one that found zero rows.
pub const SUCCESS: u8 = 0;

/// The class of a failed command. Each class has one exit code, and one name in the
/// structured error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FailureKind {
    /// Anything the CLI did not expect, such as a response it cannot read.
    Unexpected = 1,
    /// A bad flag, an unknown parameter, or a missing location or language.
    Usage = 2,
    /// The credentials are missing, or the API rejected them.
    Credentials = 3,
    /// The API rejected the request.
    ApiRejection = 4,
    /// Some tasks of a batch failed and others succeeded.
    PartialFailure = 5,
    /// The wait limit was reached with tasks still pending.
    WaitLimit = 6,
    /// The cost cap was reached.
    CostCap = 7,
    /// The network failed, or a rate limit or a temporary failure was still hit after the
    /// retries.
    Network = 8,
}

impl FailureKind {
    /// The code the process exits with.
    pub const fn exit_code(self) -> u8 {
        self as u8
    }

    /// The class as the structured error's `kind`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unexpected => "unexpected",
            Self::Usage => "usage",
            Self::Credentials => "credentials",
            Self::ApiRejection => "api_rejection",
            Self::PartialFailure => "partial_failure",
            Self::WaitLimit => "wait_limit",
            Self::CostCap => "cost_cap",
            Self::Network => "network",
        }
    }
}

/// The class of a failed call: that of the client's error, except that a rate limit, and
/// any failure the client retried until its retries ran out (such as `50000` or HTTP 500),
/// count with the network failures. They all exit 8, and waiting may help with each.
impl From<&Error> for FailureKind {
    fn from(error: &Error) -> Self {
        if error.is_rate_limit() || error.retries_exhausted() {
            Self::Network
        } else {
            error.kind().into()
        }
    }
}

/// The class of a failure the client reported.
impl From<ErrorKind> for FailureKind {
    fn from(kind: ErrorKind) -> Self {
        match kind {
            ErrorKind::Credentials => Self::Credentials,
            ErrorKind::ApiRejection => Self::ApiRejection,
            ErrorKind::Network => Self::Network,
            ErrorKind::Unexpected => Self::Unexpected,
        }
    }
}
