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
//! Given many inputs with `--input`, one per line, it picks how to send them: on an
//! endpoint that also queues ([`Spec::queue`]) a bulk run posts its tasks to the Standard
//! queue and collects them, with the wait limit, the run ledger and the cost cap, while a
//! single input goes Live; `--live` and `--queue` choose either way. On an endpoint that
//! answers at once only, a bulk run sends parallel Live requests. A bulk run's compact rows
//! stream as NDJSON, each with its input under `input`; the ledger records the command, so
//! `dfs runs resume` prints the same rows.
//!
//! `dfs describe` and `dfs search` know them all ([`COMMANDS`]).

use std::collections::HashSet;
use std::time::Instant;

use clap::{Args, CommandFactory, ValueEnum};
use dataforseo_client::Method;
use dataforseo_client::catalogue::Catalogue;
use serde_json::{Map, Value, json};

use crate::bulk::{self, POST_BATCH};
use crate::cli::Cli;
use crate::commands::serp;
use crate::config::{MAX_CONCURRENCY, parse_max_cost};
use crate::failure::Failure;
use crate::output::{self, RowFormat};
use crate::request::{self, Request};
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::workflow::{self, Options, Plan, Tasks};
use crate::{credentials, lost};

/// Every polished command.
pub static COMMANDS: &[&Spec] = &[
    &serp::ORGANIC,
    &serp::MAPS,
    &serp::NEWS,
    &serp::AI_MODE,
    &serp::AUTOCOMPLETE,
];

/// What a polished command is.
#[derive(Debug)]
pub struct Spec {
    /// Its name after `dfs`, its words split by a space, such as `serp organic`.
    pub name: &'static str,
    /// What it does, in one line.
    pub about: &'static str,
    /// The Live endpoint it calls.
    pub endpoint: &'static str,
    /// The task-post endpoint it queues tasks at, when it has one.
    pub queue: Option<&'static str>,
    /// The field of the task the query, or each line of `--input`, fills, such as `keyword`.
    pub input: &'static str,
    /// The dotted path of the answer text in an item, for a command whose result is an
    /// answer with its sources, such as AI Mode's. See [`print_result`].
    pub answer: Option<&'static str>,
    /// The list in each item whose entries are the rows, such as `references`, numbered from
    /// 1 under `position`. The items themselves are the rows when this is `None`.
    pub rows_in: Option<&'static str>,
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

    /// The input a row of a bulk run carries: the value the command was given, from the
    /// task the ledger records for it.
    pub fn input_of(&self, task: &Value) -> Value {
        task.get(self.input)
            .cloned()
            .unwrap_or_else(|| task.clone())
    }

    /// The compact rows of a result's items (see [`Spec::rows_in`]).
    pub fn compact_rows(&self, items: &[Value]) -> Vec<Value> {
        let Some(list) = self.rows_in else {
            return items.iter().map(|item| self.compact(item)).collect();
        };
        items
            .iter()
            .filter_map(|item| dotted(item, list)?.as_array())
            .flatten()
            .enumerate()
            .map(|(index, entry)| {
                let mut entry = entry.clone();
                if let Value::Object(fields) = &mut entry {
                    fields.insert("position".to_owned(), (index + 1).into());
                }
                self.compact(&entry)
            })
            .collect()
    }

    /// The answer text of a result's items, for a command that has one: the first item's.
    pub fn answer_of(&self, items: &[Value]) -> Option<Value> {
        let path = self.answer?;
        items
            .iter()
            .find_map(|item| dotted(item, path).filter(|answer| !answer.is_null()))
            .cloned()
    }

    /// What one task's result is in a bulk run: its compact rows, or for a command with an
    /// answer one object with the answer and its rows as `sources`.
    pub fn compact_task(&self, items: &[Value]) -> Vec<Value> {
        if self.answer.is_some() {
            vec![json!({
                "answer": self.answer_of(items),
                "sources": self.compact_rows(items),
            })]
        } else {
            self.compact_rows(items)
        }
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

/// The priority of queued tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Priority {
    Normal,
    High,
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

    /// Read many inputs, one per line, from a file or - for stdin. Rows stream as NDJSON,
    /// each with its input under `input`. Where the endpoint also queues, the tasks are
    /// posted to the Standard queue and collected, as --queue does
    #[arg(long, value_name = "FILE|-")]
    pub input: Option<String>,

    /// Send each input as a Live request, which answers at once, even with --input
    #[arg(long, conflicts_with_all = ["queue", "priority"])]
    pub live: bool,

    /// Post the tasks to the Standard queue and wait for them, even for a single input
    #[arg(long)]
    pub queue: bool,

    /// The priority of queued tasks: normal, or high, which costs more. Queues the tasks
    #[arg(long, value_enum, value_name = "PRIORITY")]
    pub priority: Option<Priority>,

    /// The most seconds to wait for queued tasks, counted from the start of the command.
    /// At the limit the command prints what it collected and the command that collects
    /// the rest, and exits 6. The wait-limit setting, 100 unless it is set, applies
    /// otherwise
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    pub wait_limit: Option<u64>,

    /// With --input, how many requests to send at once, from 1 to 30. The concurrency
    /// setting, 5 unless it is set, applies otherwise
    #[arg(long, value_name = "N", requires = "input",
          value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_CONCURRENCY)))]
    pub concurrency: Option<u32>,

    /// The most the run may cost, in USD. Once the cost the API reported reaches it, no
    /// further request is sent: the run stops with exit 7, and `dfs runs resume` goes on
    /// with a higher cap. The first request always goes. The cost-cap setting, 1 unless it
    /// is set, applies otherwise
    #[arg(long, value_name = "USD", value_parser = parse_max_cost)]
    pub max_cost: Option<f64>,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// Runs a polished command: its query, or each line of `--input`, sent as one task over
/// the parameters `base` gives, by the way [`Way::of`] picks, and its rows printed.
///
/// `base` is called once the input is read and the way is known, so that a missing input
/// or a conflicting flag fails before anything is looked up.
pub fn run(
    shell: &mut Shell,
    spec: &'static Spec,
    query: Option<&str>,
    args: &CallArgs,
    base: impl FnOnce(&mut Shell) -> Result<Map<String, Value>, Failure>,
) -> Result<(), Failure> {
    let started = Instant::now();
    let shape = Shape::new(&args.shape)?;
    let (values, bulk) = match (args.input.as_deref(), query) {
        (Some(source), _) => (inputs(shell, source)?, true),
        (None, Some(query)) => (vec![query.to_owned()], false),
        (None, None) => {
            return Err(Failure::usage(format!(
                "`dfs {}` needs a query, or --input with one per line",
                spec.name
            )));
        }
    };
    let way = Way::of(spec, args, bulk)?;
    let base = base(shell)?;
    let mut tasks: Vec<Map<String, Value>> = values
        .into_iter()
        .map(|value| {
            let mut task = Map::new();
            task.insert(spec.input.to_owned(), value.into());
            task.extend(base.clone());
            if way == Way::Queue && args.priority == Some(Priority::High) {
                task.insert("priority".to_owned(), HIGH_PRIORITY.into());
            }
            task
        })
        .collect();
    let path = match way {
        Way::Queue => spec.queue.unwrap_or(spec.endpoint),
        Way::Live => spec.endpoint,
    };
    let request = Request {
        method: Method::Post,
        path: path.to_owned(),
        body: None,
    };
    if args.dry_run && (bulk || way == Way::Queue) {
        let batch = if way == Way::Queue { POST_BATCH } else { 1 };
        return bulk::dry_run(shell, &shape, &request, tasks, batch);
    }
    match way {
        Way::Queue => {
            let plan = Plan::new(Catalogue::embedded(), path, None)?;
            let options = Options {
                raw: args.raw,
                full: true,
                wait_limit: args.wait_limit,
                concurrency: args.concurrency,
                max_cost: args.max_cost,
                command: Some(spec),
                compact: !args.full,
            };
            let inputs = tasks.iter().cloned().map(Value::Object).collect();
            let tasks = Tasks {
                inputs,
                tasks,
                bulk,
            };
            workflow::run(shell, &shape, plan, tasks, options, started)
        }
        Way::Live if bulk => {
            let live = bulk::Live {
                path: path.to_owned(),
                endpoint: path.to_owned(),
                inputs: tasks.iter().cloned().map(Value::Object).collect(),
                tasks,
                raw: args.raw,
                concurrency: args.concurrency,
                max_cost: args.max_cost,
                retry_lost: true,
                command: Some(spec),
                compact: !args.full,
            };
            bulk::live(shell, &shape, live, started)
        }
        Way::Live => {
            let task = tasks.pop().unwrap_or_default();
            let request = Request {
                body: Some(Value::Array(vec![Value::Object(task)])),
                ..request
            };
            call(shell, spec, &shape, &request, args, started)
        }
    }
}

/// The priority the API gives a task posted with `--priority high`.
const HIGH_PRIORITY: u8 = 2;

/// How a polished command sends its tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Each task as one Live request, which answers at once.
    Live,
    /// Posted to the Standard queue, then collected once ready.
    Queue,
}

impl Way {
    /// The way to send: `--live` or `--queue` (or `--priority`, which only queued tasks
    /// have) when given; else the queue for a bulk run on an endpoint that has one, and Live
    /// for a single input or an endpoint that answers at once only.
    fn of(spec: &Spec, args: &CallArgs, bulk: bool) -> Result<Self, Failure> {
        if args.live {
            return Ok(Self::Live);
        }
        let asked = args.queue || args.priority.is_some();
        match spec.queue {
            Some(_) if asked || bulk => Ok(Self::Queue),
            None if asked => Err(Failure::usage(format!(
                "`dfs {}` cannot queue its tasks: {} answers at once only",
                spec.name, spec.endpoint
            ))
            .with_hint("Leave out --queue and --priority.")),
            _ => Ok(Self::Live),
        }
    }
}

/// The inputs of a bulk run: each line of `source` that is not blank, trimmed, a repeated
/// one left out with a note.
fn inputs(shell: &mut Shell, source: &str) -> Result<Vec<String>, Failure> {
    let text = bulk::read(shell, source)?;
    let mut seen = HashSet::new();
    let mut values = Vec::new();
    let mut repeated = 0;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if seen.insert(line) {
            values.push(line.to_owned());
        } else {
            repeated += 1;
        }
    }
    if repeated > 0 {
        shell.note(&bulk::repeated_note(repeated));
    }
    if values.is_empty() {
        let name = if source == "-" { "stdin" } else { source };
        return Err(Failure::usage(format!(
            "{name} holds no input: give one value per line"
        )));
    }
    Ok(values)
}

/// Sends one task as one Live request and prints the answer: compact rows, the complete
/// result with `--full`, or the whole response with `--raw`. The summary line goes to
/// stderr, as for a generic call.
fn call(
    shell: &mut Shell,
    spec: &Spec,
    shape: &Shape,
    request: &Request,
    args: &CallArgs,
    started: Instant,
) -> Result<(), Failure> {
    if args.dry_run {
        let planned = request::planned(shell, request)?;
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
        print_result(shell, shape, spec, &items)
    };
    shell.note(&summary);
    output::conclude(shell, failure, printed)
}

/// Prints the items of a single call in a command's compact form: its rows as
/// [`print_compact`] does, or for a command with an answer, the answer and its rows.
///
/// An answer prints on a terminal as its text, then a table of its rows; as JSON, as one
/// object, `{"answer": …, "sources": […]}`, which `--jq` filters. A row format prints the
/// rows alone, with a note that the answer is left out. A result with no answer prints as
/// `{"answer": null, "sources": []}`, and as nothing on a terminal.
pub fn print_result(
    shell: &mut Shell,
    shape: &Shape,
    spec: &Spec,
    items: &[Value],
) -> Result<(), Failure> {
    let rows = spec.compact_rows(items);
    if spec.answer.is_none() {
        return print_compact(shell, shape, rows, &spec.columns());
    }
    let answer = spec.answer_of(items);
    let rows: Vec<Value> = rows.into_iter().map(|row| shape.keep(row)).collect();
    let columns = shape
        .columns()
        .map_or_else(|| spec.columns(), <[String]>::to_vec);
    if shell.readable() && !shape.has_jq() {
        let mut text = answer
            .as_ref()
            .map(|answer| format!("{}\n", output::text_of(answer).trim_end()))
            .unwrap_or_default();
        if rows.is_empty() {
            return if text.is_empty() {
                Ok(())
            } else {
                shell.write_data(&text)
            };
        }
        if !text.is_empty() {
            text.push('\n');
            shell.write_data(&text)?;
        }
        return output::print_rows(shell, RowFormat::Table, rows, Some(&columns));
    }
    match RowFormat::of(shell.options().format) {
        Some(format) if !shape.has_jq() => {
            if answer.is_some() {
                shell.note(
                    "The answer text is left out of this format: it prints as JSON, under \
                     `answer`, and on a terminal.",
                );
            }
            output::print_rows(shell, format, rows, Some(&columns))
        }
        format => {
            let values = shape.filter(json!({"answer": answer, "sources": rows}))?;
            match format {
                None => values
                    .iter()
                    .try_for_each(|value| output::json(shell, value)),
                Some(format) => {
                    let rows = values.into_iter().flat_map(output::rows).collect();
                    output::print_rows(shell, format, rows, None)
                }
            }
        }
    }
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
    use clap::Parser;

    use super::*;

    /// The flags every polished command has, alone.
    #[derive(Parser)]
    struct Flags {
        #[command(flatten)]
        call: CallArgs,
    }

    /// A command whose endpoint answers at once only.
    static LIVE_ONLY: Spec = Spec {
        name: "test live",
        about: "",
        endpoint: "serp/google/ai_mode/live/advanced",
        queue: None,
        input: "keyword",
        answer: None,
        rows_in: None,
        fields: &[],
        examples: &[],
    };

    /// The way `spec` sends with these flags.
    fn way(spec: &Spec, flags: &[&str]) -> Result<Way, Failure> {
        let flags = Flags::try_parse_from([&["test"], flags].concat()).expect("valid flags");
        let bulk = flags.call.input.is_some();
        Way::of(spec, &flags.call, bulk)
    }

    #[test]
    fn one_input_goes_live_and_many_are_queued_where_the_endpoint_queues() {
        assert_eq!(way(&serp::ORGANIC, &[]).ok(), Some(Way::Live));
        assert_eq!(
            way(&serp::ORGANIC, &["--input", "f"]).ok(),
            Some(Way::Queue)
        );
        assert_eq!(
            way(&serp::ORGANIC, &["--input", "f", "--live"]).ok(),
            Some(Way::Live)
        );
        assert_eq!(way(&serp::ORGANIC, &["--queue"]).ok(), Some(Way::Queue));
        assert_eq!(
            way(&serp::ORGANIC, &["--priority", "high"]).ok(),
            Some(Way::Queue)
        );
    }

    #[test]
    fn a_live_only_command_sends_many_live_and_cannot_queue() {
        assert_eq!(way(&LIVE_ONLY, &["--input", "f"]).ok(), Some(Way::Live));
        assert!(way(&LIVE_ONLY, &["--queue"]).is_err());
        assert!(way(&LIVE_ONLY, &["--priority", "high"]).is_err());
    }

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
