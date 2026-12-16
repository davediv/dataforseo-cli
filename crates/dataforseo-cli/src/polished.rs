//! Polished commands: a short, named command for each common lookup, such as
//! `dfs serp organic "rust cli"`, so that a caller assembles no API path and no parameter
//! object.
//!
//! A polished command is declared by a [`Spec`]: its name, what it does, the endpoint it
//! calls, the compact fields of its rows and the examples its help shows. Its flags are
//! clap's, in its own module; those every polished command has are [`CallArgs`]. A flag
//! the command requires, such as the query, is checked before anything is sent.
//!
//! It sends one Live request for the complete response, never the trimmed one, and prints
//! compact rows projected from its items ([`Spec::compact`]): the same keys on every row,
//! in the same order, with null where the item has no value. A terminal gets a table of
//! them and a pipe gets JSON, unless `--format` says otherwise. `--full` prints the
//! complete result and `--raw` the whole response, envelope included; `--fields` and
//! `--jq` work as on generic calls.
//!
//! `dfs describe` and `dfs search` know them all ([`COMMANDS`]).

use std::time::Instant;

use clap::{Args, CommandFactory};
use dataforseo_client::Method;
use serde_json::{Map, Value, json};

use crate::cli::Cli;
use crate::commands::serp;
use crate::failure::Failure;
use crate::output::{self, RowFormat};
use crate::request::{self, Request};
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::{credentials, lost};

/// Every polished command.
pub static COMMANDS: &[&Spec] = &[&serp::ORGANIC];

/// What a polished command is.
#[derive(Debug)]
pub struct Spec {
    /// Its name after `dfs`, its words split by a space, such as `serp organic`.
    pub name: &'static str,
    /// What it does, in one line.
    pub about: &'static str,
    /// The Live endpoint it calls.
    pub endpoint: &'static str,
    /// The fields of its compact rows, in order.
    pub fields: &'static [Field],
    /// Commands its help shows, each without `dfs`.
    pub examples: &'static [&'static str],
}

/// One field of a polished command's compact rows.
#[derive(Debug)]
pub struct Field {
    /// Its name in the row.
    pub name: &'static str,
    /// The dotted path of its value in an item of the result.
    pub from: &'static str,
    /// What it holds.
    pub about: &'static str,
}

/// The polished command called `name`, such as `serp organic`.
pub fn find(name: &str) -> Option<&'static Spec> {
    COMMANDS.iter().copied().find(|spec| spec.name == name)
}

impl Spec {
    /// The examples as the end of its help.
    pub fn help(&self) -> String {
        let mut help = "Examples:".to_owned();
        for example in self.examples {
            help.push_str("\n  dfs ");
            help.push_str(example);
        }
        help
    }

    /// The names of its compact fields, in order.
    pub fn columns(&self) -> Vec<String> {
        self.fields
            .iter()
            .map(|field| field.name.to_owned())
            .collect()
    }

    /// The compact row of one item: each field's value, null where the item has none.
    pub fn compact(&self, item: &Value) -> Value {
        let row: Map<String, Value> = self
            .fields
            .iter()
            .map(|field| {
                let value = dotted(item, field.from).cloned().unwrap_or(Value::Null);
                (field.name.to_owned(), value)
            })
            .collect();
        Value::Object(row)
    }

    /// Its flags as its help lists them, from its clap definition: each with its name,
    /// the name of its value, and what it does.
    pub fn flags(&self) -> Vec<Value> {
        let mut command = Cli::command();
        let mut found = Some(&mut command);
        for word in self.name.split(' ') {
            found = found.and_then(|command| command.find_subcommand_mut(word));
        }
        let Some(command) = found else {
            return Vec::new();
        };
        command
            .get_arguments()
            .filter(|argument| !argument.is_hide_set())
            .map(|argument| {
                let value = argument
                    .get_value_names()
                    .and_then(|names| names.first())
                    .map(ToString::to_string);
                let name = match argument.get_long() {
                    Some(long) => format!("--{long}"),
                    None => format!("<{}>", value.clone().unwrap_or_default()),
                };
                let about = argument.get_help().map(ToString::to_string);
                json!({"name": name, "value": value, "about": about})
            })
            .collect()
    }
}

/// The value at a dotted path, such as `rank_changes.previous_rank_absolute`.
fn dotted<'v>(value: &'v Value, path: &str) -> Option<&'v Value> {
    path.split('.').try_fold(value, |value, key| value.get(key))
}

/// The flags every polished command has.
#[derive(Debug, Args)]
pub struct CallArgs {
    /// Print the complete result instead of compact rows
    #[arg(long, conflicts_with = "raw")]
    pub full: bool,

    /// Print the entire API response as it was sent, envelope included, instead of compact
    /// rows
    #[arg(long)]
    pub raw: bool,

    /// Print the method, URL and body of the request instead of sending it. Costs nothing,
    /// and needs no credentials unless a location or language name must be looked up in a
    /// list not cached yet
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// Sends a polished command's one task to its endpoint and prints the answer: compact rows,
/// the complete result with `--full`, or the whole response with `--raw`. The summary line
/// goes to stderr, as for a generic call.
pub fn call(
    shell: &mut Shell,
    spec: &Spec,
    task: Map<String, Value>,
    args: &CallArgs,
) -> Result<(), Failure> {
    let started = Instant::now();
    let shape = Shape::new(&args.shape)?;
    let request = Request {
        method: Method::Post,
        path: spec.endpoint.to_owned(),
        body: Some(Value::Array(vec![Value::Object(task)])),
    };
    if args.dry_run {
        let planned = request::planned(shell, &request)?;
        return shape.print(shell, planned);
    }
    let client = credentials::client(shell)?;
    let sent = lost::send_live(
        &client,
        request.method,
        &request.path,
        request.body.as_ref(),
    );
    let response = shell.block_on(sent)??;
    let summary = output::response_summary(&response, started.elapsed());
    let tasks = response.tasks().len();
    let failed = response.failed_tasks().count();
    let failure = response
        .check()
        .err()
        .map(|first| Failure::from(&first).of_tasks(failed, tasks));

    let printed = if args.raw {
        shape.print(shell, response.into_raw())
    } else if failed > 0 && failed == tasks {
        Ok(())
    } else if args.full {
        shape.print(shell, Value::Array(output::results(response)))
    } else {
        let items = output::rows(Value::Array(output::results(response)));
        let rows = items.iter().map(|item| spec.compact(item)).collect();
        print_compact(shell, &shape, rows, &spec.columns())
    };
    shell.note(&summary);
    output::conclude(shell, failure, printed)
}

/// Prints compact rows: as a table on a terminal and as JSON otherwise, unless `--format`
/// names another format. The table's columns are `columns`, or those `--fields` keeps;
/// `--jq` runs over the rows as a whole.
pub fn print_compact(
    shell: &mut Shell,
    shape: &Shape,
    rows: Vec<Value>,
    columns: &[String],
) -> Result<(), Failure> {
    let format = match shell.options().format {
        None if shell.stdout_is_terminal() => Some(RowFormat::Table),
        format => RowFormat::of(format),
    };
    if shape.has_jq() {
        let values = shape.apply(Value::Array(rows))?;
        return match format {
            None => values
                .iter()
                .try_for_each(|value| output::json(shell, value)),
            Some(format) => {
                let rows = values.into_iter().flat_map(output::rows).collect();
                output::print_rows(shell, format, rows, None)
            }
        };
    }
    let (rows, columns) = match shape.columns() {
        Some(fields) => {
            let rows = rows.into_iter().map(|row| shape.keep(row)).collect();
            (rows, fields.to_vec())
        }
        None => (rows, columns.to_vec()),
    };
    match format {
        None => output::json(shell, &Value::Array(rows)),
        Some(format) => output::print_rows(shell, format, rows, Some(&columns)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compact_row_has_every_field_in_order_and_null_for_a_missing_one() {
        let item = json!({
            "type": "organic",
            "rank_absolute": 3,
            "title": "Rust",
            "url": "https://www.rust-lang.org/",
            "domain": "www.rust-lang.org",
            "extra": true,
        });

        let row = serp::ORGANIC.compact(&item);

        assert_eq!(
            serde_json::to_string(&row).unwrap(),
            r#"{"rank":3,"type":"organic","title":"Rust","url":"https://www.rust-lang.org/","domain":"www.rust-lang.org","description":null}"#
        );
    }

    #[test]
    fn every_command_has_two_examples_and_flags() {
        for spec in COMMANDS {
            assert!(spec.examples.len() >= 2, "{}", spec.name);
            assert!(!spec.flags().is_empty(), "{}", spec.name);
            assert_eq!(find(spec.name).map(|found| found.name), Some(spec.name));
        }
    }
}
