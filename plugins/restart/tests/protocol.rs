//! Runs the real binary the way Barkley does and parses its stdout. Never runs an action.

use std::process::Command;

use barkley_plugin::{Action, Output};

const EXE: &str = env!("CARGO_BIN_EXE_barkley-restart");

fn run(query: &str) -> Output {
    let out = Command::new(EXE).arg(query).output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn bare_keyword_lists_all_services() {
    let titles: Vec<String> = run("").items.into_iter().map(|i| i.title).collect();
    assert_eq!(titles, ["Restart Bluetooth", "Restart Audio", "Restart Wi-Fi", "Restart Network"]);
}

#[test]
fn row_reruns_this_binary_with_the_service() {
    let out = run("bt");
    assert_eq!(out.items.len(), 1);
    let Some(Action::Run { cmd, args }) = &out.items[0].action else { panic!("no run action") };
    assert!(cmd.ends_with("barkley-restart"), "{cmd}");
    assert_eq!(args, &["--restart", "bluetooth"]);
}

#[test]
fn typed_flag_is_just_a_query() {
    // One argument means "query", even when it looks like the action flag.
    assert_eq!(run("--restart bluetooth").items[0].action, None);
}
