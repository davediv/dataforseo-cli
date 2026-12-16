//! Automatic pagination: a call that asks for more rows than one page gets them all.
//!
//! An endpoint that takes `limit` and `offset` gives at most [`PAGE`] rows to a request.
//! When the one task of a call asks for more, the CLI asks for successive pages and prints
//! their rows as one result: the first page's result, its `items` those of every page.
//!
//! Pages go by offset first. An endpoint that answers with an `offset_token` takes it in
//! place of the offset on each page after the first: the API reads no other parameter
//! beside it but `limit`. One that answers with a `search_after_token` goes by offset up to
//! its ceiling of [`SEARCH_AFTER_CEILING`] rows, then by the token, the rest of the request
//! unchanged.
//!
//! Paging stops once the rows asked for are fetched, when a page holds fewer rows than it
//! was asked for (the API has no more), when a page fails, or at the cost cap: each page
//! after the first goes only while the cost the pages reported stays below it. SERP `depth`
//! is not paged: it is sent as given.

use dataforseo_client::catalogue::{Endpoint, Kind};
use dataforseo_client::{Client, Error, Method, Response};
use serde_json::{Map, Value};

use crate::failure::Failure;
use crate::lost;
use crate::output;
use crate::workflow;

/// The most rows one request gives: the API's largest `limit`.
pub const PAGE: u64 = 1000;

/// The highest offset an endpoint with a `search_after_token` reaches by offset.
const SEARCH_AFTER_CEILING: u64 = 20_000;

/// A continuation token an endpoint answers with, to ask for the rows after a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    /// `offset_token`, which takes the offset's place after the first page.
    Offset,
    /// `search_after_token`, which goes on where the offset reaches its ceiling.
    SearchAfter,
}

impl Token {
    /// The token's name, in requests and in results alike.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Offset => "offset_token",
            Self::SearchAfter => "search_after_token",
        }
    }
}

/// How a call is paged.
#[derive(Debug, Clone, PartialEq)]
pub struct Paging {
    /// The call's one task, as the caller gave it.
    task: Map<String, Value>,
    /// How many rows it asks for in all.
    wanted: u64,
    /// The offset of its first row.
    start: u64,
    /// The continuation token the endpoint answers with, if any.
    token: Option<Token>,
    /// Whether the endpoint is a Live one, whose page is sent once more when its reply was
    /// lost (see [`crate::lost`]).
    live: bool,
}

impl Paging {
    /// The paging a call to `endpoint` with `body` needs: when the body's one task asks for
    /// more than [`PAGE`] rows of an endpoint that pages them. `None` otherwise, and the
    /// call is sent as it is.
    pub fn of(endpoint: &Endpoint, body: Option<&Value>) -> Option<Self> {
        let pages = endpoint.kind() != Kind::TaskPost
            && endpoint.method() == Method::Post
            && endpoint.parameter("limit").is_some()
            && endpoint.parameter("offset").is_some();
        let [Value::Object(task)] = body?.as_array()?.as_slice() else {
            return None;
        };
        let wanted = task.get("limit")?.as_u64()?;
        if !pages || wanted <= PAGE {
            return None;
        }
        let token = [Token::Offset, Token::SearchAfter]
            .into_iter()
            .find(|token| endpoint.parameter(token.name()).is_some());
        Some(Self {
            start: task.get("offset").and_then(Value::as_u64).unwrap_or(0),
            task: task.clone(),
            wanted,
            token,
            live: endpoint.kind() == Kind::Live,
        })
    }

    /// How many rows the call asks for in all.
    pub fn wanted(&self) -> u64 {
        self.wanted
    }

    /// The continuation token the endpoint answers with, if any.
    pub fn token(&self) -> Option<Token> {
        self.token
    }

    /// The offset of the first row not fetched, after `fetched` rows.
    pub fn offset_after(&self, fetched: u64) -> u64 {
        self.start + fetched
    }

    /// The task of the page after `fetched` rows. `previous` is the task of the page before,
    /// and `token` the continuation token its result carried, if any.
    fn next_task(
        &self,
        fetched: u64,
        previous: Option<&Map<String, Value>>,
        token: Option<&str>,
    ) -> Option<Map<String, Value>> {
        let limit = (self.wanted - fetched).min(PAGE);
        let offset = self.offset_after(fetched);
        let by_offset = |mut task: Map<String, Value>| {
            task.insert("limit".to_owned(), limit.into());
            task.insert("offset".to_owned(), offset.into());
            Some(task)
        };
        let Some(previous) = previous else {
            return by_offset(self.task.clone());
        };
        match (self.token, token) {
            (Some(Token::Offset), Some(token)) => {
                let mut task = self.task.clone();
                task.remove("offset");
                task.insert("limit".to_owned(), limit.into());
                task.insert(Token::Offset.name().to_owned(), token.into());
                Some(task)
            }
            (Some(Token::SearchAfter), _) if offset + limit <= SEARCH_AFTER_CEILING => {
                by_offset(self.task.clone())
            }
            (Some(Token::SearchAfter), Some(token)) => {
                let mut task = previous.clone();
                task.insert("limit".to_owned(), limit.into());
                task.insert(Token::SearchAfter.name().to_owned(), token.into());
                Some(task)
            }
            // Past the ceiling with no token to go on by.
            (Some(Token::SearchAfter), None) => None,
            _ => by_offset(self.task.clone()),
        }
    }
}

/// What paging a call gave.
#[derive(Debug, Default)]
pub struct Pages {
    /// The answer to each page, in order. The first is there even when its task failed.
    pub responses: Vec<Response>,
    /// How many rows the pages held.
    pub rows: u64,
    /// What the pages cost, when one reported a cost.
    pub cost: Option<f64>,
    /// The failure of a page after the first, which stopped the paging.
    pub stopped: Option<Failure>,
    /// Whether the cost cap stopped the paging before every row asked for was fetched.
    pub capped: bool,
}

/// Asks `path` for the pages of `paging`, one after another, until the rows asked for are
/// fetched, the API has no more, a page fails, or the cost reaches `cost_cap`. A Live
/// endpoint's page whose reply was lost is sent once more (see [`crate::lost`]).
///
/// Only a failure of the first page is an error; that of a later one stops the paging, and
/// the pages before it stand.
pub async fn fetch(
    client: &Client,
    path: &str,
    paging: &Paging,
    cost_cap: f64,
) -> Result<Pages, Error> {
    let mut pages = Pages::default();
    let mut previous: Option<Map<String, Value>> = None;
    let mut token: Option<String> = None;
    while pages.rows < paging.wanted {
        if !workflow::may_send(previous.is_none(), pages.cost.unwrap_or_default(), cost_cap) {
            pages.capped = true;
            break;
        }
        let Some(task) = paging.next_task(pages.rows, previous.as_ref(), token.as_deref()) else {
            break;
        };
        let asked = task.get("limit").and_then(Value::as_u64).unwrap_or(PAGE);
        let body = Value::Array(vec![Value::Object(task.clone())]);
        let answer = lost::send(client, Method::Post, path, Some(&body), paging.live).await;
        let response = match answer {
            Ok(response) => response,
            Err(error) if previous.is_none() => return Err(error),
            Err(error) => {
                pages.stopped = Some(Failure::from(&error));
                break;
            }
        };
        if let Err(error) = response.check() {
            if previous.is_some() {
                pages.stopped = Some(Failure::from(&error));
            } else {
                pages.responses.push(response);
            }
            break;
        }
        if let Some(cost) = response.total_cost() {
            pages.cost = Some(pages.cost.unwrap_or_default() + cost);
        }
        let rows = output::items_in(&response) as u64;
        pages.rows += rows;
        token = paging
            .token
            .and_then(|kind| token_in(&response, kind.name()));
        pages.responses.push(response);
        previous = Some(task);
        if rows < asked {
            break;
        }
    }
    Ok(pages)
}

/// The continuation token called `name` that the first result of a response carries.
fn token_in(response: &Response, name: &str) -> Option<String> {
    response
        .successful_tasks()
        .filter_map(|task| task.result().as_array())
        .flatten()
        .find_map(|result| result.get(name)?.as_str().map(str::to_owned))
        .filter(|token| !token.is_empty())
}

/// The pages' results as one: the first page's results, the first of them holding the
/// items of every page, counted again, and the continuation token of the last page.
pub fn merged(responses: Vec<Response>, token: Option<Token>) -> Vec<Value> {
    let mut responses = responses.into_iter();
    let Some(first) = responses.next() else {
        return Vec::new();
    };
    let mut results = output::results(first);
    let Some(Value::Object(head)) = results.first_mut() else {
        return results;
    };
    for response in responses {
        for result in output::results(response) {
            let Value::Object(mut result) = result else {
                continue;
            };
            if let Some(Value::Array(mut items)) = result.remove("items") {
                match head.get_mut("items") {
                    Some(Value::Array(all)) => all.append(&mut items),
                    _ => {
                        head.insert("items".to_owned(), Value::Array(items));
                    }
                }
            }
            if let Some(name) = token.map(Token::name)
                && let Some(value) = result.remove(name)
            {
                head.insert(name.to_owned(), value);
            }
        }
    }
    let count = match head.get("items") {
        Some(Value::Array(items)) => Some(items.len()),
        _ => None,
    };
    if let Some(count) = count.filter(|_| head.contains_key("items_count")) {
        head.insert("items_count".to_owned(), count.into());
    }
    results
}

#[cfg(test)]
mod tests {
    use dataforseo_client::catalogue::Catalogue;
    use serde_json::json;

    use super::*;

    fn paging(path: &str, task: Value) -> Option<Paging> {
        let endpoint = Catalogue::embedded().get(path).expect("in the catalogue");
        Paging::of(endpoint, Some(&json!([task])))
    }

    fn page(paging: &Paging, fetched: u64, previous: Option<&Value>, token: Option<&str>) -> Value {
        let previous = previous.and_then(Value::as_object);
        Value::Object(paging.next_task(fetched, previous, token).expect("a page"))
    }

    #[test]
    fn only_a_limit_above_one_page_of_an_endpoint_that_pages_is_paged() {
        let labs = "dataforseo_labs/google/ranked_keywords/live";
        assert!(paging(labs, json!({"target": "a.com", "limit": 2500})).is_some());
        assert!(paging(labs, json!({"target": "a.com", "limit": 1000})).is_none());
        assert!(paging(labs, json!({"target": "a.com"})).is_none());
        let serp = "serp/google/organic/live/advanced";
        assert!(paging(serp, json!({"keyword": "a", "depth": 200, "limit": 5000})).is_none());
    }

    #[test]
    fn pages_go_by_offset_from_the_callers_own() {
        let paging = paging(
            "dataforseo_labs/google/ranked_keywords/live",
            json!({"target": "a.com", "limit": 2500, "offset": 10}),
        )
        .unwrap();

        let first = page(&paging, 0, None, None);
        assert_eq!(
            first,
            json!({"target": "a.com", "limit": 1000, "offset": 10})
        );
        let last = page(&paging, 2000, Some(&first), Some("ignored"));
        assert_eq!(
            last,
            json!({"target": "a.com", "limit": 500, "offset": 2010})
        );
    }

    #[test]
    fn an_offset_token_takes_the_offsets_place_after_the_first_page() {
        let paging = paging(
            "dataforseo_labs/google/keyword_ideas/live",
            json!({"keywords": ["a"], "limit": 1500}),
        )
        .unwrap();
        assert_eq!(paging.token(), Some(Token::Offset));

        let first = page(&paging, 0, None, None);
        let second = page(&paging, 1000, Some(&first), Some("t1"));
        assert_eq!(
            second,
            json!({"keywords": ["a"], "limit": 500, "offset_token": "t1"})
        );
    }

    #[test]
    fn a_search_after_token_goes_on_past_the_offset_ceiling() {
        let paging = paging(
            "backlinks/backlinks/live",
            json!({"target": "a.com", "limit": 3000, "offset": 18000}),
        )
        .unwrap();
        assert_eq!(paging.token(), Some(Token::SearchAfter));

        let first = page(&paging, 0, None, None);
        assert_eq!(first["offset"], 18000);
        // Rows 19,000 to 20,000 are still within the ceiling.
        let second = page(&paging, 1000, Some(&first), Some("s1"));
        assert_eq!(second["offset"], 19000, "{second}");
        assert!(second.get("search_after_token").is_none());
        let third = page(&paging, 2000, Some(&second), Some("s2"));
        assert_eq!(
            third,
            json!({"target": "a.com", "limit": 1000, "offset": 19000, "search_after_token": "s2"})
        );
        assert!(
            paging.next_task(2000, second.as_object(), None).is_none(),
            "no token, no page past the ceiling"
        );
    }
}
