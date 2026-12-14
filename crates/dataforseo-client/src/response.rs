//! The parsed response: the envelope's status and every task, results kept as dynamic JSON.

use serde_json::{Map, Value};

use crate::error::{Error, ErrorKind};

/// Returned by the accessors of a field the API left out.
static NULL: Value = Value::Null;

/// Whether a DataForSEO status code means success.
///
/// The API's codes follow HTTP's classes: `20000` ("Ok.") and `20100` ("Task Created.") are
/// the successes in use, and `40000` and up are failures.
pub(crate) fn is_success_code(code: u32) -> bool {
    (20000..30000).contains(&code)
}

/// A response whose top-level status is a success.
///
/// Each task carries its own status, and a task can fail while the response as a whole
/// succeeds, so check [`Response::all_succeeded`], [`Task::error`] or [`Response::check`]
/// before treating the results as complete.
#[derive(Debug, Clone)]
pub struct Response {
    http_status: u16,
    status_code: u32,
    status_message: String,
    /// The envelope as received, with its `tasks` list emptied: the tasks live in `tasks`.
    envelope: Map<String, Value>,
    tasks: Vec<Task>,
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
        &self.status_message
    }

    /// The API version the response reports, such as `0.1.20250101`.
    pub fn version(&self) -> Option<&str> {
        self.envelope.get("version").and_then(Value::as_str)
    }

    /// The execution time the response reports, such as `0.1234 sec.`.
    pub fn time(&self) -> Option<&str> {
        self.envelope.get("time").and_then(Value::as_str)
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

    /// The cost in USD summed over the tasks.
    pub fn total_cost(&self) -> f64 {
        self.tasks.iter().map(Task::cost).sum()
    }

    /// Treats any failed task as an error: returns the first failed task's error.
    pub fn check(&self) -> Result<(), Error> {
        match self.failed_tasks().next() {
            Some(task) => Err(task.error().cloned().unwrap_or_else(|| {
                Error::new(ErrorKind::Unexpected, "a task failed without an error")
            })),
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
        let mut envelope = self.envelope.clone();
        if let Some(Value::Array(items)) = envelope.get_mut("tasks") {
            items.extend(self.tasks.iter().map(|task| task.raw.clone()));
        }
        Value::Object(envelope)
    }

    /// Like [`Response::to_raw`], without copying.
    pub fn into_raw(self) -> Value {
        let mut envelope = self.envelope;
        if let Some(Value::Array(items)) = envelope.get_mut("tasks") {
            items.extend(self.tasks.into_iter().map(|task| task.raw));
        }
        Value::Object(envelope)
    }
}

/// One task of a response, with its own status, cost and dynamic `result`.
#[derive(Debug, Clone)]
pub struct Task {
    id: Option<String>,
    status_code: Option<u32>,
    status_message: String,
    cost: f64,
    error: Option<Error>,
    /// The task object exactly as received.
    raw: Value,
}

impl Task {
    fn from_raw(raw: Value) -> Self {
        let id = raw.get("id").and_then(Value::as_str).map(str::to_owned);
        let status_code = raw.get("status_code").and_then(status_code_of);
        let status_message = raw.as_object().map(message_of).unwrap_or_default();
        let cost = raw.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
        let error = match status_code {
            Some(code) if is_success_code(code) => None,
            Some(code) => Some(Error::from_api_code(
                code,
                &message_or_default(&status_message, code),
                None,
            )),
            None => Some(Error::new(
                ErrorKind::Unexpected,
                "a task in the response carries no status code",
            )),
        };
        Self {
            id,
            status_code,
            status_message,
            cost,
            error,
            raw,
        }
    }

    /// The task id the API assigned, when it sent one.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The task's DataForSEO status code; `None` when the task carries none.
    pub fn status_code(&self) -> Option<u32> {
        self.status_code
    }

    /// The task's status message, such as `Ok.` or `Invalid Field: 'keyword'.`.
    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    /// The task's cost in USD; `0.0` when the API sent none.
    pub fn cost(&self) -> f64 {
        self.cost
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
        self.raw.get("data").unwrap_or(&NULL)
    }

    /// The endpoint path segments the API returns with the task (`path`); null when absent.
    pub fn path(&self) -> &Value {
        self.raw.get("path").unwrap_or(&NULL)
    }

    /// The task's `result`, as dynamic JSON; null when the API sent none.
    pub fn result(&self) -> &Value {
        self.raw.get("result").unwrap_or(&NULL)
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
}

/// Parses a response body and checks its top-level status.
///
/// `content_type` only feeds the message of a body that is not JSON.
pub(crate) fn parse(
    http_status: u16,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<Response, Error> {
    let http = Some(http_status);
    let mut envelope = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => map,
        Ok(_) if http_status == 401 => return Err(credentials_without_envelope()),
        Ok(_) => {
            return Err(Error::new(
                ErrorKind::Unexpected,
                "the response is JSON but not an envelope",
            )
            .with_http_status(http));
        }
        Err(_) if http_status == 401 => return Err(credentials_without_envelope()),
        Err(err) => {
            let message = format!(
                "the response is not JSON ({}, {} bytes)",
                content_type.unwrap_or("no content type"),
                body.len()
            );
            return Err(Error::new(ErrorKind::Unexpected, message)
                .with_http_status(http)
                .with_source(err));
        }
    };

    let status_message = message_of(&envelope);
    let Some(status_code) = envelope.get("status_code").and_then(status_code_of) else {
        if http_status == 401 {
            return Err(credentials_without_envelope());
        }
        return Err(Error::new(
            ErrorKind::Unexpected,
            "the response carries no top-level status code",
        )
        .with_http_status(http));
    };

    if http_status == 401 {
        // Credentials whatever the body says; keep the API's code when it is a failure code.
        let Some(code) = Some(status_code).filter(|code| !is_success_code(*code)) else {
            return Err(credentials_without_envelope());
        };
        return Err(Error::new(
            ErrorKind::Credentials,
            message_or_default(&status_message, code),
        )
        .with_api_code(Some(code))
        .with_http_status(http));
    }

    if !is_success_code(status_code) {
        let message = message_or_default(&status_message, status_code);
        return Err(Error::from_api_code(status_code, &message, http));
    }

    if !(200..300).contains(&http_status) {
        return Err(Error::new(
            ErrorKind::Unexpected,
            format!("the response reports success ({status_code}) with HTTP {http_status}"),
        )
        .with_api_code(Some(status_code))
        .with_http_status(http));
    }

    let tasks = match envelope.get_mut("tasks") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => std::mem::take(items)
            .into_iter()
            .map(Task::from_raw)
            .collect(),
        Some(_) => {
            return Err(Error::new(
                ErrorKind::Unexpected,
                "the response's `tasks` field is not a list",
            )
            .with_api_code(Some(status_code))
            .with_http_status(http));
        }
    };

    Ok(Response {
        http_status,
        status_code,
        status_message,
        envelope,
        tasks,
    })
}

fn credentials_without_envelope() -> Error {
    Error::new(
        ErrorKind::Credentials,
        "the API answered HTTP 401 Unauthorized",
    )
    .with_http_status(Some(401))
}

/// Reads a status code sent as a number (or, defensively, as a numeric string).
fn status_code_of(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn message_of(object: &Map<String, Value>) -> String {
    object
        .get("status_message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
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
    fn success_codes_are_the_20000_class() {
        assert!(is_success_code(20000));
        assert!(is_success_code(20100));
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
