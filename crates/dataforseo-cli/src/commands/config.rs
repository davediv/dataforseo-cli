//! `dfs config`: list, read and change the settings in the config file.
//!
//! The default location and language belong to a profile: the one `--profile` or
//! `DATAFORSEO_PROFILE` selects, else the default. The other settings are shared by every
//! profile. A value is checked before anything is written, and writing keeps everything
//! else in the file.

use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::config::{
    Config, ConfigFile, DEFAULT_CONCURRENCY, DEFAULT_COST_CAP, DEFAULT_PROFILE, DEFAULT_WAIT_LIMIT,
    Location, MAX_CONCURRENCY,
};
use crate::failure::Failure;
use crate::output;
use crate::shell::Shell;

/// What `dfs config` does.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show every setting with its value, or its default when it is not set
    List,
    /// Print one setting's value, or its default when it is not set
    Get {
        /// The setting
        key: Key,
    },
    /// Change one setting
    Set {
        /// The setting
        key: Key,
        /// Its new value
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
}

/// A setting of the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Key {
    /// The location a command uses when it is given none: a location code or name. Per profile
    DefaultLocation,
    /// The language a command uses when it is given none: a language code or name. Per profile
    DefaultLanguage,
    /// The most a run may spend, in USD. 1 by default
    CostCap,
    /// The longest a command waits for queued tasks, in seconds. 100 by default
    WaitLimit,
    /// How many requests a bulk run sends at once, from 1 to 30. 5 by default
    Concurrency,
    /// The profile used when neither --profile nor DATAFORSEO_PROFILE names one
    DefaultProfile,
}

impl Key {
    /// The setting's name on the command line, such as `cost-cap`.
    fn name(self) -> String {
        self.to_possible_value()
            .map(|value| value.get_name().to_owned())
            .unwrap_or_default()
    }

    /// Whether each profile has its own value.
    fn per_profile(self) -> bool {
        matches!(self, Self::DefaultLocation | Self::DefaultLanguage)
    }

    /// The value the config file sets for the selected profile, or null.
    fn configured(self, config: &Config, profile: &str) -> Value {
        let profile = config.profiles.get(profile);
        match self {
            Self::DefaultLocation => profile
                .and_then(|p| p.default_location.as_ref())
                .map_or(Value::Null, location_value),
            Self::DefaultLanguage => profile.and_then(|p| p.default_language.as_deref()).into(),
            Self::CostCap => config.cost_cap.into(),
            Self::WaitLimit => config.wait_limit.into(),
            Self::Concurrency => config.concurrency.into(),
            Self::DefaultProfile => config.default_profile.as_deref().into(),
        }
    }

    /// The value that applies when the config file sets none. Null when nothing does.
    fn default_value(self) -> Value {
        match self {
            Self::DefaultLocation | Self::DefaultLanguage => Value::Null,
            Self::CostCap => DEFAULT_COST_CAP.into(),
            Self::WaitLimit => DEFAULT_WAIT_LIMIT.into(),
            Self::Concurrency => DEFAULT_CONCURRENCY.into(),
            Self::DefaultProfile => DEFAULT_PROFILE.into(),
        }
    }

    /// Checks a new value and writes it into `config`, for `profile` when the setting is
    /// per profile. Returns the value as it is stored.
    fn set(self, config: &mut Config, profile: &str, value: &str) -> Result<Value, Failure> {
        let value = value.trim();
        let invalid = |expected: &str| {
            Failure::usage(format!(
                "{value:?} is not a valid {}: expected {expected}",
                self.name()
            ))
        };
        let stored = match self {
            Self::DefaultLocation => {
                let location = parse_location(value)
                    .ok_or_else(|| invalid("a location code above 0, such as 2840, or a name"))?;
                let stored = location_value(&location);
                config
                    .profiles
                    .entry(profile.to_owned())
                    .or_default()
                    .default_location = Some(location);
                stored
            }
            Self::DefaultLanguage => {
                if value.is_empty() {
                    return Err(invalid("a language code, such as en, or a language name"));
                }
                config
                    .profiles
                    .entry(profile.to_owned())
                    .or_default()
                    .default_language = Some(value.to_owned());
                Value::from(value)
            }
            Self::CostCap => match value.parse::<f64>() {
                Ok(cap) if cap.is_finite() && cap > 0.0 => {
                    config.cost_cap = Some(cap);
                    Value::from(cap)
                }
                _ => return Err(invalid("a number of USD above 0, such as 2.5")),
            },
            Self::WaitLimit => match value.parse::<u64>() {
                Ok(seconds) if seconds > 0 => {
                    config.wait_limit = Some(seconds);
                    Value::from(seconds)
                }
                _ => return Err(invalid("a whole number of seconds, 1 or more")),
            },
            Self::Concurrency => match value.parse::<u32>() {
                Ok(count) if (1..=MAX_CONCURRENCY).contains(&count) => {
                    config.concurrency = Some(count);
                    Value::from(count)
                }
                _ => {
                    return Err(invalid(&format!(
                        "a whole number from 1 to {MAX_CONCURRENCY}"
                    )));
                }
            },
            Self::DefaultProfile => {
                if value.is_empty() {
                    return Err(invalid("a profile name"));
                }
                config.default_profile = Some(value.to_owned());
                Value::from(value)
            }
        };
        Ok(stored)
    }
}

/// A location given on the command line: digits are a location code, anything else a name.
fn parse_location(value: &str) -> Option<Location> {
    if value.is_empty() {
        None
    } else if value.bytes().all(|byte| byte.is_ascii_digit()) {
        value
            .parse()
            .ok()
            .filter(|&code| code > 0)
            .map(Location::Code)
    } else {
        Some(Location::Name(value.to_owned()))
    }
}

/// A location as JSON: a code is a number, a name is text.
fn location_value(location: &Location) -> Value {
    serde_json::to_value(location).unwrap_or_default()
}

/// Runs `dfs config`.
pub fn execute(command: ConfigCommand, shell: &mut Shell) -> Result<(), Failure> {
    let (file, mut config, profile) = ConfigFile::open(shell)?;
    match command {
        ConfigCommand::List => list(shell, &config, &profile),
        ConfigCommand::Get { key } => {
            let value = effective(key, key.configured(&config, &profile));
            // Bare text unless a format is asked for, so a script can read it as it is.
            if shell.options().format.is_some() {
                return output::data(shell, value);
            }
            if value.is_null() {
                return Ok(());
            }
            shell.write_data(&format!("{}\n", output::plain(&value)))
        }
        ConfigCommand::Set { key, value } => {
            let stored = key.set(&mut config, &profile, &value)?;
            file.save(&config)?;
            let target = if key.per_profile() {
                format!(" for profile `{profile}`")
            } else {
                String::new()
            };
            shell.note(&format!(
                "Set {} to {}{target}.",
                key.name(),
                output::plain(&stored)
            ));
            if key == Key::DefaultProfile
                && let Some(name) = stored.as_str()
                && !config.profiles.contains_key(name)
            {
                shell.warn(&format!(
                    "profile `{name}` holds nothing yet; sign in to it with \
                     `dfs auth login --profile {name}`"
                ));
            }
            Ok(())
        }
    }
}

/// The value that applies: the `configured` one, else the default.
fn effective(key: Key, configured: Value) -> Value {
    if configured.is_null() {
        key.default_value()
    } else {
        configured
    }
}

/// One setting as `dfs config list` shows it.
struct Setting<'a> {
    key: Key,
    /// Whether the config file leaves it unset, so its default applies.
    is_default: bool,
    /// The value that applies.
    value: Value,
    /// The profile it belongs to, for a setting each profile has its own value of.
    profile: Option<&'a str>,
}

/// Prints every setting: aligned lines on a terminal, else rows in the format asked for.
///
/// A row has the setting's `key`, whether its value `is_default`, the `value` that
/// applies, and the `profile` it belongs to (null for a shared setting).
fn list(shell: &mut Shell, config: &Config, profile: &str) -> Result<(), Failure> {
    let settings: Vec<Setting<'_>> = Key::value_variants()
        .iter()
        .map(|&key| {
            let configured = key.configured(config, profile);
            Setting {
                key,
                is_default: configured.is_null(),
                value: effective(key, configured),
                profile: key.per_profile().then_some(profile),
            }
        })
        .collect();
    let readable = || {
        let lines: Vec<Vec<String>> = settings
            .iter()
            .map(|setting| {
                let mut notes = Vec::new();
                if let Some(profile) = setting.profile {
                    notes.push(format!("profile {profile}"));
                }
                if setting.is_default {
                    let default = if setting.value.is_null() {
                        "not set"
                    } else {
                        "default"
                    };
                    notes.push(default.to_owned());
                }
                vec![
                    setting.key.name(),
                    output::plain(&setting.value),
                    notes.join(", "),
                ]
            })
            .collect();
        output::aligned(&lines)
    };
    let data = || {
        let rows = settings.iter().map(|setting| {
            json!({
                "key": setting.key.name(),
                "is_default": setting.is_default,
                "value": setting.value,
                "profile": setting.profile,
            })
        });
        Value::Array(rows.collect())
    };
    output::print(shell, readable, data)
}
