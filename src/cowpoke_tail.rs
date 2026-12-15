//! `yeehaw cowpoke tail --json`: the cowpoke's conversation as a small, stable
//! event stream, for the phone app and anything else that wants to show it.
//!
//! Claude Code's transcript format is internal and changes between versions,
//! so this is the one place that reads it. Everything downstream sees only the
//! events below; when Claude changes its files, only this module changes.
//!
//! ```text
//! {"type":"hello","barn":"smashed-air","name":"Dusty","state":"waiting"}
//! {"type":"message","id":"…","t":1734200000,"from":"cam","text":"…"}
//! {"type":"reply","id":"…","t":…,"text":"markdown"}
//! {"type":"tool","id":"…","t":…,"name":"Bash","summary":"du -sh ~/Library",
//!  "call":"toolu_…","detail":[["command","du -sh ~/Library"]]}
//! {"type":"result","id":"…","t":…,"call":"toolu_…","text":"first lines…","error":false}
//! {"type":"state","t":…,"state":"needs","ask":"Bash command …"}
//! {"type":"compacted","t":…}
//! {"type":"ping","t":…}
//! ```
//!
//! `from` is the envelope's sender, or `window` for text typed straight into
//! the cowpoke's tmux window. A tool's result is cut to its first lines, so it
//! can be inspected without flooding the phone. Thinking and Claude's own
//! bookkeeping records are left out.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::cowpoke;
use crate::signals::SessionStatus;
use crate::tmux;

/// How much of the end of a transcript to read for the backlog. Transcripts of
/// a long-lived cowpoke grow large; the last few MB hold far more than 50 events.
const BACKLOG_BYTES: u64 = 4 * 1024 * 1024;

/// The transcript the cowpoke is writing: the newest `.jsonl` in its Claude
/// project folder.
pub fn transcript() -> Option<PathBuf> {
    let projects = dirs::home_dir()?.join(".claude/projects");
    let folder = cowpoke::conversation_folder(&projects, &cowpoke::dir())?;
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// Turn one transcript line into zero or more events.
pub fn events_from_line(line: &str) -> Vec<Value> {
    let Ok(rec) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let t = rec["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp())
        .unwrap_or(0);
    let uuid = rec["uuid"].as_str().unwrap_or("").to_string();
    let mut out = Vec::new();
    match rec["type"].as_str() {
        Some("system") if rec["subtype"] == "compact_boundary" => {
            out.push(json!({"type":"compacted","t":t}));
        }
        Some("user") => {
            if rec["isMeta"] == true || rec["isCompactSummary"] == true {
                return out;
            }
            if let Some(blocks) = rec["message"]["content"].as_array() {
                for (i, b) in blocks.iter().enumerate().filter(|(_, b)| b["type"] == "tool_result") {
                    out.push(json!({"type":"result","id":format!("{uuid}:{i}"),"t":t,
                        "call":b["tool_use_id"].as_str().unwrap_or(""),
                        "text":result_excerpt(&b["content"]),"error":b["is_error"] == true}));
                }
                if !out.is_empty() {
                    return out;
                }
            }
            // Claude Code marks who a turn came from; only a person's turns are
            // messages. Background-task notices and the like are not.
            if let Some(kind) = rec["origin"]["kind"].as_str() {
                if kind != "human" {
                    return out;
                }
            }
            let text = match &rec["message"]["content"] {
                Value::String(s) => s.clone(),
                Value::Array(blocks) => blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            let text = text.trim();
            // Tool results come back as user records with no text; slash
            // commands and their output are Claude's own bookkeeping.
            if text.is_empty()
                || text.starts_with("<command-")
                || text.starts_with("<local-command")
                || text.starts_with("<task-notification>")
            {
                return out;
            }
            let (from, body) = unwrap_envelope(text);
            out.push(json!({"type":"message","id":uuid,"t":t,"from":from,"text":body}));
        }
        Some("assistant") => {
            let Some(blocks) = rec["message"]["content"].as_array() else { return out };
            for (i, b) in blocks.iter().enumerate() {
                let id = format!("{uuid}:{i}");
                match b["type"].as_str() {
                    Some("text") => {
                        let text = b["text"].as_str().unwrap_or("").trim();
                        if !text.is_empty() {
                            out.push(json!({"type":"reply","id":id,"t":t,"text":text}));
                        }
                    }
                    Some("tool_use") => {
                        let name = b["name"].as_str().unwrap_or("tool");
                        out.push(json!({"type":"tool","id":id,"t":t,"name":short_tool(name),"summary":tool_summary(&b["input"]),
                            "call":b["id"].as_str().unwrap_or(""),"detail":tool_detail(&b["input"])}));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// `<ranch-message from="worm:x" at="…">\nbody\n</ranch-message>` → ("worm:x", "body").
/// Anything else was typed into the window by hand.
fn unwrap_envelope(text: &str) -> (String, String) {
    let parsed = (|| {
        let rest = strip_pasted(text.trim()).strip_prefix("<ranch-message from=\"")?;
        let (from, rest) = rest.split_once('"')?;
        let (_, body) = rest.split_once(">\n")?;
        let body = body.trim_end().strip_suffix("</ranch-message>")?;
        Some((from.to_string(), body.trim().to_string()))
    })();
    parsed.unwrap_or_else(|| ("window".to_string(), text.to_string()))
}

/// Claude Code wraps a long paste, such as a long `say`, in
/// `<pasted_content id="…">` … `</pasted_content id="…">`. The envelope is inside.
fn strip_pasted(text: &str) -> &str {
    let unwrapped = (|| {
        let rest = text.strip_prefix("<pasted_content id=\"")?;
        let (id, rest) = rest.split_once("\">")?;
        let closing = format!("</pasted_content id=\"{id}\">");
        Some(rest.trim_end().strip_suffix(closing.as_str())?.trim())
    })();
    unwrapped.unwrap_or(text)
}

/// `mcp__yeehaw__list_sessions` → `yeehaw list_sessions`.
fn short_tool(name: &str) -> String {
    match name.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", " ", 1),
        None => name.to_string(),
    }
}

/// One short line about what a tool call was for, from the fields tools
/// commonly carry. Never the whole input: a Write's content stays out.
fn tool_summary(input: &Value) -> String {
    let pick = ["description", "command", "file_path", "pattern", "url", "query", "path", "prompt"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("");
    let one_line = pick.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > 80 {
        format!("{}…", one_line.chars().take(79).collect::<String>())
    } else {
        one_line
    }
}

/// The inputs worth showing when a tool call is opened on the phone, in a
/// fixed order. A file's content and an edit's text stay out, as in the summary.
fn tool_detail(input: &Value) -> Value {
    const KEYS: [&str; 13] = [
        "description", "command", "file_path", "path", "pattern", "glob", "url", "query",
        "subagent_type", "skill", "args", "prompt", "notebook_path",
    ];
    let pairs: Vec<Value> = KEYS
        .iter()
        .filter_map(|k| input[*k].as_str().map(|v| json!([k, clip(v, DETAIL_CHARS)])))
        .collect();
    Value::Array(pairs)
}

/// How much of a tool's result reaches the phone.
const RESULT_LINES: usize = 30;
const RESULT_CHARS: usize = 3000;
const DETAIL_CHARS: usize = 1500;

fn result_excerpt(content: &Value) -> String {
    let full = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(str::to_string),
                Some("image") => Some("[image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let lines: Vec<&str> = full.trim_end().lines().collect();
    let mut text = lines.iter().take(RESULT_LINES).copied().collect::<Vec<_>>().join("\n");
    let cut = lines.len() > RESULT_LINES;
    text = clip(&text, RESULT_CHARS);
    if cut && !text.ends_with('…') {
        text.push_str("\n…");
    }
    text
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    } else {
        s.to_string()
    }
}

/// The cowpoke's state, and the permission prompt's text when it needs you.
fn current_state() -> (String, Option<String>) {
    let windows = tmux::list_yeehaw_windows();
    let Some(w) = cowpoke::find_window(&windows) else { return ("asleep".into(), None) };
    match crate::signals::read_signal_any_age(&w.pane_id).map(|s| s.status) {
        Some(SessionStatus::Working) => ("working".into(), None),
        Some(SessionStatus::Needs) => ("needs".into(), prompt_text(&w.pane_id)),
        _ => ("waiting".into(), None),
    }
}

/// The bottom of the pane, where Claude draws a permission prompt, without
/// the box-drawing. Good enough to say what is being asked.
fn prompt_text(pane: &str) -> Option<String> {
    let out = std::process::Command::new("tmux").args(["capture-pane", "-p", "-t", pane]).output().ok()?;
    let screen = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<String> = screen
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || "│╭╮╰╯─┌┐└┘".contains(c)).to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(14);
    Some(lines[start..].join("\n")).filter(|s| !s.is_empty())
}

/// Print the backlog (and with `follow`, everything after it).
pub fn tail(lines: usize, follow: bool) -> Result<()> {
    let name = cowpoke::hired().map(|c| c.name).context("no cowpoke hired on this barn")?;
    let barn = crate::config::this_machine_label().unwrap_or_default();
    let (mut state, mut ask) = current_state();
    let mut out = std::io::stdout().lock();
    emit(&mut out, &json!({"type":"hello","barn":barn,"name":name,"state":state}))?;

    // `offset` always points at the first byte not yet turned into events:
    // the start of an unfinished last line, which is read again next time.
    let mut file = transcript();
    let mut offset = 0u64;
    if let Some(path) = &file {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let start = len.saturating_sub(BACKLOG_BYTES);
        let (events, end, _) = read_from(path, start, start > 0)?;
        for e in events.iter().skip(events.len().saturating_sub(lines)) {
            emit(&mut out, e)?;
        }
        offset = end;
    }
    if ask.is_some() || state != "waiting" {
        emit(&mut out, &json!({"type":"state","t":now(),"state":state,"ask":ask}))?;
    }
    if !follow {
        return Ok(());
    }

    let mut last_ping = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        // A restarted cowpoke may write a new transcript file.
        let newest = transcript();
        if newest != file {
            file = newest;
            offset = 0;
        }
        if let Some(path) = &file {
            let (events, end, _) = read_from(path, offset, false)?;
            for e in &events {
                emit(&mut out, e)?;
            }
            offset = end;
        }
        let (s, a) = current_state();
        if s != state || a != ask {
            state = s;
            ask = a;
            emit(&mut out, &json!({"type":"state","t":now(),"state":state,"ask":ask}))?;
        }
        if last_ping.elapsed() > Duration::from_secs(30) {
            emit(&mut out, &json!({"type":"ping","t":now()}))?;
            last_ping = Instant::now();
        }
    }
}

/// Events from `path` starting at byte `start`. Returns them, the offset of
/// the first byte not consumed (the start of an unfinished last line, if any),
/// and that unfinished line. `skip_first` drops a line cut by `start`.
fn read_from(path: &Path, start: u64, skip_first: bool) -> Result<(Vec<Value>, u64, String)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = start.min(len);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let complete = buf.iter().rposition(|&b| b == b'\n').map(|i| i + 1).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..complete]);
    let mut events = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 && skip_first {
            continue;
        }
        events.extend(events_from_line(line));
    }
    let rest = String::from_utf8_lossy(&buf[complete..]).to_string();
    Ok((events, start + complete as u64, rest))
}

fn emit(out: &mut impl Write, v: &Value) -> Result<()> {
    // A closed pipe (the phone hung up) ends the tail.
    writeln!(out, "{v}").and_then(|_| out.flush()).context("output closed")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Answer the cowpoke's permission prompt. Allow presses Enter on Claude's
/// first option ("Yes"), deny presses Escape. Refuses unless it is actually
/// at a prompt with "Yes" selected, so a stray answer can't type into the
/// conversation.
pub fn answer(allow: bool) -> Result<()> {
    let windows = tmux::list_yeehaw_windows();
    let w = cowpoke::find_window(&windows).context("the cowpoke is asleep")?;
    let status = crate::signals::read_signal_any_age(&w.pane_id).map(|s| s.status);
    anyhow::ensure!(status == Some(SessionStatus::Needs), "the cowpoke isn't waiting on a permission prompt");
    let screen = prompt_text(&w.pane_id).unwrap_or_default();
    let key = if allow {
        anyhow::ensure!(
            screen.lines().any(|l| l.starts_with("❯ 1.") || l.starts_with("> 1.")),
            "couldn't find the prompt's \"Yes\" option selected; answer it in the window"
        );
        "Enter"
    } else {
        "Escape"
    };
    let ok = std::process::Command::new("tmux").args(["send-keys", "-t", &w.pane_id, key]).status()?.success();
    anyhow::ensure!(ok, "tmux send-keys failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: Value) -> String {
        v.to_string()
    }

    #[test]
    fn a_delivered_message_shows_its_sender_and_body() {
        let l = line(json!({"type":"user","uuid":"u1","timestamp":"2026-12-14T21:40:21.656Z",
            "message":{"role":"user","content":"<ranch-message from=\"worm:nightly\" at=\"2026-12-14 14:40\">\nBuild failed.\nSee log.\n</ranch-message>"}}));
        let e = events_from_line(&l);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["type"], "message");
        assert_eq!(e[0]["from"], "worm:nightly");
        assert_eq!(e[0]["text"], "Build failed.\nSee log.");
        assert_eq!(e[0]["id"], "u1");
        assert_eq!(e[0]["t"], 1797284421);
    }

    #[test]
    fn a_tool_call_carries_its_id_and_the_inputs_worth_inspecting() {
        let l = line(json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-14T21:40:21.656Z",
            "message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash",
                "input":{"command":"du -sh ~/Library","description":"Size the library","timeout":5}}]}}));
        let e = events_from_line(&l);
        assert_eq!(e[0]["call"], "toolu_1");
        assert_eq!(e[0]["detail"], json!([["description","Size the library"],["command","du -sh ~/Library"]]));
    }

    #[test]
    fn a_files_content_is_never_part_of_the_detail() {
        let l = line(json!({"type":"assistant","uuid":"a2","message":{"content":[{"type":"tool_use","id":"toolu_2","name":"Write",
            "input":{"file_path":"/x/secret.txt","content":"hunter2"}}]}}));
        let e = events_from_line(&l);
        assert_eq!(e[0]["detail"], json!([["file_path","/x/secret.txt"]]));
        assert!(!e[0].to_string().contains("hunter2"));
    }

    #[test]
    fn a_tool_result_comes_through_short() {
        let long = (1..=100).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let l = line(json!({"type":"user","uuid":"u9","timestamp":"2026-12-14T21:40:22Z","message":{"content":[
            {"type":"tool_result","tool_use_id":"toolu_1","content":long},
            {"type":"tool_result","tool_use_id":"toolu_2","is_error":true,"content":[{"type":"text","text":"nope"},{"type":"image","source":{}}]}
        ]}}));
        let e = events_from_line(&l);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0]["type"], "result");
        assert_eq!(e[0]["call"], "toolu_1");
        assert_eq!(e[0]["error"], false);
        let text = e[0]["text"].as_str().unwrap();
        assert!(text.starts_with("line 1\nline 2"));
        assert!(text.lines().count() <= RESULT_LINES + 1);
        assert!(text.ends_with("…"));
        assert_eq!(e[1]["text"], "nope\n[image]");
        assert_eq!(e[1]["error"], true);
    }

    #[test]
    fn background_task_notices_are_left_out() {
        let marked = line(json!({"type":"user","uuid":"u5","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification>\n<task-id>abc</task-id>\n<status>completed</status>\n</task-notification>"}}));
        assert!(events_from_line(&marked).is_empty());
        let unmarked = line(json!({"type":"user","uuid":"u6","message":{"content":"<task-notification>\n<task-id>abc</task-id>\n</task-notification>"}}));
        assert!(events_from_line(&unmarked).is_empty());
        let person = line(json!({"type":"user","uuid":"u7","origin":{"kind":"human"},"message":{"content":"hello"}}));
        assert_eq!(events_from_line(&person)[0]["text"], "hello");
    }

    #[test]
    fn a_long_message_pasted_by_claude_code_still_shows_its_sender() {
        let l = line(json!({"type":"user","uuid":"u3","message":{"content":
            "\n\n<pasted_content id=\"66b9\">\n<ranch-message from=\"owner\" at=\"2026-12-15 10:15\">\nA long one.\nTwo lines.\n</ranch-message>\n</pasted_content id=\"66b9\">\n"}}));
        let e = events_from_line(&l);
        assert_eq!(e[0]["from"], "owner");
        assert_eq!(e[0]["text"], "A long one.\nTwo lines.");
    }

    #[test]
    fn a_pasted_block_without_an_envelope_is_from_window() {
        let l = line(json!({"type":"user","uuid":"u4","message":{"content":"<pasted_content id=\"1\">\nnotes\n</pasted_content id=\"1\">"}}));
        let e = events_from_line(&l);
        assert_eq!(e[0]["from"], "window");
    }

    #[test]
    fn typing_in_the_window_is_from_window() {
        let l = line(json!({"type":"user","uuid":"u2","message":{"content":[{"type":"text","text":"how's the disk?"}]}}));
        let e = events_from_line(&l);
        assert_eq!(e[0]["from"], "window");
        assert_eq!(e[0]["text"], "how's the disk?");
    }

    #[test]
    fn bookkeeping_is_left_out() {
        for rec in [
            json!({"type":"user","isMeta":true,"message":{"content":"<local-command-caveat>x"}}),
            json!({"type":"user","isCompactSummary":true,"message":{"content":"This session is being continued"}}),
            json!({"type":"user","message":{"content":"<command-name>/compact</command-name>"}}),
            json!({"type":"user","message":{"content":"<local-command-stdout>Compacted</local-command-stdout>"}}),
            json!({"type":"attachment"}),
            json!({"type":"api-request-blob","message":{"content":[{"type":"text","text":"x"}]}}),
        ] {
            assert!(events_from_line(&line(rec.clone())).is_empty(), "{rec}");
        }
        assert!(events_from_line("not json").is_empty());
    }

    #[test]
    fn replies_and_tools_come_out_in_order_and_thinking_does_not() {
        let l = line(json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-14T21:40:23.519Z","message":{"content":[
            {"type":"thinking","thinking":"hmm"},
            {"type":"text","text":"Checking."},
            {"type":"tool_use","name":"Bash","input":{"command":"du -sh ~/Library\n  | sort"}},
            {"type":"tool_use","name":"mcp__yeehaw__list_projects","input":{}},
            {"type":"tool_use","name":"Write","input":{"file_path":"/tmp/x","content":"do not leak"}},
        ]}}));
        let e = events_from_line(&l);
        let kinds: Vec<&str> = e.iter().map(|v| v["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["reply", "tool", "tool", "tool"]);
        assert_eq!(e[0]["id"], "a1:1");
        assert_eq!(e[1]["summary"], "du -sh ~/Library | sort");
        assert_eq!(e[2]["name"], "yeehaw list_projects");
        assert_eq!(e[3]["summary"], "/tmp/x");
        assert!(!e.iter().any(|v| v.to_string().contains("do not leak")));
    }

    #[test]
    fn a_compaction_is_one_event() {
        let e = events_from_line(&line(json!({"type":"system","subtype":"compact_boundary","timestamp":"2026-12-14T21:40:48.131Z"})));
        assert_eq!(e, vec![json!({"type":"compacted","t":1797284448})]);
    }

    #[test]
    fn reading_stops_at_an_unfinished_line_and_picks_it_up_later() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let msg = |id: &str| line(json!({"type":"user","uuid":id,"message":{"content":"hi"}}));
        std::fs::write(&p, format!("{}\n{}", msg("a"), &msg("b")[..10])).unwrap();
        let (e, end, rest) = read_from(&p, 0, false).unwrap();
        assert_eq!(e.len(), 1);
        assert!(!rest.is_empty());
        std::fs::write(&p, format!("{}\n{}\n", msg("a"), msg("b"))).unwrap();
        let (e, _, rest) = read_from(&p, end, false).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["id"], "b");
        assert!(rest.is_empty());
    }

    #[test]
    fn a_backlog_read_from_the_middle_skips_the_cut_line() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let msg = |id: &str| line(json!({"type":"user","uuid":id,"message":{"content":"hi"}}));
        std::fs::write(&p, format!("{}\n{}\n", msg("a"), msg("b"))).unwrap();
        let (e, _, _) = read_from(&p, 5, true).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["id"], "b");
    }
}
