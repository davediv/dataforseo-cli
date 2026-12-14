//! Checks the catalogue built into the crate: that it holds the whole pinned
//! specification plus the overlay, and that the lookups later commands rely
//! on work. Nothing here touches the network.

use std::collections::BTreeMap;

use dataforseo_client::Method;
use dataforseo_client::catalogue::{
    Catalogue, CatalogueError, Endpoint, Kind, ParameterLocation, ParameterType, family_name,
};

/// The commit of DataForSEO's specification the catalogue is pinned to.
const PINNED_COMMIT: &str = "f80d358027ae9a427b6c16c31d23e1ac1d6d1956";

/// The operations of the specification at the pinned commit, by family.
const FAMILIES: &[(&str, usize)] = &[
    ("SERP", 175),
    ("Keywords Data", 70),
    ("AI Optimization", 54),
    ("Business Data", 53),
    ("DataForSEO Labs", 48),
    ("App Data", 42),
    ("Merchant", 38),
    ("OnPage", 31),
    ("Backlinks", 24),
    ("Domain Analytics", 14),
    ("Content Analysis", 11),
    ("Appendix", 4),
];

/// The documented endpoints the specification lacks, which the overlay adds.
const OVERLAY_PATHS: &[&str] = &[
    "serp/google/web_mode/task_post",
    "serp/google/web_mode/tasks_ready",
    "serp/google/web_mode/task_get/regular/{id}",
    "serp/google/web_mode/task_get/advanced/{id}",
    "serp/google/web_mode/task_get/html/{id}",
    "serp/google/web_mode/live/regular",
    "serp/google/web_mode/live/advanced",
    "serp/google/web_mode/live/html",
    "appendix/goto_url_converter",
    "ai_optimization/id_list",
];

/// Every HTML element the specification's descriptions use, and the common
/// ones besides. A description must not contain a tag of any of them.
const HTML_ELEMENTS: &[&str] = &[
    "a",
    "b",
    "blockquote",
    "br",
    "code",
    "div",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "li",
    "ol",
    "p",
    "pre",
    "s",
    "small",
    "span",
    "strong",
    "sub",
    "sup",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "tr",
    "u",
    "ul",
];

fn catalogue() -> &'static Catalogue {
    Catalogue::embedded()
}

fn endpoint(path: &str) -> &'static Endpoint {
    catalogue()
        .get(path)
        .unwrap_or_else(|| panic!("{path} should be in the catalogue"))
}

fn paths(endpoints: &[&Endpoint]) -> Vec<&'static str> {
    endpoints
        .iter()
        .map(|endpoint| self::endpoint(endpoint.path()).path())
        .collect()
}

/// The first HTML tag in `text`, if it has one: `<` or `</`, an element name,
/// then the end of the tag or of the name.
fn html_tag(text: &str) -> Option<&str> {
    text.match_indices('<').find_map(|(start, _)| {
        let rest = &text[start + 1..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        let name_end = rest
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(name_end);
        let closes = after.starts_with(['>', '/', ' ', '\n']);
        let known = HTML_ELEMENTS.contains(&name.to_ascii_lowercase().as_str());
        (known && closes).then(|| &text[start..(start + 24).min(text.len())])
    })
}

#[test]
fn it_holds_every_operation_of_the_pinned_specification() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for endpoint in catalogue().endpoints() {
        if !endpoint.is_overlay() {
            *counts.entry(family_name(endpoint.family())).or_default() += 1;
        }
    }

    let expected: BTreeMap<&str, usize> = FAMILIES.iter().copied().collect();
    assert_eq!(counts, expected);
    assert_eq!(counts.values().sum::<usize>(), 564);
}

#[test]
fn the_overlay_adds_the_documented_endpoints_the_specification_lacks() {
    for path in OVERLAY_PATHS {
        let endpoint = endpoint(path);
        assert_eq!(endpoint.path(), *path);
        assert!(endpoint.is_overlay(), "{path} should come from the overlay");
        assert!(
            !endpoint.description().is_empty(),
            "{path} should be described"
        );
    }

    let overlay = catalogue()
        .endpoints()
        .iter()
        .filter(|endpoint| endpoint.is_overlay())
        .count();
    assert_eq!(overlay, OVERLAY_PATHS.len());
    assert_eq!(catalogue().endpoints().len(), 564 + OVERLAY_PATHS.len());
}

#[test]
fn the_overlay_endpoints_have_their_methods_kinds_and_parameters() {
    let post = endpoint("serp/google/web_mode/task_post");
    assert_eq!((post.method(), post.kind()), (Method::Post, Kind::TaskPost));
    for name in [
        "keyword",
        "location_code",
        "language_code",
        "depth",
        "tag",
        "postback_url",
    ] {
        assert!(
            post.parameter(name).is_some(),
            "task_post should take {name}"
        );
    }

    let ready = endpoint("serp/google/web_mode/tasks_ready");
    assert_eq!(
        (ready.method(), ready.kind()),
        (Method::Get, Kind::Readiness)
    );

    let result = endpoint("serp/google/web_mode/task_get/advanced/{id}");
    assert_eq!(
        (result.method(), result.kind()),
        (Method::Get, Kind::TaskResult)
    );
    assert_eq!(
        result.parameter("id").unwrap().location,
        ParameterLocation::Path
    );

    let live = endpoint("serp/google/web_mode/live/advanced");
    assert_eq!((live.method(), live.kind()), (Method::Post, Kind::Live));
    assert!(live.parameter("resolve_goto_urls").is_some());

    let converter = endpoint("appendix/goto_url_converter");
    assert_eq!(
        (converter.method(), converter.kind()),
        (Method::Post, Kind::Other)
    );
    let urls = converter.parameter("goto_urls").unwrap();
    assert_eq!(
        (urls.value_type, urls.items),
        (ParameterType::Array, Some(ParameterType::String))
    );

    let ids = endpoint("ai_optimization/id_list");
    assert_eq!((ids.method(), ids.kind()), (Method::Post, Kind::Other));
    assert_eq!(ids.parameters(), endpoint("serp/id_list").parameters());
}

#[test]
fn every_endpoint_has_a_path_a_method_a_family_and_a_kind() {
    let known_families: Vec<&str> = FAMILIES.iter().map(|(name, _)| *name).collect();

    for endpoint in catalogue().endpoints() {
        let path = endpoint.path();
        assert!(!path.is_empty());
        assert!(!path.starts_with('/') && !path.ends_with('/'), "{path}");
        assert!(!path.starts_with("v3/"), "{path}");
        assert!(path.split('/').all(|segment| !segment.is_empty()), "{path}");
        assert!(matches!(endpoint.method(), Method::Get | Method::Post));
        assert!(
            known_families.contains(&family_name(endpoint.family())),
            "{path}"
        );
        assert!(!endpoint.kind().as_str().is_empty());
    }
}

#[test]
fn endpoints_are_sorted_by_path_and_listed_once() {
    let paths: Vec<&str> = catalogue().endpoints().iter().map(Endpoint::path).collect();

    assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn every_parameter_has_a_name_and_a_type() {
    for endpoint in catalogue().endpoints() {
        let path = endpoint.path();
        for parameter in endpoint.parameters() {
            assert!(!parameter.name.is_empty(), "{path}");
            assert!(!parameter.value_type.as_str().is_empty(), "{path}");
            if parameter.items.is_some() {
                assert_eq!(parameter.value_type, ParameterType::Array, "{path}");
            }
            let twice = endpoint
                .parameters()
                .iter()
                .filter(|other| other.name == parameter.name)
                .count();
            assert_eq!(twice, 1, "{path} lists {} twice", parameter.name);
        }
    }
}

#[test]
fn every_path_parameter_is_in_the_path_and_the_other_way_round() {
    for endpoint in catalogue().endpoints() {
        let path = endpoint.path();
        let in_path: Vec<&str> = path
            .split('/')
            .filter_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'))
            .collect();
        let declared: Vec<&str> = endpoint
            .parameters()
            .iter()
            .filter(|parameter| parameter.location == ParameterLocation::Path)
            .map(|parameter| parameter.name.as_str())
            .collect();

        assert_eq!(in_path, declared, "{path}");
        if endpoint.method() == Method::Get {
            let in_body = endpoint
                .parameters()
                .iter()
                .any(|parameter| parameter.location == ParameterLocation::Body);
            assert!(!in_body, "{path} is a GET with a body parameter");
        }
    }
}

#[test]
fn no_description_contains_an_html_tag() {
    for endpoint in catalogue().endpoints() {
        let path = endpoint.path();
        assert_eq!(html_tag(endpoint.description()), None, "{path}");
        for parameter in endpoint.parameters() {
            assert_eq!(
                html_tag(&parameter.description),
                None,
                "{path} {}",
                parameter.name
            );
            assert!(
                !parameter.description.contains("&nbsp;"),
                "{path} {}",
                parameter.name
            );
        }
    }

    // The check itself sees a tag when there is one.
    assert_eq!(html_tag("up to <code>700</code>"), Some("<code>700</code>"));
    assert_eq!(html_tag("line<br/>break"), Some("<br/>break"));
    assert_eq!(
        html_tag(r#"a <a href="x">link</a>"#),
        Some(r#"<a href="x">link</a>"#)
    );
    assert_eq!(
        html_tag(r#"["cpc","<",0.5] and <>, <= or <your value>"#),
        None
    );
}

#[test]
fn descriptions_are_plain_text_with_one_line_per_paragraph() {
    let live = endpoint("serp/google/organic/live/advanced");
    let depth = &live.parameter("depth").unwrap().description;

    assert!(
        live.description()
            .starts_with("Live SERP provides real-time data")
    );
    assert!(depth.starts_with("parsing depth\noptional field\nnumber of results in SERP\n"));
    assert!(depth.contains("default value: 10\n"));
    // A link keeps its words and loses its address.
    assert!(depth.contains("The cost can be calculated on the Pricing page."));
    assert!(!depth.contains("https://dataforseo.com/pricing"));
}

#[test]
fn an_endpoint_lists_its_parameters_in_the_order_of_the_specification() {
    let live = endpoint("serp/google/organic/live/advanced");
    let names: Vec<&str> = live
        .parameters()
        .iter()
        .take(4)
        .map(|parameter| parameter.name.as_str())
        .collect();

    assert_eq!(
        names,
        ["keyword", "location_code", "language_code", "depth"]
    );
    assert_eq!(live.method(), Method::Post);
    assert_eq!(live.family(), "serp");
    assert_eq!(live.kind(), Kind::Live);
    assert_eq!(
        live.parameter("keyword").unwrap().value_type,
        ParameterType::String
    );
    assert_eq!(
        live.parameter("location_code").unwrap().value_type,
        ParameterType::Integer
    );
    assert_eq!(
        live.parameter("calculate_rectangles").unwrap().value_type,
        ParameterType::Boolean
    );
    let remove = live.parameter("remove_from_url").unwrap();
    assert_eq!(
        (remove.value_type, remove.items),
        (ParameterType::Array, Some(ParameterType::String))
    );
    assert!(live.parameter("no_such_parameter").is_none());
}

#[test]
fn a_path_is_found_however_it_is_written() {
    let expected = endpoint("serp/google/organic/live/advanced");

    for path in [
        "/serp/google/organic/live/advanced",
        "v3/serp/google/organic/live/advanced",
        "/v3/serp/google/organic/live/advanced/",
    ] {
        assert_eq!(catalogue().get(path), Some(expected), "{path}");
    }
    assert_eq!(catalogue().get("serp/google/organic/live"), None);
    assert_eq!(
        catalogue().get("serp/google/organic/live/advanced/extra"),
        None
    );
    assert_eq!(catalogue().get("serp/not/a/real/path"), None);
    assert_eq!(catalogue().get(""), None);
}

#[test]
fn a_concrete_path_resolves_to_its_template() {
    let id = "11081545-3399-0066-0000-17b3a7d2d1f6";
    let resolved = catalogue()
        .resolve(&format!("serp/google/organic/task_get/advanced/{id}"))
        .expect("a task result path should resolve");

    assert_eq!(
        resolved.endpoint.path(),
        "serp/google/organic/task_get/advanced/{id}"
    );
    assert_eq!(resolved.endpoint.kind(), Kind::TaskResult);
    assert_eq!(resolved.path_parameters, [("id", id.to_owned())]);

    // The template itself is a path of the catalogue, with nothing filled in.
    let template = catalogue()
        .resolve("/v3/serp/google/organic/task_get/advanced/{id}")
        .unwrap();
    assert_eq!(template.endpoint, resolved.endpoint);
    assert!(template.path_parameters.is_empty());

    let country = catalogue().resolve("serp/google/locations/us").unwrap();
    assert_eq!(country.endpoint.path(), "serp/google/locations/{country}");
    assert_eq!(country.path_parameters, [("country", "us".to_owned())]);
    // Without the country it is another endpoint, found exactly.
    assert_eq!(
        endpoint("serp/google/locations").path(),
        "serp/google/locations"
    );

    assert_eq!(
        catalogue().get("serp/google/organic/task_get/advanced"),
        None
    );
    assert_eq!(
        catalogue().get("serp/google/organic/task_get/unknown/abc"),
        None
    );
}

#[test]
fn a_task_post_endpoint_has_its_readiness_and_result_siblings() {
    let post = endpoint("serp/google/organic/task_post");
    let readiness = catalogue().readiness_of(post).expect("a readiness sibling");

    assert_eq!(post.kind(), Kind::TaskPost);
    assert_eq!(readiness.path(), "serp/google/organic/tasks_ready");
    assert_eq!(readiness.kind(), Kind::Readiness);
    assert_eq!(
        paths(&catalogue().results_of(post)),
        [
            "serp/google/organic/task_get/advanced/{id}",
            "serp/google/organic/task_get/html/{id}",
            "serp/google/organic/task_get/regular/{id}",
        ]
    );

    // One result format, with the id straight after `task_get`.
    let volume = endpoint("keywords_data/google_ads/search_volume/task_post");
    assert_eq!(
        paths(&catalogue().results_of(volume)),
        ["keywords_data/google_ads/search_volume/task_get/{id}"]
    );

    // An overlay endpoint finds its overlay siblings.
    let web_mode = endpoint("serp/google/web_mode/task_post");
    assert_eq!(
        catalogue().readiness_of(web_mode).map(Endpoint::path),
        Some("serp/google/web_mode/tasks_ready")
    );
    assert_eq!(catalogue().results_of(web_mode).len(), 3);
}

#[test]
fn every_task_post_endpoint_has_a_readiness_sibling() {
    let posts: Vec<&Endpoint> = catalogue()
        .endpoints()
        .iter()
        .filter(|endpoint| endpoint.kind() == Kind::TaskPost)
        .collect();

    assert_eq!(posts.len(), 70);
    for post in posts {
        let path = post.path();
        assert!(catalogue().readiness_of(post).is_some(), "{path}");
        // OnPage results come from its own endpoints, not from `task_get`.
        let results = catalogue().results_of(post);
        assert_eq!(results.is_empty(), path == "on_page/task_post", "{path}");
        assert!(
            results
                .iter()
                .all(|result| result.kind() == Kind::TaskResult),
            "{path}"
        );
    }
}

#[test]
fn only_a_task_post_endpoint_has_siblings() {
    for path in [
        "serp/google/organic/live/advanced",
        "serp/google/organic/tasks_ready",
        "serp/google/organic/task_get/advanced/{id}",
        "appendix/user_data",
    ] {
        let endpoint = endpoint(path);
        assert_eq!(catalogue().readiness_of(endpoint), None, "{path}");
        assert!(catalogue().results_of(endpoint).is_empty(), "{path}");
    }
}

#[test]
fn kinds_follow_the_api_workflows() {
    let kinds = [
        (
            "dataforseo_labs/google/bulk_keyword_difficulty/live",
            Kind::Live,
        ),
        ("backlinks/summary/live", Kind::Live),
        ("on_page/task_post", Kind::TaskPost),
        ("serp/tasks_ready", Kind::Readiness),
        ("serp/google/organic/tasks_fixed", Kind::Readiness),
        ("on_page/summary/{id}", Kind::Other),
        ("serp/google/locations", Kind::Reference),
        ("serp/google/locations/{country}", Kind::Reference),
        ("serp/google/languages", Kind::Reference),
        ("dataforseo_labs/categories", Kind::Reference),
        ("backlinks/available_filters", Kind::Reference),
        ("appendix/errors", Kind::Reference),
        ("serp/id_list", Kind::Other),
        ("serp/errors", Kind::Other),
        // Account data is no reference list: the overlay says so.
        ("appendix/user_data", Kind::Other),
    ];

    for (path, kind) in kinds {
        assert_eq!(endpoint(path).kind(), kind, "{path}");
    }
    for endpoint in catalogue().endpoints() {
        let path = endpoint.path();
        match endpoint.kind() {
            Kind::Live | Kind::TaskPost => assert_eq!(endpoint.method(), Method::Post, "{path}"),
            Kind::Readiness | Kind::TaskResult | Kind::Reference => {
                assert_eq!(endpoint.method(), Method::Get, "{path}");
            }
            Kind::Other => {}
        }
    }
}

#[test]
fn the_overlay_corrects_the_type_of_the_screen_resolution_ratio() {
    let live = endpoint("serp/google/organic/live/advanced");
    let ratio = live.parameter("browser_screen_resolution_ratio").unwrap();
    assert_eq!(ratio.value_type, ParameterType::Number);

    // The specification types it as an integer on nine endpoints.
    let mut corrected = 0;
    for endpoint in catalogue().endpoints() {
        if let Some(ratio) = endpoint.parameter("browser_screen_resolution_ratio") {
            assert_eq!(
                ratio.value_type,
                ParameterType::Number,
                "{}",
                endpoint.path()
            );
            corrected += 1;
        }
    }
    assert_eq!(corrected, 9);
    // Its integer neighbours are left alone.
    let width = live.parameter("browser_screen_width").unwrap();
    assert_eq!(width.value_type, ParameterType::Integer);
}

#[test]
fn the_pinned_specification_commit_is_readable() {
    let specification = catalogue().specification();

    assert_eq!(specification.commit, PINNED_COMMIT);
    assert!(specification.commit.starts_with("f80d358"));
    assert_eq!(specification.repository, "dataforseo/OpenApiDocumentation");
    assert_eq!(specification.committed, "2026-11-22T16:36:42Z");
    assert_eq!(
        specification.url(),
        format!(
            "https://raw.githubusercontent.com/dataforseo/OpenApiDocumentation/{PINNED_COMMIT}/openapi_specification.yaml"
        )
    );
}

#[test]
fn the_embedded_file_is_exactly_what_the_catalogue_writes() {
    let embedded = include_str!("../catalogue/catalogue.json");
    let written = catalogue().to_json();

    // Byte for byte: the file is the generator's output, untouched by hand.
    assert!(
        written == embedded,
        "catalogue.json is not in the generator's form"
    );
    assert_eq!(&Catalogue::from_json(&written).unwrap(), catalogue());
}

#[test]
fn a_catalogue_that_cannot_be_read_says_why() {
    let specification = r#"{"repository":"r","file":"f","commit":"c","committed":"d"}"#;
    let read = |rest: &str| {
        Catalogue::from_json(&format!(r#"{{"specification":{specification},{rest}}}"#))
    };

    assert!(matches!(
        Catalogue::from_json("not json"),
        Err(CatalogueError::Json(_))
    ));
    assert!(matches!(
        read(r#""format":2,"endpoints":[]"#),
        Err(CatalogueError::UnsupportedFormat(2))
    ));
    assert!(matches!(
        read(
            r#""format":1,"endpoints":[{"path":"a/live","method":"POST","kind":"live","parameters":[3]}]"#
        ),
        Err(CatalogueError::UnknownParameter { index: 3, .. })
    ));
    assert!(matches!(
        read(
            r#""format":1,"endpoints":[{"path":"a/b","method":"GET","kind":"other"},{"path":"a/b","method":"GET","kind":"other"}]"#
        ),
        Err(CatalogueError::DuplicatePath(path)) if path == "a/b"
    ));
    assert!(matches!(
        read(r#""format":1,"endpoints":[{"path":"a/b","method":"PUT","kind":"other"}]"#),
        Err(CatalogueError::Json(_))
    ));

    let empty = read(r#""format":1,"endpoints":[]"#).unwrap();
    assert!(empty.endpoints().is_empty());
    assert_eq!(empty.get("a/b"), None);
}
