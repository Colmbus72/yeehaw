//! `yeehaw gate`: the forced command on a phone's key.
//!
//! `yeehaw invite` adds the phone's key to `~/.ssh/authorized_keys` as
//! `command="<yeehaw> gate",restrict …`, so sshd runs this instead of whatever
//! the phone asked for. The request arrives in `SSH_ORIGINAL_COMMAND`, shaped
//! exactly as the Cowpoke app sends it:
//!
//! ```text
//! /bin/sh -c '[printf '\''%s'\'' '\''<text>'\'' | ][PATH="…" ]yeehaw <args>'
//! ```
//!
//! It is split into words the way sh would quote them, but nothing is ever
//! expanded or run by a shell. Only a short list of cowpoke and ranch commands
//! gets through, and those run this same binary directly.

use std::io::Write;
use std::process::{Command, Stdio};

/// A request the gate lets through: yeehaw's arguments, and the text to pipe
/// into it, if any.
#[derive(Debug, PartialEq, Eq)]
pub struct Allowed {
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

pub const REFUSED: &str = "This key can only talk to the cowpoke here.";

/// Splits a command line into words like sh does for quoting (single quotes,
/// double quotes, backslashes), without expanding anything. A bare `|` is its
/// own word. Any other shell syntax outside quotes is refused.
pub fn split_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return Err("unclosed single quote".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(ch @ ('"' | '\\' | '$' | '`')) => cur.push(ch),
                            Some(ch) => {
                                cur.push('\\');
                                cur.push(ch);
                            }
                            None => return Err("unclosed double quote".into()),
                        },
                        Some(ch) => cur.push(ch),
                        None => return Err("unclosed double quote".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(ch) => cur.push(ch),
                    None => return Err("trailing backslash".into()),
                }
            }
            '|' if !in_word && chars.peek().map_or(true, |n| n.is_whitespace()) => {
                words.push("|".into());
            }
            ';' | '&' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '*' | '?' | '[' | '{' | '}' | '~' | '#' => {
                return Err(format!("unexpected {c:?}"));
            }
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

/// Decides whether `original` (the `SSH_ORIGINAL_COMMAND`) is allowed, and
/// what to run if so.
pub fn check(original: &str) -> Result<Allowed, String> {
    let outer = split_words(original)?;
    let script = match outer.as_slice() {
        [sh, flag, script] if (sh == "/bin/sh" || sh == "sh") && flag == "-c" => script.clone(),
        _ => original.to_string(),
    };
    let mut words = split_words(&script)?;

    let mut stdin = None;
    if words.first().map(String::as_str) == Some("printf") {
        match words.as_slice() {
            [_, fmt, text, bar, ..] if fmt == "%s" && bar == "|" => {
                stdin = Some(text.clone());
                words.drain(..4);
            }
            _ => return Err("unexpected printf".into()),
        }
    }
    if words.first().is_some_and(|w| w.starts_with("PATH=")) {
        words.remove(0);
    }
    match words.first() {
        Some(w) if w == "yeehaw" || w.ends_with("/yeehaw") => {
            words.remove(0);
        }
        _ => return Err("not a yeehaw command".into()),
    }
    if words.iter().any(|w| w == "|") {
        return Err("unexpected pipe".into());
    }

    let a: Vec<&str> = words.iter().map(String::as_str).collect();
    let ok = match a.as_slice() {
        ["--version"] => stdin.is_none(),
        ["ranch", "snapshot"] => stdin.is_none(),
        ["cowpoke", "answer", "allow" | "deny"] => stdin.is_none(),
        ["cowpoke", "tail", "--json", "--lines", n] | ["cowpoke", "tail", "--json", "--lines", n, "--follow"] => {
            stdin.is_none() && n.len() <= 5 && n.chars().all(|c| c.is_ascii_digit())
        }
        ["cowpoke", "say", "--from", who] => stdin.is_some() && is_sender(who),
        // Hands a waiting message over without waiting for the turn to end.
        ["cowpoke", "now", id] => stdin.is_none() && crate::cowpoke::valid_id(id),
        // Picks answers to the cowpoke's open question; typed answers come on
        // stdin, one line per `o`, and only then.
        ["cowpoke", "choose", call, picks] => {
            crate::cowpoke_ask::valid_call(call)
                && crate::cowpoke_ask::valid_spec(picks)
                && stdin.is_some() == picks.contains('o')
                && stdin.as_ref().is_none_or(|t| t.len() <= 4 * crate::cowpoke_ask::MAX_QUESTIONS * crate::cowpoke_ask::MAX_OTHER_CHARS)
        }
        ["cowpoke", "agent", id] => {
            stdin.is_none() && (2..=40).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric())
        }
        // The file's bytes come on the channel's own input, not through printf.
        ["cowpoke", "upload", name, size] => {
            stdin.is_none()
                && crate::cowpoke::valid_upload_name(name)
                && size.len() <= 9
                && size.chars().all(|c| c.is_ascii_digit())
                && size.parse::<usize>().is_ok_and(|n| n <= crate::cowpoke::upload_max(name))
        }
        // What a session's window shows, read-only, for the barn view.
        ["ranch", "peek", pane] => stdin.is_none() && crate::ranch_watch::valid_pane(pane),
        _ => false,
    };
    if !ok {
        return Err(format!("not allowed: {}", a.join(" ")));
    }
    Ok(Allowed { args: words, stdin })
}

fn is_sender(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "._@-".contains(c))
}

/// Runs the gate and exits with the command's status. Never returns.
pub fn run() -> ! {
    let original = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
    let allowed = match check(&original) {
        Ok(a) => a,
        Err(why) => {
            eprintln!("{REFUSED} ({why})");
            std::process::exit(126);
        }
    };
    let exe = std::env::current_exe().unwrap_or_else(|_| "yeehaw".into());
    let mut cmd = Command::new(exe);
    cmd.args(&allowed.args).env("PATH", child_path());
    match allowed.stdin {
        None => {
            use std::os::unix::process::CommandExt;
            // Replace this process, so a dropped connection reaches the command
            // (a `tail --follow` must end when the phone goes away).
            let err = cmd.exec();
            eprintln!("yeehaw gate: {err}");
            std::process::exit(1);
        }
        Some(text) => {
            let mut child = match cmd.stdin(Stdio::piped()).spawn() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("yeehaw gate: {e}");
                    std::process::exit(1);
                }
            };
            if let Some(mut input) = child.stdin.take() {
                let _ = input.write_all(text.as_bytes());
            }
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
            std::process::exit(code);
        }
    }
}

/// The UTF-8 locale to force, when the session hasn't one.
///
/// Outside tmux and without one, tmux prints the tabs in `list-windows -F` as
/// `_`. Yeehaw then couldn't read its own window list, took the cowpoke for
/// asleep and started a second one.
fn utf8_locale(var: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    // The first of these that is set decides, as it does for tmux.
    let current = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|k| var(k).filter(|v| !v.is_empty()));
    let utf8 = current.map(|v| {
        let v = v.to_ascii_lowercase();
        v.contains("utf-8") || v.contains("utf8")
    });
    if utf8 == Some(true) {
        return None;
    }
    Some(if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" })
}

/// Give this process, and every tmux it runs, a UTF-8 locale. Called once, at
/// the start of `main`, so no way of starting yeehaw can miss it.
pub fn ensure_utf8_locale() {
    if let Some(locale) = utf8_locale(|k| std::env::var(k).ok()) {
        std::env::set_var("LC_ALL", locale);
    }
}

/// sshd gives forced commands a thin PATH; yeehaw needs tmux and friends.
pub(crate) fn child_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let base = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    format!("{home}/.local/bin:{home}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:{base}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_without_a_utf8_locale_gets_one() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        // What sshd hands a forced command: nothing.
        assert!(utf8_locale(env(&[])).is_some());
        assert!(utf8_locale(env(&[("LANG", "C")])).is_some());
        // LC_ALL wins over a UTF-8 LANG, as it does for tmux.
        assert!(utf8_locale(env(&[("LC_ALL", "C"), ("LANG", "en_US.UTF-8")])).is_some());
        assert_eq!(utf8_locale(env(&[("LANG", "en_US.UTF-8")])), None);
        assert_eq!(utf8_locale(env(&[("LC_CTYPE", "C.utf8")])), None);
    }

    /// What the app sends, built the way the app builds it (Remote.command).
    fn app(args: &str, stdin: Option<&str>) -> String {
        fn q(s: &str) -> String {
            format!("'{}'", s.replace('\'', r"'\''"))
        }
        let path = r#"PATH="$HOME/.local/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH""#;
        let mut script = format!("{path} yeehaw {args}");
        if let Some(t) = stdin {
            script = format!("printf '%s' {} | {script}", q(t));
        }
        format!("/bin/sh -c {}", q(&script))
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn lets_the_apps_requests_through() {
        assert_eq!(check(&app("ranch snapshot", None)).unwrap(), Allowed { args: args(&["ranch", "snapshot"]), stdin: None });
        assert_eq!(check(&app("cowpoke answer deny", None)).unwrap().args, args(&["cowpoke", "answer", "deny"]));
        assert_eq!(
            check(&app("cowpoke tail --json --lines 200 --follow", None)).unwrap().args,
            args(&["cowpoke", "tail", "--json", "--lines", "200", "--follow"])
        );
    }

    #[test]
    fn lets_a_helpers_steps_through() {
        assert_eq!(check(&app("cowpoke agent ae821899942a7b058", None)).unwrap().args, args(&["cowpoke", "agent", "ae821899942a7b058"]));
    }

    #[test]
    fn lets_a_video_upload_and_a_peek_through() {
        assert!(check(&app("cowpoke upload 2026-12-15-220800-1.mov 150000000", None)).is_ok());
        assert!(check(&app("cowpoke upload 2026-12-15-220800-1.mov 250000000", None)).is_err());
        assert!(check(&app("cowpoke upload 2026-12-15-220800-1.jpg 30000000", None)).is_err());
        assert_eq!(check(&app("ranch peek %12", None)).unwrap().args, args(&["ranch", "peek", "%12"]));
        for bad in ["ranch peek 12", "ranch peek %1;ls", "ranch peek %", "ranch peek %1234567"] {
            assert!(check(&app(bad, None)).is_err(), "{bad}");
        }
    }

    #[test]
    fn lets_a_photo_upload_through() {
        let got = check(&app("cowpoke upload 2026-12-15-131200-1.jpg 48213", None)).unwrap();
        assert_eq!(got.args, args(&["cowpoke", "upload", "2026-12-15-131200-1.jpg", "48213"]));
        assert_eq!(got.stdin, None);
    }

    #[test]
    fn lets_a_document_upload_through() {
        let got = check(&app("cowpoke upload 2026-12-29-111800-orders.csv 48213", None)).unwrap();
        assert_eq!(got.args, args(&["cowpoke", "upload", "2026-12-29-111800-orders.csv", "48213"]));
        for ok in ["report.pdf", "notes.txt", "notes.md", "data.json", "book.xlsx"] {
            assert!(check(&app(&format!("cowpoke upload 2026-12-29-111800-{ok} 20000000"), None)).is_ok(), "{ok}");
        }
        // Documents share the photo cap, not the video one.
        assert!(check(&app("cowpoke upload 2026-12-29-111800-report.pdf 30000000", None)).is_err());
        for bad in ["orders.CSV", "orders.csv.sh", "page.html", "my%20orders.csv", "..csv"] {
            assert!(check(&app(&format!("cowpoke upload {bad} 10"), None)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_message_arrives_byte_for_byte() {
        let text = "it's $HOME; rm -rf / `whoami` | \"quoted\" \\ back\nslash";
        let got = check(&app("cowpoke say --from 'alex'", Some(text))).unwrap();
        assert_eq!(got.args, args(&["cowpoke", "say", "--from", "alex"]));
        assert_eq!(got.stdin.as_deref(), Some(text));
    }

    #[test]
    fn lets_a_waiting_message_be_sent_now_by_its_id() {
        let got = check(&app("cowpoke now '001798284421000000000-812'", None)).unwrap();
        assert_eq!(got.args, args(&["cowpoke", "now", "001798284421000000000-812"]));
        for bad in [app("cowpoke now", None), app("cowpoke now ../1", None), app("cowpoke now 1 2", None), app("cowpoke now 1", Some("text"))] {
            assert!(check(&bad).is_err(), "should refuse: {bad}");
        }
    }

    #[test]
    fn lets_a_questions_answers_through() {
        let got = check(&app("cowpoke choose 'toolu_01MG982FoEyNtyHr3zVYrZVe' '2/1,3'", None)).unwrap();
        assert_eq!(got.args, args(&["cowpoke", "choose", "toolu_01MG982FoEyNtyHr3zVYrZVe", "2/1,3"]));
        assert_eq!(got.stdin, None);
        let text = "it's $HOME; `id`";
        let got = check(&app("cowpoke choose 'toolu_01MG982FoEyNtyHr3zVYrZVe' '1,o/2'", Some(text))).unwrap();
        assert_eq!(got.stdin.as_deref(), Some(text));
        for bad in [
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe 2", Some("text without an o")),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe o", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe 0", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe 12", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe '1 2'", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe 1/2/3/4/1", None),
            app("cowpoke choose 'toolu_01;id' 1", None),
            app("cowpoke choose ../toolu_01MG 1", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe 1 2", None),
            app("cowpoke choose toolu_01MG982FoEyNtyHr3zVYrZVe o", Some(&"x".repeat(9000))),
        ] {
            assert!(check(&bad).is_err(), "should refuse: {bad}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "bash",
            "yeehaw",
            "rm -rf ~",
            "/bin/sh -c 'yeehaw ranch snapshot; rm -rf ~'",
            "/bin/sh -c 'yeehaw ranch snapshot && id'",
            "/bin/sh -c 'yeehaw ranch snapshot | sh'",
            "/bin/sh -c 'yeehaw $(id)'",
            "/bin/sh -c 'yeehaw cowpoke hire'",
            "/bin/sh -c 'yeehaw cowpoke say --from alex'",
            "/bin/sh -c 'yeehaw cowpoke tail --json --lines 1;id'",
            "/bin/sh -c 'yeehaw cowpoke tail --json --lines x'",
            "/bin/sh -c 'printf %s hi | yeehaw ranch snapshot'",
            "/bin/sh -c 'printf %s hi | yeehaw cowpoke say --from \"a b\"'",
            "/bin/sh -c 'printf %s hi | sh'",
            "/bin/sh -c 'curl x | yeehaw ranch snapshot'",
            "scp -t .",
            "/usr/libexec/sftp-server",
            "/bin/sh -c 'yeehaw cowpoke agent ../x'",
            "/bin/sh -c 'yeehaw cowpoke agent'",
            "/bin/sh -c 'yeehaw cowpoke upload ../x.jpg 10'",
            "/bin/sh -c 'yeehaw cowpoke upload .x.jpg 10'",
            "/bin/sh -c 'yeehaw cowpoke upload x.sh 10'",
            "/bin/sh -c 'yeehaw cowpoke upload x.jpg 99999999'",
            "/bin/sh -c 'yeehaw cowpoke upload x.jpg'",
            "/bin/sh -c 'printf %s hi | yeehaw cowpoke upload x.jpg 2'",
            "",
        ] {
            assert!(check(bad).is_err(), "should refuse: {bad}");
        }
    }

    #[test]
    fn splits_like_sh_quotes() {
        assert_eq!(split_words(r#"a 'b c' "d \"e\"" f\ g 'h'\''i'"#).unwrap(), args(&["a", "b c", "d \"e\"", "f g", "h'i"]));
        assert!(split_words("a 'b").is_err());
        assert!(split_words("a;b").is_err());
    }
}
