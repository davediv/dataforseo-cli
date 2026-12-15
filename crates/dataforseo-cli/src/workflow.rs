//! The Standard task workflow: post the tasks, record the run in the ledger, wait for the
//! tasks, and collect their results.
//!
//! `dfs api <…/task_post> --wait` runs it. The run is recorded before anything is posted,
//! its id goes on stderr before any waiting, and every task is tagged with it unless the
//! caller tagged the task. The results come from the endpoint's `task_get` sibling (its
//! `advanced` variant unless another is asked for), trimmed unless `--full` is given, and
//! are printed as a Live call prints its results.
//!
//! Waiting is bounded by the wait limit: 100 seconds unless the config file or a flag sets
//! another. At the limit the command prints what it collected, the run id and the command
//! that collects the rest, and exits 6. Nothing is lost: the ledger holds the task ids, and
//! fetching a result again is free.
//!
//! Each task's result endpoint is asked for its result directly, and answers `40601` or
//! `40602` while the task is still queued. The readiness list (`tasks_ready`) is not used: it
//! stops listing a task once the task is collected, keeps 3 days and 1,000 tasks, and on the
//! sandbox lists dummy tasks, while asking for a result is free and always answers.

use std::time::{Duration, Instant as StdInstant};

use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind, placeholder};
use dataforseo_client::{Client, Error, ErrorKind, Response, Task, trimmed_path};
use serde_json::{Map, Value};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::commands::api::{cost, counted, items_in, results, task_failure};
use crate::config::{ConfigFile, DEFAULT_WAIT_LIMIT};
use crate::credentials;
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::ledger::{Ledger, Run, RunStatus, TaskRecord, TaskStatus};
use crate::request::Request;
use crate::shape::Shape;
use crate::shell::{Reporter, Shell};

/// How long to wait between two rounds of asking for the results of queued tasks.
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// The status codes of a task that is not ready yet: handed to a worker, and in the queue.
const QUEUED_CODES: [u32; 2] = [40601, 40602];

/// The status code of a task whose results the API no longer holds.
const EXPIRED_CODE: u32 = 40403;

/// The result variant collected unless another is asked for.
const DEFAULT_VARIANT: &str = "advanced";

/// The endpoints a run goes through: the one its tasks are posted to, and the one their
/// results come from.
#[derive(Debug, Clone, Copy)]
pub struct Plan<'a> {
    post: &'a Endpoint,
    results: &'a Endpoint,
}

impl<'a> Plan<'a> {
    /// The plan for a call to `path`, whose catalogue entry is `endpoint`, collecting the
    /// results `variant` names (`advanced` when it names none and the endpoint has it).
    ///
    /// A usage error when `path` is not a task-post endpoint of the catalogue, when the
    /// endpoint has no task-result sibling, or when it has no variant of that name.
    pub fn new(
        catalogue: &'a Catalogue,
        endpoint: Option<&'a Endpoint>,
        path: &str,
        variant: Option<&str>,
    ) -> Result<Self, Failure> {
        let Some(post) = endpoint.filter(|endpoint| endpoint.kind() == Kind::TaskPost) else {
            return Err(Failure::usage(format!(
                "--wait runs the task workflow, which starts at a task_post endpoint, and \
                 {path} is not one"
            ))
            .with_hint("Call it without --wait, or find its task_post path with `dfs search`."));
        };
        let siblings = catalogue.results_of(post);
        let variants: Vec<String> = siblings.iter().map(|results| variant_of(results)).collect();
        let chosen = match variant {
            Some(name) => variants.iter().position(|variant| variant == name),
            None => variants
                .iter()
                .position(|variant| variant == DEFAULT_VARIANT)
                .or((!siblings.is_empty()).then_some(0)),
        };
        let Some(chosen) = chosen else {
            return Err(no_variant(post, variant, &variants));
        };
        Ok(Self {
            post,
            results: siblings[chosen],
        })
    }
}

/// The failure for a task-post endpoint without the results asked for.
fn no_variant(post: &Endpoint, variant: Option<&str>, variants: &[String]) -> Failure {
    let named: Vec<&str> = variants
        .iter()
        .map(String::as_str)
        .filter(|variant| !variant.is_empty())
        .collect();
    match variant {
        _ if variants.is_empty() => Failure::usage(format!(
            "{} has no task_get endpoint in the catalogue to collect results from",
            post.path()
        ))
        .with_hint("Post without --wait, and fetch the results with `dfs api` on its endpoint."),
        Some(variant) => {
            let failure = Failure::usage(format!(
                "{} has no {variant} results to collect",
                post.path()
            ));
            if named.is_empty() {
                failure.with_hint("Leave out --result: it has one kind of result.")
            } else {
                failure.with_hint(format!("Use --result with one of: {}.", named.join(", ")))
            }
        }
        // A plan without a variant asked for takes the first there is.
        None => Failure::unexpected("no results to collect"),
    }
}

/// The variant of a task-result endpoint: what its path says between `task_get` and the task
/// id, such as `advanced` or `html`. Empty for an endpoint with one kind of result.
fn variant_of(results: &Endpoint) -> String {
    let segments: Vec<&str> = results
        .path()
        .split('/')
        .skip_while(|segment| *segment != "task_get")
        .skip(1)
        .filter(|segment| placeholder(segment).is_none())
        .collect();
    segments.join("/")
}

/// How a run of the workflow prints and collects.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Print each task's whole response instead of its results.
    pub raw: bool,
    /// Collect the complete result instead of the trimmed one.
    pub full: bool,
    /// The wait limit `--wait-limit` gives, in seconds.
    pub wait_limit: Option<u64>,
}

/// Runs the workflow for `request`, a call to `plan`'s task-post endpoint: records the run,
/// posts its tasks, waits for them and prints their results. `started` is when the command
/// started: the wait limit counts from it.
pub fn run(
    shell: &mut Shell,
    shape: &Shape,
    plan: Plan<'_>,
    request: Request,
    options: Options,
    started: StdInstant,
) -> Result<(), Failure> {
    let limit = wait_limit(shell, options.wait_limit)?;
    let mut tasks = tasks_of(request.body)?;
    let client = credentials::client(shell)?;
    let ledger = shell.ledger()?;

    // The caller's own tag, when they gave one, tags the run; the run id does otherwise.
    let tag = tasks
        .iter()
        .find_map(|task| task.get("tag").and_then(Value::as_str))
        .map(str::to_owned);
    let inputs = tasks.iter().cloned().map(Value::Object).collect();
    let mut run = ledger.create(plan.post.path(), inputs, tag)?;
    run.results = plan.results.path().to_owned();
    run.sandbox = shell.options().sandbox;
    ledger.save(&mut run)?;
    for task in &mut tasks {
        if task.get("tag").is_none_or(Value::is_null) {
            task.insert("tag".to_owned(), run.tag.clone().into());
        }
    }

    shell.note(&format!(
        "run {}: posting {} to {}, then waiting up to {} s for the results",
        run.id,
        counted(tasks.len(), "task"),
        plan.post.path(),
        limit.as_secs()
    ));
    let collector = Collector {
        client: &client,
        ledger: &ledger,
        options,
        poll: poll_interval(shell),
    };
    let reporter = shell.reporter();
    let body = Value::Array(tasks.into_iter().map(Value::Object).collect());
    let deadline = Instant::from_std(started + limit);
    let collection = shell.block_on(async {
        let posted = client
            .request(request.method, &request.path, Some(&body))
            .await;
        let response = match posted {
            Ok(response) => response,
            Err(error) => return Err(unposted(&ledger, &run, &error, &reporter)),
        };
        record_posted(&ledger, &mut run, &response)?;
        collector.collect(&mut run, deadline, true).await
    })??;
    let report = Report {
        limit,
        elapsed: started.elapsed(),
        resume: resume_command(shell, &run.id),
    };
    finish(shell, shape, &run, collection, &report)
}

/// The wait limit: the flag's, else the config file's, else 100 seconds.
pub fn wait_limit(shell: &Shell, flag: Option<u64>) -> Result<Duration, Failure> {
    let seconds = match flag {
        Some(seconds) => seconds,
        None => {
            let (_, config, _) = ConfigFile::open(shell)?;
            config.wait_limit.unwrap_or(DEFAULT_WAIT_LIMIT)
        }
    };
    Ok(Duration::from_secs(seconds))
}

/// How long to wait between two rounds of asking for results.
pub fn poll_interval(shell: &Shell) -> Duration {
    shell.env().poll_interval().unwrap_or(POLL_INTERVAL)
}

/// The command that collects a run again.
pub fn resume_command(shell: &Shell, id: &str) -> String {
    match shell.options().profile.as_deref() {
        Some(profile) if !profile.is_empty() => format!("dfs runs resume {id} --profile {profile}"),
        _ => format!("dfs runs resume {id}"),
    }
}

/// The task objects of a request body: the objects of its list, or the body itself when it
/// is one object.
fn tasks_of(body: Option<Value>) -> Result<Vec<Map<String, Value>>, Failure> {
    let not_tasks =
        || Failure::usage("with --wait, the request body must be a list of task objects");
    let tasks = match body {
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::Object(task) => Ok(task),
                _ => Err(not_tasks()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(Value::Object(task)) => vec![task],
        _ => return Err(not_tasks()),
    };
    if tasks.is_empty() {
        return Err(Failure::usage("the request body holds no task to post"));
    }
    Ok(tasks)
}

/// What becomes of the run when posting its tasks failed. A request that went out and got
/// no reply may have reached the API, so its run is kept, with a warning naming its tag; any
/// other failure posted nothing, and its run is deleted.
fn unposted(ledger: &Ledger, run: &Run, error: &Error, reporter: &Reporter) -> Failure {
    let failure = Failure::from(error);
    if error.kind() == ErrorKind::Network && !error.is_connect_failure() {
        reporter.warn(&format!(
            "run {} is kept: its tasks may have reached the API without a reply, tagged {}",
            run.id, run.tag
        ));
        return failure;
    }
    match ledger.delete(&run.id) {
        Ok(_) => failure,
        Err(unrecorded) => {
            reporter.warn(unrecorded.message());
            failure
        }
    }
}

/// Records the tasks the API accepted, and what they cost, in the run. When it accepted none
/// there is nothing to collect: the run is deleted, and the first task's failure returned.
fn record_posted(ledger: &Ledger, run: &mut Run, response: &Response) -> Result<(), Failure> {
    for (input, task) in response.tasks().iter().enumerate() {
        let Some(id) = task.id() else { continue };
        let mut record = TaskRecord::queued(id, [input]);
        record.status_code = task.status_code();
        record.cost = task.cost();
        if let Some(error) = task.error() {
            record.status = TaskStatus::Failed;
            record.message = Some(error.message().to_owned());
        }
        run.tasks.push(record);
    }
    run.cost = response.total_cost().unwrap_or_default();
    if response.successful_tasks().next().is_none() {
        ledger.delete(&run.id)?;
        return Err(match response.check() {
            Err(first) => Failure::from(&first),
            Ok(()) => Failure::unexpected("the API accepted the request but created no task"),
        });
    }
    run.status = RunStatus::Waiting;
    ledger.save(run)
}

/// Fetches the results of a run's tasks, waiting for those still queued.
#[derive(Debug)]
pub struct Collector<'a> {
    pub client: &'a Client,
    pub ledger: &'a Ledger,
    pub options: Options,
    /// How long to wait between two rounds of asking.
    pub poll: Duration,
}

/// What collecting a run's tasks gave.
#[derive(Debug, Default)]
pub struct Collection {
    /// The results of the tasks fetched, in the order of the tasks: their `result` lists
    /// joined, or each task's whole response with `--raw`.
    pub output: Vec<Value>,
    /// How many tasks were fetched.
    pub fetched: usize,
    /// The rows their results hold.
    pub items: usize,
    /// A failure that stopped the collection early, such as a network failure.
    pub stopped: Option<Failure>,
}

/// What asking a task's result endpoint gave.
enum Fetched {
    /// The result.
    Ready(Response),
    /// The task is still queued, with this code.
    Queued(u32),
    /// The task failed, or the API refused its result.
    Failed(Error),
    /// The API no longer holds the task's result.
    Expired,
    /// The request failed in a way that says nothing of the task, such as a network failure.
    Stopped(Error),
}

impl Fetched {
    fn of(answer: Result<Response, Error>) -> Self {
        match answer {
            Ok(response) => match response.tasks().first().and_then(Task::error) {
                Some(error) if error.api_code() == Some(EXPIRED_CODE) => Self::Expired,
                Some(error) => match queued_code(error) {
                    Some(code) => Self::Queued(code),
                    None => Self::Failed(error.clone()),
                },
                None => Self::Ready(response),
            },
            // A trimmed response has no envelope: the task's status is its top-level one.
            Err(error) if error.api_code() == Some(EXPIRED_CODE) => Self::Expired,
            Err(error) => match queued_code(&error) {
                Some(code) => Self::Queued(code),
                None if error.kind() == ErrorKind::ApiRejection
                    && !error.is_retryable()
                    && !error.retries_exhausted() =>
                {
                    Self::Failed(error)
                }
                None => Self::Stopped(error),
            },
        }
    }
}

/// The code of a task that is not ready yet, when the error is one.
fn queued_code(error: &Error) -> Option<u32> {
    error.api_code().filter(|code| QUEUED_CODES.contains(code))
}

impl Collector<'_> {
    /// Fetches the result of every task of `run` that has not failed, a task collected
    /// before included, until each is fetched or failed or `deadline` comes. A request still
    /// running at the deadline is dropped: fetching a result again is free. The run's record
    /// follows each change, and its status says where it ended. When the API says a task's
    /// results have expired, the run is marked expired and the collection stops.
    ///
    /// With `wait_first`, one interval passes before the first round, as after posting, when
    /// no task can be ready yet.
    pub async fn collect(
        &self,
        run: &mut Run,
        deadline: Instant,
        wait_first: bool,
    ) -> Result<Collection, Failure> {
        let trimmed = !self.options.full
            && Catalogue::embedded()
                .get(&run.results)
                .is_some_and(Endpoint::has_trimmed_response);
        let mut outputs: Vec<Option<Vec<Value>>> = vec![None; run.tasks.len()];
        let mut collection = Collection::default();
        let mut wait = wait_first;
        let mut expired = false;
        'rounds: loop {
            if wait {
                sleep_until((Instant::now() + self.poll).min(deadline)).await;
            }
            wait = true;
            let mut changed = false;
            for (index, task) in run.tasks.iter_mut().enumerate() {
                if task.status == TaskStatus::Failed || outputs[index].is_some() {
                    continue;
                }
                if Instant::now() >= deadline {
                    break 'rounds;
                }
                let path = result_path(&run.results, &task.id, trimmed);
                let Ok(answer) = timeout_at(deadline, self.client.get(&path)).await else {
                    break 'rounds;
                };
                match Fetched::of(answer) {
                    Fetched::Ready(response) => {
                        collection.items += items_in(&response);
                        outputs[index] = Some(if self.options.raw {
                            vec![response.into_raw()]
                        } else {
                            match results(response) {
                                Value::Array(results) => results,
                                other => vec![other],
                            }
                        });
                        changed |= task.status != TaskStatus::Collected;
                        task.status = TaskStatus::Collected;
                    }
                    Fetched::Queued(code) => {
                        changed |= task.status_code != Some(code);
                        task.status_code = Some(code);
                    }
                    Fetched::Failed(error) => {
                        changed = true;
                        task.status = TaskStatus::Failed;
                        task.status_code = error.api_code();
                        task.message = Some(error.message().to_owned());
                    }
                    Fetched::Expired => {
                        expired = true;
                        collection.stopped = Some(expired_failure(&run.id));
                        break 'rounds;
                    }
                    Fetched::Stopped(error) => {
                        collection.stopped = Some(Failure::from(&error));
                        break 'rounds;
                    }
                }
            }
            if changed {
                self.ledger.save(run)?;
            }
            if !any_pending(run, &outputs) || Instant::now() >= deadline {
                break;
            }
        }

        run.status = if expired {
            RunStatus::Expired
        } else if !any_pending(run, &outputs) {
            RunStatus::Complete
        } else if run
            .tasks
            .iter()
            .any(|task| task.status == TaskStatus::Collected)
        {
            RunStatus::PartlyCollected
        } else {
            RunStatus::Waiting
        };
        self.ledger.save(run)?;
        for output in outputs.into_iter().flatten() {
            collection.fetched += 1;
            collection.output.extend(output);
        }
        Ok(collection)
    }
}

/// The failure of a run whose results the API no longer holds.
pub fn expired_failure(id: &str) -> Failure {
    Failure::new(
        FailureKind::ApiRejection,
        format!("the results of run {id} have expired: the API keeps them for 30 days"),
    )
    .with_api_code(EXPIRED_CODE)
    .with_hint("Send the request again for new results, which costs again.")
}

/// Whether a task of the run has neither failed nor been fetched.
fn any_pending(run: &Run, outputs: &[Option<Vec<Value>>]) -> bool {
    run.tasks
        .iter()
        .zip(outputs)
        .any(|(task, output)| task.status != TaskStatus::Failed && output.is_none())
}

/// The path that fetches a task's result: the task-result endpoint's, with the task id in
/// place of its placeholder, trimmed when asked.
fn result_path(results: &str, id: &str, trimmed: bool) -> String {
    let path = results
        .split('/')
        .map(|segment| {
            if placeholder(segment).is_some() {
                id
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    if trimmed { trimmed_path(&path) } else { path }
}

/// What the end of a collection reports beside the run.
#[derive(Debug)]
pub struct Report {
    /// The wait limit.
    pub limit: Duration,
    /// How long the command took.
    pub elapsed: Duration,
    /// The command that collects the run again.
    pub resume: String,
}

/// Prints what a collection gave: the results fetched on stdout, the run's summary on
/// stderr, and the failure the run ended in, if any. Expired results end it as rejected
/// (exit 4); tasks still queued at the wait limit (exit 6); failed tasks in a failure of
/// their own (exit 4) or a partial failure (exit 5).
pub fn finish(
    shell: &mut Shell,
    shape: &Shape,
    run: &Run,
    collection: Collection,
    report: &Report,
) -> Result<(), Failure> {
    let tasks = run.tasks.len();
    let failed: Vec<&TaskRecord> = run
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Failed)
        .collect();
    let pending = tasks - failed.len() - collection.fetched;
    let mut summary = format!(
        "run {} · {} of {} collected",
        run.id,
        collection.fetched,
        counted(tasks, "task")
    );
    if !failed.is_empty() {
        summary.push_str(&format!(", {} failed", failed.len()));
    }
    summary.push_str(&format!(
        " · {} · {} USD · {:.2} s",
        counted(collection.items, "item"),
        cost(run.cost),
        report.elapsed.as_secs_f64()
    ));

    let printed = if collection.fetched > 0 {
        shape.print(shell, Value::Array(collection.output))
    } else {
        Ok(())
    };
    shell.note(&summary);
    let resume = format!(
        "Collect the rest later, at no cost, with `{}`.",
        report.resume
    );
    let failure = if run.status == RunStatus::Expired {
        // Nothing is left to collect, so no resume is offered.
        collection.stopped
    } else if let Some(stopped) = collection.stopped {
        let hint = match stopped.hint() {
            Some(hint) => format!("{hint} {resume}"),
            None => resume,
        };
        Some(stopped.with_hint(hint))
    } else if pending > 0 {
        Some(
            Failure::new(
                FailureKind::WaitLimit,
                format!(
                    "the wait limit of {} s was reached with {pending} of {} not ready yet \
                     (run {})",
                    report.limit.as_secs(),
                    counted(tasks, "task"),
                    run.id
                ),
            )
            .with_hint(resume),
        )
    } else {
        failed
            .first()
            .map(|first| task_failure(failure_of(first), failed.len(), tasks))
    };
    match (failure, printed) {
        (Some(failure), Err(unprinted)) => {
            shell.warn(unprinted.message());
            Err(failure)
        }
        (Some(failure), Ok(())) => Err(failure),
        (None, printed) => printed,
    }
}

/// The failure a failed task of the ledger stands for.
fn failure_of(task: &TaskRecord) -> Failure {
    let message = task
        .message
        .clone()
        .unwrap_or_else(|| format!("task {} failed", task.id));
    let failure = Failure::new(FailureKind::ApiRejection, message);
    match task.status_code {
        Some(code) => failure.with_api_code(code),
        None => failure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_path_carries_the_task_id_and_the_trimmed_suffix() {
        let results = "serp/google/organic/task_get/advanced/{id}";
        assert_eq!(
            result_path(results, "0123-ab", true),
            "serp/google/organic/task_get/advanced/0123-ab.ai"
        );
        assert_eq!(
            result_path(results, "0123-ab", false),
            "serp/google/organic/task_get/advanced/0123-ab"
        );
    }

    #[test]
    fn the_advanced_results_are_collected_unless_another_variant_is_asked_for() {
        let catalogue = Catalogue::embedded();
        let post = catalogue.get("serp/google/organic/task_post");
        let path = "serp/google/organic/task_post";

        let plan = Plan::new(catalogue, post, path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/advanced/{id}"
        );
        let plan = Plan::new(catalogue, post, path, Some("html")).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/html/{id}"
        );

        let failure = Plan::new(catalogue, post, path, Some("fancy")).unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.hint().unwrap().contains("advanced"), "{failure}");
    }

    #[test]
    fn an_endpoint_with_one_kind_of_result_collects_that_one() {
        let catalogue = Catalogue::embedded();
        let path = "ai_optimization/chat_gpt/llm_responses/task_post";

        let plan = Plan::new(catalogue, catalogue.get(path), path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "ai_optimization/chat_gpt/llm_responses/task_get/{id}"
        );
    }

    #[test]
    fn only_a_task_post_endpoint_with_results_runs_the_workflow() {
        let catalogue = Catalogue::embedded();
        for path in ["serp/google/organic/live/advanced", "on_page/task_post"] {
            let failure = Plan::new(catalogue, catalogue.get(path), path, None).unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{path}: {failure}");
        }
        let failure = Plan::new(catalogue, None, "x/task_post", None).unwrap_err();
        assert_eq!(failure.exit_code(), 2);
    }

    #[test]
    fn a_body_is_a_list_of_task_objects() {
        let tasks = tasks_of(Some(
            serde_json::json!([{"keyword": "a"}, {"keyword": "b"}]),
        ));
        assert_eq!(tasks.unwrap().len(), 2);
        assert_eq!(
            tasks_of(Some(serde_json::json!({"keyword": "a"})))
                .unwrap()
                .len(),
            1
        );
        for body in [
            Some(serde_json::json!([])),
            Some(serde_json::json!([1])),
            Some(serde_json::json!("a")),
            None,
        ] {
            assert_eq!(tasks_of(body).unwrap_err().exit_code(), 2);
        }
    }
}
