//! `dfs config`: list, read and change the settings in the config file.
//!
//! The default location and language belong to a profile: the one `--profile` or
//! `DATAFORSEO_PROFILE` selects, else the default. The other settings are shared by every
//! profile. A value is checked before anything is written, and writing keeps everything
//! else in the file.

use clap::{Subcommand, ValueEnum};
use serde_json::{Map, Value};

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
    /// Every setting, in the order `dfs config list` shows them.
    const ALL: [Self; 6] = [
        Self::DefaultLocation,
        Self::DefaultLanguage,
        Self::CostCap,
        Self::WaitLimit,
        Self::Concurrency,
        Self::DefaultProfile,
    ];

    /// The setting's name on the command line, such as `cost-cap`.
    fn name(self) -> &'static str {
        match self {
            Self::DefaultLocation => "default-location",
            Self::DefaultLanguage => "default-language",
            Self::CostCap => "cost-cap",
            Self::WaitLimit => "wait-limit",
            Self::Concurrency => "concurrency",
            Self::DefaultProfile => "default-profile",
        }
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
            Self::DefaultLanguage => profile
                .and_then(|p| p.default_language.as_deref())
                .map_or(Value::Null, Value::from),
            Self::CostCap => config.cost_cap.map_or(Value::Null, Value::from),
            Self::WaitLimit => config.wait_limit.map_or(Value::Null, Value::from),
            Self::Concurrency => config.concurrency.map_or(Value::Null, Value::from),
            Self::DefaultProfile => config
                .default_profile
                .as_deref()
                .map_or(Value::Null, Value::from),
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
    match location {
        Location::Code(code) => (*code).into(),
        Location::Name(name) => name.as_str().into(),
    }
}

/// Runs `dfs config`.
pub fn execute(command: ConfigCommand, shell: &mut Shell) -> Result<(), Failure> {
    let file = ConfigFile::locate(shell.env())?;
    let mut config = file.load(shell)?;
    let profile = config.selected_profile(shell);
    match command {
        ConfigCommand::List => list(shell, &config, &profile),
        ConfigCommand::Get { key } => {
            let value = effective(key, &config, &profile);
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
            let name = value.trim();
            if key == Key::DefaultProfile && !config.profiles.contains_key(name) {
                shell.warn(&format!(
                    "profile `{name}` holds nothing yet; sign in to it with \
                     `dfs auth login --profile {name}`"
                ));
            }
            Ok(())
        }
    }
}

/// The value that applies: the configured one, else the default.
fn effective(key: Key, config: &Config, profile: &str) -> Value {
    match key.configured(config, profile) {
        Value::Null => key.default_value(),
        value => value,
    }
}

/// Prints every setting: a JSON array of rows when piped, aligned lines on a terminal.
///
/// A row has the setting's `key`, the `value` that applies, whether that value
/// `is_default`, and the `profile` it belongs to (null for a shared setting).
fn list(shell: &mut Shell, config: &Config, profile: &str) -> Result<(), Failure> {
    let rows: Vec<Map<String, Value>> = Key::ALL
        .iter()
        .map(|&key| {
            let configured = key.configured(config, profile);
            let mut row = Map::new();
            row.insert("key".to_owned(), key.name().into());
            row.insert("is_default".to_owned(), configured.is_null().into());
            row.insert("value".to_owned(), effective(key, config, profile));
            row.insert(
                "profile".to_owned(),
                if key.per_profile() {
                    profile.into()
                } else {
                    Value::Null
                },
            );
            row
        })
        .collect();
    if !shell.stdout_is_terminal() {
        let rows = rows.into_iter().map(Value::Object).collect();
        return output::json(shell, &Value::Array(rows));
    }

    let cells: Vec<[String; 3]> = rows
        .iter()
        .map(|row| {
            let mut notes = Vec::new();
            if let Some(profile) = row["profile"].as_str() {
                notes.push(format!("profile {profile}"));
            }
            if row["is_default"] == true {
                notes.push(
                    if row["value"].is_null() {
                        "not set"
                    } else {
                        "default"
                    }
                    .to_owned(),
                );
            }
            [
                row["key"].as_str().unwrap_or_default().to_owned(),
                output::plain(&row["value"]),
                notes.join(", "),
            ]
        })
        .collect();
    let key_width = cells
        .iter()
        .map(|c| c[0].chars().count())
        .max()
        .unwrap_or(0);
    let value_width = cells
        .iter()
        .map(|c| c[1].chars().count())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for [key, value, note] in &cells {
        let line = format!("{key:key_width$}  {value:value_width$}  {note}");
        text.push_str(line.trim_end());
        text.push('\n');
    }
    shell.write_data(&text)
}
