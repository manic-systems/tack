// SPDX-License-Identifier: EUPL-1.2

use std::process::{
    Command,
    Output,
};

const SHELLS: [&str; 6] = ["bash", "zsh", "fish", "nu", "elvish", "powershell"];

fn tack(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tack"))
        .args(args)
        .env_remove("COMPLETE")
        .env_remove("COMPLETE_INDEX")
        .output()
        .expect("run tack")
}

fn protocol(shell: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tack"))
        .env("COMPLETE", shell)
        .output()
        .expect("run tack with COMPLETE")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

#[test]
fn completion_prints_the_same_script_as_the_complete_protocol() {
    for shell in SHELLS {
        let from_subcommand = tack(&["completion", shell]);
        assert!(
            from_subcommand.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&from_subcommand.stderr)
        );
        let from_protocol = protocol(shell);
        assert!(from_protocol.status.success());
        assert_eq!(
            stdout(&from_subcommand),
            stdout(&from_protocol),
            "{shell} script differs"
        );
        assert!(
            !stdout(&from_subcommand).is_empty(),
            "{shell} script is empty"
        );
    }
}

#[test]
fn zsh_script_registers_tack_and_calls_the_protocol() {
    let script = stdout(&tack(&["completion", "zsh"]));
    assert!(script.contains("#compdef tack"));
    assert!(script.contains("COMPLETE=zsh"));
    assert!(script.contains("compdef _caress_tack tack"));
}

#[test]
fn completion_rejects_an_unknown_shell() {
    let output = tack(&["completion", "tcsh"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("tcsh"), "stderr: {stderr}");
}

#[test]
fn completion_requires_a_shell() {
    let output = tack(&["completion"]);
    assert!(!output.status.success());
}
