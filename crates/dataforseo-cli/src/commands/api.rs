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

use std::fs;
use std::time::Instant;

use clap::{Args, ValueEnum};
use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind};
use dataforseo_client::{Method, Response, normalise_path, trimmed_path, untrimmed_path};
use serde_json::{Map, Value, json};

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
        .then(|| Plan::new(catalogue, path, args.result.as_deref()))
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
    // The summary line, such as `20000 Ok. · 1 task · 100 items · 0.002 USD · 1.24 s`.
    let tasks = response.tasks().len();
    let failed = response.failed_tasks().count();
    let summary = format!(
        "{} {} · {}{}",
        response.status_code(),
        response.status_message(),
        output::counted(tasks, "task"),
        output::summary_tail(
            failed,
            output::items_in(&response),
            response.total_cost(),
            started.elapsed()
        )
    );
    let failure = response
        .check()
        .err()
        .map(|first| Failure::from(&first).of_tasks(failed, tasks));

    let queued = endpoint.is_some_and(|endpoint| endpoint.kind() == Kind::TaskPost);
    let printed = if args.raw {
        shape.print(shell, response.into_raw())
    } else if failed > 0 && failed == tasks {
        Ok(())
    } else if queued {
        shape.print(shell, task_ids(&response))
    } else {
        shape.print(shell, Value::Array(output::results(response)))
    };
    // The call is over and paid for: its summary and its outcome are told whatever
    // printing made of it.
    shell.note(&summary);
    output::conclude(shell, failure, printed)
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
