//! The DataForSEO v3 HTTP client behind the `dfs` command line.
//!
//! This crate is internal to [`dataforseo-cli`]. It is published only so that
//! the CLI can be installed from crates.io. It is unsupported and carries no
//! stability promise: any release may change or remove anything in it.
//!
//! [`Client::request`] sends one request with HTTP Basic credentials to the
//! production or sandbox host and checks the status at both levels: a
//! top-level failure is an [`Error`], and each [`Task`] of a successful
//! [`Response`] carries its own outcome. Results stay dynamic JSON
//! ([`serde_json::Value`]); the crate has no typed response models.
//!
//! The client keeps under the API's rate limits on its own and retries the
//! failures a retry may fix, as its [`RetryPolicy`] says, so that no caller
//! has to.
//!
//! The [`catalogue`] describes every endpoint: its path, method, family, kind
//! and parameters. It is built into the crate, so reading it needs no network.
//!
//! [`dataforseo-cli`]: https://crates.io/crates/dataforseo-cli

pub mod catalogue;
mod client;
mod error;
mod pacing;
mod response;

pub use client::{
    Client, ClientBuilder, DEFAULT_TIMEOUT, Event, Host, Method, USER_AGENT, bare_path,
    normalise_path, trimmed_path, untrimmed_path,
};
pub use error::{Error, ErrorKind};
pub use pacing::RetryPolicy;
pub use response::{Response, Task};
