//! `--jq` against the reference jq: each fixture's expected output was produced by
//! jq 1.8.2 (`jq -c <filter> input.json`) and is stored here, one JSON text per output.

use dataforseo_cli::shape::{Shape, ShapeArgs};
use serde_json::Value;

/// A SERP result as `dfs api` prints it: three items, nested and null fields, floats.
const INPUT: &str = r##"[{"keyword":"rust cli","type":"organic","se_domain":"google.com","location_code":2840,"language_code":"en","se_results_count":1250000,"items_count":3,"items":[{"type":"organic","rank_group":1,"rank_absolute":1,"domain":"www.rust-lang.org","title":"Rust Programming Language","url":"https://www.rust-lang.org/","etv":12.5,"rank_changes":{"previous_rank_absolute":2,"is_new":false}},{"type":"featured_snippet","rank_group":1,"rank_absolute":2,"domain":"rust-cli.github.io","title":"Command Line Applications in Rust","url":"https://rust-cli.github.io/book/","etv":7.25,"rank_changes":null},{"type":"organic","rank_group":2,"rank_absolute":3,"domain":"github.com","title":"clap-rs/clap: A full featured CLI parser","url":"https://github.com/clap-rs/clap","etv":3,"rank_changes":{"previous_rank_absolute":null,"is_new":true}}]}]"##;

/// Each filter and jq's outputs for [`INPUT`].
const FIXTURES: &[(&str, &[&str])] = &[
    (
        r##"."##,
        &[
            r##"[{"keyword":"rust cli","type":"organic","se_domain":"google.com","location_code":2840,"language_code":"en","se_results_count":1250000,"items_count":3,"items":[{"type":"organic","rank_group":1,"rank_absolute":1,"domain":"www.rust-lang.org","title":"Rust Programming Language","url":"https://www.rust-lang.org/","etv":12.5,"rank_changes":{"previous_rank_absolute":2,"is_new":false}},{"type":"featured_snippet","rank_group":1,"rank_absolute":2,"domain":"rust-cli.github.io","title":"Command Line Applications in Rust","url":"https://rust-cli.github.io/book/","etv":7.25,"rank_changes":null},{"type":"organic","rank_group":2,"rank_absolute":3,"domain":"github.com","title":"clap-rs/clap: A full featured CLI parser","url":"https://github.com/clap-rs/clap","etv":3,"rank_changes":{"previous_rank_absolute":null,"is_new":true}}]}]"##,
        ],
    ),
    (r##"length"##, &[r##"1"##]),
    (r##".[0].items | length"##, &[r##"3"##]),
    (
        r##"[.[].items[] | .url]"##,
        &[
            r##"["https://www.rust-lang.org/","https://rust-cli.github.io/book/","https://github.com/clap-rs/clap"]"##,
        ],
    ),
    (
        r##".[0].items[] | select(.rank_absolute > 1) | .domain"##,
        &[r##""rust-cli.github.io""##, r##""github.com""##],
    ),
    (
        r##".[0].items | map({url, rank: .rank_absolute})"##,
        &[
            r##"[{"url":"https://www.rust-lang.org/","rank":1},{"url":"https://rust-cli.github.io/book/","rank":2},{"url":"https://github.com/clap-rs/clap","rank":3}]"##,
        ],
    ),
    (
        r##"[.[0].items[].type] | unique"##,
        &[r##"["featured_snippet","organic"]"##],
    ),
    (
        r##".[0] | keys"##,
        &[
            r##"["items","items_count","keyword","language_code","location_code","se_domain","se_results_count","type"]"##,
        ],
    ),
    (
        r##".[0].items | sort_by(-.rank_absolute) | first | .url"##,
        &[r##""https://github.com/clap-rs/clap""##],
    ),
    (
        r##".[0].items | group_by(.type) | map({type: .[0].type, count: length})"##,
        &[r##"[{"type":"featured_snippet","count":1},{"type":"organic","count":2}]"##],
    ),
    (
        r##".[0].items[] | [.rank_absolute, .url] | @csv"##,
        &[
            r##""1,\"https://www.rust-lang.org/\"""##,
            r##""2,\"https://rust-cli.github.io/book/\"""##,
            r##""3,\"https://github.com/clap-rs/clap\"""##,
        ],
    ),
    (r##".[0].missing // "default""##, &[r##""default""##]),
    (
        r##"[.[0].items[] | .rank_changes.previous_rank_absolute]"##,
        &[r##"[2,null,null]"##],
    ),
    (r##".[0].items | map(.etv) | add"##, &[r##"22.75"##]),
    (
        r##".[0].items | map(.etv) | add / length"##,
        &[r##"7.583333333333333"##],
    ),
    (
        r##".[0].items[0].title | ascii_downcase | test("rust")"##,
        &[r##"true"##],
    ),
    (r##"[limit(2; .[0].items[])] | length"##, &[r##"2"##]),
    (
        r##".[0].items | to_entries | map(.key)"##,
        &[r##"[0,1,2]"##],
    ),
    (r##".[0].keyword | split(" ")"##, &[r##"["rust","cli"]"##]),
    (
        r##".[0].items | min_by(.rank_absolute) | .domain"##,
        &[r##""www.rust-lang.org""##],
    ),
    (r##"[paths(type == "number")] | length"##, &[r##"13"##]),
    (
        r##".[0].items | map(.rank_absolute * 2)"##,
        &[r##"[2,4,6]"##],
    ),
    (r##".[0].se_results_count | tostring"##, &[r##""1250000""##]),
    (
        r##".[0].items | any(.domain == "github.com")"##,
        &[r##"true"##],
    ),
    (r##"[.[0].items[] | .title | length] | max"##, &[r##"40"##]),
    (
        r##".[0] | del(.items) | keys_unsorted"##,
        &[
            r##"["keyword","type","se_domain","location_code","language_code","se_results_count","items_count"]"##,
        ],
    ),
    (
        r##".[0].items | map(select(.url | contains("rust"))) | length"##,
        &[r##"2"##],
    ),
    (r##"{a: 1} + {b: 2}"##, &[r##"{"a":1,"b":2}"##]),
    (
        r##"reduce .[0].items[] as $i (0; . + $i.rank_absolute)"##,
        &[r##"6"##],
    ),
    (
        r##".[0].items | first(.[] | select(.type == "organic")) | .rank_absolute"##,
        &[r##"1"##],
    ),
    (
        r##".[0].items | map(.etv / 2)"##,
        &[r##"[6.25,3.625,1.5]"##],
    ),
    (
        r##".[0].items[] | .title | ascii_upcase"##,
        &[
            r##""RUST PROGRAMMING LANGUAGE""##,
            r##""COMMAND LINE APPLICATIONS IN RUST""##,
            r##""CLAP-RS/CLAP: A FULL FEATURED CLI PARSER""##,
        ],
    ),
    (
        r##"[.[0].items[] | select(.rank_changes.is_new == true) | .domain]"##,
        &[r##"["github.com"]"##],
    ),
    (
        r##".[0].items | map(.url | sub("https://"; ""))"##,
        &[r##"["www.rust-lang.org/","rust-cli.github.io/book/","github.com/clap-rs/clap"]"##],
    ),
    (
        r##".[0] | with_entries(select(.value | type == "string"))"##,
        &[
            r##"{"keyword":"rust cli","type":"organic","se_domain":"google.com","language_code":"en"}"##,
        ],
    ),
    (r##".[0].items | map(has("etv")) | all"##, &[r##"true"##]),
    (
        r##".[0].items[] | [.rank_absolute, .domain, .etv] | @tsv"##,
        &[
            r##""1\twww.rust-lang.org\t12.5""##,
            r##""2\trust-cli.github.io\t7.25""##,
            r##""3\tgithub.com\t3""##,
        ],
    ),
    (
        r##"[.[0].keyword, null, true, 2.5, "say \"hi\""] | @csv"##,
        &[r##""\"rust cli\",,true,2.5,\"say \"\"hi\"\"\"""##],
    ),
    (
        r##"["a\tb\\c\nd", 1, null] | @tsv"##,
        &[r##""a\\tb\\\\c\\nd\t1\t""##],
    ),
    (
        r##".[0].items | map(.domain | @base64)"##,
        &[r##"["d3d3LnJ1c3QtbGFuZy5vcmc=","cnVzdC1jbGkuZ2l0aHViLmlv","Z2l0aHViLmNvbQ=="]"##],
    ),
    (
        r##".[0].items[0].url | @uri"##,
        &[r##""https%3A%2F%2Fwww.rust-lang.org%2F""##],
    ),
];

#[test]
fn every_fixture_gives_the_reference_jq_output() {
    let input: Value = serde_json::from_str(INPUT).unwrap();
    for (filter, expected) in FIXTURES {
        let shape = Shape::new(&ShapeArgs {
            fields: Vec::new(),
            jq: Some((*filter).to_owned()),
        })
        .unwrap_or_else(|failure| panic!("{filter}: {failure}"));
        let expected: Vec<Value> = expected
            .iter()
            .map(|text| serde_json::from_str(text).unwrap())
            .collect();

        let outputs = shape
            .apply(input.clone())
            .unwrap_or_else(|failure| panic!("{filter}: {failure}"));

        assert_eq!(outputs, expected, "{filter}");
    }
}
