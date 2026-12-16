//! `dfs serp maps` and `dfs serp news`: Google Maps places and Google News articles as
//! compact rows, with the same flags, output and geo rule as `serp organic`.

mod support;

use serde_json::{Value, json};
use support::{Dfs, block_on, ok, requests};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer};

const MAPS_PATH: &str = "/v3/serp/google/maps/live/advanced";
const NEWS_PATH: &str = "/v3/serp/google/news/live/advanced";

/// A complete response with one task whose one result holds `items`.
fn answer(items: Value) -> Value {
    json!({
        "status_code": 20000,
        "status_message": "Ok.",
        "tasks": [{
            "id": "task",
            "status_code": 20000,
            "status_message": "Ok.",
            "cost": 0.002,
            "result": [{"keyword": "x", "items": items}],
        }],
    })
}

/// Two places: one with every field, one with no rating, website or phone.
fn places() -> Value {
    answer(json!([
        {
            "type": "maps_search",
            "rank_group": 1,
            "rank_absolute": 1,
            "domain": "bluebottlecoffee.com",
            "title": "Blue Bottle Coffee",
            "url": "https://bluebottlecoffee.com/",
            "rating": {"rating_type": "Max5", "value": 4.5, "votes_count": 1234, "rating_max": null},
            "address": "1 Ferry Building, San Francisco, CA 94111",
            "phone": "+1 510-653-3394",
            "category": "Coffee shop",
            "place_id": "ChIJ-blue",
        },
        {
            "type": "maps_search",
            "rank_group": 2,
            "rank_absolute": 2,
            "title": "Corner Cart",
            "rating": null,
            "address": "Market St, San Francisco, CA",
            "category": "Coffee stand",
        },
    ]))
}

/// One article.
fn articles() -> Value {
    answer(json!([{
        "type": "news_search",
        "rank_group": 1,
        "rank_absolute": 1,
        "domain": "www.theverge.com",
        "title": "Rust ships a new edition",
        "url": "https://www.theverge.com/rust",
        "source": "The Verge",
        "snippet": "The language gets faster builds.",
        "time_published": "2 hours ago",
        "timestamp": "2026-12-15 10:00:00 +00:00",
    }]))
}

fn api() -> MockServer {
    block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(MAPS_PATH))
            .respond_with(ok(places()))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(NEWS_PATH))
            .respond_with(ok(articles()))
            .mount(&server)
            .await;
        server
    })
}

/// `dfs serp <command> x --location 2840 --language en` and `extra`.
fn search(dfs: &Dfs, command: &str, extra: &[&str]) -> support::Ran {
    let mut arguments = vec![
        "serp",
        command,
        "x",
        "--location",
        "2840",
        "--language",
        "en",
    ];
    arguments.extend_from_slice(extra);
    dfs.run(&arguments)
}

/// The rows of [`places`] as `dfs serp maps` prints them in JSON.
const PLACES_JSON: &str = concat!(
    r#"[{"rank":1,"title":"Blue Bottle Coffee","rating":4.5,"reviews":1234,"#,
    r#""address":"1 Ferry Building, San Francisco, CA 94111","category":"Coffee shop","#,
    r#""website":"https://bluebottlecoffee.com/","phone":"+1 510-653-3394"},"#,
    r#"{"rank":2,"title":"Corner Cart","rating":null,"reviews":null,"#,
    r#""address":"Market St, San Francisco, CA","category":"Coffee stand","website":null,"#,
    r#""phone":null}]"#,
    "\n"
);

/// The rows of [`articles`] as `dfs serp news` prints them in JSON.
const ARTICLES_JSON: &str = concat!(
    r#"[{"rank":1,"title":"Rust ships a new edition","source":"The Verge","#,
    r#""domain":"www.theverge.com","url":"https://www.theverge.com/rust","#,
    r#""published":"2026-12-15 10:00:00 +00:00","snippet":"The language gets faster builds."}]"#,
    "\n"
);

/// The rows of [`places`] as a table: `-` where a place has no value.
const PLACES_TABLE: &str = concat!(
    "rank  title               rating  reviews  address                                    category      website                        phone\n",
    "1     Blue Bottle Coffee  4.5     1234     1 Ferry Building, San Francisco, CA 94111  Coffee shop   https://bluebottlecoffee.com/  +1 510-653-3394\n",
    "2     Corner Cart         -       -        Market St, San Francisco, CA               Coffee stand  -                              -\n",
);

/// The rows of [`articles`] as a table.
const ARTICLES_TABLE: &str = concat!(
    "rank  title                     source     domain            url                            published                   snippet\n",
    "1     Rust ships a new edition  The Verge  www.theverge.com  https://www.theverge.com/rust  2026-12-15 10:00:00 +00:00  The language gets faster builds.\n",
);

#[test]
fn maps_prints_places_with_one_fixed_key_set() {
    let server = api();

    let ran = search(&Dfs::signed_in_at(&server), "maps", &[]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, PLACES_JSON);
    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), MAPS_PATH);
}

#[test]
fn news_prints_articles_with_one_fixed_key_set() {
    let server = api();

    let ran = search(&Dfs::signed_in_at(&server), "news", &[]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, ARTICLES_JSON);
    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), NEWS_PATH);
}

#[test]
fn a_terminal_gets_a_table_of_each() {
    let server = api();

    let maps = search(&Dfs::signed_in_at(&server).on_terminal(), "maps", &[]);
    assert_eq!(maps.stdout, PLACES_TABLE);

    let news = search(&Dfs::signed_in_at(&server).on_terminal(), "news", &[]);
    assert_eq!(news.stdout, ARTICLES_TABLE);
}

#[test]
fn full_prints_the_complete_result_of_each() {
    let server = api();
    let dfs = Dfs::signed_in_at(&server);

    let maps = search(&dfs, "maps", &["--full"]);
    assert_eq!(maps.json(), places()["tasks"][0]["result"]);

    let news = search(&dfs, "news", &["--full"]);
    assert_eq!(news.json(), articles()["tasks"][0]["result"]);
}

#[test]
fn news_as_csv_has_a_header_row_and_data_rows() {
    let server = api();

    let ran = search(&Dfs::signed_in_at(&server), "news", &["--format", "csv"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(lines[0], "rank,title,source,domain,url,published,snippet");
    assert_eq!(lines.len(), 2);
}

#[test]
fn depth_and_device_are_sent_as_given() {
    let maps = Dfs::new().run(&[
        "serp",
        "maps",
        "x",
        "--location",
        "2840",
        "--language",
        "en",
        "--depth",
        "20",
        "--device",
        "mobile",
        "--dry-run",
    ]);
    assert_eq!(maps.code, 0, "{}", maps.stderr);
    assert_eq!(
        maps.json()["body"],
        json!([{"keyword": "x", "location_code": 2840, "language_code": "en", "depth": 20, "device": "mobile"}])
    );

    let news = Dfs::new().run(&["serp", "news", "x", "--device", "mobile"]);
    assert_eq!(news.code, 2, "news takes no device: {}", news.stderr);
}

#[test]
fn each_help_shows_examples() {
    for command in ["maps", "news"] {
        let ran = Dfs::new().run(&["serp", command, "--help"]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let examples = ran
            .stdout
            .lines()
            .skip_while(|line| !line.starts_with("Examples:"))
            .filter(|line| {
                line.trim_start()
                    .starts_with(&format!("dfs serp {command}"))
            })
            .count();
        assert!(examples >= 2, "{}", ran.stdout);
    }
}

#[test]
fn describe_and_search_know_both() {
    for (command, field) in [("maps", "rating"), ("news", "published")] {
        let described = Dfs::new().run_ok(&["describe", "serp", command]).json();
        assert_eq!(described["command"], format!("serp {command}"));
        let fields: Vec<&str> = described["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field["name"].as_str().unwrap())
            .collect();
        assert!(fields.contains(&field), "{fields:?}");

        let found = Dfs::new().run_ok(&["search", command]).json();
        assert!(
            found
                .as_array()
                .unwrap()
                .iter()
                .any(|result| result["command"] == format!("dfs serp {command}")),
            "{found}"
        );
    }
}

#[test]
fn the_geo_rule_holds_for_both() {
    for command in ["maps", "news"] {
        let server = api();
        let dfs = Dfs::signed_in_at(&server);

        let missing = dfs.run(&["serp", command, "x"]);
        assert_eq!(missing.code, 2, "{}", missing.stderr);
        assert!(requests(&server).is_empty());

        dfs.run_ok(&["config", "set", "default-location", "2840"]);
        dfs.run_ok(&["config", "set", "default-language", "en"]);
        let defaulted = dfs.run(&["serp", command, "x"]);
        assert_eq!(defaulted.code, 0, "{}", defaulted.stderr);
        let body: Value = serde_json::from_slice(&requests(&server)[0].body).unwrap();
        assert_eq!(body[0]["location_code"], 2840);
        assert_eq!(body[0]["language_code"], "en");
    }
}
