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
//!
//! `dfs runs resume` collects a recorded run the same way, without posting: it fetches every
//! result again, those printed before included, from the host the run posted to.

use std::time::{Duration, Instant as StdInstant};

use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind, placeholder};
use dataforseo_client::{Client, Error, ErrorKind, Response, Task, trimmed_path};
use serde_json::{Map, Value};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::config::{ConfigFile, DEFAULT_WAIT_LIMIT};
use crate::credentials::{self, Credentials};
use crate::env::PROFILE_VAR;
use crate::exit::FailureKind;
use crate::failure::Failure;
use crate::ledger::{Ledger, NewRun, Run, RunStatus, TaskRecord, TaskStatus};
use crate::output::{self, counted, items_in, results, summary_tail};
use crate::request::Request;
use crate::shape::Shape;
use crate::shell::Shell;

/// How long to wait between two rounds of asking for the results of queued tasks.
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// The status codes of a task that is not ready yet: handed to a worker, and in the queue.
const QUEUED_CODES: [u32; 2] = [40601, 40602];

/// The status code of a task whose results the API no longer holds.
const EXPIRED_CODE: u32 = 40403;

/// Whether a status code says that the task failed for good, so that asking for its result
/// again gives the same answer: the search engine or the task's execution failed (40101,
/// 40103), the task was deleted (40105), a model or the target page ran out of time (40107,
/// 50401, 50402), the target was unfit (40404 to 40408), or a field of the task was invalid
/// (405xx).
///
/// Any other refusal is about the request rather than the task, such as the credentials,
/// the balance, the IP address, the path, or a task id another account posted (40401), or
/// says the API is in trouble: it stops the collection and leaves the task to a resume.
const fn failed_for_good(code: u32) -> bool {
    matches!(
        code,
        40101 | 40103 | 40105 | 40107 | 40404..=40408 | 40500..=40599 | 50401 | 50402
    )
}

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
    /// The plan for a call to `path`, collecting the results `variant` names (`advanced`
    /// when it names none and the endpoint has it, its first results otherwise).
    ///
    /// A usage error when `path` is not a task-post endpoint of the catalogue, when the
    /// endpoint has no task-result sibling, or when it has no variant of that name.
    pub fn new(
        catalogue: &'a Catalogue,
        path: &str,
        variant: Option<&str>,
    ) -> Result<Self, Failure> {
        let Some(post) = catalogue
            .get(path)
            .filter(|endpoint| endpoint.kind() == Kind::TaskPost)
        else {
            return Err(Failure::usage(format!(
                "--wait runs the task workflow, which starts at a task_post endpoint, and \
                 {path} is not one"
            ))
            .with_hint("Call it without --wait, or find its task_post path with `dfs search`."));
        };
        let siblings = catalogue.results_of(post);
        if siblings.is_empty() {
            return Err(Failure::usage(format!(
                "{} has no task_get endpoint in the catalogue to collect results from",
                post.path()
            ))
            .with_hint(
                "Post without --wait, and fetch the results with `dfs api` on its endpoint.",
            ));
        }
        let variants: Vec<String> = siblings.iter().map(|results| variant_of(results)).collect();
        let position = |name: &str| variants.iter().position(|variant| variant == name);
        let chosen = match variant {
            Some(name) => position(name).ok_or_else(|| unknown_variant(post, name, &variants))?,
            None => position(DEFAULT_VARIANT).unwrap_or(0),
        };
        Ok(Self {
            post,
            results: siblings[chosen],
        })
    }
}

/// The failure for a task-post endpoint without the variant of results asked for.
fn unknown_variant(post: &Endpoint, variant: &str, variants: &[String]) -> Failure {
    let named: Vec<&str> = variants
        .iter()
        .map(String::as_str)
        .filter(|variant| !variant.is_empty())
        .collect();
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

/// How a run of the workflow prints, collects and waits.
#[derive(Debug, Clone, Copy)]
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
    let mut tasks = tasks_of(request.body)?;
    let (limit, credentials) = settings(shell, options.wait_limit)?;
    let sandbox = shell.options().sandbox;
    let client = credentials::connect(shell, credentials, sandbox)?;
    let ledger = shell.ledger()?;

    // The caller's own tag, when they gave one, tags the run; the run id does otherwise.
    let tag = tasks
        .iter()
        .find_map(|task| task.get("tag").and_then(Value::as_str))
        .map(str::to_owned);
    let mut run = ledger.create(NewRun {
        endpoint: plan.post.path().to_owned(),
        results: plan.results.path().to_owned(),
        sandbox,
        inputs: tasks.iter().cloned().map(Value::Object).collect(),
        tag,
    })?;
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
    let collector = Collector::new(shell, &client, &ledger, options, started + limit);
    let reader: &Shell = shell;
    let collection = reader.block_on(async {
        let posted = {
            // The body is only needed until it is sent.
            let body = Value::Array(tasks.into_iter().map(Value::Object).collect());
            client
                .request(request.method, &request.path, Some(&body))
                .await
        };
        let response = match posted {
            Ok(response) => response,
            Err(error) => return Err(unposted(reader, &ledger, &run, &error)),
        };
        record_posted(&ledger, &mut run, &response)?;
        collector.collect(&mut run, true).await
    })??;
    finish(shell, shape, &run, collection, limit, started)
}

/// Collects a recorded run again, without posting, and prints its results as [`run`]
/// does: every result that is ready, those printed before included, from the host the run
/// posted to. `started` is when the command started: the wait limit counts from it.
pub fn resume(
    shell: &mut Shell,
    shape: &Shape,
    ledger: &Ledger,
    mut run: Run,
    options: Options,
    started: StdInstant,
) -> Result<(), Failure> {
    if run.status == RunStatus::Expired {
        return Err(expired_failure(&run.id));
    }
    if run.results.is_empty() {
        return Err(Failure::unexpected(format!(
            "run {} records no endpoint to collect its results from",
            run.id
        )));
    }
    if run.tasks.is_empty() {
        // Its post got no reply: the tasks it may have made are unknown, and the run is kept
        // as it is to say so.
        return Err(Failure::usage(format!(
            "run {} has no task to collect: its post got no reply",
            run.id
        ))
        .with_hint(format!(
            "Any task the API made for it carries tag {}: look for it among the endpoint's \
             ready tasks.",
            run.tag
        )));
    }
    let (limit, credentials) = settings(shell, options.wait_limit)?;
    let client = credentials::connect(shell, credentials, run.sandbox)?;
    let collector = Collector::new(shell, &client, ledger, options, started + limit);
    let collection = shell.block_on(collector.collect(&mut run, false))??;
    finish(shell, shape, &run, collection, limit, started)
}

/// The wait limit and the credentials of a run, from one reading of the config file at
/// most. The limit is the flag's, else the config file's, else 100 seconds.
fn settings(shell: &Shell, flag: Option<u64>) -> Result<(Duration, Credentials), Failure> {
    let (seconds, credentials) = match (flag, credentials::from_env(shell.env())) {
        (Some(seconds), Some(credentials)) => (seconds, credentials),
        (flag, from_env) => {
            let (_, config, profile) = ConfigFile::open(shell)?;
            let seconds = flag.or(config.wait_limit).unwrap_or(DEFAULT_WAIT_LIMIT);
            let credentials = match from_env {
                Some(credentials) => credentials,
                None => credentials::of_profile(&config, profile)?,
            };
            (seconds, credentials)
        }
    };
    Ok((Duration::from_secs(seconds), credentials))
}

/// The command that collects a run again. It names the profile `--profile` or
/// `DATAFORSEO_PROFILE` chose, because the run's tasks can only be fetched by the account
/// that posted them, and another shell may not set that variable.
fn resume_command(shell: &Shell, id: &str) -> String {
    let profile = shell
        .options()
        .profile
        .as_deref()
        .filter(|profile| !profile.is_empty())
        .or_else(|| shell.env().var(PROFILE_VAR));
    match profile {
        Some(profile) => format!("dfs runs resume {id} --profile {profile}"),
        None => format!("dfs runs resume {id}"),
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
fn unposted(shell: &Shell, ledger: &Ledger, run: &Run, error: &Error) -> Failure {
    if error.kind() == ErrorKind::Network && !error.is_connect_failure() {
        shell.warn(&format!(
            "run {} is kept: its tasks may have reached the API without a reply, tagged {}",
            run.id, run.tag
        ));
    } else if let Err(unrecorded) = ledger.delete(&run.id) {
        shell.warn(unrecorded.message());
    }
    Failure::from(error)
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
struct Collector<'a> {
    client: &'a Client,
    ledger: &'a Ledger,
    options: Options,
    /// How long to wait between two rounds of asking.
    poll: Duration,
    /// When to stop waiting: the wait limit.
    deadline: Instant,
}

/// What collecting a run's tasks gave.
#[derive(Debug, Default)]
struct Collection {
    /// The results of the tasks fetched, in the order of the tasks: their `result` lists
    /// joined, or each task's whole response with `--raw`.
    output: Vec<Value>,
    /// How many tasks were fetched.
    fetched: usize,
    /// The rows their results hold.
    items: usize,
    /// A failure that stopped the collection early, such as a network failure.
    stopped: Option<Failure>,
}

/// What asking a task's result endpoint gave.
enum Fetched {
    /// The result.
    Ready(Response),
    /// The task is still queued, with this code.
    Queued(u32),
    /// The task failed for good.
    Failed(Error),
    /// The API no longer holds the task's result.
    Expired,
    /// The request failed in a way that says nothing of the task, such as a network failure
    /// or a refusal of the account: a resume asks again.
    Stopped(Error),
}

impl Fetched {
    /// What an answer says, whatever its shape: a complete response holds the task's
    /// status in its one task, and a trimmed one, which has no envelope, at its top level.
    fn of(answer: Result<Response, Error>) -> Self {
        let error = match answer {
            Ok(response) => match response.tasks().first().and_then(Task::error) {
                Some(error) => error.clone(),
                None => return Self::Ready(response),
            },
            Err(error) => error,
        };
        match error.api_code() {
            Some(EXPIRED_CODE) => Self::Expired,
            Some(code) if QUEUED_CODES.contains(&code) => Self::Queued(code),
            Some(code) if failed_for_good(code) => Self::Failed(error),
            _ => Self::Stopped(error),
        }
    }
}

impl<'a> Collector<'a> {
    /// A collector that asks `client` and records in `ledger` until `deadline`.
    fn new(
        shell: &Shell,
        client: &'a Client,
        ledger: &'a Ledger,
        options: Options,
        deadline: StdInstant,
    ) -> Self {
        Self {
            client,
            ledger,
            options,
            poll: shell.env().poll_interval().unwrap_or(POLL_INTERVAL),
            deadline: Instant::from_std(deadline),
        }
    }

    /// Fetches the result of every task of `run` that has not failed, a task collected
    /// before included, until each is fetched or failed or the deadline comes. A request
    /// still running at the deadline is dropped: fetching a result again is free. The run's
    /// record follows each task collected or failed, and its status says where it ended.
    /// When the API says a task's results have expired, the run is marked expired and the
    /// collection stops.
    ///
    /// With `wait_first`, one interval passes before the first round, as after posting, when
    /// no task can be ready yet.
    async fn collect(&self, run: &mut Run, wait_first: bool) -> Result<Collection, Failure> {
        let deadline = self.deadline;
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
                            results(response)
                        });
                        changed |= task.status != TaskStatus::Collected;
                        task.status = TaskStatus::Collected;
                    }
                    // Not worth a write of its own: the last save records it.
                    Fetched::Queued(code) => task.status_code = Some(code),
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
            if !any_pending(run, &outputs) || Instant::now() >= deadline {
                break;
            }
            if changed {
                self.ledger.save(run)?;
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
fn expired_failure(id: &str) -> Failure {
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

/// Prints what a collection gave: the results fetched on stdout, the run's summary on
/// stderr, and the failure the run ended in, if any. Expired results end it as rejected
/// (exit 4); a failure that stopped the collection, such as a network failure, as that
/// failure, with the resume command in its hint; tasks still queued at the wait limit
/// `limit` (exit 6); failed tasks in a failure of their own (exit 4) or a partial failure
/// (exit 5).
fn finish(
    shell: &mut Shell,
    shape: &Shape,
    run: &Run,
    collection: Collection,
    limit: Duration,
    started: StdInstant,
) -> Result<(), Failure> {
    let tasks = run.tasks.len();
    let failed: Vec<&TaskRecord> = run
        .tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Failed)
        .collect();
    let pending = tasks - failed.len() - collection.fetched;
    let summary = format!(
        "run {} · {} of {} collected{}",
        run.id,
        collection.fetched,
        counted(tasks, "task"),
        summary_tail(
            failed.len(),
            collection.items,
            Some(run.cost),
            started.elapsed()
        )
    );

    let printed = if collection.fetched > 0 {
        shape.print(shell, Value::Array(collection.output))
    } else {
        Ok(())
    };
    shell.note(&summary);
    let resume = format!(
        "Collect the rest later, at no cost, with `{}`.",
        resume_command(shell, &run.id)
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
                    limit.as_secs(),
                    counted(tasks, "task"),
                    run.id
                ),
            )
            .with_hint(resume),
        )
    } else {
        failed
            .first()
            .map(|first| failure_of(first).of_tasks(failed.len(), tasks))
    };
    output::conclude(shell, failure, printed)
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
        let path = "serp/google/organic/task_post";

        let plan = Plan::new(catalogue, path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/advanced/{id}"
        );
        let plan = Plan::new(catalogue, path, Some("html")).unwrap();
        assert_eq!(
            plan.results.path(),
            "serp/google/organic/task_get/html/{id}"
        );

        let failure = Plan::new(catalogue, path, Some("fancy")).unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.hint().unwrap().contains("advanced"), "{failure}");
    }

    #[test]
    fn an_endpoint_with_one_kind_of_result_collects_that_one() {
        let catalogue = Catalogue::embedded();
        let path = "ai_optimization/chat_gpt/llm_responses/task_post";

        let plan = Plan::new(catalogue, path, None).unwrap();
        assert_eq!(
            plan.results.path(),
            "ai_optimization/chat_gpt/llm_responses/task_get/{id}"
        );
    }

    #[test]
    fn only_a_task_post_endpoint_with_results_runs_the_workflow() {
        let catalogue = Catalogue::embedded();
        for path in ["serp/google/organic/live/advanced", "on_page/task_post"] {
            let failure = Plan::new(catalogue, path, None).unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{path}: {failure}");
        }
        let failure = Plan::new(catalogue, "x/task_post", None).unwrap_err();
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
