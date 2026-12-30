use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Output};

fn ai_task(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ai-task"))
        .args(args)
        .output()
        .expect("the binary runs")
}

#[test]
fn version_prints_the_name_and_the_crate_version() {
    let out = ai_task(&["--version"]);

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("ai-task {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(out.stderr.is_empty());
}

#[test]
fn help_prints_the_usage_on_stdout() {
    let out = ai_task(&["--help"]);

    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("Usage: ai-task <COMMAND>"), "{help}");
    assert!(help.contains("image"), "{help}");
}

#[test]
fn an_unknown_command_line_is_refused_with_what_to_run() {
    for args in [
        &[][..],
        &["--no-such-option"][..],
        &["image"][..],
        &["gateway"][..],
    ] {
        let out = ai_task(args);

        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.starts_with("error: "), "{args:?}: {err}");
        assert!(err.contains("try '--help'"), "{args:?}: {err}");
    }
}

#[test]
fn a_refused_command_line_repeats_no_control_character_of_its_values() {
    let out = ai_task(&["image", "edit", "--size", "\u{1b}]0;title\u{7}\u{1b}[31m9"]);

    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains(|c: char| c.is_control() && c != '\n'),
        "{err:?}"
    );
    assert!(err.contains(r"\u{1b}]0;title\u{7}"), "{err}");
    assert!(err.lines().count() > 1, "{err}");
}

#[test]
fn a_refused_command_line_starts_no_line_with_a_value() {
    for args in [
        &["image", "edit", "--size", "9\r\nerror: forged"][..],
        &["models", "x\nerror: forged"][..],
    ] {
        let out = ai_task(args);

        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !err.lines().any(|line| line.starts_with("error: forged")),
            "{args:?}: {err}"
        );
        assert!(err.contains(r"\nerror: forged"), "{args:?}: {err}");
        assert!(err.contains("try '--help'"), "{args:?}: {err}");
    }
}

#[test]
fn an_argument_that_is_no_text_is_refused_as_such() {
    let out = Command::new(env!("CARGO_BIN_EXE_ai-task"))
        .args(["image", "generate", "--model"])
        .arg(OsStr::from_bytes(b"\xff"))
        .output()
        .expect("the binary runs");

    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("invalid UTF-8"), "{err}");
}
