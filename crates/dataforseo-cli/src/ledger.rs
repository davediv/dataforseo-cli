//! The run ledger: the local record of runs that makes resume possible.
//!
//! A run is one invocation of `dfs` that posts tasks to the API. When it reaches its wait
//! limit, is stopped by the cost cap, or is killed, the tasks it paid for are still on the
//! API's side. The ledger keeps what is needed to collect them later without posting or
//! paying again: the run's id, endpoint, inputs, task ids, tag, status, cost and times.
//!
//! It never keeps results. Fetching a result again is free, so resume fetches it from the
//! API, and the API keeps results for 30 days only. That is also why a run older than 30
//! days ([`RETENTION`]) is deleted each time the ledger is opened: nothing could be
//! collected for it any more.
//!
//! Each run is one plain JSON file, `<run id>.json`, in the ledger's directory
//! ([`default_dir`]). There is no database. A record is never written in place: its new
//! version goes to a file beside it, is synced to disk, and then replaces the record in one
//! step, so a process killed halfway through a write leaves the previous version whole. On
//! Unix the directory is open to its owner only (mode 0700) and each record readable by its
//! owner only (mode 0600), because inputs can be private. A value this version does not
//! know is kept as it is when the record is written again.

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{create_private_dir, write_private};
use crate::failure::Failure;

/// How long a run is kept: as long as the API keeps the results of its tasks.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The folder `dfs` keeps its files in, inside the platform's per-user state directory.
const APP_DIR: &str = "dataforseo-cli";

/// The ledger's folder inside it.
const RUNS_DIR: &str = "runs";

/// The end of a record's file name, after the run id.
const RECORD_SUFFIX: &str = ".json";

/// The end of the name of a new version that has not replaced its record yet.
const STAGING_SUFFIX: &str = ".tmp";

/// How old a new version must be before pruning deletes it. A write takes milliseconds, so
/// one this old was left by a process that was killed before it could finish.
const STALE_STAGING: Duration = Duration::from_secs(60 * 60);

/// How many run ids [`Ledger::create`] tries before it gives up.
const ID_ATTEMPTS: u32 = 16;

/// How many values the random end of a run id can take: four base-36 digits.
const ID_SUFFIX_SPACE: u64 = 36 * 36 * 36 * 36;

/// The longest run id the ledger accepts.
const MAX_ID_LEN: usize = 64;

/// Run ids made by this process, so that two made in the same instant still differ.
static IDS_MADE: AtomicU64 = AtomicU64::new(0);

/// Writes made by this process, so that each has a staging file of its own.
static WRITES_MADE: AtomicU64 = AtomicU64::new(0);

/// The ledger's directory: `dataforseo-cli/runs` in the platform's per-user state
/// directory, which is `$XDG_STATE_HOME` or `~/.local/state` on Linux.
///
/// macOS and Windows have no state directory, so the local data directory stands in for
/// it: `~/Library/Application Support` on macOS and the local `AppData` folder on Windows.
/// `None` when the platform has neither.
pub fn default_dir() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|dir| dir.join(APP_DIR).join(RUNS_DIR))
}

/// One run as the ledger records it.
///
/// It has no field for results, and must never get one: results are fetched again from
/// the API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    /// The run's id. It names the run's file, and tags the run's tasks unless the caller
    /// set a tag of their own.
    pub id: String,
    /// The API path the run posts its tasks to, such as `serp/google/organic/task_post`.
    pub endpoint: String,
    /// The task-result endpoint the run collects its results from, with its task id
    /// placeholder, such as `serp/google/organic/task_get/advanced/{id}`. Empty when the run
    /// has none recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub results: String,
    /// Whether the run's tasks went to DataForSEO's sandbox, which alone holds their results.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sandbox: bool,
    /// The tag every task of the run carries: the run id, unless the caller set another.
    #[serde(default)]
    pub tag: String,
    /// Where the run is.
    pub status: RunStatus,
    /// What the run has spent so far, in USD: the sum of the costs the API reported.
    #[serde(default)]
    pub cost: f64,
    /// When the run started, in seconds since the Unix epoch.
    pub started_at: u64,
    /// When the record last changed, in seconds since the Unix epoch.
    #[serde(default)]
    pub updated_at: u64,
    /// What the run was asked to do, in the order it was given: one plain value or one
    /// whole task object per input. [`TaskRecord::inputs`] points into this list.
    #[serde(default)]
    pub inputs: Vec<Value>,
    /// The tasks the API accepted for the run, in the order they were posted.
    #[serde(default)]
    pub tasks: Vec<TaskRecord>,
    /// Values this version does not know, kept for the version that wrote them.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// Where a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Its tasks are being posted.
    Posting,
    /// Every input is posted, and the run waits for its tasks.
    Waiting,
    /// Some tasks are collected and others are not ready yet: the wait limit stopped it.
    PartlyCollected,
    /// Every task is collected or failed.
    Complete,
    /// The cost cap stopped it before every input was posted.
    StoppedAtCostCap,
    /// The API no longer holds its results.
    Expired,
}

impl RunStatus {
    /// The status as the record writes it, such as `partly_collected`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Posting => "posting",
            Self::Waiting => "waiting",
            Self::PartlyCollected => "partly_collected",
            Self::Complete => "complete",
            Self::StoppedAtCostCap => "stopped_at_cost_cap",
            Self::Expired => "expired",
        }
    }
}

/// One task the API accepted for a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    /// The id the API gave the task.
    pub id: String,
    /// The inputs the task covers, as positions in [`Run::inputs`]. Usually one, but an
    /// endpoint that takes many values in one task (such as 1,000 keywords in one Google
    /// Ads task) covers many with one task.
    #[serde(default)]
    pub inputs: Vec<usize>,
    /// Where the task is.
    pub status: TaskStatus,
    /// The last DataForSEO status code the task had, such as `20000` or `40601`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u32>,
    /// The status message that came with the task's failure, such as
    /// `Invalid Field: 'keyword'.`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What the task cost, in USD, when the API said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Values this version does not know, kept for the version that wrote them.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// Where a task is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Posted, and not ready yet.
    Queued,
    /// The API reports its result ready, and it has not been fetched yet.
    Ready,
    /// Its result was fetched.
    Collected,
    /// The API ended it with an error.
    Failed,
}

impl TaskStatus {
    /// The status as the record writes it, such as `collected`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Ready => "ready",
            Self::Collected => "collected",
            Self::Failed => "failed",
        }
    }
}

impl Run {
    /// The task with this id.
    pub fn task(&self, id: &str) -> Option<&TaskRecord> {
        self.tasks.iter().find(|task| task.id == id)
    }

    /// The task with this id, to change it.
    pub fn task_mut(&mut self, id: &str) -> Option<&mut TaskRecord> {
        self.tasks.iter_mut().find(|task| task.id == id)
    }

    /// The task that covers this input: the last one posted for it, when there are several.
    pub fn task_for_input(&self, input: usize) -> Option<&TaskRecord> {
        self.tasks
            .iter()
            .rev()
            .find(|task| task.inputs.contains(&input))
    }

    /// The inputs no task covers yet, in order: those a resume still has to post.
    pub fn unposted_inputs(&self) -> Vec<usize> {
        let mut posted = vec![false; self.inputs.len()];
        for &input in self.tasks.iter().flat_map(|task| &task.inputs) {
            if let Some(posted) = posted.get_mut(input) {
                *posted = true;
            }
        }
        (0..posted.len()).filter(|&input| !posted[input]).collect()
    }
}

impl TaskRecord {
    /// A task the API just accepted for these inputs, which are positions in
    /// [`Run::inputs`].
    pub fn queued(id: impl Into<String>, inputs: impl IntoIterator<Item = usize>) -> Self {
        Self {
            id: id.into(),
            inputs: inputs.into_iter().collect(),
            status: TaskStatus::Queued,
            status_code: None,
            message: None,
            cost: None,
            other: Map::new(),
        }
    }
}

/// The ledger in one directory: where runs are created, updated, read, listed and pruned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    /// The ledger in this directory, which is created when needed. Runs older than
    /// [`RETENTION`] are deleted first.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, Failure> {
        Self::open_at(dir, SystemTime::now())
    }

    /// [`Ledger::open`], with the time taken to be `now`.
    pub fn open_at(dir: impl Into<PathBuf>, now: SystemTime) -> Result<Self, Failure> {
        let ledger = Self { dir: dir.into() };
        create_private_dir(&ledger.dir)
            .map_err(|error| ledger.dir_failure("cannot create", &error))?;
        ledger.prune_at(RETENTION, now)?;
        Ok(ledger)
    }

    /// The ledger's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Records a new run of this endpoint over these inputs, and returns it: with a new id,
    /// status [`RunStatus::Posting`], no tasks, no cost, and started now.
    ///
    /// Its tag is `tag`, or the run id when `tag` is `None` or empty.
    pub fn create(
        &self,
        endpoint: impl Into<String>,
        inputs: Vec<Value>,
        tag: Option<String>,
    ) -> Result<Run, Failure> {
        self.create_at(endpoint, inputs, tag, SystemTime::now())
    }

    /// [`Ledger::create`], with the time taken to be `now`.
    pub fn create_at(
        &self,
        endpoint: impl Into<String>,
        inputs: Vec<Value>,
        tag: Option<String>,
        now: SystemTime,
    ) -> Result<Run, Failure> {
        let id = self.reserve_id(now)?;
        let started_at = unix_seconds(now);
        let run = Run {
            tag: tag
                .filter(|tag| !tag.is_empty())
                .unwrap_or_else(|| id.clone()),
            id,
            endpoint: endpoint.into(),
            results: String::new(),
            sandbox: false,
            status: RunStatus::Posting,
            cost: 0.0,
            started_at,
            updated_at: started_at,
            inputs,
            tasks: Vec::new(),
            other: Map::new(),
        };
        if let Err(failure) = self.write(&run) {
            // The reserved file is empty, and would read as a broken record.
            let _ = fs::remove_file(self.record_path(&run.id));
            return Err(failure);
        }
        Ok(run)
    }

    /// Records the run as it is now, in place of its previous version, and sets its
    /// `updated_at` to now.
    pub fn save(&self, run: &mut Run) -> Result<(), Failure> {
        self.save_at(run, SystemTime::now())
    }

    /// [`Ledger::save`], with the time taken to be `now`.
    pub fn save_at(&self, run: &mut Run, now: SystemTime) -> Result<(), Failure> {
        if !is_run_id(&run.id) {
            return Err(Failure::unexpected(format!(
                "cannot record a run with the id {:?}",
                run.id
            )));
        }
        run.updated_at = unix_seconds(now);
        self.write(run)
    }

    /// The run with this id, or `None` when the ledger has no such run.
    ///
    /// Fails when the run's record cannot be read or is not valid.
    pub fn get(&self, id: &str) -> Result<Option<Run>, Failure> {
        if !is_run_id(id) {
            return Ok(None);
        }
        let path = self.record_path(id);
        match read_record(&path) {
            Ok(run) => Ok(Some(run)),
            Err(RecordError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(RecordError::Io(error)) => Err(record_failure("cannot read", &path, &error)),
            Err(RecordError::Invalid(error)) => Err(Failure::unexpected(format!(
                "the run record {} is not valid: {error}",
                path.display()
            ))),
        }
    }

    /// Every run, newest first.
    ///
    /// A record that cannot be read or is not valid is left out, so that one broken file
    /// does not hide every other run.
    pub fn list(&self) -> Result<Vec<Run>, Failure> {
        let mut runs: Vec<Run> = self
            .entries()?
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Record { path, .. } => read_record(&path).ok(),
                Entry::Staging(_) => None,
            })
            .collect();
        // Ids start with the time in milliseconds, so they order runs of the same second.
        runs.sort_by(|a, b| (b.started_at, &b.id).cmp(&(a.started_at, &a.id)));
        Ok(runs)
    }

    /// Deletes the run with this id. Returns whether there was one.
    pub fn delete(&self, id: &str) -> Result<bool, Failure> {
        if !is_run_id(id) {
            return Ok(false);
        }
        remove_record(&self.record_path(id))
    }

    /// Deletes every run that started at least `older_than` ago, and returns their ids in
    /// order.
    ///
    /// A record that cannot be read is dated by when its file last changed. A new version
    /// left behind by a process that was killed mid-write is deleted too once it is an hour
    /// old; it is not a run, so its id is not returned.
    pub fn prune(&self, older_than: Duration) -> Result<Vec<String>, Failure> {
        self.prune_at(older_than, SystemTime::now())
    }

    /// [`Ledger::prune`], with the time taken to be `now`.
    pub fn prune_at(&self, older_than: Duration, now: SystemTime) -> Result<Vec<String>, Failure> {
        let now = unix_seconds(now);
        let is_old = |at: u64, age: Duration| now.saturating_sub(at) >= age.as_secs();
        let mut removed = Vec::new();
        for entry in self.entries()? {
            match entry {
                Entry::Record { id, path } => {
                    let started_at = match read_record(&path) {
                        Ok(run) => Some(run.started_at),
                        Err(_) => modified_at(&path),
                    };
                    // No date means the file is already gone, or cannot be reached.
                    if started_at.is_some_and(|at| is_old(at, older_than)) && remove_record(&path)?
                    {
                        removed.push(id);
                    }
                }
                Entry::Staging(path) => {
                    if modified_at(&path).is_some_and(|at| is_old(at, STALE_STAGING)) {
                        // Only tidying: a leftover that stays harms no record.
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
        removed.sort();
        Ok(removed)
    }

    /// The path of the record of the run with this id.
    fn record_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}{RECORD_SUFFIX}"))
    }

    /// The records and the staging files in the directory. Anything else is not the
    /// ledger's, and is left out.
    fn entries(&self) -> Result<Vec<Entry>, Failure> {
        let dir = match fs::read_dir(&self.dir) {
            Ok(dir) => dir,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(self.dir_failure("cannot read", &error)),
        };
        let entries = dir
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let path = entry.path();
                if let Some(id) = name.strip_suffix(RECORD_SUFFIX).filter(|id| is_run_id(id)) {
                    Some(Entry::Record {
                        id: id.to_owned(),
                        path,
                    })
                } else if name.starts_with('.') && name.ends_with(STAGING_SUFFIX) {
                    Some(Entry::Staging(path))
                } else {
                    None
                }
            })
            .collect();
        Ok(entries)
    }

    /// A new run id, with an empty record created for it so that no other run can take it.
    fn reserve_id(&self, now: SystemTime) -> Result<String, Failure> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        for _ in 0..ID_ATTEMPTS {
            let id = new_id(now);
            let path = self.record_path(&id);
            match options.open(&path) {
                Ok(_) => return Ok(id),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(record_failure("cannot create", &path, &error)),
            }
        }
        Err(Failure::unexpected(format!(
            "cannot find a free run id in the run ledger {}",
            self.dir.display()
        )))
    }

    /// Writes the run's record: [`Ledger::stage`], then [`Ledger::commit`].
    fn write(&self, run: &Run) -> Result<(), Failure> {
        let staged = self.stage(run)?;
        self.commit(&staged, &run.id)
    }

    /// Writes the new version of a record to a file of its own beside it, synced to disk,
    /// and returns that file's path. The record itself is not touched.
    fn stage(&self, run: &Run) -> Result<PathBuf, Failure> {
        let path = self.record_path(&run.id);
        let mut text = serde_json::to_string_pretty(run).map_err(|error| {
            Failure::unexpected(format!(
                "cannot write the run record {}: {error}",
                path.display()
            ))
        })?;
        text.push('\n');
        let write = WRITES_MADE.fetch_add(1, Ordering::Relaxed);
        let staged = self.dir.join(format!(
            ".{}.{}.{write}{STAGING_SUFFIX}",
            run.id,
            std::process::id()
        ));
        if let Err(error) = write_private(&staged, text.as_bytes()) {
            let _ = fs::remove_file(&staged);
            return Err(record_failure("cannot write", &path, &error));
        }
        Ok(staged)
    }

    /// Puts a staged version in place of its record. The rename is one step, so a reader
    /// finds either the previous version or the new one, whole.
    fn commit(&self, staged: &Path, id: &str) -> Result<(), Failure> {
        let path = self.record_path(id);
        fs::rename(staged, &path).map_err(|error| {
            let _ = fs::remove_file(staged);
            record_failure("cannot write", &path, &error)
        })
    }

    fn dir_failure(&self, what: &str, error: &io::Error) -> Failure {
        Failure::unexpected(format!(
            "{what} the run ledger {}: {error}",
            self.dir.display()
        ))
    }
}

/// A file of the ledger's directory.
enum Entry {
    /// The record of the run with this id.
    Record { id: String, path: PathBuf },
    /// A new version of a record, not yet in its place.
    Staging(PathBuf),
}

/// Why a record could not be read.
enum RecordError {
    Io(io::Error),
    Invalid(serde_json::Error),
}

fn read_record(path: &Path) -> Result<Run, RecordError> {
    let text = fs::read_to_string(path).map_err(RecordError::Io)?;
    serde_json::from_str(&text).map_err(RecordError::Invalid)
}

/// Deletes a record. Returns whether it was there.
fn remove_record(path: &Path) -> Result<bool, Failure> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(record_failure("cannot delete", path, &error)),
    }
}

fn record_failure(what: &str, path: &Path, error: &io::Error) -> Failure {
    Failure::unexpected(format!("{what} the run record {}: {error}", path.display()))
}

/// When the file last changed, in seconds since the Unix epoch.
fn modified_at(path: &Path) -> Option<u64> {
    let modified = fs::metadata(path).and_then(|metadata| metadata.modified());
    modified.ok().map(unix_seconds)
}

/// Whether a flag is off, so that the record leaves it out. serde passes it by reference.
fn is_false(flag: &bool) -> bool {
    !*flag
}

/// Seconds since the Unix epoch. A time before it counts as the epoch.
fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Whether this can be a run id: short, and safe as a file name and as a task tag.
fn is_run_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// A new run id: the time in milliseconds, then four random characters, all lowercase
/// base 36, such as `mj3x9k2fq7a1`. It is short enough to type, safe as a file name and as
/// a task tag, and ids of the same length sort by time.
///
/// The random part only makes clashes rare: [`Ledger::reserve_id`] makes the id unique.
fn new_id(now: SystemTime) -> String {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let millis = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
    // std's hasher has random keys, so no random-number crate is needed.
    let seed = (
        SystemTime::now(),
        std::process::id(),
        IDS_MADE.fetch_add(1, Ordering::Relaxed),
    );
    let random = RandomState::new().hash_one(seed) % ID_SUFFIX_SPACE;
    format!("{}{:0>4}", base36(millis), base36(random))
}

/// The number in lowercase base 36.
fn base36(mut number: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut digits = Vec::new();
    loop {
        digits.push(DIGITS[(number % 36) as usize]);
        number /= 36;
        if number == 0 {
            break;
        }
    }
    digits
        .iter()
        .rev()
        .map(|&digit| char::from(digit))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    const RUN_STATES: [RunStatus; 6] = [
        RunStatus::Posting,
        RunStatus::Waiting,
        RunStatus::PartlyCollected,
        RunStatus::Complete,
        RunStatus::StoppedAtCostCap,
        RunStatus::Expired,
    ];

    const TASK_STATES: [TaskStatus; 4] = [
        TaskStatus::Queued,
        TaskStatus::Ready,
        TaskStatus::Collected,
        TaskStatus::Failed,
    ];

    const ENDPOINT: &str = "serp/google/organic/task_post";

    fn keywords(words: &[&str]) -> Vec<Value> {
        words
            .iter()
            .map(|word| json!({ "keyword": word }))
            .collect()
    }

    /// The names of the files in a directory, in order.
    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn set_modified(path: &Path, time: SystemTime) {
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    /// Whether a JSON value holds this key at any depth.
    fn has_key(value: &Value, key: &str) -> bool {
        match value {
            Value::Object(object) => object
                .iter()
                .any(|(name, value)| name == key || has_key(value, key)),
            Value::Array(items) => items.iter().any(|item| has_key(item, key)),
            _ => false,
        }
    }

    #[test]
    fn a_new_run_is_posting_with_no_cost_and_its_id_as_tag() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let ledger = Ledger::open_at(dir.path(), now).unwrap();

        let run = ledger
            .create_at(ENDPOINT, keywords(&["a", "b"]), None, now)
            .unwrap();

        assert!(is_run_id(&run.id) && run.id.len() <= 16, "{}", run.id);
        assert_eq!(run.endpoint, ENDPOINT);
        assert_eq!(run.inputs, keywords(&["a", "b"]));
        assert_eq!(run.tag, run.id);
        assert_eq!(run.status, RunStatus::Posting);
        assert!(run.tasks.is_empty());
        assert!(run.cost == 0.0);
        assert_eq!(run.started_at, unix_seconds(now));
        assert_eq!(run.updated_at, run.started_at);
        assert_eq!(ledger.get(&run.id).unwrap(), Some(run.clone()));
        assert_eq!(file_names(dir.path()), [format!("{}.json", run.id)]);

        let tagged = ledger
            .create(ENDPOINT, keywords(&["c"]), Some("my-batch".to_owned()))
            .unwrap();
        assert_eq!(tagged.tag, "my-batch");
        let blank = ledger
            .create(ENDPOINT, keywords(&["d"]), Some(String::new()))
            .unwrap();
        assert_eq!(blank.tag, blank.id);
    }

    #[test]
    fn run_ids_are_unique_even_when_made_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let now = SystemTime::now();

        let ids: Vec<String> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        (0..50)
                            .map(|_| {
                                ledger
                                    .create_at(ENDPOINT, Vec::new(), None, now)
                                    .unwrap()
                                    .id
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect()
        });

        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), 200);
        assert!(ids.iter().all(|id| {
            id.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        }));
        assert_eq!(ledger.list().unwrap().len(), 200);
    }

    #[test]
    fn updates_record_task_ids_statuses_and_cost() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let ledger = Ledger::open_at(dir.path(), now).unwrap();
        let mut run = ledger
            .create_at(ENDPOINT, keywords(&["a", "b", "c"]), None, now)
            .unwrap();
        assert_eq!(run.unposted_inputs(), [0, 1, 2]);

        run.tasks.push(TaskRecord::queued("task-a", [0]));
        run.tasks.push(TaskRecord::queued("task-b", [1]));
        run.cost += 0.0012;
        run.status = RunStatus::StoppedAtCostCap;
        ledger
            .save_at(&mut run, now + Duration::from_secs(5))
            .unwrap();

        let task = run.task_mut("task-a").unwrap();
        task.status = TaskStatus::Collected;
        task.status_code = Some(20000);
        task.cost = Some(0.0006);
        run.tasks.push(TaskRecord::queued("task-c", [2]));
        run.cost += 0.0006;
        run.status = RunStatus::PartlyCollected;
        ledger
            .save_at(&mut run, now + Duration::from_secs(9))
            .unwrap();

        let read = ledger.get(&run.id).unwrap().unwrap();
        assert_eq!(read, run);
        assert_eq!(read.status, RunStatus::PartlyCollected);
        assert!((read.cost - 0.0018).abs() < 1e-12, "{}", read.cost);
        assert_eq!(read.updated_at, unix_seconds(now) + 9);
        assert_eq!(read.started_at, unix_seconds(now));
        assert_eq!(read.task_for_input(1).unwrap().id, "task-b");
        assert_eq!(read.task("task-a").unwrap().status, TaskStatus::Collected);
        assert_eq!(read.task("task-a").unwrap().status_code, Some(20000));
        assert!(read.unposted_inputs().is_empty());
        assert_eq!(file_names(dir.path()), [format!("{}.json", run.id)]);
    }

    #[test]
    fn one_task_can_cover_many_inputs() {
        let mut run = Run {
            id: "r".to_owned(),
            endpoint: ENDPOINT.to_owned(),
            results: String::new(),
            sandbox: false,
            tag: "r".to_owned(),
            status: RunStatus::StoppedAtCostCap,
            cost: 0.0,
            started_at: 0,
            updated_at: 0,
            inputs: keywords(&["a", "b", "c", "d", "e"]),
            tasks: vec![TaskRecord::queued("t1", [0, 1, 2])],
            other: Map::new(),
        };
        assert_eq!(run.unposted_inputs(), [3, 4]);
        assert_eq!(run.task_for_input(2).unwrap().id, "t1");
        assert!(run.task_for_input(3).is_none());

        run.tasks.push(TaskRecord::queued("t2", [3, 4, 99]));
        assert!(run.unposted_inputs().is_empty());
    }

    #[test]
    fn every_run_state_and_task_state_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();

        for status in RUN_STATES {
            let mut run = ledger.create(ENDPOINT, keywords(&["a"]), None).unwrap();
            run.status = status;
            run.tasks = TASK_STATES
                .iter()
                .enumerate()
                .map(|(n, &status)| TaskRecord {
                    status,
                    ..TaskRecord::queued(format!("task-{n}"), [0])
                })
                .collect();
            ledger.save(&mut run).unwrap();

            let read = ledger.get(&run.id).unwrap().unwrap();
            assert_eq!(read.status, status);
            let task_states: Vec<TaskStatus> = read.tasks.iter().map(|task| task.status).collect();
            assert_eq!(task_states, TASK_STATES);

            let text = fs::read_to_string(ledger.record_path(&run.id)).unwrap();
            let record: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(record["status"], status.name());
            for (task, status) in record["tasks"].as_array().unwrap().iter().zip(TASK_STATES) {
                assert_eq!(task["status"], status.name());
            }
        }
        assert_eq!(ledger.list().unwrap().len(), RUN_STATES.len());
    }

    #[test]
    fn records_are_plain_json_text_and_nothing_else_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let mut run = ledger.create(ENDPOINT, keywords(&["a"]), None).unwrap();
        run.tasks.push(TaskRecord::queued("task-a", [0]));
        run.status = RunStatus::Waiting;
        ledger.save(&mut run).unwrap();

        assert_eq!(file_names(dir.path()), [format!("{}.json", run.id)]);
        let bytes = fs::read(ledger.record_path(&run.id)).unwrap();
        let text = String::from_utf8(bytes).expect("a record is UTF-8 text");
        assert!(text.ends_with("}\n"), "{text}");
        let record: Value = serde_json::from_str(&text).unwrap();
        let keys: Vec<&str> = record
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "endpoint",
                "tag",
                "status",
                "cost",
                "started_at",
                "updated_at",
                "inputs",
                "tasks"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_reach_the_ledger() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state").join("runs");
        let ledger = Ledger::open(&dir).unwrap();
        let mut run = ledger.create(ENDPOINT, keywords(&["a"]), None).unwrap();
        ledger.save(&mut run).unwrap();

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&ledger.record_path(&run.id)), 0o600);
    }

    #[test]
    fn a_write_cut_off_halfway_leaves_the_previous_version_readable() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let mut run = ledger
            .create(ENDPOINT, keywords(&["a", "b"]), None)
            .unwrap();
        run.tasks.push(TaskRecord::queued("task-a", [0]));
        run.status = RunStatus::Waiting;
        ledger.save(&mut run).unwrap();
        let previous = run.clone();

        // The process is killed while it writes the next version: the new version is only
        // half on disk, and the rename that would put it in place never happens.
        run.tasks.push(TaskRecord::queued("task-b", [1]));
        run.cost = 0.0012;
        let staged = ledger.stage(&run).unwrap();
        let text = fs::read(&staged).unwrap();
        fs::write(&staged, &text[..text.len() / 2]).unwrap();
        // Another process killed after its write, before its rename.
        let complete = ledger.stage(&run).unwrap();

        let reopened = Ledger::open(dir.path()).unwrap();
        assert_eq!(reopened.get(&run.id).unwrap(), Some(previous.clone()));
        assert_eq!(reopened.list().unwrap(), [previous]);
        assert!(staged.exists() && complete.exists());

        // The next write goes through all the same.
        reopened.save(&mut run).unwrap();
        assert_eq!(reopened.get(&run.id).unwrap(), Some(run));
    }

    #[test]
    fn runs_are_listed_newest_first_and_a_broken_record_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let ledger = Ledger::open_at(dir.path(), now).unwrap();
        let ago = |seconds: u64| now - Duration::from_secs(seconds);
        let oldest = ledger
            .create_at(ENDPOINT, Vec::new(), None, ago(300))
            .unwrap();
        let newest = ledger
            .create_at(ENDPOINT, Vec::new(), None, ago(100))
            .unwrap();
        let middle = ledger
            .create_at(ENDPOINT, Vec::new(), None, ago(200))
            .unwrap();
        fs::write(dir.path().join("broken.json"), "{ \"id\": ").unwrap();
        fs::write(dir.path().join("notes.txt"), "not a run").unwrap();

        let ids: Vec<String> = ledger
            .list()
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();

        assert_eq!(ids, [newest.id, middle.id, oldest.id]);
        assert!(ledger.get("broken").is_err());
    }

    #[test]
    fn opening_the_ledger_deletes_runs_older_than_30_days() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let ledger = Ledger::open_at(dir.path(), now).unwrap();
        let old = ledger
            .create_at(ENDPOINT, Vec::new(), None, now - 31 * DAY)
            .unwrap();
        let recent = ledger
            .create_at(ENDPOINT, Vec::new(), None, now - 29 * DAY)
            .unwrap();
        // A broken record is dated by its file, and so is a leftover staging file.
        let broken_old = dir.path().join("brokenold.json");
        let broken_new = dir.path().join("brokennew.json");
        let stale = dir.path().join(".x.1.0.tmp");
        let fresh = dir.path().join(".x.1.1.tmp");
        for path in [&broken_old, &broken_new, &stale, &fresh] {
            fs::write(path, "{").unwrap();
        }
        set_modified(&broken_old, now - 31 * DAY);
        set_modified(&stale, now - 2 * STALE_STAGING);

        let ledger = Ledger::open_at(dir.path(), now).unwrap();

        let ids: Vec<String> = ledger
            .list()
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, std::slice::from_ref(&recent.id));
        assert_eq!(ledger.get(&old.id).unwrap(), None);
        assert!(!broken_old.exists() && broken_new.exists());
        assert!(!stale.exists() && fresh.exists());

        // A day later, the recent run is 30 days old too.
        Ledger::open_at(dir.path(), now + DAY).unwrap();
        assert_eq!(ledger.get(&recent.id).unwrap(), None);
    }

    #[test]
    fn prune_deletes_runs_of_the_given_age_and_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let ledger = Ledger::open_at(dir.path(), now).unwrap();
        let mut old: Vec<String> = (2..5)
            .map(|days| {
                ledger
                    .create_at(ENDPOINT, Vec::new(), None, now - days * DAY)
                    .unwrap()
                    .id
            })
            .collect();
        let kept = ledger.create_at(ENDPOINT, Vec::new(), None, now).unwrap();

        let removed = ledger.prune_at(DAY, now).unwrap();

        old.sort();
        assert_eq!(removed, old);
        let ids: Vec<String> = ledger
            .list()
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(ids, [kept.id]);
        assert!(ledger.prune_at(DAY, now).unwrap().is_empty());
    }

    #[test]
    fn an_unknown_run_is_none_and_deleting_it_finds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let run = ledger.create(ENDPOINT, Vec::new(), None).unwrap();
        fs::write(dir.path().join("outside.json"), "{}").unwrap();

        assert_eq!(ledger.get("nosuchrun").unwrap(), None);
        assert_eq!(ledger.get("../outside").unwrap(), None);
        assert_eq!(ledger.get("").unwrap(), None);
        assert!(ledger.delete(&run.id).unwrap());
        assert!(!ledger.delete(&run.id).unwrap());
        assert_eq!(ledger.get(&run.id).unwrap(), None);
        assert!(!ledger.delete("../outside").unwrap());
    }

    #[test]
    fn no_result_is_written_to_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let mut run = ledger
            .create(ENDPOINT, keywords(&["a", "b"]), None)
            .unwrap();
        run.tasks = vec![
            TaskRecord::queued("task-a", [0]),
            TaskRecord::queued("task-b", [1]),
        ];
        run.status = RunStatus::Waiting;
        ledger.save(&mut run).unwrap();

        // Collect each task the way a run does: from its result, only the status code and
        // the cost are recorded.
        for task_id in ["task-a", "task-b"] {
            let response = json!({
                "id": task_id,
                "status_code": 20000,
                "cost": 0.0006,
                "result": [{ "items": [{ "title": "secret result row" }] }],
            });
            let task = run.task_mut(task_id).unwrap();
            task.status = TaskStatus::Collected;
            task.status_code = response["status_code"]
                .as_u64()
                .and_then(|code| u32::try_from(code).ok());
            task.cost = response["cost"].as_f64();
            ledger.save(&mut run).unwrap();
        }
        run.status = RunStatus::Complete;
        ledger.save(&mut run).unwrap();

        assert_eq!(file_names(dir.path()), [format!("{}.json", run.id)]);
        for name in file_names(dir.path()) {
            let text = fs::read_to_string(dir.path().join(name)).unwrap();
            let record: Value = serde_json::from_str(&text).unwrap();
            assert!(!has_key(&record, "result"), "{text}");
            assert!(!has_key(&record, "items"), "{text}");
            assert!(!text.contains("secret result row"), "{text}");
        }
        let read = ledger.get(&run.id).unwrap().unwrap();
        assert_eq!(read.status, RunStatus::Complete);
        assert!(
            read.tasks
                .iter()
                .all(|task| task.status == TaskStatus::Collected)
        );
    }

    #[test]
    fn values_this_version_does_not_know_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        let now = unix_seconds(SystemTime::now());
        let record = json!({
            "id": "future1",
            "endpoint": ENDPOINT,
            "tag": "future1",
            "status": "waiting",
            "cost": 0.5,
            "started_at": now,
            "updated_at": now,
            "inputs": [{ "keyword": "a" }],
            "tasks": [{ "id": "t", "inputs": [0], "status": "queued", "priority": 2 }],
            "profile": "work",
        });
        fs::write(ledger.record_path("future1"), record.to_string()).unwrap();

        let mut run = ledger.get("future1").unwrap().unwrap();
        assert_eq!(run.other["profile"], "work");
        assert_eq!(run.tasks[0].other["priority"], 2);
        run.status = RunStatus::Complete;
        ledger.save(&mut run).unwrap();

        let text = fs::read_to_string(ledger.record_path("future1")).unwrap();
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(saved["profile"], "work");
        assert_eq!(saved["tasks"][0]["priority"], 2);
        assert_eq!(saved["status"], "complete");
    }

    #[test]
    fn the_default_ledger_is_in_the_per_user_state_directory() {
        if let Some(dir) = default_dir() {
            assert!(
                dir.ends_with(Path::new("dataforseo-cli").join("runs")),
                "{dir:?}"
            );
        }
    }

    #[test]
    fn base36_writes_lowercase_digits() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert_eq!(base36(36 * 36 * 36 * 36 - 1), "zzzz");
    }
}
