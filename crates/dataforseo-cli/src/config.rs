//! The config file, in TOML: named profiles with their credentials and their default
//! location and language, and the settings every profile shares.
//!
//! It lives in the platform's per-user config directory ([`crate::env::Env::config_dir`])
//! as `config.toml`. On Unix it is written readable by its owner only (mode 0600), and
//! reading it warns when other users can reach it. A value this version does not know is
//! kept as it is when the file is written again.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env::{CONFIG_DIR_VAR, Env, PROFILE_VAR};
use crate::failure::Failure;
use crate::shell::Shell;

/// The file's name in the config directory.
const FILE_NAME: &str = "config.toml";

/// The profile used when nothing selects another.
pub const DEFAULT_PROFILE: &str = "default";

/// The most a run may spend, in USD, unless the config file sets another cap.
pub const DEFAULT_COST_CAP: f64 = 1.0;

/// The longest a command waits for queued tasks, in seconds, unless the config file sets
/// another limit.
pub const DEFAULT_WAIT_LIMIT: u64 = 100;

/// How many requests a bulk run sends at once, unless the config file sets another number.
pub const DEFAULT_CONCURRENCY: u32 = 5;

/// The most requests a bulk run may send at once: the API's limit of simultaneous requests
/// on its restricted families.
pub const MAX_CONCURRENCY: u32 = 30;

/// What the config file holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// The profile used when neither `--profile` nor `DATAFORSEO_PROFILE` names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// The most a run may spend, in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_cap: Option<f64>,
    /// The longest a command waits for queued tasks, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_limit: Option<u64>,
    /// How many requests a bulk run sends at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    /// Every profile, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Profile>,
    /// Values this version does not know, kept for the version that wrote them.
    #[serde(flatten)]
    pub other: toml::Table,
}

/// A named set of credentials and defaults.
///
/// `Debug` never shows the password.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// The API login: the email address of the DataForSEO account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The API password, which DataForSEO generates apart from the account's password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// The location a command uses when it is given none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_location: Option<Location>,
    /// The language a command uses when it is given none: a code such as `en`, or a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_language: Option<String>,
    /// Values this version does not know, kept for the version that wrote them.
    #[serde(flatten)]
    pub other: toml::Table,
}

/// A location as the API knows it: by its numeric code, such as `2840`, or by its name,
/// such as `United States`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Location {
    /// A location code.
    Code(u32),
    /// A location name.
    Name(String),
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(code) => write!(f, "{code}"),
            Self::Name(name) => f.write_str(name),
        }
    }
}

impl Config {
    /// The profile commands use: the one `--profile` names, else the one
    /// `DATAFORSEO_PROFILE` names, else the configured default, else `default`.
    fn selected_profile(&self, shell: &Shell) -> String {
        shell
            .options()
            .profile
            .as_deref()
            .filter(|name| !name.is_empty())
            .or_else(|| shell.env().var(PROFILE_VAR))
            .or(self.default_profile.as_deref())
            .unwrap_or(DEFAULT_PROFILE)
            .to_owned()
    }
}

impl Profile {
    /// The login and the password, when the profile holds both.
    pub fn credentials(&self) -> Option<(&str, &str)> {
        Some((self.login.as_deref()?, self.password.as_deref()?))
    }

    /// Whether the profile holds nothing at all.
    pub fn is_empty(&self) -> bool {
        self.login.is_none()
            && self.password.is_none()
            && self.default_location.is_none()
            && self.default_language.is_none()
            && self.other.is_empty()
    }
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("login", &self.login)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("default_location", &self.default_location)
            .field("default_language", &self.default_language)
            .field("other", &self.other)
            .finish()
    }
}

/// Where the config file is, and how it is read and written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    path: PathBuf,
}

impl ConfigFile {
    /// The config file of this run, read, and the profile it selects (see
    /// [`Config::selected_profile`]).
    pub fn open(shell: &Shell) -> Result<(Self, Config, String), Failure> {
        let file = Self::locate(shell.env())?;
        let config = file.load(shell)?;
        let profile = config.selected_profile(shell);
        Ok((file, config, profile))
    }

    /// The config file of this environment. Fails when the platform has no per-user
    /// config directory and `DATAFORSEO_CONFIG_DIR` names none.
    fn locate(env: &Env) -> Result<Self, Failure> {
        let dir = env.config_dir().ok_or_else(|| {
            Failure::unexpected("cannot find a config directory for this user").with_hint(format!(
                "Set {CONFIG_DIR_VAR} to a directory to keep it in."
            ))
        })?;
        Ok(Self {
            path: dir.join(FILE_NAME),
        })
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads the file. A file that does not exist yet reads as an empty config.
    ///
    /// On Unix it warns, on stderr, when other users can read or change the file.
    fn load(&self, shell: &Shell) -> Result<Config, Failure> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Config::default()),
            Err(error) => return Err(self.failure("cannot read", &error)),
        };
        if let Some(warning) = self.permission_warning() {
            shell.warn(&warning);
        }
        toml::from_str(&text).map_err(|error| {
            let reason = error.message().to_owned();
            Failure::usage(format!(
                "the config file {} is not valid: {reason}",
                self.path.display()
            ))
            .with_hint("Correct the file, or delete it and sign in again with `dfs auth login`.")
        })
    }

    /// Writes the file, creating its directory when needed.
    ///
    /// The new contents go to a file beside it that then replaces it, so a failed write
    /// never leaves half a file. On Unix the file is readable by its owner only (mode 0600)
    /// and a directory it creates is open to its owner only (mode 0700).
    pub fn save(&self, config: &Config) -> Result<(), Failure> {
        let text = toml::to_string_pretty(config).map_err(|error| {
            Failure::unexpected(format!("cannot write the config file: {error}"))
        })?;
        let dir = self.path.parent().unwrap_or(Path::new("."));
        create_private_dir(dir)
            .map_err(|error| self.failure("cannot create the folder of", &error))?;
        let staging = dir.join(format!(".{FILE_NAME}.{}.tmp", std::process::id()));
        let written = write_private(&staging, text.as_bytes())
            .and_then(|()| fs::rename(&staging, &self.path));
        if let Err(error) = written {
            let _ = fs::remove_file(&staging);
            return Err(self.failure("cannot write", &error));
        }
        Ok(())
    }

    fn failure(&self, what: &str, error: &std::io::Error) -> Failure {
        Failure::unexpected(format!(
            "{what} the config file {}: {error}",
            self.path.display()
        ))
    }

    /// What to say when users other than the owner can reach the file.
    #[cfg(unix)]
    fn permission_warning(&self) -> Option<String> {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(&self.path).ok()?.permissions().mode();
        (mode & 0o077 != 0).then(|| {
            let path = self.path.display();
            format!(
                "the config file {path} holds your API password and other users can read it \
                 (mode {:o}); run `chmod 600 {path}`",
                mode & 0o777
            )
        })
    }

    /// Windows guards the file with the access control of the user's profile directory.
    #[cfg(not(unix))]
    fn permission_warning(&self) -> Option<String> {
        None
    }
}

/// Creates a directory and its parents. On Unix a directory it creates is open to its
/// owner only.
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Writes a new file that, on Unix, only its owner can read or change.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // A file left from an earlier attempt keeps its old mode: set it again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_this_version_does_not_know_are_kept() {
        let text = r#"
default_profile = "work"
future_setting = 3

[profiles.work]
login = "me@example.com"
password = "pw"
colour = "blue"

[profiles.home]
login = "home@example.com"
"#;
        let config: Config = toml::from_str(text).unwrap();
        let again: Config = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();

        assert_eq!(config, again);
        assert_eq!(config.default_profile.as_deref(), Some("work"));
        assert_eq!(config.other["future_setting"].as_integer(), Some(3));
        let work = &config.profiles["work"];
        assert_eq!(work.credentials(), Some(("me@example.com", "pw")));
        assert_eq!(work.other["colour"].as_str(), Some("blue"));
        assert_eq!(config.profiles["home"].credentials(), None);
    }

    #[test]
    fn a_location_is_a_code_or_a_name() {
        let config: Config = toml::from_str(
            "[profiles.a]\ndefault_location = 2840\n[profiles.b]\ndefault_location = \"Jakarta\"\n",
        )
        .unwrap();

        assert_eq!(
            config.profiles["a"].default_location,
            Some(Location::Code(2840))
        );
        assert_eq!(
            config.profiles["b"].default_location,
            Some(Location::Name("Jakarta".to_owned()))
        );
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(text.contains("default_location = 2840"), "{text}");
        assert!(text.contains("default_location = \"Jakarta\""), "{text}");
    }

    #[test]
    fn a_profile_never_shows_its_password_in_debug() {
        let profile = Profile {
            login: Some("me@example.com".to_owned()),
            password: Some("hunter2".to_owned()),
            ..Profile::default()
        };
        let debug = format!("{profile:?}");
        assert!(
            debug.contains("me@example.com") && !debug.contains("hunter2"),
            "{debug}"
        );
    }
}
