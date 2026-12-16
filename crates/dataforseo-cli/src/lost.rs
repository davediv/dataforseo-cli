//! The lost-reply check: a task is never paid for twice because a reply was lost.
//!
//! A request that went out and got no reply, such as one that timed out, may still have
//! been carried out. For a task post, that means tasks the API made and charged for. So
//! before posting again, the CLI looks the run's tag up in the task list of the endpoint's
//! family (`<family>/id_list`), which lists the tasks made lately with the parameters they
//! were posted with, and takes the run's tasks it finds there as posted ([`match_batch`]).
//! Only the inputs it does not find are posted again, once. When the task list cannot be
//! read, or its tasks cannot be told apart, nothing is posted again.
//!
//! A Live call leaves no task to find, and its answer is lost with the reply, so it is sent
//! once more ([`send`]).

use std::time::{Duration, SystemTime};

use dataforseo_client::catalogue::{Catalogue, Endpoint, Kind};
use dataforseo_client::{Client, Error, ErrorKind, Method, Response};
use serde_json::{Map, Value, json};

use crate::clock::api_datetime;
use crate::output;

/// How long before a post the task list is searched from, so that a clock running ahead
/// of the API's still finds the tasks the post made.
const CLOCK_MARGIN: Duration = Duration::from_secs(10 * 60);

/// The most tasks the task list gives in one answer: the API's limit.
const LISTED: u32 = 1000;

/// Whether a failed request went out and got no reply, so that the API may have carried
/// it out: a network failure after the connection was made, such as a timeout.
pub fn is_lost_reply(error: &Error) -> bool {
    error.kind() == ErrorKind::Network && !error.is_connect_failure()
}

/// Whether the endpoint at `path` is a Live one, whose request is sent once more when its
/// reply was lost ([`send`]). A path the catalogue does not hold is not.
pub fn is_live(path: &str) -> bool {
    Catalogue::embedded()
        .get(path)
        .is_some_and(|endpoint| endpoint.kind() == Kind::Live)
}

/// Sends a request; a Live call (`live`) is sent once more when its reply was lost.
pub async fn send(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<&Value>,
    live: bool,
) -> Result<Response, Error> {
    match client.request(method, path, body).await {
        Err(error) if live && is_lost_reply(&error) => client.request(method, path, body).await,
        answer => answer,
    }
}

/// A task the task list holds: its id, what it cost, and the parameters it was posted with.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    /// The task's id.
    pub id: String,
    /// What it cost, in USD, when the list says.
    pub cost: Option<f64>,
    /// The parameters it was posted with.
    pub parameters: Map<String, Value>,
}

/// The task list of the family a task-post endpoint belongs to, when the catalogue has one.
pub fn task_list_of(post: &Endpoint) -> Option<&'static Endpoint> {
    Catalogue::embedded().get(&format!("{}/id_list", post.family()))
}

/// The tasks the task list at `path` holds that carry `tag` and were made since `since`,
/// newest first.
pub async fn tagged(
    client: &Client,
    path: &str,
    tag: &str,
    since: SystemTime,
) -> Result<Vec<Listed>, Error> {
    let from = since.checked_sub(CLOCK_MARGIN).unwrap_or(since);
    let body = json!([{
        "datetime_from": api_datetime(from),
        "datetime_to": api_datetime(SystemTime::now()),
        "limit": LISTED,
        "sort": "desc",
        "include_metadata": true,
    }]);
    let response = client.post(path, &body).await?.into_checked()?;
    let listed = output::rows(Value::Array(output::results(response)))
        .into_iter()
        .filter_map(|row| {
            let Value::Object(mut row) = row else {
                return None;
            };
            let Some(Value::Object(parameters)) = row.remove("metadata") else {
                return None;
            };
            if parameters.get("tag").and_then(Value::as_str) != Some(tag) {
                return None;
            }
            Some(Listed {
                id: row.get("id")?.as_str()?.to_owned(),
                cost: row.get("cost").and_then(Value::as_f64),
                parameters,
            })
        })
        .collect();
    Ok(listed)
}

/// What the task list says of a batch whose reply was lost.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The tasks the API made for the batch, each with the position in the batch of the
    /// task it was posted as.
    pub adopted: Vec<(usize, Listed)>,
    /// The positions in the batch of the tasks it made nothing for, in order.
    pub missing: Vec<usize>,
}

/// Matches the tasks the task list holds for a run's tag, those the run has not recorded
/// yet, to the tasks of a batch whose reply was lost. A listed task is a batch task's when
/// it was posted with every parameter the batch task has.
///
/// The task list may write a parameter its own way, so that no batch task matches a listed
/// task. When the tag is the run's own (`unique_tag`), every listed task is the run's, and
/// those that match nothing are taken to be the batch tasks left over, in order, when there
/// are enough of them. Otherwise the batch cannot be told apart from what the list holds,
/// and `None` is returned: posting any task again could pay for it twice.
pub fn match_batch(
    batch: &[Map<String, Value>],
    mut listed: Vec<Listed>,
    unique_tag: bool,
) -> Option<Found> {
    let mut adopted = Vec::new();
    let mut missing = Vec::new();
    for (position, task) in batch.iter().enumerate() {
        match listed
            .iter()
            .position(|found| covers(&found.parameters, task))
        {
            Some(at) => adopted.push((position, listed.remove(at))),
            None => missing.push(position),
        }
    }
    if !missing.is_empty() && !listed.is_empty() {
        if !unique_tag || listed.len() < missing.len() {
            return None;
        }
        adopted.extend(missing.drain(..).zip(listed));
        adopted.sort_by_key(|(position, _)| *position);
    }
    Some(Found { adopted, missing })
}

/// Whether `parameters` hold every field of `task`, with the same value.
fn covers(parameters: &Map<String, Value>, task: &Map<String, Value>) -> bool {
    task.iter()
        .all(|(name, value)| parameters.get(name) == Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(fields) => fields,
            other => panic!("{other} is not an object"),
        }
    }

    fn listed(id: &str, parameters: Value) -> Listed {
        Listed {
            id: id.to_owned(),
            cost: Some(0.0006),
            parameters: object(parameters),
        }
    }

    fn batch(keywords: &[&str]) -> Vec<Map<String, Value>> {
        keywords
            .iter()
            .map(|keyword| object(json!({"keyword": keyword, "tag": "r1"})))
            .collect()
    }

    fn ids(found: &Found) -> Vec<(usize, &str)> {
        found
            .adopted
            .iter()
            .map(|(position, listed)| (*position, listed.id.as_str()))
            .collect()
    }

    #[test]
    fn listed_tasks_are_matched_by_the_parameters_they_were_posted_with() {
        let found = match_batch(
            &batch(&["a", "b", "c"]),
            vec![
                listed("t-c", json!({"keyword": "c", "tag": "r1", "se": "google"})),
                listed("t-a", json!({"keyword": "a", "tag": "r1"})),
            ],
            true,
        )
        .unwrap();

        assert_eq!(ids(&found), [(0, "t-a"), (2, "t-c")]);
        assert_eq!(found.missing, [1]);
    }

    #[test]
    fn tasks_written_another_way_are_taken_in_order_only_under_the_runs_own_tag() {
        let batch = batch(&["a", "b"]);
        let written_otherwise = || {
            vec![
                listed("t-1", json!({"keyword": "A", "tag": "r1"})),
                listed("t-2", json!({"keyword": "B", "tag": "r1"})),
            ]
        };

        let found = match_batch(&batch, written_otherwise(), true).unwrap();
        assert_eq!(ids(&found), [(0, "t-1"), (1, "t-2")]);
        assert!(found.missing.is_empty());

        assert_eq!(match_batch(&batch, written_otherwise(), false), None);
        let too_few = vec![listed("t-1", json!({"keyword": "A", "tag": "r1"}))];
        assert_eq!(match_batch(&batch, too_few, true), None);
    }

    #[test]
    fn an_empty_list_leaves_every_task_missing() {
        let found = match_batch(&batch(&["a", "b"]), Vec::new(), false).unwrap();
        assert!(found.adopted.is_empty());
        assert_eq!(found.missing, [0, 1]);
    }
}
