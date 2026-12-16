//! `dfs auth`: sign in, show who is signed in, and sign out.

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::config::ConfigFile;
use crate::credentials::{self, Source};
use crate::env::{LOGIN_VAR, PASSWORD_VAR};
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::output;
use crate::shell::{self, Shell};

/// The free endpoint that describes the signed-in account. Signing in checks the
/// credentials against it.
pub const USER_DATA: &str = "appendix/user_data";

/// What `dfs auth` does.
#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Check an API login and password with DataForSEO, then save them under a profile
    ///
    /// On a terminal it asks for the login and for the password, which it does not show.
    /// Elsewhere, give the login with --login and pipe the password in with
    /// --password-stdin. Nothing is saved unless DataForSEO accepts the credentials.
    /// The profile is the one --profile or DATAFORSEO_PROFILE names, else the default.
    Login(LoginArgs),
    /// Show the profile and login that commands use, without the password
    Status,
    /// Remove a profile's credentials from the config file
    Logout,
}

/// The flags of `dfs auth login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// The API login: the email address of the DataForSEO account
    #[arg(long, value_name = "EMAIL")]
    pub login: Option<String>,

    /// Read the API password from stdin instead of asking for it
    #[arg(long)]
    pub password_stdin: bool,

    /// Refused with an explanation: a password on the command line leaks
    #[arg(long, hide = true, num_args = 0..=1, value_name = "PASSWORD")]
    pub password: Option<Option<String>>,
}

/// Runs `dfs auth`.
pub fn execute(command: AuthCommand, shell: &mut Shell) -> Result<(), Failure> {
    match command {
        AuthCommand::Login(args) => login(args, shell),
        AuthCommand::Status => status(shell),
        AuthCommand::Logout => logout(shell),
    }
}

/// `dfs auth login`: checks the credentials with the API, then saves them to the profile.
fn login(args: LoginArgs, shell: &mut Shell) -> Result<(), Failure> {
    if args.password.is_some() {
        return Err(Failure::usage(
            "dfs never takes the password as an argument: shell history and the process list \
             would keep it",
        )
        .with_hint(
            "Pipe it in with --password-stdin, or run `dfs auth login` on a terminal to be \
             asked for it.",
        ));
    }
    let (file, mut config, profile) = ConfigFile::open(shell)?;
    let can_ask = shell.can_prompt();

    let login = match args.login {
        Some(login) => login,
        None if can_ask && !args.password_stdin => shell.ask("API login: ")?,
        None => {
            return Err(Failure::usage("the API login is missing")
                .with_hint("Give it with --login <EMAIL>."));
        }
    };
    let password = if args.password_stdin {
        let text = shell.read_stdin()?;
        text.lines().next().unwrap_or_default().to_owned()
    } else if can_ask {
        shell.ask_secret("API password: ")?
    } else {
        return Err(
            Failure::usage("there is no terminal to ask for the password on")
                .with_hint("Pipe it in with --password-stdin."),
        );
    };
    let login = login.trim().to_owned();
    if login.is_empty() {
        return Err(Failure::usage("the API login is empty"));
    }
    if password.is_empty() {
        return Err(Failure::usage("the API password is empty"));
    }

    verify(shell, &login, &password)?;
    let entry = config.profiles.entry(profile.clone()).or_default();
    entry.login = Some(login.clone());
    entry.password = Some(password);
    file.save(&config)?;
    shell.note(&format!(
        "Signed in as {login}. Saved under profile `{profile}` in {}.",
        file.path().display()
    ));
    Ok(())
}

/// Asks the free account endpoint whether DataForSEO accepts these credentials.
fn verify(shell: &Shell, login: &str, password: &str) -> Result<(), Failure> {
    let client = shell.client(login, password).build()?;
    let checked = shell::block_on(client.get(USER_DATA))?.and_then(|response| response.check());
    checked.map_err(|error| {
        let failure = Failure::from(&error);
        match failure.kind() {
            FailureKind::Credentials => failure.with_hint(
                "Nothing was saved. The API password is not the account's password: both the \
                 API login and the API password are on the API Access page of the DataForSEO \
                 dashboard.",
            ),
            _ => failure.with_hint("Nothing was saved."),
        }
    })
}

/// `dfs auth status`: the login in force, and where it comes from.
fn status(shell: &mut Shell) -> Result<(), Failure> {
    let credentials = credentials::resolve(shell)?;
    let (profile, source) = match credentials.source() {
        Source::Environment => (Value::Null, "environment"),
        Source::Profile(name) => (Value::from(name.as_str()), "profile"),
    };
    let record = json!({"profile": profile, "login": credentials.login(), "source": source});
    output::record(shell, record)
}

/// `dfs auth logout`: removes the profile's credentials from the config file.
fn logout(shell: &mut Shell) -> Result<(), Failure> {
    let (file, mut config, name) = ConfigFile::open(shell)?;
    let removed = match config.profiles.get_mut(&name) {
        Some(profile) if profile.login.is_some() || profile.password.is_some() => {
            profile.login = None;
            profile.password = None;
            if profile.is_empty() {
                config.profiles.remove(&name);
            }
            true
        }
        _ => false,
    };
    if removed {
        file.save(&config)?;
        shell.note(&format!("Removed the credentials of profile `{name}`."));
    } else {
        shell.note(&format!(
            "Profile `{name}` holds no credentials: nothing to remove."
        ));
    }
    if credentials::from_env(shell.env()).is_some() {
        shell.note(&format!(
            "{LOGIN_VAR} and {PASSWORD_VAR} are still set, and commands still use them."
        ));
    }
    Ok(())
}
