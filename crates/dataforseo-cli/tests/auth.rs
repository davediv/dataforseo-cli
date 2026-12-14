//! `dfs auth`: signing in, where credentials come from, status and signing out.

mod support;

use serde_json::json;
use support::{
    AUTH_TOKEN, Dfs, LOGIN, PASSWORD, envelope, ok, requests, server_with, unauthorized, user_data,
};

const OTHER_LOGIN: &str = "other@example.com";

/// A config file with a default profile and a `work` profile.
const TWO_PROFILES: &str = r#"
[profiles.default]
login = "default@example.com"
password = "default-pw"

[profiles.work]
login = "work@example.com"
password = "work-pw"
"#;

/// Signs in under `profile` through the mock account endpoint, and checks it worked.
fn signed_in(profile: &str) -> Dfs {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server).stdin(&format!("{PASSWORD}\n"));
    let ran = dfs.run(&[
        "auth",
        "login",
        "--login",
        LOGIN,
        "--password-stdin",
        "--profile",
        profile,
    ]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    dfs
}

// ------------------------------------------------------------------- login

#[test]
fn login_checks_the_credentials_with_the_account_endpoint_then_saves_the_profile() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server).stdin(&format!("{PASSWORD}\n"));

    let ran = dfs.run(&[
        "auth",
        "login",
        "--login",
        LOGIN,
        "--password-stdin",
        "--profile",
        "test",
    ]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.contains("`test`"), "{}", ran.stderr);
    assert!(!ran.stderr.contains(PASSWORD), "{}", ran.stderr);

    let sent = requests(&server);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method.as_str(), "GET");
    assert_eq!(sent[0].url.path(), "/v3/appendix/user_data");
    assert_eq!(
        sent[0].headers["authorization"],
        format!("Basic {AUTH_TOKEN}").as_str()
    );

    let config = dfs.config();
    assert_eq!(config["profiles"]["test"]["login"].as_str(), Some(LOGIN));
    assert_eq!(
        config["profiles"]["test"]["password"].as_str(),
        Some(PASSWORD)
    );
}

#[cfg(unix)]
#[test]
fn the_config_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let dfs = signed_in("default");
    let mode = std::fs::metadata(dfs.config_path())
        .unwrap()
        .permissions()
        .mode();

    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn credentials_the_api_rejects_are_not_saved_and_exit_3() {
    let server = server_with(unauthorized());
    let dfs = Dfs::new().server(&server).stdin(PASSWORD);

    let ran = dfs.run(&["auth", "login", "--login", LOGIN, "--password-stdin"]);

    assert_eq!(ran.code, 3);
    assert_eq!(ran.stdout, "");
    let error = ran.error();
    assert_eq!(error["kind"], "credentials");
    assert_eq!(error["api_code"], 40100);
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains("Nothing was saved")
    );
    assert!(!dfs.config_path().exists());
}

#[test]
fn login_keeps_the_other_profiles_in_the_file() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server).stdin(PASSWORD);
    dfs.write_config(TWO_PROFILES);

    let ran = dfs.run(&["auth", "login", "--login", LOGIN, "--password-stdin"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let config = dfs.config();
    assert_eq!(config["profiles"]["default"]["login"].as_str(), Some(LOGIN));
    assert_eq!(
        config["profiles"]["work"]["password"].as_str(),
        Some("work-pw")
    );
}

#[test]
fn the_password_is_never_taken_as_an_argument() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server);

    for arguments in [
        &["auth", "login", "--login", LOGIN, "--password", "hunter2"][..],
        &["auth", "login", "--login", LOGIN, "--password=hunter2"],
        &["auth", "login", "--password"],
    ] {
        let ran = dfs.run(arguments);
        let error = ran.error();

        assert_eq!(ran.code, 2, "{arguments:?}");
        assert_eq!(error["kind"], "usage");
        assert!(error["hint"].as_str().unwrap().contains("--password-stdin"));
        assert!(!ran.stderr.contains("hunter2"), "{}", ran.stderr);
    }
    assert!(requests(&server).is_empty());
    assert!(!dfs.config_path().exists());
}

#[test]
fn without_a_terminal_login_needs_the_login_flag_and_the_password_on_stdin() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server).stdin(PASSWORD);

    let no_login = dfs.run(&["auth", "login", "--password-stdin"]);
    let no_password = dfs.run(&["auth", "login", "--login", LOGIN]);

    assert_eq!((no_login.code, no_password.code), (2, 2));
    assert!(
        no_login.error()["hint"]
            .as_str()
            .unwrap()
            .contains("--login")
    );
    assert!(
        no_password.error()["hint"]
            .as_str()
            .unwrap()
            .contains("--password-stdin")
    );
    assert!(requests(&server).is_empty());
}

#[test]
fn an_empty_password_is_refused_before_any_request() {
    let server = server_with(ok(envelope(user_data())));
    let dfs = Dfs::new().server(&server).stdin("\n");

    let ran = dfs.run(&["auth", "login", "--login", LOGIN, "--password-stdin"]);

    assert_eq!(ran.code, 2);
    assert!(requests(&server).is_empty());
}

// -------------------------------------------------------------- resolution

#[test]
fn the_environment_variables_win_over_any_profile() {
    let dfs = Dfs::new()
        .var("DATAFORSEO_LOGIN", OTHER_LOGIN)
        .var("DATAFORSEO_PASSWORD", "env-pw");
    dfs.write_config(TWO_PROFILES);

    for arguments in [
        &["auth", "status"][..],
        &["auth", "status", "--profile", "work"],
    ] {
        let ran = dfs.run(arguments);

        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(
            ran.json(),
            json!({"profile": null, "login": OTHER_LOGIN, "source": "environment"})
        );
    }
}

#[test]
fn one_credential_variable_alone_is_not_used() {
    let dfs = Dfs::new().var("DATAFORSEO_LOGIN", OTHER_LOGIN);
    dfs.write_config(TWO_PROFILES);

    let ran = dfs.run(&["auth", "status"]);

    assert_eq!(ran.json()["login"], "default@example.com");
}

#[test]
fn the_profile_comes_from_the_flag_then_the_variable_then_the_default() {
    let dfs = Dfs::new().var("DATAFORSEO_PROFILE", "work");
    dfs.write_config(TWO_PROFILES);
    let profile_of = |dfs: &Dfs, arguments: &[&str]| {
        let ran = dfs.run(arguments);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        ran.json()
    };

    assert_eq!(
        profile_of(&dfs, &["auth", "status"]),
        json!({"profile": "work", "login": "work@example.com", "source": "profile"})
    );
    assert_eq!(
        profile_of(&dfs, &["--profile", "default", "auth", "status"])["login"],
        "default@example.com"
    );

    let unset = Dfs::new();
    unset.write_config(TWO_PROFILES);
    assert_eq!(
        profile_of(&unset, &["auth", "status"])["profile"],
        "default"
    );
    assert_eq!(
        profile_of(&unset, &["auth", "status", "--profile", "work"])["profile"],
        "work"
    );
}

#[test]
fn the_configured_default_profile_is_used_when_nothing_names_one() {
    let dfs = Dfs::new();
    dfs.write_config(&format!("default_profile = \"work\"\n{TWO_PROFILES}"));

    assert_eq!(dfs.run(&["auth", "status"]).json()["profile"], "work");
}

// ------------------------------------------------------------------ status

#[test]
fn status_shows_the_profile_and_login_and_never_the_password() {
    let dfs = signed_in("test");

    let piped = dfs.run(&["auth", "status", "--profile", "test"]);
    let terminal = Dfs::new().on_terminal().var("DATAFORSEO_PROFILE", "test");
    std::fs::copy(dfs.config_path(), terminal.config_path()).unwrap();
    let readable = terminal.run(&["auth", "status"]);

    assert_eq!(piped.code, 0);
    assert_eq!(
        piped.json(),
        json!({"profile": "test", "login": LOGIN, "source": "profile"})
    );
    assert_eq!(readable.code, 0);
    assert_eq!(
        readable.stdout,
        format!("profile  test\nlogin    {LOGIN}\nsource   profile\n")
    );
    for ran in [&piped, &readable] {
        assert!(!ran.stdout.contains(PASSWORD) && !ran.stderr.contains(PASSWORD));
    }
}

#[test]
fn without_credentials_status_exits_3_naming_the_login_command_and_the_variables() {
    let dfs = Dfs::new();

    let ran = dfs.run(&["auth", "status", "--profile", "none"]);
    let error = ran.error();
    let text = format!("{} {}", error["message"], error["hint"]);

    assert_eq!(ran.code, 3);
    assert_eq!(ran.stdout, "");
    assert_eq!(error["kind"], "credentials");
    assert!(text.contains("`none`"), "{text}");
    for needed in ["dfs auth login", "DATAFORSEO_LOGIN", "DATAFORSEO_PASSWORD"] {
        assert!(text.contains(needed), "{needed} is not in {text}");
    }
}

#[cfg(unix)]
#[test]
fn a_config_file_other_users_can_read_is_warned_about() {
    use std::os::unix::fs::PermissionsExt;

    let dfs = Dfs::new();
    dfs.write_config(TWO_PROFILES);
    std::fs::set_permissions(dfs.config_path(), std::fs::Permissions::from_mode(0o644)).unwrap();

    let ran = dfs.run(&["auth", "status"]);

    assert_eq!(ran.code, 0);
    assert!(ran.stderr.starts_with("warning: "), "{}", ran.stderr);
    assert!(ran.stderr.contains("chmod 600"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("default-pw"));

    std::fs::set_permissions(dfs.config_path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(dfs.run(&["auth", "status"]).stderr, "");
}

#[test]
fn a_config_file_that_is_not_toml_is_a_usage_error_naming_the_file() {
    let dfs = Dfs::new();
    dfs.write_config("profiles = [unclosed");

    let ran = dfs.run(&["auth", "status"]);

    assert_eq!(ran.code, 2);
    assert!(
        ran.error()["message"]
            .as_str()
            .unwrap()
            .contains("config.toml")
    );
}

// ------------------------------------------------------------------ logout

#[test]
fn logout_removes_the_profiles_credentials_and_keeps_the_others() {
    let dfs = Dfs::new();
    dfs.write_config(TWO_PROFILES);

    let ran = dfs.run(&["auth", "logout", "--profile", "work"]);
    let after = dfs.run(&["auth", "status", "--profile", "work"]);

    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stderr.contains("`work`"), "{}", ran.stderr);
    assert_eq!(after.code, 3);
    let config = dfs.config();
    assert!(config["profiles"].get("work").is_none());
    assert_eq!(
        config["profiles"]["default"]["password"].as_str(),
        Some("default-pw")
    );
}

#[test]
fn logout_keeps_the_rest_of_a_profile() {
    let dfs = Dfs::new();
    dfs.write_config(
        "[profiles.default]\nlogin = \"a@example.com\"\npassword = \"pw\"\nlocation = 2840\n",
    );

    assert_eq!(dfs.run(&["auth", "logout"]).code, 0);

    let config = dfs.config();
    let profile = config["profiles"]["default"].as_table().unwrap();
    assert_eq!(profile.get("login"), None);
    assert_eq!(profile.get("password"), None);
    assert_eq!(profile["location"].as_integer(), Some(2840));
}

#[test]
fn logout_of_a_profile_without_credentials_changes_nothing() {
    let dfs = Dfs::new();

    let ran = dfs.run(&["auth", "logout", "--profile", "nobody"]);

    assert_eq!(ran.code, 0);
    assert!(ran.stderr.contains("nothing to remove"), "{}", ran.stderr);
    assert!(!dfs.config_path().exists());
}

#[test]
fn logout_says_when_the_environment_still_signs_commands_in() {
    let dfs = Dfs::new().signed_in_by_env();
    dfs.write_config(TWO_PROFILES);

    let ran = dfs.run(&["auth", "logout"]);

    assert_eq!(ran.code, 0);
    assert!(ran.stderr.contains("DATAFORSEO_LOGIN"), "{}", ran.stderr);
}
