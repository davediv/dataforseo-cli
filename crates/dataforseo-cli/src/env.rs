//! What `dfs` takes from the environment it runs in: the variables it reads and the
//! directory of its config file.
//!
//! [`Env::from_process`] reads the real process once. A test builds its own [`Env`], so
//! that it never depends on, or changes, the environment of whoever runs it.

use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The API login, used with [`PASSWORD_VAR`] in place of any profile.
pub const LOGIN_VAR: &str = "DATAFORSEO_LOGIN";

/// The API password, used with [`LOGIN_VAR`] in place of any profile.
pub const PASSWORD_VAR: &str = "DATAFORSEO_PASSWORD";

/// The profile to use when no `--profile` flag names one.
pub const PROFILE_VAR: &str = "DATAFORSEO_PROFILE";

/// A directory to keep the config file in, in place of the platform's own.
pub const CONFIG_DIR_VAR: &str = "DATAFORSEO_CONFIG_DIR";

/// The variables `dfs` reads. Nothing else is taken from the process's environment.
const VARIABLES: [&str; 3] = [LOGIN_VAR, PASSWORD_VAR, PROFILE_VAR];

/// The folder `dfs` keeps its files in, inside the platform's per-user config directory.
const APP_DIR: &str = "dataforseo-cli";

/// The environment of a run.
///
/// It has no `Debug`: it holds the API password when the environment sets one.
#[derive(Clone, Default)]
pub struct Env {
    vars: HashMap<String, String>,
    config_dir: Option<PathBuf>,
    ledger_dir: Option<PathBuf>,
    base_url: Option<String>,
    retry_delay: Option<Duration>,
    poll_interval: Option<Duration>,
}

impl Env {
    /// The process's own environment.
    ///
    /// The config directory is [`CONFIG_DIR_VAR`] when it is set, and otherwise
    /// `dataforseo-cli` in the platform's per-user config directory: `$XDG_CONFIG_HOME` or
    /// `~/.config` on Linux, `~/Library/Application Support` on macOS, and the roaming
    /// `AppData` folder on Windows. The run ledger is in the platform's per-user state
    /// directory (see [`crate::ledger::default_dir`]).
    pub fn from_process() -> Self {
        let vars = VARIABLES
            .iter()
            .filter_map(|&name| Some((name.to_owned(), env::var(name).ok()?)))
            .collect();
        let config_dir = env::var_os(CONFIG_DIR_VAR)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::config_dir().map(|dir| dir.join(APP_DIR)));
        Self {
            vars,
            config_dir,
            ledger_dir: crate::ledger::default_dir(),
            base_url: None,
            retry_delay: None,
            poll_interval: None,
        }
    }

    /// Sets a variable.
    pub fn with_var(mut self, name: &str, value: impl Into<String>) -> Self {
        self.vars.insert(name.to_owned(), value.into());
        self
    }

    /// Keeps the config file in this directory.
    pub fn with_config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = Some(dir.into());
        self
    }

    /// Keeps the run ledger in this directory.
    pub fn with_ledger_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.ledger_dir = Some(dir.into());
        self
    }

    /// Sends every request to this base URL, for a mock server. Only a test sets it: no
    /// variable of the process does.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Waits this long before the first retry of a failed request, in place of the client's
    /// one second, so that a test of a failure the client retries takes no time. Only a test
    /// sets it: no variable of the process does.
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = Some(delay);
        self
    }

    /// Asks for the results of queued tasks this often, in place of the usual interval, so
    /// that a test of the task workflow takes no time. Only a test sets it: no variable of
    /// the process does.
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = Some(interval);
        self
    }

    /// The value of a variable, when it is set and not empty.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    /// The directory of the config file, when one is known.
    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    /// The directory of the run ledger, when one is known.
    pub fn ledger_dir(&self) -> Option<&Path> {
        self.ledger_dir.as_deref()
    }

    /// The base URL that replaces the API host, when a test set one.
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// The wait before the first retry, when a test set one.
    pub fn retry_delay(&self) -> Option<Duration> {
        self.retry_delay
    }

    /// The interval between polls for queued tasks, when a test set one.
    pub fn poll_interval(&self) -> Option<Duration> {
        self.poll_interval
    }
}
