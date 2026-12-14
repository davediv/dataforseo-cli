//! Runs the built `dfs` binary and checks what it prints and how it exits.

use std::process::{Command, Output};

fn dfs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dfs"))
        .args(args)
        .output()
        .expect("the dfs binary should run")
}

#[test]
fn version_prints_the_binary_name_and_the_package_version() {
    let output = dfs(&["--version"]);

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        concat!("dfs ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_exits_successfully_and_prints_usage() {
    let output = dfs(&["--help"]);

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
}
