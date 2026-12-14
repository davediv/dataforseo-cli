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
//! [`dataforseo-cli`]: https://crates.io/crates/dataforseo-cli

mod client;
mod error;
mod response;

pub use client::{
    Client, ClientBuilder, DEFAULT_TIMEOUT, Host, Method, USER_AGENT, normalize_path,
};
pub use error::{Error, ErrorKind};
pub use response::{Response, Task};
