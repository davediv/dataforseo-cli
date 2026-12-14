//! `dfs api`: the generic call, which reaches any endpoint.
//!
//! A call to an endpoint in the catalogue is checked before it is sent: every parameter
//! name must be the endpoint's and every value must have its type. A path the catalogue
//! does not know is sent as given, with a warning. `--dry-run` prints the request instead
//! of sending it.
//!
//! stdout carries the unwrapped result alone: the `result` of every task, in one JSON
//! array. stderr carries one summary line with the status, the number of tasks and items,
//! the actual cost and the time taken. `--raw` prints the whole response instead, envelope
//! and all.

use std::fs;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use dataforseo_client::catalogue::{Catalogue, Endpoint};
use dataforseo_client::{Method, Response, Task, normalise_path};
use serde_json::{Value, json};

use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::request::Request;
use crate::shell::Shell;
use crate::{credentials, output, request, suggest};

/// The task status that means "no search results": a success with zero rows.
const NO_RESULTS: u32 = 40102;

/// The flags of `dfs api`.
#[derive(Debug, Args)]
#[command(after_help = "Examples:\n  \
    dfs api serp/google/organic/live/advanced keyword=\"rust cli\" location_code=2840 language_code=en\n  \
    dfs api appendix/user_data\n  \
    dfs api serp/google/organic/live/advanced --data @tasks.json\n  \
    dfs api serp/google/organic/live/advanced keyword=test --dry-run")]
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

    /// Print the entire API response, envelope included, instead of the result alone
    #[arg(long)]
    pub raw: bool,

    /// Send the request with this method instead of the catalogue's. A path the catalogue
    /// does not know is sent as POST when it has parameters or a body, and as GET otherwise
    #[arg(long, value_enum, ignore_case = true, value_name = "METHOD")]
    pub method: Option<MethodArg>,

    /// Print the method, URL and body of the request instead of sending it. Needs no
    /// credentials and costs nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// An HTTP method, as `--method` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MethodArg {
    Get,
    Post,
}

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
    let catalogue = Catalogue::embedded();
    let endpoint = catalogue.get(&args.path);
    if endpoint.is_none() {
        shell.warn(&not_in_catalogue(catalogue, &args.path));
    }
    let body = match &args.data {
        Some(data) => Some(read_body(shell, data)?),
        None => None,
    };
    let method = args.method.map(Method::from);
    let request = request::build(endpoint, &args.path, &args.parameters, body, method)?;
    if args.dry_run {
        return dry_run(shell, &request);
    }

    let client = credentials::client(shell)?;
    let started = Instant::now();
    let sent = client.request(request.method, &request.path, request.body.as_ref());
    let response = shell.block_on(sent)??;
    let elapsed = started.elapsed();

    let failed: Vec<&Task> = response
        .tasks()
        .iter()
        .filter(|task| failed(task))
        .collect();
    let all_failed = !failed.is_empty() && failed.len() == response.tasks().len();
    if args.raw {
        output::json(shell, &response.to_raw())?;
    } else if !all_failed {
        output::json(shell, &unwrapped(&response))?;
    }
    shell.note(&summary(&response, failed.len(), elapsed));

    let Some(first) = failed.first().and_then(|task| task.error()) else {
        return Ok(());
    };
    if all_failed {
        return Err(Failure::from(first));
    }
    let partial = Failure::new(
        FailureKind::PartialFailure,
        format!(
            "{} of {} tasks failed; the first: {}",
            failed.len(),
            response.tasks().len(),
            first.message()
        ),
    );
    Err(match first.api_code() {
        Some(code) => partial.with_api_code(code),
        None => partial,
    })
}

/// The warning for a path the catalogue does not hold, naming the nearest path it does.
fn not_in_catalogue(catalogue: &Catalogue, path: &str) -> String {
    let warning = format!(
        "{path} is not in the catalogue: it is sent as given, and its parameters are not checked"
    );
    let paths = catalogue.endpoints().iter().map(Endpoint::path);
    match suggest::nearest(path, paths, 1).first() {
        Some(nearest) => format!("{warning} (did you mean {nearest}?)"),
        None => warning,
    }
}

/// Prints the request `--dry-run` would have sent: its method, the path and full URL it
/// goes to, and its body (`null` for a GET).
fn dry_run(shell: &mut Shell, request: &Request) -> Result<(), Failure> {
    // The URL depends on the host and never on the credentials, which a dry run does not
    // need: a client without them gives the URL a real call would use.
    let url = shell.client("", "").build()?.url(&request.path);
    let printed = json!({
        "method": request.method.as_str(),
        "path": normalise_path(&request.path),
        "url": url,
        "body": request.body,
    });
    output::json(shell, &printed)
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

/// Whether a task failed. "No search results" is a success with zero rows.
fn failed(task: &Task) -> bool {
    !task.is_success() && task.status_code() != Some(NO_RESULTS)
}

/// The `result` of every task that did not fail, in one array.
pub fn unwrapped(response: &Response) -> Value {
    let mut results = Vec::new();
    for task in response.tasks().iter().filter(|task| !failed(task)) {
        match task.result() {
            Value::Array(items) => results.extend(items.iter().cloned()),
            Value::Null => {}
            other => results.push(other.clone()),
        }
    }
    Value::Array(results)
}

/// The summary line: status, tasks, items, actual cost in USD and time taken.
///
/// For example `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`.
fn summary(response: &Response, failed: usize, elapsed: Duration) -> String {
    let tasks = response.tasks().len();
    let mut tasks = counted(tasks, "task");
    if failed > 0 {
        tasks.push_str(&format!(", {failed} failed"));
    }
    let items = response.tasks().iter().map(items_in).sum();
    format!(
        "{} {} · {tasks} · {} · {} USD · {:.2} s",
        response.status_code(),
        response.status_message(),
        counted(items, "item"),
        cost(response.total_cost()),
        elapsed.as_secs_f64()
    )
}

/// How many items a task returned: the items of each result that lists them, and one for
/// each result that does not.
fn items_in(task: &Task) -> usize {
    let Value::Array(results) = task.result() else {
        return 0;
    };
    results
        .iter()
        .map(|result| match (&result["items"], &result["items_count"]) {
            (Value::Array(items), _) => items.len(),
            (_, count) => count
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(1),
        })
        .sum()
}

fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A cost in USD with up to six decimals and no trailing zeros: `0.002`, `0`.
fn cost(usd: f64) -> String {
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
