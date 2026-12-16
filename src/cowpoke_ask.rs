//! Claude Code's multiple-choice questions (its AskUserQuestion tool), for the
//! phone: what the cowpoke is asking, and `yeehaw cowpoke choose`, which picks
//! the answers in the cowpoke's window.
//!
//! Claude writes the question to its transcript only once it has been
//! answered, so while the dialog is open the question comes from the hook
//! script, which keeps the PreToolUse input beside the pane's signal as
//! `<pane>.ask` and drops it on the PostToolUse that follows.
//!
//! The dialog, as Claude Code 2.1 draws it (keys tried on a live session):
//! - One choice: a digit picks that option and moves on: to the next question,
//!   to the review, or (a lone question) straight to Claude.
//! - Several choices: a digit ticks that option and the cursor stays put. ↓ past
//!   the options and "Type something else" reaches "Next" (or "Submit"); Enter.
//! - "Type something else" is option n+1. With one choice its digit opens the
//!   text field: type, Enter. With several, ↓ onto it and type (typing ticks it).
//! - Several questions end on a review screen whose first row is "Submit answers".
//!
//! Every step checks the screen before the next key, so nothing is typed into
//! the wrong place: if the dialog isn't what was expected, it stops and says so.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::config;

/// Claude allows 1–4 questions of 2–4 options; the dialog's digits reach 9.
pub const MAX_QUESTIONS: usize = 4;
const MAX_OPTIONS: usize = 8;
/// The longest "other" answer the phone can send.
pub const MAX_OTHER_CHARS: usize = 500;
const DESCRIPTION_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub question: String,
    pub header: String,
    pub multi: bool,
    pub options: Vec<String>,
}

/// The question waiting in the cowpoke's window.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    /// Claude's tool_use id, which the answer's tool_result carries.
    pub call: String,
    pub questions: Vec<Question>,
    /// The questions as the phone gets them, labels and descriptions.
    pub shown: Value,
}

/// Claude's ids look like `toolu_01MG982FoEyNtyHr3zVYrZVe`.
pub fn valid_call(id: &str) -> bool {
    (8..=80).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn ask_file(pane: &str) -> PathBuf {
    config::signals_dir().join(format!("{}.ask", crate::signals::sanitize_pane_id(pane)))
}

/// The open question in `pane`, if the hook kept one.
pub fn pending(pane: &str) -> Option<Pending> {
    parse_pending(&std::fs::read_to_string(ask_file(pane)).ok()?)
}

/// The hook's PreToolUse input, as Claude sends it.
pub fn parse_pending(text: &str) -> Option<Pending> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v["tool_name"] != "AskUserQuestion" {
        return None;
    }
    let call = v["tool_use_id"].as_str().filter(|c| valid_call(c))?.to_string();
    let raw = v["tool_input"]["questions"].as_array()?;
    if raw.is_empty() || raw.len() > MAX_QUESTIONS {
        return None;
    }
    let mut questions = Vec::new();
    let mut shown = Vec::new();
    for q in raw {
        let opts = q["options"].as_array()?;
        if opts.is_empty() || opts.len() > MAX_OPTIONS {
            return None;
        }
        let options = opts.iter().map(|o| o["label"].as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?;
        let question = q["question"].as_str()?.to_string();
        let header = q["header"].as_str().unwrap_or("").to_string();
        let multi = q["multiSelect"] == true;
        shown.push(json!({
            "question": question, "header": header, "multiSelect": multi,
            "options": opts.iter().map(|o| json!({
                "label": o["label"],
                "description": clip(o["description"].as_str().unwrap_or(""), DESCRIPTION_CHARS),
            })).collect::<Vec<_>>(),
        }));
        questions.push(Question { question, header, multi, options });
    }
    Some(Pending { call, questions, shown: Value::Array(shown) })
}

/// `{"type":"question",…}` for the tail.
pub fn question_event(p: &Pending, t: i64) -> Value {
    json!({"type":"question","id":format!("ask:{}", p.call),"t":t,"call":p.call,"questions":p.shown})
}

/// `{"type":"answer",…}` from the result Claude records once the questions are
/// answered: each question with what was picked, in the order asked. Several
/// choices come as one string, "Apple, Cherry", as Claude passes them on.
pub fn answer_event(call: &str, result: &Value, t: i64) -> Option<Value> {
    let answers = result["answers"].as_object()?;
    let mut out: Vec<Value> = Vec::new();
    for q in result["questions"].as_array().into_iter().flatten() {
        let Some(text) = q["question"].as_str() else { continue };
        if let Some(a) = answers.get(text).and_then(Value::as_str) {
            out.push(json!({"question":text,"header":q["header"].as_str().unwrap_or(""),"answer":a}));
        }
    }
    for (text, a) in answers {
        if let (Some(a), false) = (a.as_str(), out.iter().any(|o| o["question"] == text.as_str())) {
            out.push(json!({"question":text,"header":"","answer":a}));
        }
    }
    Some(json!({"type":"answer","id":format!("answer:{call}"),"t":t,"call":call,"answers":out}))
}

/// One question's answer: option numbers (from 1), and typed text, if any.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Answer {
    pub options: Vec<usize>,
    pub other: Option<String>,
}

/// What the phone sends: each question's picks, questions split by `/`, picks
/// by `,`; a digit is an option, `o` the typed answer. `2/1,3,o`.
pub fn valid_spec(spec: &str) -> bool {
    !spec.is_empty()
        && spec.len() <= 64
        && spec.split('/').count() <= MAX_QUESTIONS
        && spec.split('/').all(|g| {
            !g.is_empty() && g.split(',').count() <= MAX_OPTIONS + 1 && g.split(',').all(|p| p == "o" || (p.len() == 1 && p.as_bytes()[0].is_ascii_digit() && p != "0"))
        })
}

/// The picks for `questions`. `others` holds one line of text per `o`, in order.
pub fn parse_answers(spec: &str, others: &str, questions: &[Question]) -> Result<Vec<Answer>> {
    anyhow::ensure!(valid_spec(spec), "answers look like 2/1,3,o: one group per question, `o` for typed text");
    let groups: Vec<&str> = spec.split('/').collect();
    anyhow::ensure!(
        groups.len() == questions.len(),
        "{} answers for {} questions",
        groups.len(),
        questions.len()
    );
    let others = others.trim_end_matches(['\n', '\r']);
    let mut lines = if others.trim().is_empty() { Vec::new() } else { others.split('\n').collect() }.into_iter();
    let mut out = Vec::new();
    for (g, q) in groups.iter().zip(questions) {
        let mut a = Answer::default();
        for p in g.split(',') {
            if p == "o" {
                anyhow::ensure!(a.other.is_none(), "one typed answer per question");
                let text = clean_other(lines.next().context("an `o` with no text for it")?);
                anyhow::ensure!(!text.is_empty(), "a typed answer is empty");
                a.other = Some(text);
            } else {
                let k: usize = p.parse()?;
                anyhow::ensure!((1..=q.options.len()).contains(&k), "\"{}\" has no option {k}", q.question);
                anyhow::ensure!(!a.options.contains(&k), "option {k} twice");
                a.options.push(k);
            }
        }
        if !q.multi {
            anyhow::ensure!(a.options.len() + a.other.is_some() as usize == 1, "\"{}\" takes one answer", q.question);
        }
        a.options.sort_unstable();
        out.push(a);
    }
    anyhow::ensure!(lines.next().is_none(), "more typed answers than `o`s");
    Ok(out)
}

/// Typed text goes in as keystrokes: one line, no control characters.
fn clean_other(s: &str) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    flat.trim().chars().take(MAX_OTHER_CHARS).collect()
}

/// One thing to do in the window: a check of the screen, or keys to press.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The dialog shows question i (from 0) and its options.
    Shows(usize),
    /// The highlighted row is option row n (from 1).
    CursorOn(usize),
    /// The highlighted row is "Next" or "Submit", under the options.
    CursorOnSubmit,
    /// Question i's option rows are ticked exactly at these numbers.
    Ticked(usize, Vec<usize>),
    /// The review of several questions, "Submit answers" highlighted.
    Review,
    /// A tmux key name: "1", "Down", "Enter".
    Key(String),
    /// Typed as it stands.
    Text(String),
    /// The dialog has gone.
    Closed,
}

/// The checks and keys that answer `questions` with `answers`.
pub fn steps(questions: &[Question], answers: &[Answer]) -> Vec<Step> {
    use Step::*;
    let key = |k: &str| Key(k.to_string());
    let mut s = Vec::new();
    for (i, (q, a)) in questions.iter().zip(answers).enumerate() {
        let n = q.options.len();
        s.push(Shows(i));
        if !q.multi {
            match (&a.other, a.options.first()) {
                (Some(text), _) => s.extend([Key((n + 1).to_string()), CursorOn(n + 1), Text(text.clone()), key("Enter")]),
                (None, Some(k)) => s.push(Key(k.to_string())),
                (None, None) => {}
            }
            continue;
        }
        s.push(CursorOn(1));
        s.extend(a.options.iter().map(|k| Key(k.to_string())));
        s.push(Ticked(i, a.options.clone()));
        s.extend((0..n).map(|_| key("Down")));
        if let Some(text) = &a.other {
            s.extend([CursorOn(n + 1), Text(text.clone())]);
        }
        s.extend([key("Down"), CursorOnSubmit, key("Enter")]);
    }
    if questions.len() > 1 {
        s.extend([Review, key("1")]);
    }
    s.push(Closed);
    s
}

/// Where the keys go and the screen comes from. tmux, or a fake in tests.
pub trait Screen {
    fn capture(&self) -> Result<String>;
    fn key(&self, key: &str) -> Result<()>;
    fn text(&self, text: &str) -> Result<()>;
}

pub struct Timing {
    /// After each key, so the dialog takes them one at a time.
    pub gap: Duration,
    /// How long a check waits for the screen to catch up.
    pub patience: Duration,
}

impl Timing {
    pub fn real() -> Self {
        Timing { gap: Duration::from_millis(150), patience: Duration::from_secs(3) }
    }
}

/// Carries out `steps`, stopping at the first check the screen fails.
pub fn run(screen: &impl Screen, questions: &[Question], steps: &[Step], timing: &Timing) -> Result<()> {
    let mut pressed = false;
    for step in steps {
        match step {
            Step::Key(k) => {
                screen.key(k)?;
                pressed = true;
                std::thread::sleep(timing.gap);
            }
            Step::Text(t) => {
                screen.text(t)?;
                pressed = true;
                std::thread::sleep(timing.gap);
            }
            check => {
                let start = Instant::now();
                loop {
                    let shot = screen.capture()?;
                    match holds(check, questions, &shot) {
                        Ok(()) => break,
                        Err(why) if start.elapsed() >= timing.patience => {
                            if !pressed {
                                anyhow::bail!("couldn't find the question on the cowpoke's screen ({why}); answer it in the window");
                            }
                            anyhow::bail!("the question didn't go as expected ({why}); finish it in the window");
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(60)),
                    }
                }
            }
        }
    }
    Ok(())
}

/// Whether the screen shows what `check` expects; if not, why.
pub fn holds(check: &Step, questions: &[Question], screen: &str) -> Result<(), String> {
    let dialog = dialog(screen);
    if *check == Step::Closed {
        let open = dialog.as_ref().is_some_and(|d| {
            questions.iter().any(|q| shows(d, q)) || rows(d).any(|r| r.cursor && r.num == Some(1) && r.text.starts_with("Submit"))
        });
        return if open { Err("the question is still open".into()) } else { Ok(()) };
    }
    let d = dialog.ok_or("no question dialog")?;
    match check {
        Step::Shows(i) => {
            let q = &questions[*i];
            if shows(&d, q) { Ok(()) } else { Err(format!("\"{}\" isn't showing", clip(&q.question, 60))) }
        }
        Step::CursorOn(n) => {
            if rows(&d).any(|r| r.cursor && r.num == Some(*n)) { Ok(()) } else { Err(format!("row {n} isn't highlighted")) }
        }
        Step::CursorOnSubmit => {
            if rows(&d).any(|r| r.cursor && r.num.is_none() && matches!(r.text, "Next" | "Submit")) {
                Ok(())
            } else {
                Err("Next isn't highlighted".into())
            }
        }
        Step::Ticked(i, want) => {
            for k in 1..=questions[*i].options.len() {
                let row = rows(&d).find(|r| r.num == Some(k)).ok_or(format!("no row {k}"))?;
                let ticked = row.tick.is_some_and(|c| c != ' ');
                if row.tick.is_none() || ticked != want.contains(&k) {
                    return Err(format!("row {k} isn't {}", if want.contains(&k) { "ticked" } else { "clear" }));
                }
            }
            Ok(())
        }
        Step::Review => {
            if rows(&d).any(|r| r.cursor && r.num == Some(1) && r.text.starts_with("Submit")) {
                Ok(())
            } else {
                Err("no Submit answers".into())
            }
        }
        Step::Key(_) | Step::Text(_) | Step::Closed => Ok(()),
    }
}

/// The dialog at the bottom of the screen: the lines under the last rule,
/// trimmed, when they end in key help that offers "esc to cancel".
fn dialog(screen: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = lines.iter().rposition(|l| {
        let t = l.trim();
        t.chars().count() >= 10 && t.chars().all(|c| c == '─' || c == '━')
    })?;
    let body: Vec<String> = lines[rule + 1..].iter().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    body.iter().any(|l| l.contains("esc to cancel")).then_some(body)
}

/// Whether the dialog shows this question: its text, and a row per option.
fn shows(d: &[String], q: &Question) -> bool {
    let all = squash(&d.join(" "));
    let text: String = squash(&q.question).chars().take(60).collect();
    all.contains(&text)
        && q.options.iter().enumerate().all(|(i, label)| {
            let label: String = squash(label).chars().take(20).collect();
            rows(d).any(|r| r.num == Some(i + 1) && squash(r.text).starts_with(&label))
        })
}

/// One row of the dialog: `❯ 2. [✔] Banana`, `3. Type something else`, `❯ Next`.
#[derive(Debug)]
struct Row<'a> {
    cursor: bool,
    num: Option<usize>,
    tick: Option<char>,
    text: &'a str,
}

fn rows(d: &[String]) -> impl Iterator<Item = Row<'_>> {
    d.iter().map(|l| {
        let (cursor, rest) = match l.strip_prefix('❯').or_else(|| l.strip_prefix("> ")) {
            Some(r) => (true, r.trim_start()),
            None => (false, l.as_str()),
        };
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let (num, rest) = match (digits, rest[digits..].strip_prefix(". ")) {
            (1..=2, Some(r)) => (rest[..digits].parse().ok(), r),
            _ => (None, rest),
        };
        let mut tick = None;
        let mut text = rest;
        if num.is_some() {
            let mut cs = rest.chars();
            if let (Some('['), Some(c), Some(']')) = (cs.next(), cs.next(), cs.next()) {
                tick = Some(c);
                text = cs.as_str().trim_start();
            }
        }
        Row { cursor, num, tick, text: text.trim() }
    })
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    } else {
        s.to_string()
    }
}

/// The cowpoke's tmux pane.
struct Tmux<'a>(&'a str);

impl Screen for Tmux<'_> {
    fn capture(&self) -> Result<String> {
        let out = std::process::Command::new("tmux").args(["capture-pane", "-p", "-t", self.0]).output()?;
        anyhow::ensure!(out.status.success(), "tmux capture-pane failed");
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    fn key(&self, key: &str) -> Result<()> {
        let ok = std::process::Command::new("tmux").args(["send-keys", "-t", self.0, key]).status()?.success();
        anyhow::ensure!(ok, "tmux send-keys failed");
        Ok(())
    }
    fn text(&self, text: &str) -> Result<()> {
        let ok = std::process::Command::new("tmux").args(["send-keys", "-t", self.0, "-l", "--", text]).status()?.success();
        anyhow::ensure!(ok, "tmux send-keys failed");
        Ok(())
    }
}

/// Answer the question in `pane` whose call is `call`.
pub fn choose_in(pane: &str, call: &str, spec: &str, others: &str) -> Result<()> {
    anyhow::ensure!(valid_call(call), "not a question id: {call}");
    let p = pending(pane).context("the cowpoke isn't asking a question right now")?;
    anyhow::ensure!(p.call == call, "that question isn't the one on the cowpoke's screen any more");
    let answers = parse_answers(spec, others, &p.questions)?;
    run(&Tmux(pane), &p.questions, &steps(&p.questions, &answers), &Timing::real())
}

/// `yeehaw cowpoke choose <call> <picks>`: answer the cowpoke's open question.
pub fn choose(call: &str, spec: &str, others: &str) -> Result<()> {
    let windows = crate::tmux::list_yeehaw_windows();
    let w = crate::cowpoke::find_window(&windows).context("the cowpoke is asleep")?;
    choose_in(&w.pane_id, call, spec, others)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn q(text: &str, multi: bool, options: &[&str]) -> Question {
        Question { question: text.into(), header: "H".into(), multi, options: options.iter().map(|s| s.to_string()).collect() }
    }

    fn hook_input(questions: Value) -> String {
        json!({"session_id":"s","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion",
            "tool_input":{"questions":questions},"tool_use_id":"toolu_01LVDA8s54D5jHNSFR38cLb7"})
        .to_string()
    }

    #[test]
    fn the_hooks_input_becomes_a_question_event() {
        let input = hook_input(json!([
            {"question":"Which fruits?","header":"Fruit","multiSelect":true,"options":[
                {"label":"Apple","description":"Crisp"},{"label":"Banana","description":"Soft"}]},
            {"question":"Which color?","header":"Color","multiSelect":false,"options":[
                {"label":"Red","description":"Warm"},{"label":"Green"}]}
        ]));
        let p = parse_pending(&input).unwrap();
        assert_eq!(p.call, "toolu_01LVDA8s54D5jHNSFR38cLb7");
        assert_eq!(p.questions[0], q("Which fruits?", true, &["Apple", "Banana"]).with_header("Fruit"));
        assert!(!p.questions[1].multi);
        let e = question_event(&p, 5);
        assert_eq!(e["type"], "question");
        assert_eq!(e["id"], "ask:toolu_01LVDA8s54D5jHNSFR38cLb7");
        assert_eq!(e["questions"][1]["options"][1], json!({"label":"Green","description":""}));
        assert_eq!(e["questions"][0]["multiSelect"], true);
    }

    impl Question {
        fn with_header(mut self, h: &str) -> Self {
            self.header = h.into();
            self
        }
    }

    #[test]
    fn anything_else_is_not_a_question() {
        assert!(parse_pending("{}").is_none());
        assert!(parse_pending("not json").is_none());
        let bash = json!({"tool_name":"Bash","tool_input":{"command":"ls"},"tool_use_id":"toolu_1234567"}).to_string();
        assert!(parse_pending(&bash).is_none());
        assert!(parse_pending(&hook_input(json!([]))).is_none());
        assert!(parse_pending(&hook_input(json!([{"question":"Q","options":[]}]))).is_none());
        let bad_id = hook_input(json!([{"question":"Q","options":[{"label":"A"}]}])).replace("toolu_01LVDA8s54D5jHNSFR38cLb7", "x;rm -rf");
        assert!(parse_pending(&bad_id).is_none());
    }

    #[test]
    fn the_answer_comes_back_in_the_order_asked() {
        let result = json!({"questions":[{"question":"Which fruits?","header":"Fruit"},{"question":"Which color?","header":"Color"}],
            "answers":{"Which color?":"Green","Which fruits?":"Apple, Cherry"},"annotations":{}});
        let e = answer_event("toolu_9", &result, 7).unwrap();
        assert_eq!(e["id"], "answer:toolu_9");
        assert_eq!(e["answers"], json!([
            {"question":"Which fruits?","header":"Fruit","answer":"Apple, Cherry"},
            {"question":"Which color?","header":"Color","answer":"Green"}]));
        assert!(answer_event("toolu_9", &json!("User rejected tool use"), 7).is_none());
    }

    #[test]
    fn picks_are_checked_against_the_question() {
        let qs = [q("Fruits?", true, &["Apple", "Banana", "Cherry"]), q("Color?", false, &["Red", "Green"])];
        let a = parse_answers("3,1,o/2", "a pony\n", &qs).unwrap();
        assert_eq!(a[0], Answer { options: vec![1, 3], other: Some("a pony".into()) });
        assert_eq!(a[1], Answer { options: vec![2], other: None });
        let a = parse_answers("o/o", "first\tline\nsecond", &qs).unwrap();
        assert_eq!((a[0].other.as_deref(), a[1].other.as_deref()), (Some("first line"), Some("second")));
        for (spec, others) in [
            ("1", ""),           // one answer for two questions
            ("1/1,2", ""),       // two picks for a one-choice question
            ("4/1", ""),         // no option 4
            ("1,1/1", ""),       // twice
            ("o/1", ""),         // no text
            ("1/1", "spare"),    // text with no `o`
            ("o/1", "  "),       // blank text
            ("1/0", ""),
            ("1;2/1", ""),
        ] {
            assert!(parse_answers(spec, others, &qs).is_err(), "{spec:?} {others:?}");
        }
    }

    #[test]
    fn specs_are_short_and_plain() {
        for ok in ["1", "2/1,3,o", "o", "1/2/3/4", "9"] {
            assert!(valid_spec(ok), "{ok}");
        }
        for bad in ["", "0", "10", "1//2", "1/2/3/4/1", "a", "1,", "1 2", "1;id", "$(id)", "o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o,o"] {
            assert!(!valid_spec(bad), "{bad}");
        }
    }

    #[test]
    fn keys_for_each_kind_of_question() {
        use Step::*;
        let k = |s: &str| Key(s.to_string());
        let one = [q("Fruit?", false, &["Apple", "Banana", "Cherry"])];
        assert_eq!(steps(&one, &parse_answers("2", "", &one).unwrap()), vec![Shows(0), k("2"), Closed]);
        assert_eq!(
            steps(&one, &parse_answers("o", "Fig", &one).unwrap()),
            vec![Shows(0), k("4"), CursorOn(4), Text("Fig".into()), k("Enter"), Closed]
        );
        let many = [q("Pets?", true, &["Dog", "Cat"])];
        assert_eq!(
            steps(&many, &parse_answers("2,o", "a pony", &many).unwrap()),
            vec![Shows(0), CursorOn(1), k("2"), Ticked(0, vec![2]), k("Down"), k("Down"), CursorOn(3),
                 Text("a pony".into()), k("Down"), CursorOnSubmit, k("Enter"), Closed]
        );
        let two = [q("Tools?", true, &["Hammer", "Saw"]), q("Size?", false, &["S", "L"])];
        assert_eq!(
            steps(&two, &parse_answers("1/2", "", &two).unwrap()),
            vec![Shows(0), CursorOn(1), k("1"), Ticked(0, vec![1]), k("Down"), k("Down"), k("Down"), CursorOnSubmit, k("Enter"),
                 Shows(1), k("2"), Review, k("1"), Closed]
        );
    }

    // What the dialog looked like on screen, captured from Claude Code 2.1.348.
    const SINGLE: &str = "\
❯ Use the AskUserQuestion tool
────────────────────────────────────────────────
  Ask · Fruit
  Which fruit do you like?
  ❯ 1. Apple
       Crisp and sweet, easy to carry anywhere.
    2. Banana
       Soft, potassium-rich, and naturally portable.
    3. Type something else
  ↑/↓ to navigate · enter to select · esc to cancel
";

    const PROMPT: &str = "\
⏺ Answered Claude's questions:
  ⎿  · Which fruit do you like? → Banana
────────────────────────────────────────────────
❯
────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)
";

    #[test]
    fn reads_the_dialog_off_the_screen() {
        let fruit = [q("Which fruit do you like?", false, &["Apple", "Banana"])];
        assert_eq!(holds(&Step::Shows(0), &fruit, SINGLE), Ok(()));
        assert_eq!(holds(&Step::CursorOn(1), &fruit, SINGLE), Ok(()));
        assert!(holds(&Step::CursorOn(3), &fruit, SINGLE).is_err());
        assert!(holds(&Step::Closed, &fruit, SINGLE).is_err());
        // The answered question is still in view above the prompt, but no dialog is open.
        assert!(holds(&Step::Shows(0), &fruit, PROMPT).is_err());
        assert_eq!(holds(&Step::Closed, &fruit, PROMPT), Ok(()));
        let other = [q("Which pet?", false, &["Apple", "Banana"])];
        assert!(holds(&Step::Shows(0), &other, SINGLE).is_err());
        let relabelled = [q("Which fruit do you like?", false, &["Apple", "Pear"])];
        assert!(holds(&Step::Shows(0), &relabelled, SINGLE).is_err());
    }

    /// A small model of the dialog, drawn the way Claude Code draws it, that
    /// takes the same keys. Enough to run the steps end to end.
    struct Fake {
        qs: Vec<Question>,
        st: RefCell<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        at: usize,
        cursor: usize,
        typing: bool,
        ticks: Vec<Vec<bool>>,
        other: Vec<String>,
        picked: Vec<Option<String>>,
        review: bool,
        done: Option<Vec<String>>,
        keys: Vec<String>,
    }

    impl Fake {
        fn new(qs: &[Question]) -> Self {
            let st = FakeState {
                ticks: qs.iter().map(|q| vec![false; q.options.len() + 1]).collect(),
                other: vec![String::new(); qs.len()],
                picked: vec![None; qs.len()],
                ..Default::default()
            };
            Fake { qs: qs.to_vec(), st: RefCell::new(st) }
        }

        fn advance(&self, st: &mut FakeState) {
            st.typing = false;
            st.cursor = 0;
            if st.at + 1 < self.qs.len() {
                st.at += 1;
            } else if self.qs.len() > 1 {
                st.review = true;
            } else {
                self.finish(st);
            }
        }

        fn finish(&self, st: &mut FakeState) {
            st.done = Some(
                self.qs
                    .iter()
                    .enumerate()
                    .map(|(i, q)| {
                        if !q.multi {
                            return st.picked[i].clone().unwrap_or_default();
                        }
                        let mut v: Vec<String> =
                            (0..q.options.len()).filter(|&k| st.ticks[i][k]).map(|k| q.options[k].clone()).collect();
                        if st.ticks[i][q.options.len()] {
                            v.push(st.other[i].clone());
                        }
                        v.join(", ")
                    })
                    .collect(),
            );
        }

        fn answers(&self) -> Option<Vec<String>> {
            self.st.borrow().done.clone()
        }
    }

    impl Screen for Fake {
        fn capture(&self) -> Result<String> {
            let st = self.st.borrow();
            let mut s = String::from("some earlier output\n────────────────────────\n");
            if st.done.is_some() {
                s.push_str("❯ \n────────────────────────\n  ⏵⏵ auto mode on\n");
                return Ok(s);
            }
            if st.review {
                s.push_str("  Ask  Submit\n  ❯ 1. Submit answers\n    2. Cancel\n  esc to cancel\n");
                return Ok(s);
            }
            let q = &self.qs[st.at];
            s.push_str(&format!("  Ask · {}\n  {}\n", q.header, q.question));
            let n = q.options.len();
            for (i, label) in q.options.iter().chain(std::iter::once(&"Type something else".to_string())).enumerate() {
                let mark = if st.cursor == i { "❯" } else { " " };
                let label = if i == n && !st.other[st.at].is_empty() { st.other[st.at].clone() } else { label.clone() };
                let tick = if q.multi { if st.ticks[st.at][i] { "[✔] " } else { "[ ] " } } else { "" };
                s.push_str(&format!("  {mark} {}. {tick}{label}\n       a description\n", i + 1));
            }
            if q.multi {
                let mark = if st.cursor == n + 1 { "❯" } else { " " };
                s.push_str(&format!("  {mark}    {}\n", if self.qs.len() > 1 { "Next" } else { "Submit" }));
            }
            s.push_str("  ↑/↓ to navigate · esc to cancel\n");
            Ok(s)
        }

        fn key(&self, key: &str) -> Result<()> {
            let mut st = self.st.borrow_mut();
            st.keys.push(key.to_string());
            if st.review {
                if key == "1" || key == "Enter" {
                    self.finish(&mut st);
                }
                return Ok(());
            }
            let q = self.qs[st.at].clone();
            let n = q.options.len();
            let at = st.at;
            match key {
                "Down" => st.cursor = (st.cursor + 1).min(if q.multi { n + 1 } else { n }),
                "Enter" if q.multi && st.cursor == n + 1 => self.advance(&mut st),
                "Enter" if !q.multi && st.typing => {
                    st.picked[at] = Some(st.other[at].clone());
                    self.advance(&mut st)
                }
                k if k.len() == 1 && st.typing => st.other[at].push_str(k),
                k => {
                    let Ok(d) = k.parse::<usize>() else { return Ok(()) };
                    if !(1..=n + 1).contains(&d) {
                        return Ok(());
                    }
                    if q.multi {
                        st.ticks[at][d - 1] ^= true;
                    } else if d == n + 1 {
                        st.cursor = n;
                        st.typing = true;
                    } else {
                        st.picked[at] = Some(q.options[d - 1].clone());
                        self.advance(&mut st);
                    }
                }
            }
            Ok(())
        }

        fn text(&self, text: &str) -> Result<()> {
            let mut st = self.st.borrow_mut();
            let q = &self.qs[st.at];
            let n = q.options.len();
            if st.cursor == n {
                let at = st.at;
                st.other[at].push_str(text);
                if q.multi {
                    st.ticks[at][n] = true;
                }
            }
            Ok(())
        }
    }

    fn answer_with(qs: &[Question], spec: &str, others: &str) -> Result<Vec<String>> {
        let fake = Fake::new(qs);
        let fast = Timing { gap: Duration::ZERO, patience: Duration::ZERO };
        run(&fake, qs, &steps(qs, &parse_answers(spec, others, qs)?), &fast)?;
        Ok(fake.answers().expect("the dialog closed"))
    }

    #[test]
    fn the_steps_answer_the_dialog() {
        let fruit = [q("Which fruit?", false, &["Apple", "Banana", "Cherry"])];
        assert_eq!(answer_with(&fruit, "2", "").unwrap(), ["Banana"]);
        assert_eq!(answer_with(&fruit, "o", "Friday, 3 pm").unwrap(), ["Friday, 3 pm"]);
        let pets = [q("Which pets?", true, &["Dog", "Cat"])];
        assert_eq!(answer_with(&pets, "2,o", "a pony 42").unwrap(), ["Cat, a pony 42"]);
        assert_eq!(answer_with(&pets, "1,2", "").unwrap(), ["Dog, Cat"]);
        let both = [q("Which tools?", true, &["Hammer", "Saw", "Drill"]), q("Which size?", false, &["Small", "Large"])];
        assert_eq!(answer_with(&both, "2,o/1", "chisel").unwrap(), ["Saw, chisel", "Small"]);
        assert_eq!(answer_with(&both, "1,3/o", "huge").unwrap(), ["Hammer, Drill", "huge"]);
    }

    /// Answers a real dialog, to check the keys against a new Claude Code.
    /// Start `claude` in a scratch tmux pane with the hook script from
    /// `hooks.rs` and a scratch ranch, have it ask something, then:
    /// `ASKQ_PANE=%12 ASKQ_FILE=<ranch>/session-signals/_12.ask ASKQ_PICKS=2,o/1 ASKQ_OTHERS=fig cargo test live_dialog -- --ignored`
    #[test]
    #[ignore = "drives a live Claude Code in tmux"]
    fn live_dialog() {
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        let p = parse_pending(&std::fs::read_to_string(var("ASKQ_FILE")).unwrap()).expect("no question in ASKQ_FILE");
        let answers = parse_answers(&var("ASKQ_PICKS"), &var("ASKQ_OTHERS"), &p.questions).unwrap();
        run(&Tmux(&var("ASKQ_PANE")), &p.questions, &steps(&p.questions, &answers), &Timing::real()).unwrap();
    }

    #[test]
    fn nothing_is_pressed_unless_the_question_is_on_screen() {
        let asked = [q("Which fruit?", false, &["Apple", "Banana"])];
        let showing = [q("Which pet?", false, &["Dog", "Cat"])];
        let fake = Fake::new(&showing);
        let fast = Timing { gap: Duration::ZERO, patience: Duration::ZERO };
        let err = run(&fake, &asked, &steps(&asked, &parse_answers("1", "", &asked).unwrap()), &fast).unwrap_err();
        assert!(err.to_string().contains("couldn't find the question"), "{err}");
        assert!(fake.st.borrow().keys.is_empty());
    }
}
