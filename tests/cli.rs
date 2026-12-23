use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_veritas"))
        .args(args)
        .output()
        .expect("failed to run veritas")
}

#[test]
fn prints_hello() {
    let out = run(&[]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello\n");
}

#[test]
fn stdout_is_exactly_one_line() {
    let out = run(&[]);
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(s.lines().count(), 1);
    assert!(s.ends_with('\n') && !s.ends_with("\n\n"));
}

#[test]
fn stderr_is_empty() {
    assert!(run(&[]).stderr.is_empty());
}

#[test]
fn unknown_args_are_ignored() {
    let out = run(&["--foo", "bar"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello\n");
}
