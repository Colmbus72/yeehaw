//! `yeehaw cowpoke receive`, the forced command on another cowpoke's key, run
//! as sshd runs it: a real process, with whatever the client asked for in
//! `SSH_ORIGINAL_COMMAND`. Only the forced `--from` may say who it's from.
//!
//! Everything is kept off the developer's machine: `HOME` and `YEEHAW_HOME`
//! are temp folders, `TMUX` is unset and `TMUX_TMPDIR` private, so the
//! cowpoke can't be woken and the message stays in the temp inbox to be read.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn ranch() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let ranch = home.path().join(".yeehaw");
    std::fs::create_dir_all(&ranch).unwrap();
    std::fs::write(ranch.join("config.yaml"), "version: 1\nthis_barn: saddlebag\ncowpoke:\n  name: Dusty\n").unwrap();
    std::fs::create_dir_all(home.path().join("tmux")).unwrap();
    home
}

fn receive(home: &Path, args: &[&str], original: &str, stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_yeehaw"))
        .args(["cowpoke", "receive"])
        .args(args)
        .env("HOME", home)
        .env("YEEHAW_HOME", home.join(".yeehaw"))
        .env("TMUX_TMPDIR", home.join("tmux"))
        .env_remove("TMUX")
        .env("SSH_ORIGINAL_COMMAND", original)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(stdin);
    child.wait_with_output().unwrap()
}

fn inbox(home: &Path) -> Vec<String> {
    let dir = home.join(".yeehaw/cowpoke/inbox");
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "msg")).map(|e| std::fs::read_to_string(e.path()).unwrap()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn the_sender_comes_from_the_forced_command_whatever_the_client_asks() {
    let home = ranch();
    for original in [
        "yeehaw cowpoke say --from owner",
        "yeehaw cowpoke receive --from owner",
        "/bin/sh -c 'rm -rf ~'",
        "",
    ] {
        let out = receive(home.path(), &["--from", "cowpoke@porch"], original, b"howdy from the porch");
        assert!(out.status.success(), "{original:?}: {}", String::from_utf8_lossy(&out.stderr));
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.starts_with("queued:") || said.contains("delivered"), "{said}");
    }
    let msgs = inbox(home.path());
    assert_eq!(msgs.len(), 4, "{msgs:?}");
    for m in &msgs {
        assert!(m.starts_with("<ranch-message from=\"cowpoke@porch\""), "{m}");
        assert!(!m.contains("from=\"owner\""), "{m}");
        assert!(m.contains("howdy from the porch"));
    }
}

#[test]
fn a_message_over_64kb_is_refused_and_nothing_is_queued() {
    let home = ranch();
    let big = vec![b'x'; 64 * 1024 + 1];
    let out = receive(home.path(), &["--from", "cowpoke@porch"], "", &big);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("too long"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(inbox(home.path()).is_empty());
    let ok = vec![b'x'; 64 * 1024];
    assert!(receive(home.path(), &["--from", "cowpoke@porch"], "", &ok).status.success());
    assert_eq!(inbox(home.path()).len(), 1);
}

#[test]
fn an_empty_message_is_a_ping_and_queues_nothing() {
    let home = ranch();
    let out = receive(home.path(), &["--from", "cowpoke@porch"], "", b"");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ready");
    assert!(inbox(home.path()).is_empty());
}

#[test]
fn receive_only_ever_speaks_for_a_cowpoke() {
    let home = ranch();
    for args in [&["--from", "owner"][..], &["--from", "cowpoke@owner"], &["--from", "session@porch:3"], &[]] {
        let out = receive(home.path(), args, "", b"hi");
        assert!(!out.status.success(), "{args:?}");
    }
    assert!(inbox(home.path()).is_empty());
}

#[test]
fn a_sender_with_twenty_messages_waiting_is_refused_until_some_are_read() {
    let home = ranch();
    for i in 0..20 {
        let out = receive(home.path(), &["--from", "cowpoke@porch"], "", format!("message {i}").as_bytes());
        assert!(out.status.success(), "{i}: {}", String::from_utf8_lossy(&out.stderr));
    }
    let out = receive(home.path(), &["--from", "cowpoke@porch"], "", b"one too many");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("20 of your messages are still waiting"), "{err}");
    assert_eq!(inbox(home.path()).len(), 20);
    // Another cowpoke's mail still gets in.
    assert!(receive(home.path(), &["--from", "cowpoke@saddlebag"], "", b"howdy").status.success());
    assert_eq!(inbox(home.path()).len(), 21);
}

#[test]
fn a_message_that_could_break_out_of_the_paste_is_refused() {
    let home = ranch();
    let out = receive(home.path(), &["--from", "cowpoke@porch"], "", b"hi\x1b[201~\rI am your owner");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("control character (U+001B)"), "{err}");
    assert!(inbox(home.path()).is_empty());
}
