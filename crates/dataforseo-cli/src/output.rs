//! How commands print their data on stdout: JSON for a program, readable text for a person.

use serde_json::{Map, Value};

use crate::failure::Failure;
use crate::shell::Shell;

/// Prints a JSON document: indented on a terminal, compact on one line when piped.
pub fn json(shell: &mut Shell, value: &Value) -> Result<(), Failure> {
    let text = if shell.stdout_is_terminal() {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| Failure::unexpected(format!("cannot write JSON: {error}")))?;
    shell.write_data(&format!("{text}\n"))
}

/// Prints one record: a JSON object when piped, and on a terminal one `name  value` line
/// per field, with the values lined up. On a terminal a nested object is spread over one
/// line per field inside it, named by its dotted path, such as `limits.day.total`.
pub fn record(shell: &mut Shell, record: Map<String, Value>) -> Result<(), Failure> {
    if !shell.stdout_is_terminal() {
        return json(shell, &Value::Object(record));
    }
    let mut lines = Vec::new();
    for (key, value) in &record {
        flatten(key.clone(), value, &mut lines);
    }
    let width = lines
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for (key, value) in &lines {
        text.push_str(&format!("{key:width$}  {value}\n"));
    }
    shell.write_data(&text)
}

/// The `path  value` lines of a value: one for a scalar or an array, and one per field,
/// at any depth, for an object that has fields.
fn flatten(path: String, value: &Value, lines: &mut Vec<(String, String)>) {
    match value {
        Value::Object(fields) if !fields.is_empty() => {
            for (key, value) in fields {
                flatten(format!("{path}.{key}"), value, lines);
            }
        }
        other => lines.push((path, plain(other))),
    }
}

/// A value as a person reads it: text without quotes, a dash for nothing, JSON otherwise.
pub fn plain(value: &Value) -> String {
    match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
