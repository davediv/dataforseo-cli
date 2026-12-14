//! `dfs account`: the balance and limits of the signed-in account, from a mock server.

mod support;

use serde_json::json;
use support::{
    AUTH_TOKEN, Dfs, LOGIN, envelope, ok, requests, server_with, unauthorized, user_data,
};

#[test]
fn account_asks_the_account_endpoint_and_prints_the_balance_and_limits_as_json() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().signed_in_by_env().server(&server);

    let ran = dfs.run(&["account"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.json(),
        json!({
            "login": LOGIN,
            "balance": 12.3456,
            "total_deposited": 50.0,
            "rate_limits": {"day": {"total": 0}, "minute": {"total": 2000}},
            "cost_limits": {"day": {"total": 0}, "minute": {"total": 0}},
        })
    );
    assert_eq!(ran.stdout.lines().count(), 1, "piped JSON is one line");

    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method.as_str(), "GET");
    assert_eq!(sent[0].url.path(), "/v3/appendix/user_data");
    assert!(sent[0].body.is_empty());
    assert_eq!(
        sent[0].headers["authorization"],
        format!("Basic {AUTH_TOKEN}").as_str()
    );
}

#[test]
fn on_a_terminal_account_prints_one_readable_line_per_value() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().signed_in_by_env().server(&server).on_terminal();

    let ran = dfs.run(&["account"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        format!(
            "login                     {LOGIN}\n\
             balance                   12.3456\n\
             total_deposited           50.0\n\
             rate_limits.day.total     0\n\
             rate_limits.minute.total  2000\n\
             cost_limits.day.total     0\n\
             cost_limits.minute.total  0\n"
        )
    );
}

#[test]
fn account_uses_the_profile_when_the_environment_has_no_credentials() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server);
    dfs.write_config(&format!(
        "[profiles.default]\nlogin = \"{LOGIN}\"\npassword = \"{}\"\n",
        support::PASSWORD
    ));

    let ran = dfs.run(&["account"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        requests(&server)[0].headers["authorization"],
        format!("Basic {AUTH_TOKEN}").as_str()
    );
}

#[test]
fn without_credentials_account_exits_3_and_sends_nothing() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server);

    let ran = dfs.run(&["account", "--profile", "none"]);

    assert_eq!(ran.code, 3);
    assert_eq!(ran.stdout, "");
    let error = ran.error();
    assert_eq!(error["kind"], "credentials");
    assert!(error["hint"].as_str().unwrap().contains("dfs auth login"));
    assert!(requests(&server).is_empty());
}

#[test]
fn credentials_the_api_rejects_exit_3() {
    let server = server_with(unauthorized());
    let dfs = Dfs::new().signed_in_by_env().server(&server);

    let ran = dfs.run(&["account"]);

    assert_eq!(ran.code, 3);
    assert_eq!(ran.error()["api_code"], 40100);
}

#[test]
fn an_answer_without_account_data_is_an_unexpected_failure() {
    let server = server_with(ok(envelope(json!([]))));
    let dfs = Dfs::new().signed_in_by_env().server(&server);

    let ran = dfs.run(&["account"]);

    assert_eq!(ran.code, 1);
    assert_eq!(ran.error()["kind"], "unexpected");
}
