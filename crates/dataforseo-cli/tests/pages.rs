//! Automatic pagination: a call that asks for more rows than one page is sent page by page,
//! by offset and then by continuation token, under the cost cap, and its rows are printed
//! as one result.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const RANKED: &str = "dataforseo_labs/google/ranked_keywords/live";
const IDEAS: &str = "dataforseo_labs/google/keyword_ideas/live";
const BACKLINKS: &str = "backlinks/backlinks/live";
const SERP: &str = "serp/google/organic/live/advanced";

fn body_of(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("the body is JSON")
}

/// An endpoint holding `total` rows, each page costing `cost` USD. With a `token`, each
/// result carries a continuation token of that name, which names where the next page
/// starts, and a request that carries one starts there.
struct Rows {
    total: u64,
    cost: f64,
    token: Option<&'static str>,
}

impl Respond for Rows {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let task = &body_of(request)[0];
        let limit = task["limit"].as_u64().unwrap_or(100);
        let offset = match self.token.and_then(|name| task[name].as_str()) {
            Some(token) => token.trim_start_matches("from-").parse().unwrap(),
            None => task["offset"].as_u64().unwrap_or(0),
        };
        let end = (offset + limit).min(self.total);
        let items: Vec<Value> = (offset..end).map(|n| json!({"n": n})).collect();
        let mut result = json!({
            "total_count": self.total,
            "items_count": items.len(),
            "offset": offset,
            "items": items,
        });
        if let Some(name) = self.token {
            result[name] = format!("from-{end}").into();
        }
        ok(json!({
            "status_code": 20000,
            "status_message": "Ok.",
            "tasks": [{
                "id": "page",
                "status_code": 20000,
                "status_message": "Ok.",
                "cost": self.cost,
                "result": [result],
            }],
        }))
    }
}

/// A server whose `endpoint` holds `rows`.
fn server(endpoint: &str, rows: Rows) -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/v3/{endpoint}")))
            .respond_with(rows)
            .mount(&server)
            .await;
        server
    })
}

/// The task of each request `server` received, in order.
fn pages(server: &MockServer) -> Vec<Value> {
    requests(server)
        .iter()
        .map(|request| body_of(request)[0].clone())
        .collect()
}

/// The `n` of each NDJSON row.
fn numbers(stdout: &str) -> Vec<u64> {
    stdout
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["n"]
                .as_u64()
                .unwrap()
        })
        .collect()
}

#[test]
fn a_limit_above_one_page_is_fetched_by_offset_and_printed_as_one_result() {
    let server = server(
        RANKED,
        Rows {
            total: 2500,
            cost: 0.01,
            token: None,
        },
    );

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        RANKED,
        "target=example.com",
        "limit=2500",
        "--format",
        "ndjson",
        "--verbose",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let pages = pages(&server);
    let asked: Vec<(u64, u64)> = pages
        .iter()
        .map(|task| {
            (
                task["limit"].as_u64().unwrap(),
                task["offset"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(asked, [(1000, 0), (1000, 1000), (500, 2000)]);
    assert!(pages.iter().all(|task| task["target"] == "example.com"));
    assert_eq!(numbers(&ran.stdout), (0..2500).collect::<Vec<_>>());
    assert!(
        requests(&server)
            .iter()
            .all(|request| request.url.path() == format!("/v3/{RANKED}")),
        "pages ask for the complete response, which reports its cost"
    );
    assert!(ran.stderr.contains("3 pages"), "{}", ran.stderr);
    assert!(ran.stderr.contains("0.03 USD"), "{}", ran.stderr);
}

#[test]
fn the_pages_make_one_result_whose_items_are_every_rows() {
    let server = server(
        RANKED,
        Rows {
            total: 1500,
            cost: 0.01,
            token: None,
        },
    );

    let ran = Dfs::signed_in_at(&server).run(&["api", RANKED, "target=example.com", "limit=1500"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let results = ran.json();
    let results = results.as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["items_count"], 1500);
    assert_eq!(results[0]["items"].as_array().unwrap().len(), 1500);
}

#[test]
fn past_the_offset_ceiling_the_search_after_token_carries_on() {
    let server = server(
        BACKLINKS,
        Rows {
            total: 30_000,
            cost: 0.0,
            token: Some("search_after_token"),
        },
    );

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        BACKLINKS,
        "target=example.com",
        "offset=18000",
        "limit=3000",
        "--format",
        "ndjson",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let pages = pages(&server);
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0]["offset"], 18000);
    assert_eq!(pages[1]["offset"], 19000);
    assert!(pages[1].get("search_after_token").is_none());
    let mut expected = pages[1].clone();
    expected["search_after_token"] = "from-20000".into();
    assert_eq!(pages[2], expected, "the same parameters, and the token");
    assert_eq!(numbers(&ran.stdout), (18_000..21_000).collect::<Vec<_>>());
}

#[test]
fn an_offset_token_is_carried_by_the_follow_up_requests() {
    let server = server(
        IDEAS,
        Rows {
            total: 5000,
            cost: 0.0,
            token: Some("offset_token"),
        },
    );

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        IDEAS,
        "keywords=rust",
        "limit=2500",
        "--format",
        "ndjson",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let pages = pages(&server);
    assert_eq!(pages.len(), 3);
    assert!(pages[0].get("offset_token").is_none());
    assert_eq!(pages[1]["offset_token"], "from-1000");
    assert_eq!(pages[2]["offset_token"], "from-2000");
    assert_eq!(pages[2]["limit"], 500);
    assert_eq!(numbers(&ran.stdout), (0..2500).collect::<Vec<_>>());
}

#[test]
fn paging_stops_when_a_page_holds_fewer_rows_than_asked_for() {
    let server = server(
        RANKED,
        Rows {
            total: 1200,
            cost: 0.0,
            token: None,
        },
    );

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        RANKED,
        "target=example.com",
        "limit=5000",
        "--format",
        "ndjson",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(pages(&server).len(), 2);
    assert_eq!(ran.stdout.lines().count(), 1200);
}

#[test]
fn the_cost_cap_stops_the_paging_and_the_completed_pages_are_printed() {
    let rows = || Rows {
        total: 5000,
        cost: 0.1,
        token: None,
    };

    // The second page brings the cost to 0.2, past the cap.
    let api = server(RANKED, rows());
    let ran = Dfs::signed_in_at(&api).run(&[
        "api",
        RANKED,
        "target=example.com",
        "limit=5000",
        "--max-cost",
        "0.15",
        "--format",
        "ndjson",
    ]);
    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(pages(&api).len(), 2);
    assert_eq!(ran.stdout.lines().count(), 2000);
    let error = ran.last_error();
    assert_eq!(error["kind"], "cost_cap", "{error}");
    assert!(
        error["hint"].as_str().unwrap().contains("offset=2000"),
        "{error}"
    );

    // A cap of 0 lets the first page go alone.
    let api = server(RANKED, rows());
    let ran = Dfs::signed_in_at(&api).run(&[
        "api",
        RANKED,
        "target=example.com",
        "limit=5000",
        "--max-cost",
        "0",
        "--format",
        "ndjson",
    ]);
    assert_eq!(ran.code, 7, "{}", ran.stderr);
    assert_eq!(pages(&api).len(), 1);
    assert_eq!(ran.stdout.lines().count(), 1000);
}

#[test]
fn a_page_that_fails_after_the_first_keeps_the_rows_before_it() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/v3/{RANKED}")))
            .respond_with(Rows {
                total: 5000,
                cost: 0.0,
                token: None,
            })
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ok(json!({
                "status_code": 20000,
                "status_message": "Ok.",
                "tasks": [{
                    "id": "page",
                    "status_code": 40501,
                    "status_message": "Invalid Field: 'offset'.",
                    "result": null,
                }],
            })))
            .mount(&server)
            .await;
        server
    });

    let ran = Dfs::signed_in_at(&server).run(&[
        "api",
        RANKED,
        "target=example.com",
        "limit=3000",
        "--format",
        "ndjson",
    ]);

    assert_eq!(ran.code, 4, "{}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), 1000);
    assert_eq!(ran.last_error()["api_code"], 40501);
}

#[test]
fn serp_depth_is_sent_as_given_in_one_request() {
    let server = block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(json!({
                "status_code": 20000,
                "status_message": "Ok.",
                "tasks": [{
                    "id": "serp",
                    "status_code": 20000,
                    "status_message": "Ok.",
                    "result": [{"items": [{"rank_absolute": 1}]}],
                }],
            })))
            .mount(&server)
            .await;
        server
    });

    let ran = Dfs::signed_in_at(&server).run(&["api", SERP, "keyword=rust", "depth=200"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let pages = pages(&server);
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0]["depth"], 200);
}
