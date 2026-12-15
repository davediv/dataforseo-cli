//! `dfs api`: the generic call, which reaches any endpoint.
//!
//! A call to an endpoint in the catalogue is checked before it is sent: every parameter
//! name must be the endpoint's and every value must have its type. A path the catalogue
//! does not know is sent as given, with a warning. `--dry-run` prints the request instead
//! of sending it.
//!
//! Live and task-result calls request DataForSEO's trimmed response (see
//! [`dataforseo_client::trimmed_path`]) unless `--full` is given. It reports no cost.
//!
//! stdout carries the unwrapped result alone: the `result` of every task, in one JSON
//! array. stderr carries one summary line with the status, the number of tasks and items,
//! the actual cost when the response reports it, and the time taken. `--raw` prints the
//! whole response instead, as the API sent it.
//!
//! A call to a task-post endpoint queues tasks. Without `--wait` it prints their ids and
//! returns at once; with `--wait` it runs the whole Standard workflow (see
//! [`crate::workflow`]): it records the run, waits for the tasks within the wait limit, and
//! prints their results as a Live call prints its own.

use std::fmt;
use std::fs;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind};
use dataforseo_client::{Method, Response, Task, normalise_path, trimmed_path, untrimmed_path};
use serde_json::{Map, Value, json};

use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::request::Request;
use crate::shape::{Shape, ShapeArgs};
use crate::shell::Shell;
use crate::workflow::{self, Plan};
use crate::{credentials, output, request, suggest};

/// The flags of `dfs api`.
#[derive(Debug, Args)]
#[command(after_help = "Examples:\n  \
    dfs api serp/google/organic/live/advanced keyword=\"rust cli\" location_code=2840 language_code=en\n  \
    dfs api appendix/user_data\n  \
    dfs api serp/google/organic/live/advanced --data @tasks.json\n  \
    dfs api serp/google/organic/live/advanced keyword=test --dry-run\n  \
    dfs api serp/google/organic/task_post keyword=test location_code=2840 language_code=en --wait")]
pub struct ApiArgs {
    /// The endpoint's path as the API docs write it, without /v3/, such as
    /// serp/google/organic/live/advanced
    #[arg(value_name = "PATH")]
    pub path: String,

    /// The request's parameters. On an endpoint in the catalogue each must be one of its
    /// parameters, and is converted to the type the catalogue gives it
    #[arg(value_name = "NAME=VALUE")]
    pub parameters: Vec<String>,

    /// The whole request body as JSON, sent as it is: inline, @FILE, or - for stdin
    #[arg(long, value_name = "JSON")]
    pub data: Option<String>,

    /// Print the entire API response as it was sent, envelope included, instead of the
    /// result alone
    #[arg(long)]
    pub raw: bool,

    /// Request the complete response. Without --full, Live and task-result calls request
    /// the trimmed response (the path with .ai appended): empty fields removed, numbers
    /// rounded, no cost reported, and limit and depth default to 10 unless the request sets
    /// them
    #[arg(long)]
    pub full: bool,

    /// Send the request with this method instead of the catalogue's. A path the catalogue
    /// does not know is sent as POST when it has parameters or a body, and as GET otherwise
    #[arg(long, value_enum, ignore_case = true, value_name = "METHOD")]
    pub method: Option<MethodArg>,

    /// Print the method, URL and body of the request instead of sending it. Needs no
    /// credentials and costs nothing
    #[arg(long)]
    pub dry_run: bool,

    /// On a task_post endpoint, run the whole queued workflow: post the tasks, record the
    /// run, wait for the tasks and print their results. The run id goes on stderr before
    /// any waiting; at the wait limit the command prints what it collected and the command
    /// that collects the rest, and exits 6. Without --wait, a task_post call prints the ids
    /// of the tasks it queued
    #[arg(long)]
    pub wait: bool,

    /// With --wait, the most seconds to wait, counted from the start of the command. The
    /// wait-limit setting, 100 unless it is set, applies otherwise
    #[arg(long, value_name = "SECONDS", requires = "wait",
          value_parser = clap::value_parser!(u64).range(1..))]
    pub wait_limit: Option<u64>,

    /// With --wait, which results to collect, such as regular or html. The advanced results
    /// are collected unless this names others
    #[arg(long, value_name = "NAME", requires = "wait")]
    pub result: Option<String>,

    #[command(flatten)]
    pub shape: ShapeArgs,
}

/// An HTTP method, as `--method` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MethodArg {
    /// GET, sent without a body
    Get,
    /// POST, whose body is a JSON array of task objects
    Post,
}

/// The client's method for the one `--method` names.
impl From<MethodArg> for Method {
    fn from(method: MethodArg) -> Self {
        match method {
            MethodArg::Get => Self::Get,
            MethodArg::Post => Self::Post,
        }
    }
}

/// Runs `dfs api`.
pub fn execute(args: ApiArgs, shell: &mut Shell) -> Result<(), Failure> {
    let started = Instant::now();
    let shape = Shape::new(&args.shape)?;
    // A path written with `.ai` asks for the trimmed response: the catalogue knows it
    // without the suffix.
    let (path, trimmed) = untrimmed_path(&args.path);
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue.get(path);
    let plan = args
        .wait
        .then(|| Plan::new(catalogue, endpoint, path, args.result.as_deref()))
        .transpose()?;
    if endpoint.is_none() {
        shell.warn(&not_in_catalogue(catalogue, path));
    }
    let body = args
        .data
        .as_deref()
        .map(|data| read_body(shell, data))
        .transpose()?;
    let method = args.method.map(Method::from);
    let mut request = request::build(endpoint, path, &args.parameters, body, method)?;
    if trimmed || (!args.full && endpoint.is_some_and(Endpoint::has_trimmed_response)) {
        request.path = trimmed_path(&request.path);
    }
    if args.dry_run {
        return dry_run(shell, &shape, &request);
    }
    if let Some(plan) = plan {
        let options = workflow::Options {
            raw: args.raw,
            full: args.full,
            wait_limit: args.wait_limit,
        };
        return workflow::run(shell, &shape, plan, request, options, started);
    }

    let client = credentials::client(shell)?;
    let sent = client.request(request.method, &request.path, request.body.as_ref());
    let response = shell.block_on(sent)??;
    let summary = Summary::of(&response, started.elapsed());
    let (tasks, failed) = (summary.tasks, summary.failed);
    let summary = summary.to_string();
    let failure = response
        .check()
        .err()
        .map(|first| task_failure(Failure::from(&first), failed, tasks));

    let queued = endpoint.is_some_and(|endpoint| endpoint.kind() == Kind::TaskPost);
    let printed = if args.raw {
        shape.print(shell, response.into_raw())
    } else if failed > 0 && failed == tasks {
        Ok(())
    } else if queued {
        shape.print(shell, task_ids(&response))
    } else {
        shape.print(shell, results(response))
    };
    // The call is over and paid for: its summary and its outcome are told whatever
    // printing made of it.
    shell.note(&summary);
    match (failure, printed) {
        (Some(failure), Err(unprinted)) => {
            shell.warn(unprinted.message());
            Err(failure)
        }
        (Some(failure), Ok(())) => Err(failure),
        (None, printed) => printed,
    }
}

/// The warning for a path the catalogue does not hold, naming the nearest path it does.
fn not_in_catalogue(catalogue: &Catalogue, path: &str) -> String {
    let warning = format!(
        "{path} is not in the catalogue: it is sent as given, and its parameters are not checked"
    );
    match suggest::paths(catalogue, path, 1).first() {
        Some(nearest) => format!("{warning} (did you mean {nearest}?)"),
        None => warning,
    }
}

/// Prints the request `--dry-run` would have sent: its method, the path and full URL it
/// goes to, and its body (`null` for a GET).
fn dry_run(shell: &mut Shell, shape: &Shape, request: &Request) -> Result<(), Failure> {
    // The URL depends on the host and never on the credentials, which a dry run does not
    // need, and the client itself is never built.
    let url = shell.client("", "").url(&request.path)?;
    let printed = json!({
        "method": request.method.as_str(),
        "path": normalise_path(&request.path),
        "url": url,
        "body": request.body,
    });
    shape.print(shell, printed)
}

/// The body `--data` gives: inline JSON, `@FILE` or `-` for stdin.
fn read_body(shell: &mut Shell, data: &str) -> Result<Value, Failure> {
    let text = if data == "-" {
        shell.read_stdin()?
    } else if let Some(path) = data.strip_prefix('@') {
        fs::read_to_string(path)
            .map_err(|error| Failure::usage(format!("cannot read {path}: {error}")))?
    } else {
        data.to_owned()
    };
    serde_json::from_str(&text)
        .map_err(|error| Failure::usage(format!("the request body is not valid JSON: {error}")))
}

/// What failed tasks make of the call: the first task's failure when every task failed,
/// a partial failure otherwise.
pub(crate) fn task_failure(first: Failure, failed: usize, tasks: usize) -> Failure {
    if failed == tasks {
        return first;
    }
    let partial = Failure::new(
        FailureKind::PartialFailure,
        format!(
            "{failed} of {tasks} tasks failed; the first: {}",
            first.message()
        ),
    );
    match first.api_code() {
        Some(code) => partial.with_api_code(code),
        None => partial,
    }
}

/// The tasks a task-post call queued: the id of each, and its tag when it has one.
fn task_ids(response: &Response) -> Value {
    let queued = response.successful_tasks().filter_map(|task| {
        let mut queued = Map::new();
        queued.insert("id".to_owned(), task.id()?.into());
        if let Some(tag) = task.data().get("tag").filter(|tag| !tag.is_null()) {
            queued.insert("tag".to_owned(), tag.clone());
        }
        Some(Value::Object(queued))
    });
    Value::Array(queued.collect())
}

/// The `result` of every task that did not fail, in one array.
pub(crate) fn results(response: Response) -> Value {
    let mut results = Vec::new();
    for task in response.into_tasks().into_iter().filter(Task::is_success) {
        match task.into_result() {
            Value::Array(items) => results.extend(items),
            Value::Null => {}
            other => results.push(other),
        }
    }
    Value::Array(results)
}

/// The summary line: status, tasks, items, actual cost in USD and time taken.
///
/// For example `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`.
struct Summary<'a> {
    status_code: u32,
    status_message: &'a str,
    tasks: usize,
    failed: usize,
    /// The rows the results hold, as the row formats count them.
    items: usize,
    /// The actual cost in USD; `None` when the response reports none, as a trimmed one.
    cost: Option<f64>,
    elapsed: Duration,
}

impl<'a> Summary<'a> {
    /// The summary of `response`, which took `elapsed`.
    fn of(response: &'a Response, elapsed: Duration) -> Self {
        Self {
            status_code: response.status_code(),
            status_message: response.status_message(),
            tasks: response.tasks().len(),
            failed: response.failed_tasks().count(),
            items: items_in(response),
            cost: response.total_cost(),
            elapsed,
        }
    }
}

impl fmt::Display for Summary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} · {}",
            self.status_code,
            self.status_message,
            counted(self.tasks, "task")
        )?;
        if self.failed > 0 {
            write!(f, ", {} failed", self.failed)?;
        }
        write!(f, " · {} · ", counted(self.items, "item"))?;
        match self.cost {
            Some(usd) => write!(f, "{} USD", cost(usd))?,
            None => f.write_str("no cost reported")?,
        }
        write!(f, " · {:.2} s", self.elapsed.as_secs_f64())
    }
}

/// The rows the results of a response's successful tasks hold, as the row formats count
/// them.
pub(crate) fn items_in(response: &Response) -> usize {
    response
        .successful_tasks()
        .filter_map(|task| task.result().as_array())
        .flatten()
        .map(output::rows_in)
        .sum()
}

/// `count` and `noun`, plural unless the count is one: `1 task`, `0 items`.
pub(crate) fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A cost in USD with up to six decimals and no trailing zeros: `0.002`, `0`.
pub(crate) fn cost(usd: f64) -> String {
    let text = format!("{usd:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cost_has_no_trailing_zeros() {
        assert_eq!(cost(0.002), "0.002");
        assert_eq!(cost(0.0), "0");
        assert_eq!(cost(1.5), "1.5");
        assert_eq!(cost(0.000_123_4), "0.000123");
    }

    #[test]
    fn counts_are_singular_for_one() {
        assert_eq!(counted(1, "task"), "1 task");
        assert_eq!(counted(0, "item"), "0 items");
    }
}
