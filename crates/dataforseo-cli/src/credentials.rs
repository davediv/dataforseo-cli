//! Where a command's credentials come from.
//!
//! In order: `DATAFORSEO_LOGIN` and `DATAFORSEO_PASSWORD`, when both are set; then the
//! selected profile in the config file (see [`Config::selected_profile`]).

use std::fmt;

use dataforseo_client::Client;

use crate::config::{Config, ConfigFile};
use crate::env::{LOGIN_VAR, PASSWORD_VAR};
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

    /// The API password.
    pub fn password(&self) -> &str {
        &self.password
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
    let env = shell.env();
    if let (Some(login), Some(password)) = (env.var(LOGIN_VAR), env.var(PASSWORD_VAR)) {
        return Ok(Credentials {
            login: login.to_owned(),
            password: password.to_owned(),
            source: Source::Environment,
        });
    }
    let config = ConfigFile::locate(env)?.load(shell)?;
    from_profile(shell, &config)
}

/// The credentials of the selected profile in `config`.
fn from_profile(shell: &Shell, config: &Config) -> Result<Credentials, Failure> {
    let name = config.selected_profile(shell);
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

/// The failure of a command that needs credentials and finds none.
pub fn missing(profile: &str) -> Failure {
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
    let credentials = resolve(shell)?;
    Ok(shell
        .client(credentials.login, credentials.password)
        .build()?)
}
