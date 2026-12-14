//! The parsed response: the envelope's status and every task, results kept as dynamic JSON.

use serde_json::{Map, Value};

use crate::error::{Error, ErrorKind};

/// "No Search Results.": the task ran and found nothing, which is a result, not a failure.
const NO_RESULTS: u32 = 40102;

/// The fields of a trimmed response that describe its task rather than hold its result.
const SERVICE_FIELDS: [&str; 3] = ["id", "status_code", "status_message"];

/// Whether a DataForSEO status code means success.
///
/// The API's codes follow HTTP's classes: `20000` ("Ok.") and `20100` ("Task Created.") are
/// the successes in use, and `40000` and up are failures, but for `40102` ("No Search
/// Results."): a search that found nothing succeeded, with no rows.
fn is_success_code(code: u32) -> bool {
    (20000..30000).contains(&code) || code == NO_RESULTS
}

/// A response whose top-level status is a success.
///
/// Each task carries its own status, and a task can fail while the response as a whole
/// succeeds, so check [`Response::all_succeeded`], [`Task::error`] or [`Response::check`]
/// before treating the results as complete.
///
/// A trimmed response (see [`crate::trimmed_path`]) has no envelope: it is one task, its
/// `id`, `status_code` and `status_message` beside the fields of its one result. It is read
/// as a response holding that task, whose `result` lists the result, and it reports no
/// cost.
#[derive(Debug, Clone)]
pub struct Response {
    http_status: u16,
    status_code: u32,
    /// The envelope as received, with its `tasks` list emptied: the tasks live in `tasks`.
    /// For a trimmed response, its service fields.
    envelope: Value,
    tasks: Vec<Task>,
    /// Whether the response came in the trimmed shape, which [`Response::into_raw`] gives
    /// back.
    trimmed: bool,
}

impl Response {
    /// The HTTP status of the response.
    pub fn http_status(&self) -> u16 {
        self.http_status
    }

    /// The top-level DataForSEO status code, `20000` on a successful response.
    pub fn status_code(&self) -> u32 {
        self.status_code
    }

    /// The top-level status message, such as `Ok.`.
    pub fn status_message(&self) -> &str {
        message_of(&self.envelope)
    }

    /// The API version the response reports, such as `0.1.20250101`.
    pub fn version(&self) -> Option<&str> {
        self.envelope["version"].as_str()
    }

    /// The execution time the response reports, such as `0.1234 sec.`.
    pub fn time(&self) -> Option<&str> {
        self.envelope["time"].as_str()
    }

    /// Every task in the response, in the order the API returned them.
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// Takes the tasks out of the response.
    pub fn into_tasks(self) -> Vec<Task> {
        self.tasks
    }

    /// The tasks that succeeded.
    pub fn successful_tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|task| task.is_success())
    }

    /// The tasks that failed.
    pub fn failed_tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|task| !task.is_success())
    }

    /// Whether every task succeeded. True for a response with no tasks.
    pub fn all_succeeded(&self) -> bool {
        self.tasks.iter().all(Task::is_success)
    }

    /// The cost in USD summed over the tasks that report one; `None` when none does, as in
    /// a trimmed response.
    pub fn total_cost(&self) -> Option<f64> {
        self.tasks
            .iter()
            .filter_map(Task::cost)
            .reduce(|total, cost| total + cost)
    }

    /// Treats any failed task as an error: returns the first failed task's error.
    pub fn check(&self) -> Result<(), Error> {
        match self.tasks.iter().find_map(Task::error) {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// Like [`Response::check`], but hands the response back when every task succeeded.
    pub fn into_checked(self) -> Result<Self, Error> {
        self.check()?;
        Ok(self)
    }

    /// The whole response as the API sent it, envelope and tasks.
    pub fn to_raw(&self) -> Value {
        self.clone().into_raw()
    }

    /// Like [`Response::to_raw`], without copying.
    pub fn into_raw(self) -> Value {
        if self.trimmed {
            return self
                .tasks
                .into_iter()
                .next()
                .map_or(self.envelope, Task::into_trimmed);
        }
        let mut envelope = self.envelope;
        if let Some(Value::Array(items)) = envelope.get_mut("tasks") {
            items.extend(self.tasks.into_iter().map(Task::into_raw));
        }
        envelope
    }
}

/// One task of a response, with its own status, cost and dynamic `result`.
#[derive(Debug, Clone)]
pub struct Task {
    error: Option<Error>,
    /// The task object exactly as received.
    raw: Value,
}

impl Task {
    fn from_raw(raw: Value) -> Self {
        let error = match status_code_of(&raw["status_code"]) {
            Some(code) if is_success_code(code) => None,
            Some(code) => Some(Error::from_api_code(
                code,
                message_or_default(message_of(&raw), code),
            )),
            None => Some(Error::new(
                ErrorKind::Unexpected,
                "a task in the response carries no status code",
            )),
        };
        Self { error, raw }
    }

    /// The task id the API assigned, when it sent one.
    pub fn id(&self) -> Option<&str> {
        self.raw["id"].as_str()
    }

    /// The task's DataForSEO status code; `None` when the task carries none.
    pub fn status_code(&self) -> Option<u32> {
        status_code_of(&self.raw["status_code"])
    }

    /// The task's status message, such as `Ok.` or `Invalid Field: 'keyword'.`.
    pub fn status_message(&self) -> &str {
        message_of(&self.raw)
    }

    /// The task's cost in USD; `None` when the API sent none.
    pub fn cost(&self) -> Option<f64> {
        self.raw["cost"].as_f64()
    }

    /// Whether the task succeeded.
    pub fn is_success(&self) -> bool {
        self.error.is_none()
    }

    /// The classified error of a failed task; `None` when it succeeded.
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    /// The request echo the API returns with the task (`data`); null when absent.
    pub fn data(&self) -> &Value {
        &self.raw["data"]
    }

    /// The endpoint path segments the API returns with the task (`path`); null when absent.
    pub fn path(&self) -> &Value {
        &self.raw["path"]
    }

    /// The task's `result`, as dynamic JSON; null when the API sent none.
    pub fn result(&self) -> &Value {
        &self.raw["result"]
    }

    /// Takes the task's `result` out without copying it.
    pub fn into_result(mut self) -> Value {
        self.raw
            .get_mut("result")
            .map(Value::take)
            .unwrap_or(Value::Null)
    }

    /// The task object exactly as the API sent it.
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    /// Takes the task object out without copying it.
    pub fn into_raw(self) -> Value {
        self.raw
    }

    /// The task in the trimmed response's shape: the fields of its result beside its own.
    fn into_trimmed(self) -> Value {
        match self.raw {
            Value::Object(mut fields) => {
                if let Some(Value::Array(results)) = fields.shift_remove("result") {
                    for result in results {
                        if let Value::Object(result) = result {
                            fields.extend(result);
                        }
                    }
                }
                Value::Object(fields)
            }
            other => other,
        }
    }
}

/// Parses a response body and checks its top-level status.
///
/// `content_type` only feeds the message of a body that is not JSON. `trimmed` says the
/// request asked for the trimmed response, which a body without a `tasks` list then is.
pub(crate) fn parse(
    http_status: u16,
    content_type: Option<&str>,
    body: &[u8],
    trimmed: bool,
) -> Result<Response, Error> {
    let parsed = serde_json::from_slice::<Value>(body);
    if http_status == 401 {
        return Err(credentials_rejected(parsed.ok().as_ref()));
    }
    let unexpected =
        |message: &str| Error::new(ErrorKind::Unexpected, message).with_http_status(http_status);

    let mut fields = match parsed {
        Ok(Value::Object(fields)) => fields,
        Ok(_) => return Err(unexpected("the response is JSON but not an envelope")),
        Err(err) => {
            let message = format!(
                "the response is not JSON ({}, {} bytes)",
                content_type.unwrap_or("no content type"),
                body.len()
            );
            return Err(unexpected(&message).with_source(err));
        }
    };
    let Some(status_code) = fields.get("status_code").and_then(status_code_of) else {
        return Err(unexpected("the response carries no top-level status code"));
    };
    if !is_success_code(status_code) {
        let message = fields
            .get("status_message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let message = message_or_default(message, status_code);
        return Err(Error::from_api_code(status_code, message).with_http_status(http_status));
    }
    if !(200..300).contains(&http_status) {
        let message =
            format!("the response reports success ({status_code}) with HTTP {http_status}");
        return Err(unexpected(&message).with_api_code(status_code));
    }

    if trimmed && !fields.contains_key("tasks") {
        return Ok(trimmed_response(http_status, status_code, fields));
    }
    let tasks = match fields.get_mut("tasks") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => std::mem::take(items)
            .into_iter()
            .map(Task::from_raw)
            .collect(),
        Some(_) => {
            return Err(
                unexpected("the response's `tasks` field is not a list").with_api_code(status_code)
            );
        }
    };

    Ok(Response {
        http_status,
        status_code,
        envelope: Value::Object(fields),
        tasks,
        trimmed: false,
    })
}

/// A trimmed response, read as one task whose `result` lists the response's other fields,
/// or nothing when it has none.
fn trimmed_response(http_status: u16, status_code: u32, fields: Map<String, Value>) -> Response {
    // Split in one pass, so both parts keep the order the fields came in.
    let (mut task, result): (Map<String, Value>, Map<String, Value>) = fields
        .into_iter()
        .partition(|(name, _)| SERVICE_FIELDS.contains(&name.as_str()));
    let envelope = Value::Object(task.clone());
    let results = if result.is_empty() {
        Vec::new()
    } else {
        vec![Value::Object(result)]
    };
    task.insert("result".to_owned(), Value::Array(results));
    Response {
        http_status,
        status_code,
        envelope,
        tasks: vec![Task::from_raw(Value::Object(task))],
        trimmed: true,
    }
}

/// What an HTTP 401 answer is, whatever its body says: rejected credentials. The error keeps
/// the API's own code and message when the body carries a failure status.
fn credentials_rejected(body: Option<&Value>) -> Error {
    let failure = body
        .and_then(|body| Some((status_code_of(&body["status_code"])?, message_of(body))))
        .filter(|(code, _)| !is_success_code(*code));
    match failure {
        Some((code, message)) => {
            Error::new(ErrorKind::Credentials, message_or_default(message, code))
                .with_api_code(code)
        }
        None => Error::new(
            ErrorKind::Credentials,
            "the API answered HTTP 401 Unauthorized",
        ),
    }
    .with_http_status(401)
}

/// Reads a status code sent as a number (or, defensively, as a numeric string).
fn status_code_of(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The `status_message` of an envelope or a task; empty when it has none.
fn message_of(object: &Value) -> &str {
    object["status_message"].as_str().unwrap_or_default()
}

fn message_or_default(message: &str, code: u32) -> String {
    if message.trim().is_empty() {
        format!("the API reported status {code} with no message")
    } else {
        message.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_codes_are_the_20000_class_and_no_results() {
        assert!(is_success_code(20000));
        assert!(is_success_code(20100));
        assert!(is_success_code(NO_RESULTS));
        assert!(!is_success_code(40000));
        assert!(!is_success_code(40100));
        assert!(!is_success_code(50000));
        assert!(!is_success_code(0));
    }

    #[test]
    fn status_code_accepts_numbers_and_numeric_strings() {
        assert_eq!(status_code_of(&Value::from(20000)), Some(20000));
        assert_eq!(status_code_of(&Value::from("40501")), Some(40501));
        assert_eq!(status_code_of(&Value::from(-1)), None);
        assert_eq!(status_code_of(&Value::Null), None);
    }

    #[test]
    fn a_task_without_a_status_code_fails_as_unexpected() {
        let task = Task::from_raw(serde_json::json!({ "id": "t1", "result": [] }));
        assert!(!task.is_success());
        assert_eq!(task.error().map(Error::kind), Some(ErrorKind::Unexpected));
    }
}
