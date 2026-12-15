//! Where a command's credentials come from.
//!
//! In order: `DATAFORSEO_LOGIN` and `DATAFORSEO_PASSWORD`, when both are set; then the
//! profile the config file selects (see [`ConfigFile::open`]).

use std::fmt;

use dataforseo_client::Client;

use crate::config::{Config, ConfigFile};
use crate::env::{Env, LOGIN_VAR, PASSWORD_VAR};
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::shell::Shell;

/// An API login and password, and where they were found.
///
/// `Debug` never shows the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    login: String,
    password: String,
    source: Source,
}

/// Where a pair of credentials was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `DATAFORSEO_LOGIN` and `DATAFORSEO_PASSWORD`.
    Environment,
    /// The profile of this name in the config file.
    Profile(String),
}

impl Credentials {
    /// The API login.
    pub fn login(&self) -> &str {
        &self.login
    }

    /// Where they were found.
    pub fn source(&self) -> &Source {
        &self.source
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("login", &self.login)
            .field("password", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// The credentials of this run, or a credentials failure (exit 3) that says how to provide
/// them.
pub fn resolve(shell: &Shell) -> Result<Credentials, Failure> {
    if let Some(credentials) = from_env(shell.env()) {
        return Ok(credentials);
    }
    let (_, config, name) = ConfigFile::open(shell)?;
    of_profile(&config, name)
}

/// The credentials profile `name` of the config file holds, or a credentials failure
/// (exit 3) that says how to provide them.
pub fn of_profile(config: &Config, name: String) -> Result<Credentials, Failure> {
    match config
        .profiles
        .get(&name)
        .and_then(|profile| profile.credentials())
    {
        Some((login, password)) => Ok(Credentials {
            login: login.to_owned(),
            password: password.to_owned(),
            source: Source::Profile(name),
        }),
        None => Err(missing(&name)),
    }
}

/// The credentials the environment sets, when it sets both the login and the password.
pub fn from_env(env: &Env) -> Option<Credentials> {
    Some(Credentials {
        login: env.var(LOGIN_VAR)?.to_owned(),
        password: env.var(PASSWORD_VAR)?.to_owned(),
        source: Source::Environment,
    })
}

/// The failure of a command that needs credentials and finds none.
fn missing(profile: &str) -> Failure {
    Failure::new(
        FailureKind::Credentials,
        format!(
            "no DataForSEO credentials: {LOGIN_VAR} and {PASSWORD_VAR} are not both set, \
             and profile `{profile}` holds none"
        ),
    )
    .with_hint(format!(
        "Run `dfs auth login` to save them under a profile, or set {LOGIN_VAR} and \
         {PASSWORD_VAR}."
    ))
}

/// A client for the API with the credentials of this run.
pub fn client(shell: &Shell) -> Result<Client, Failure> {
    connect(shell, resolve(shell)?, shell.options().sandbox)
}

/// A client for the API with these credentials, for the sandbox when `sandbox` says so and
/// the production host otherwise, whatever `--sandbox` says: a run collects its results
/// where it posted its tasks.
pub fn connect(shell: &Shell, credentials: Credentials, sandbox: bool) -> Result<Client, Failure> {
    Ok(shell
        .client_for(sandbox, credentials.login, credentials.password)
        .build()?)
}
