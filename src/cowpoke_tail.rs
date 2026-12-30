//! `yeehaw cowpoke tail --json`: the cowpoke's conversation as a small, stable
//! event stream, for the phone app and anything else that wants to show it.
//!
//! Claude Code's transcript format is internal and changes between versions,
//! so this is the one place that reads it. Everything downstream sees only the
//! events below; when Claude changes its files, only this module changes.
//!
//! ```text
//! {"type":"hello","barn":"studio-air","name":"Dusty","state":"waiting"}
//! {"type":"message","id":"…","t":1734200000,"from":"alex","text":"…"}
//! {"type":"reply","id":"…","t":…,"text":"markdown"}
//! {"type":"tool","id":"…","t":…,"name":"Bash","summary":"du -sh ~/Library",
//!  "call":"toolu_…","detail":[["command","du -sh ~/Library"]]}
//! {"type":"result","id":"…","t":…,"call":"toolu_…","text":"first lines…","error":false}
//! {"type":"task","id":"…","t":…,"call":"toolu_…","task":"b0zby0w75","kind":"shell","state":"running"}
//! {"type":"task","id":"…","t":…,"task":"b0zby0w75","state":"done","note":"…completed (exit code 0)"}
//! {"type":"state","t":…,"state":"needs","ask":"Bash command …"}
//! {"type":"question","id":"ask:toolu_…","t":…,"call":"toolu_…","questions":[{"question":"Which fruit?",
//!  "header":"Fruit","multiSelect":false,"options":[{"label":"Apple","description":"…"}]}]}
//! {"type":"answer","id":"answer:toolu_…","t":…,"call":"toolu_…","answers":[{"question":"Which fruit?",
//!  "header":"Fruit","answer":"Apple"}]}
//! {"type":"compacted","t":…}
//! {"type":"inbox","t":…,"messages":[{"id":"…","t":…,"from":"owner","text":"…","state":"queued"},
//!  {"from":"owner","text":"…","state":"handed"}]}
//! {"type":"ping","t":…}
//! ```
//!
//! `from` is the envelope's sender, or `window` for text typed straight into
//! the cowpoke's tmux window. A tool's result is cut to its first lines, so it
//! can be inspected without flooding the phone. Thinking and Claude's own
//! bookkeeping records are left out.
//!
//! `inbox` is every message the cowpoke hasn't read yet, sent once at the start
//! and again whenever that changes. `queued` is still in Yeehaw's inbox, and
//! `yeehaw cowpoke now <id>` hands it over mid-turn; `handed` is typed in, and
//! read at the cowpoke's next step. A message that has been read is a `message`.
//!
//! A `question` is Claude's multiple-choice question (AskUserQuestion) while
//! its dialog is open; `yeehaw cowpoke choose` answers it. It comes from the
//! hook, not the transcript (see `cowpoke_ask`), and the `answer` follows from
//! the transcript once it's answered, here or in the window.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::cowpoke;
use crate::harness::Harness;
use crate::signals::SessionStatus;
use crate::tmux;

/// How much of the end of a transcript to read for the backlog. Transcripts of
/// a long-lived cowpoke grow large; the last few MB hold far more than 50 events.
const BACKLOG_BYTES: u64 = 4 * 1024 * 1024;

/// The transcript the cowpoke is writing: the newest `.jsonl` in its Claude
/// project folder, or for a Codex cowpoke its session's rollout file.
pub fn transcript() -> Option<PathBuf> {
    match cowpoke::running_harness() {
        Harness::Codex => return cowpoke::codex_conversation(&cowpoke::dir()).map(|s| s.path),
        Harness::Grok => return cowpoke::grok_conversation(&cowpoke::dir()),
        Harness::Claude => {}
    }
    let projects = dirs::home_dir()?.join(".claude/projects");
    let folder = cowpoke::conversation_folder(&projects, &cowpoke::dir())?;
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// The line parser for the harness the cowpoke runs on.
fn parser() -> fn(&str) -> Vec<Value> {
    match cowpoke::running_harness() {
        Harness::Claude => events_from_line,
        Harness::Codex => codex_events_from_line,
        Harness::Grok => grok_events_from_line,
    }
}

/// Turn one line of a Grok session's `updates.jsonl` into events: the same
/// events a Claude transcript yields.
///
/// Each line is one session update. A message arrives whole, as a single
/// `user_message_chunk` or `agent_message_chunk`. A tool call is a
/// `tool_call`, and its result the `tool_call_update` that carries a final
/// `status`; the updates before that one only redraw the call. The rest
/// A `compaction_checkpoint` marks a compaction. The rest (thoughts, hook
/// runs, turn totals) is left out.
pub fn grok_events_from_line(line: &str) -> Vec<Value> {
    let Ok(rec) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let t = rec["timestamp"].as_i64().unwrap_or(0);
    let u = &rec["params"]["update"];
    let id = rec["params"]["_meta"]["eventId"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}", rec["timestamp_us"]));
    let call = u["toolCallId"].as_str().unwrap_or("");
    let mut out = Vec::new();
    match u["sessionUpdate"].as_str() {
        Some(kind @ ("user_message_chunk" | "agent_message_chunk")) => {
            let text = u["content"]["text"].as_str().unwrap_or("").trim();
            if text.is_empty() {
                return out;
            }
            if kind == "agent_message_chunk" {
                out.push(json!({"type":"reply","id":id,"t":t,"text":text}));
            } else {
                let (from, body) = unwrap_envelope(text);
                out.push(json!({"type":"message","id":id,"t":t,"from":from,"text":body}));
            }
        }
        Some("tool_call") => {
            let (name, input) = grok_tool(u);
            out.push(json!({"type":"tool","id":id,"t":t,"name":name,"summary":tool_summary(&input),
                "call":call,"detail":tool_detail(&input)}));
        }
        Some("tool_call_update") => {
            let status = u["status"].as_str();
            if matches!(status, Some("completed" | "failed")) {
                let text = u["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|b| b["content"]["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                // An MCP tool's output comes only in the raw form.
                let text = match u["rawOutput"]["output"]["OkayOutput"].as_str() {
                    Some(raw) if text.trim().is_empty() => raw.to_string(),
                    _ => text,
                };
                out.push(json!({"type":"result","id":id,"t":t,"call":call,
                    "text":result_excerpt(&Value::String(text)),"error":status == Some("failed")}));
            }
        }
        Some("compaction_checkpoint") => out.push(json!({"type":"compacted","t":t})),
        _ => {}
    }
    out
}

/// A Grok tool call's name and input. An MCP tool is called through Grok's
/// `use_tool`, which carries the real tool (`server__tool`) and its input
/// inside its own; that one is shown, as Claude's `mcp__server__tool` is.
fn grok_tool(update: &Value) -> (String, Value) {
    let input = &update["rawInput"];
    let name = update["_meta"]["x.ai/tool"]["name"].as_str().or(update["title"].as_str()).unwrap_or("tool");
    match (name, input["tool_name"].as_str()) {
        ("use_tool", Some(inner)) => (inner.replacen("__", " ", 1), input["tool_input"].clone()),
        _ => (name.to_string(), input.clone()),
    }
}

/// Turn one line of a Codex rollout into zero or more events: the same
/// events a Claude transcript yields, so the phone needs no second reader.
///
/// Read from `response_item` records (the conversation as the model sees
/// it) and `compacted`. Codex's own context — developer instructions, the
/// environment block, AGENTS.md — arrives as user or developer messages too,
/// and is left out. Rollouts carry no AskUserQuestion, background tasks or
/// helpers, so those events never appear for Codex.
pub fn codex_events_from_line(line: &str) -> Vec<Value> {
    let Ok(rec) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let t = rec["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp())
        .unwrap_or(0);
    let p = &rec["payload"];
    // Codex ids every item; `ordinal` is the fallback, unique per file.
    let id = p["id"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}:{}", rec["timestamp"].as_str().unwrap_or(""), rec["ordinal"]));
    let mut out = Vec::new();
    match (rec["type"].as_str(), p["type"].as_str()) {
        (Some("compacted"), _) => out.push(json!({"type":"compacted","t":t})),
        (Some("response_item"), Some("message")) => {
            let text = p["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| matches!(b["type"].as_str(), Some("input_text" | "output_text")))
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim();
            match p["role"].as_str() {
                Some("assistant") if !text.is_empty() => {
                    out.push(json!({"type":"reply","id":id,"t":t,"text":text}));
                }
                Some("user") if !text.is_empty() && !codex_context(text) => {
                    let (from, body) = unwrap_envelope(text);
                    out.push(json!({"type":"message","id":id,"t":t,"from":from,"text":body}));
                }
                _ => {}
            }
        }
        (Some("response_item"), Some(kind @ ("function_call" | "custom_tool_call" | "local_shell_call"))) => {
            let name = p["name"].as_str().unwrap_or(if kind == "local_shell_call" { "shell" } else { "tool" });
            // `function_call` carries JSON in a string; `custom_tool_call`
            // free text (Codex's `exec` sends a line of script).
            let input = match kind {
                "function_call" => p["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null),
                "local_shell_call" => p["action"].clone(),
                _ => Value::Null,
            };
            let summary = match (&input, p["input"].as_str()) {
                (Value::Object(_), _) => codex_tool_summary(&input),
                (_, Some(text)) => script_command(text).unwrap_or_else(|| first_line(text)),
                _ => String::new(),
            };
            let detail = match p["input"].as_str() {
                Some(text) => json!([["input", clip(text, DETAIL_CHARS)]]),
                None => tool_detail(&input),
            };
            out.push(json!({"type":"tool","id":id,"t":t,"name":short_tool(name),"summary":summary,
                "call":p["call_id"].as_str().unwrap_or(""),"detail":detail}));
        }
        (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
            let output = &p["output"];
            let text = match output {
                Value::String(s) => s.clone(),
                Value::Object(o) => o.get("content").and_then(Value::as_str).unwrap_or("").to_string(),
                Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            out.push(json!({"type":"result","id":id,"t":t,"call":p["call_id"].as_str().unwrap_or(""),
                "text":result_excerpt(&Value::String(text)),"error":output["success"] == false}));
        }
        _ => {}
    }
    out
}

/// Text Codex puts in a user message on its own account: the environment
/// block, AGENTS.md, skill and instruction blocks. All open with a tag or the
/// AGENTS.md heading. A ranch message also opens with a tag, and is kept.
fn codex_context(text: &str) -> bool {
    let text = text.trim_start();
    (text.starts_with('<') && !text.starts_with("<ranch-message") && !text.starts_with("<pasted_content"))
        || text.starts_with("# AGENTS.md")
}

/// The fields Codex's own tools carry, then the common ones.
fn codex_tool_summary(input: &Value) -> String {
    let cmd = match &input["cmd"] {
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
    .or_else(|| {
        // `command` is an argv here: `["bash", "-lc", "ls"]` reads as `ls`.
        input["command"].as_array().map(|a| {
            let words: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            match words.as_slice() {
                [_, flag, script] if flag.starts_with('-') && flag.contains('c') => script.to_string(),
                _ => words.join(" "),
            }
        })
    });
    match cmd {
        Some(c) => first_line(&c),
        None => tool_summary(input),
    }
}

/// The shell command inside a line of Codex's `exec` script:
/// `tools.exec_command({cmd:"ls -la", …})` → `ls -la`.
fn script_command(text: &str) -> Option<String> {
    let rest = &text[text.find("cmd:\"")? + 5..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(first_line(&out)),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// One line of at most 80 characters.
fn first_line(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 80 {
        format!("{}…", one.chars().take(79).collect::<String>())
    } else {
        one
    }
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
        // Claude's own queue, for messages typed while it works. Taken back
        // out by `track_handed`.
        Some("queue-operation") => {
            out.push(json!({"type":QUEUE_OP,"op":rec["operation"],"content":rec["content"]}));
        }
        // A message typed while Claude works, once the model has it.
        Some("attachment")
            if rec["attachment"]["type"] == "queued_command" && rec["attachment"]["commandMode"] == "prompt" =>
        {
            let a = &rec["attachment"];
            let text = plain_text(&a["prompt"]);
            if !text.trim().is_empty() && a["origin"]["kind"].as_str().is_none_or(|k| k == "human") {
                let (from, body) = unwrap_envelope(text.trim());
                out.push(json!({"type":"message","id":uuid,"t":t,"from":from,"text":body}));
            }
        }
        Some("system") if rec["subtype"] == "compact_boundary" => {
            out.push(json!({"type":"compacted","t":t}));
        }
        Some("user") => {
            // A helper's final report arrives as a note from a peer, marked meta.
            if rec["origin"]["kind"] == "peer" {
                if let (Some(from), Some(body)) = (rec["origin"]["from"].as_str(), rec["origin"]["body"].as_str()) {
                    if body.starts_with("[Subagent hand-back]") {
                        out.push(json!({"type":"task","id":uuid,"t":t,"task":from,"state":"reported","note":clip(&handback_report(body), RESULT_CHARS)}));
                    }
                }
                return out;
            }
            if rec["isMeta"] == true || rec["isCompactSummary"] == true {
                return out;
            }
            if let Some(blocks) = rec["message"]["content"].as_array() {
                for (i, b) in blocks.iter().enumerate().filter(|(_, b)| b["type"] == "tool_result") {
                    let call = b["tool_use_id"].as_str().unwrap_or("");
                    out.push(json!({"type":"result","id":format!("{uuid}:{i}"),"t":t,"call":call,
                        "text":result_excerpt(&b["content"]),"error":b["is_error"] == true}));
                    if let Some(answer) = crate::cowpoke_ask::answer_event(call, &rec["toolUseResult"], t) {
                        out.push(answer);
                    }
                    if let Some(task) = task_started(&rec["toolUseResult"]) {
                        let mut e = json!({"type":"task","id":format!("{uuid}:task"),"t":t,"call":call});
                        e.as_object_mut().unwrap().extend(task.as_object().unwrap().clone());
                        out.push(e);
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
            let text = rec["message"]["content"].as_str().unwrap_or("").trim();
            if text.starts_with("<task-notification>") {
                out.extend(task_notice(text).map(|mut e| {
                    let o = e.as_object_mut().unwrap();
                    o.insert("id".into(), json!(uuid));
                    o.insert("t".into(), json!(t));
                    e
                }));
                return out;
            }
            // Claude Code marks who a turn came from; only a person's turns are
            // messages. Background-task notices and the like are not.
            if let Some(kind) = rec["origin"]["kind"].as_str() {
                if kind != "human" {
                    return out;
                }
            }
            let text = plain_text(&rec["message"]["content"]);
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

/// A message's text: a string, or its text blocks.
fn plain_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

const QUEUE_OP: &str = "queue-op";

/// Takes the queue records out of `events` and keeps `handed`, the (sender,
/// text) of what Claude holds unread, in step with them. `enqueue` and `remove`
/// carry the text; `dequeue` takes the front.
fn track_handed(events: &mut Vec<Value>, handed: &mut Vec<(String, String)>) {
    events.retain(|e| {
        if e["type"] != QUEUE_OP {
            return true;
        }
        let item = unwrap_envelope(e["content"].as_str().unwrap_or("").trim());
        match e["op"].as_str() {
            Some("enqueue") => handed.push(item),
            Some("remove") => {
                if let Some(i) = handed.iter().position(|h| *h == item) {
                    handed.remove(i);
                }
            }
            Some("dequeue") if !handed.is_empty() => {
                handed.remove(0);
            }
            _ => {}
        }
        false
    });
}

/// The `inbox` event's messages: those typed in but not read, then those
/// waiting in the inbox, oldest first.
fn waiting_messages(state: &str, handed: &[(String, String)]) -> Value {
    let queued: Vec<Value> = cowpoke::pending()
        .iter()
        .filter_map(|p| {
            let id = cowpoke::message_id(p)?;
            let (from, text) = unwrap_envelope(std::fs::read_to_string(p).ok()?.trim());
            let t = id.split('-').next().and_then(|n| n.parse::<u128>().ok()).unwrap_or(0) / 1_000_000_000;
            // Without an envelope it's Yeehaw's own note, not a message.
            (from != "window").then(|| json!({"id":id,"t":t as u64,"from":from,"text":text,"state":"queued"}))
        })
        .collect();
    // At its prompt it has read everything. And for a moment while it's typed
    // in, a message is in both places.
    let unread = handed.iter().filter(|(from, text)| {
        state != "waiting" && state != "asleep" && from != "window" && !queued.iter().any(|q| q["from"] == **from && q["text"] == **text)
    });
    let mut all: Vec<Value> = unread.map(|(from, text)| json!({"from":from,"text":text,"state":"handed"})).collect();
    all.extend(queued);
    Value::Array(all)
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
    let pick = ["description", "summary", "command", "file_path", "pattern", "url", "query", "path", "prompt"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .or_else(|| input["questions"][0]["question"].as_str())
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
    const KEYS: [&str; 16] = [
        "description", "summary", "to", "command", "file_path", "path", "pattern", "glob", "url", "query",
        "subagent_type", "skill", "args", "prompt", "message", "notebook_path",
    ];
    let mut pairs: Vec<Value> = KEYS
        .iter()
        .filter_map(|k| input[*k].as_str().map(|v| json!([k, clip(v, DETAIL_CHARS)])))
        .collect();
    // A multiple-choice question: each question with its options.
    for q in input["questions"].as_array().into_iter().flatten() {
        let labels: Vec<&str> = q["options"].as_array().into_iter().flatten().filter_map(|o| o["label"].as_str()).collect();
        if let Some(text) = q["question"].as_str() {
            pairs.push(json!(["question", clip(&format!("{text}\n{}", labels.join(" / ")), DETAIL_CHARS)]));
        }
    }
    Value::Array(pairs)
}

// Background work, as Claude's footer counts it ("1 shell, 2 monitors"):
// a shell run in the background, a monitor, or a helper agent. Each is a
// task, started by a tool call and named by that call's description; the
// phone joins them on `call`. Later updates carry only `task`.

/// The task a tool call started, from Claude's record of its result.
fn task_started(r: &Value) -> Option<Value> {
    if let Some(id) = r["backgroundTaskId"].as_str() {
        return Some(json!({"task":id,"kind":"shell","state":"running"}));
    }
    if let (Some(id), true) = (r["taskId"].as_str(), r["timeoutMs"].is_number()) {
        return Some(json!({"task":id,"kind":"monitor","state":"running"}));
    }
    // A helper sent more work wakes up again under its old id.
    if let Some(id) = r["resumedAgentId"].as_str() {
        return Some(json!({"task":id,"kind":"agent","state":"running"}));
    }
    if let Some(id) = r["agentId"].as_str() {
        let state = if r["isAsync"] == true { "running" } else { "done" };
        return Some(json!({"task":id,"kind":"agent","state":state}));
    }
    if let (Some(id), Some(_)) = (r["task_id"].as_str(), r["task_type"].as_str()) {
        return Some(json!({"task":id,"state":"stopped"}));
    }
    None
}

/// A `<task-notification>`: a task finished, failed, or (a monitor) saw something.
fn task_notice(text: &str) -> Option<Value> {
    let tag = |name: &str| -> Option<String> {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_string())
    };
    let task = tag("task-id")?;
    let state = match tag("status").as_deref() {
        Some("completed") => "done",
        Some("failed") => "failed",
        Some("killed") | Some("stopped") => "stopped",
        Some(_) => "done",
        None if tag("event").is_some() => "event",
        None => "done",
    };
    let note = if state == "event" { tag("event") } else { tag("summary") }.unwrap_or_default();
    let mut e = json!({"type":"task","task":task,"state":state,"note":clip(&note, DETAIL_CHARS)});
    if let Some(call) = tag("tool-use-id") {
        e["call"] = json!(call);
    }
    Some(e)
}

/// The report inside a helper's hand-back, without the wrapper's preamble
/// and with the two-space indent the wrapper adds taken off.
fn handback_report(body: &str) -> String {
    let rest = body.split_once("The report follows:").map(|(_, r)| r).unwrap_or(body);
    rest.lines().map(|l| l.strip_prefix("  ").unwrap_or(l).trim_end()).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// A helper's own steps, from its log beside the cowpoke's conversation.
pub fn agent_events(transcript: &Path, agent: &str) -> Result<Vec<Value>> {
    anyhow::ensure!(
        (2..=40).contains(&agent.len()) && agent.chars().all(|c| c.is_ascii_alphanumeric()),
        "not a helper id: {agent}"
    );
    let path = transcript.with_extension("").join("subagents").join(format!("agent-{agent}.jsonl"));
    let text = std::fs::read_to_string(&path).with_context(|| format!("no helper {agent} in this conversation"))?;
    Ok(text
        .lines()
        .flat_map(events_from_line)
        .filter(|e| matches!(e["type"].as_str(), Some("tool" | "result" | "reply")))
        .collect())
}

/// `yeehaw cowpoke agent <id>`: a helper's steps, one event per line.
pub fn print_agent(agent: &str) -> Result<()> {
    anyhow::ensure!(
        cowpoke::running_harness() == Harness::Claude,
        "helpers are only available for a Claude cowpoke"
    );
    let path = transcript().context("no cowpoke conversation on this barn")?;
    let mut out = std::io::stdout().lock();
    let mut events = agent_events(&path, agent)?;
    track_handed(&mut events, &mut Vec::new());
    for e in events {
        emit(&mut out, &e)?;
    }
    Ok(())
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

/// The cowpoke's state, the permission prompt's text when it needs you, and
/// its pane.
fn current_state() -> (String, Option<String>, Option<String>) {
    let windows = tmux::list_yeehaw_windows();
    let Some(w) = cowpoke::find_window(&windows) else { return ("asleep".into(), None, None) };
    let pane = Some(w.pane_id.clone());
    match crate::signals::read_signal_any_age(&w.pane_id).map(|s| s.status) {
        Some(SessionStatus::Working) => ("working".into(), None, pane),
        Some(SessionStatus::Needs) => ("needs".into(), prompt_text(&w.pane_id), pane),
        _ => ("waiting".into(), None, pane),
    }
}

/// The multiple-choice question open in the cowpoke's window, if any. The
/// dialog shows while Claude works or waits on you; one whose answer is
/// already in the transcript is over.
fn open_question(state: &str, pane: Option<&str>, answered: &HashSet<String>) -> Option<crate::cowpoke_ask::Pending> {
    if state != "working" && state != "needs" {
        return None;
    }
    crate::cowpoke_ask::pending(pane?).filter(|p| !answered.contains(&p.call))
}

/// Calls whose results have come back.
fn note_results(events: &[Value], answered: &mut HashSet<String>) {
    for e in events.iter().filter(|e| e["type"] == "result") {
        if let Some(call) = e["call"].as_str() {
            answered.insert(call.to_string());
        }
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
    // Grok draws its approval menu down a heavy bar, under whatever else is
    // on screen: the menu alone is the prompt.
    let lines: Vec<String> = match lines.iter().position(|l| l.starts_with('┃')) {
        Some(at) => lines[at..].iter().map(|l| l.trim_start_matches('┃').trim().to_string()).filter(|l| !l.is_empty()).collect(),
        None => lines,
    };
    let start = lines.len().saturating_sub(14);
    Some(lines[start..].join("\n")).filter(|s| !s.is_empty())
}

/// Print the backlog (and with `follow`, everything after it).
pub fn tail(lines: usize, follow: bool) -> Result<()> {
    let name = cowpoke::hired().map(|c| c.name).context("no cowpoke hired on this barn")?;
    let barn = crate::config::this_machine_label().unwrap_or_default();
    let (mut state, mut ask, pane) = current_state();
    let mut answered = HashSet::new();
    let mut handed = Vec::new();
    let mut out = std::io::stdout().lock();
    emit(&mut out, &json!({"type":"hello","barn":barn,"name":name,"state":state}))?;

    // `offset` always points at the first byte not yet turned into events:
    // the start of an unfinished last line, which is read again next time.
    let mut file = transcript();
    let mut parse = parser();
    let mut offset = 0u64;
    if let Some(path) = &file {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let start = len.saturating_sub(BACKLOG_BYTES);
        let (mut events, end, _) = read_from(path, start, start > 0, parse)?;
        track_handed(&mut events, &mut handed);
        for e in events.iter().skip(events.len().saturating_sub(lines)) {
            emit(&mut out, e)?;
        }
        note_results(&events, &mut answered);
        offset = end;
    }
    let mut inbox = waiting_messages(&state, &handed);
    emit(&mut out, &json!({"type":"inbox","t":now(),"messages":inbox}))?;
    // The question last sent, so each is sent once.
    let mut asked = open_question(&state, pane.as_deref(), &answered);
    if let Some(q) = &asked {
        emit(&mut out, &crate::cowpoke_ask::question_event(q, now()))?;
    }
    if ask.is_some() || state != "waiting" {
        emit(&mut out, &json!({"type":"state","t":now(),"state":state,"ask":ask}))?;
    }
    if !follow {
        return Ok(());
    }

    let mut last_ping = Instant::now();
    // Finding a Codex rollout reads the head of every session file, so it is
    // looked for every few seconds rather than every half second.
    let mut ticks: u32 = 0;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        ticks = ticks.wrapping_add(1);
        // A restarted cowpoke may write a new transcript file.
        if cowpoke::running_harness() == Harness::Claude || ticks.is_multiple_of(10) {
            let newest = transcript();
            if newest != file {
                file = newest;
                parse = parser();
                offset = 0;
                handed.clear();
            }
        }
        if let Some(path) = &file {
            let (mut events, end, _) = read_from(path, offset, false, parse)?;
            track_handed(&mut events, &mut handed);
            for e in &events {
                emit(&mut out, e)?;
            }
            note_results(&events, &mut answered);
            offset = end;
        }
        let (s, a, pane) = current_state();
        let q = open_question(&s, pane.as_deref(), &answered);
        if let Some(q) = q.as_ref().filter(|q| asked.as_ref().map(|a| &a.call) != Some(&q.call)) {
            emit(&mut out, &crate::cowpoke_ask::question_event(q, now()))?;
        }
        asked = q;
        if s != state || a != ask {
            state = s;
            ask = a;
            emit(&mut out, &json!({"type":"state","t":now(),"state":state,"ask":ask}))?;
        }
        if state == "waiting" {
            handed.clear();
        }
        let waiting = waiting_messages(&state, &handed);
        if waiting != inbox {
            inbox = waiting;
            emit(&mut out, &json!({"type":"inbox","t":now(),"messages":inbox}))?;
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
fn read_from(path: &Path, start: u64, skip_first: bool, parse: fn(&str) -> Vec<Value>) -> Result<(Vec<Value>, u64, String)> {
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
        events.extend(parse(line));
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
    if cowpoke::running_harness() == Harness::Grok {
        let key = grok_menu_key(&screen, allow)
            .context("couldn't find that option in the prompt; answer it in the window")?;
        let ok = std::process::Command::new("tmux").args(["send-keys", "-t", &w.pane_id, &key.to_string()]).status()?.success();
        anyhow::ensure!(ok, "tmux send-keys failed");
        return Ok(());
    }
    let key = if allow {
        anyhow::ensure!(
            // `❯` Claude, `›` Codex: both draw their approval menu with the
            // first option ("Yes") selected.
            screen.lines().any(|l| l.starts_with("❯ 1.") || l.starts_with("> 1.") || l.starts_with("› 1.")),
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

/// The key that answers Grok's approval menu. Grok numbers its options and
/// takes the number itself as the answer, with no Enter:
///
/// ```text
/// ┃  2 (●) Yes, proceed
/// ┃  3 (○) No, reject (type to add feedback)
/// ```
///
/// Allow is the first "Yes" option, deny the first "No". Escape only opens
/// the scrollback there, so a deny has to be the number too.
fn grok_menu_key(screen: &str, allow: bool) -> Option<char> {
    let want = if allow { "Yes" } else { "No," };
    screen.lines().find_map(|l| {
        let l = l.trim_start_matches(|c: char| c.is_whitespace() || c == '┃');
        let (key, rest) = l.split_once(' ')?;
        let label = rest.strip_prefix("(●)").or_else(|| rest.strip_prefix("(○)"))?.trim_start();
        let mut digits = key.chars();
        match (digits.next(), digits.next()) {
            (Some(d), None) if d.is_ascii_digit() && label.starts_with(want) => Some(d),
            _ => None,
        }
    })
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

    /// Typed while Claude works, a message is recorded as an attachment
    /// once the model gets it, never as a user turn.
    #[test]
    fn a_message_taken_in_mid_turn_is_a_message() {
        let att = |kind: &str, mode: &str| line(json!({"type":"attachment","uuid":"q1","timestamp":"2026-12-14T21:40:21.656Z",
            "attachment":{"type":kind,"commandMode":mode,"origin":{"kind":"human"},
                "prompt":"<ranch-message from=\"owner\" at=\"2026-12-14 14:40\">\nuse the blue one\n</ranch-message>"}}));
        let e = events_from_line(&att("queued_command", "prompt"));
        assert_eq!(e, [json!({"type":"message","id":"q1","t":1797284421,"from":"owner","text":"use the blue one"})]);
        assert!(events_from_line(&att("queued_command", "task-notification")).is_empty());
        assert!(events_from_line(&att("file", "prompt")).is_empty());
    }

    /// Between being typed in and being read, a message sits in Claude's own
    /// queue, which the transcript logs.
    #[test]
    fn a_message_typed_in_but_not_yet_read_is_tracked() {
        let msg = |t: &str| format!("<ranch-message from=\"owner\" at=\"2026-12-14 14:40\">\n{t}\n</ranch-message>");
        let op = |op: &str, text: Option<&str>| {
            let mut v = json!({"type":"queue-operation","operation":op});
            if let Some(t) = text { v["content"] = json!(t); }
            events_from_line(&line(v))
        };
        let mut handed = Vec::new();
        let mut feed = |events: Vec<Value>, handed: &mut Vec<(String, String)>| {
            let mut events = events;
            track_handed(&mut events, handed);
            assert!(events.is_empty(), "bookkeeping never reaches the app");
        };
        let texts = |h: &[(String, String)]| h.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
        feed(op("enqueue", Some(&msg("one"))), &mut handed);
        feed(op("enqueue", Some("<task-notification>x</task-notification>")), &mut handed);
        feed(op("enqueue", Some(&msg("two"))), &mut handed);
        feed(op("enqueue", Some(&msg("three"))), &mut handed);
        feed(op("remove", Some(&msg("two"))), &mut handed);
        // `dequeue` names nothing: it takes the front, here "one", then the notice.
        feed(op("dequeue", None), &mut handed);
        feed(op("dequeue", None), &mut handed);
        assert_eq!(texts(&handed), ["three"]);
    }

    #[test]
    fn the_inbox_event_lists_what_is_still_waiting() {
        crate::testing::with_temp_ranch(|_| {
            crate::config::ensure_config_dirs();
            assert_eq!(waiting_messages("working", &[]), json!([]));
            let dir = cowpoke::inbox_dir();
            std::fs::create_dir_all(&dir).unwrap();
            let put = |name: &str, body: &str| std::fs::write(dir.join(name), body).unwrap();
            put("000001797284421000000000-7.msg", &cowpoke::envelope("owner", "2026-12-14 14:40", "second"));
            put("000001797284420000000000-7.msg", &cowpoke::envelope("worm:nightly", "2026-12-14 14:40", "first"));
            put("raw-000001797284422000000000-7.msg", "/compact");
            let handed = [("owner".to_string(), "typed in".to_string())];
            assert_eq!(waiting_messages("working", &handed), json!([
                {"from":"owner","text":"typed in","state":"handed"},
                {"id":"000001797284420000000000-7","t":1797284420,"from":"worm:nightly","text":"first","state":"queued"},
                {"id":"000001797284421000000000-7","t":1797284421,"from":"owner","text":"second","state":"queued"},
            ]));
            // At its prompt nothing is left unread, whatever an interrupted log says.
            assert_eq!(waiting_messages("waiting", &handed).as_array().unwrap().len(), 2);
        });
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

    fn result_rec(call: &str, text: &str, extra: Value) -> String {
        line(json!({"type":"user","uuid":"r1","timestamp":"2026-12-15T21:00:00Z",
            "message":{"content":[{"type":"tool_result","tool_use_id":call,"content":text}]},"toolUseResult":extra}))
    }

    fn notice(body: &str) -> String {
        line(json!({"type":"user","uuid":"n1","timestamp":"2026-12-15T21:00:05Z","origin":{"kind":"task-notification"},
            "message":{"content":body}}))
    }

    #[test]
    fn a_background_shell_monitor_or_helper_starts_a_task() {
        let shell = events_from_line(&result_rec("toolu_s", "Command running in background with ID: b0zby0w75.",
            json!({"stdout":"","backgroundTaskId":"b0zby0w75"})));
        assert_eq!(shell[1], json!({"type":"task","id":"r1:task","t":1797368400,"call":"toolu_s","task":"b0zby0w75","kind":"shell","state":"running"}));
        let monitor = events_from_line(&result_rec("toolu_m", "Monitor started (task b9n65287b…)", json!({"taskId":"b9n65287b","timeoutMs":1800000})));
        assert_eq!((monitor[1]["kind"].as_str(), monitor[1]["task"].as_str()), (Some("monitor"), Some("b9n65287b")));
        let agent = events_from_line(&result_rec("toolu_a", "Async agent launched", json!({"isAsync":true,"agentId":"ae82","description":"Build sand"})));
        assert_eq!((agent[1]["kind"].as_str(), agent[1]["task"].as_str()), (Some("agent"), Some("ae82")));
        let sync_agent = events_from_line(&result_rec("toolu_b", "The report", json!({"agentId":"af01","status":"completed"})));
        assert_eq!((sync_agent[1]["kind"].as_str(), sync_agent[1]["state"].as_str()), (Some("agent"), Some("done")));
        let plain = events_from_line(&result_rec("toolu_p", "ok", json!({"stdout":"ok"})));
        assert_eq!(plain.len(), 1);
    }

    /// Claude writes a question's call and its answer together, once it's
    /// answered. The phone gets the call as a tool, and the answer.
    #[test]
    fn an_answered_question_comes_through_with_its_answers() {
        let call = line(json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-16T05:54:59Z","message":{"content":[
            {"type":"tool_use","id":"toolu_01MG","name":"AskUserQuestion","input":{"questions":[
                {"question":"Which fruit do you like?","header":"Fruit","multiSelect":false,
                 "options":[{"label":"Apple","description":"Crisp"},{"label":"Banana","description":"Soft"}]}]}}]}}));
        let tool = &events_from_line(&call)[0];
        assert_eq!(tool["summary"], "Which fruit do you like?");
        assert_eq!(tool["detail"], json!([["question", "Which fruit do you like?\nApple / Banana"]]));
        let res = result_rec("toolu_01MG", "Your questions have been answered: \"Which fruit do you like?\"=\"Banana\".",
            json!({"questions":[{"question":"Which fruit do you like?","header":"Fruit","options":[],"multiSelect":false}],
                   "answers":{"Which fruit do you like?":"Banana"},"annotations":{}}));
        let e = events_from_line(&res);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0]["type"], "result");
        assert_eq!(e[1], json!({"type":"answer","id":"answer:toolu_01MG","t":1797368400,"call":"toolu_01MG",
            "answers":[{"question":"Which fruit do you like?","header":"Fruit","answer":"Banana"}]}));
        // Turned down in the window: a failed result and no answer.
        let declined = events_from_line(&result_rec("toolu_01MG", "The user doesn't want to proceed", json!("User rejected tool use")));
        assert_eq!(declined.len(), 1);
    }

    #[test]
    fn a_question_is_open_only_until_its_result_is_in() {
        crate::testing::with_temp_ranch(|_| {
            crate::config::ensure_config_dirs();
            let input = json!({"tool_name":"AskUserQuestion","tool_use_id":"toolu_01open",
                "tool_input":{"questions":[{"question":"Q?","options":[{"label":"A"},{"label":"B"}]}]}});
            std::fs::write(crate::cowpoke_ask::ask_file("%9"), input.to_string()).unwrap();
            let mut answered = HashSet::new();
            assert_eq!(open_question("needs", Some("%9"), &answered).map(|p| p.call), Some("toolu_01open".into()));
            assert!(open_question("working", Some("%9"), &answered).is_some());
            assert!(open_question("waiting", Some("%9"), &answered).is_none());
            assert!(open_question("needs", Some("%8"), &answered).is_none());
            note_results(&[json!({"type":"result","call":"toolu_01open"})], &mut answered);
            assert!(open_question("needs", Some("%9"), &answered).is_none());
        });
    }

    #[test]
    fn stopping_a_task_ends_it() {
        let e = events_from_line(&result_rec("toolu_x", "stopped", json!({"task_id":"bmx","task_type":"local_bash","command":"sleep 9"})));
        assert_eq!((e[1]["task"].as_str(), e[1]["state"].as_str()), (Some("bmx"), Some("stopped")));
    }

    #[test]
    fn task_notices_become_task_updates() {
        let done = events_from_line(&notice("<task-notification>\n<task-id>bvs</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<output-file>/tmp/x</output-file>\n<status>completed</status>\n<summary>Background command \"Render it\" completed (exit code 0)</summary>\n</task-notification>"));
        assert_eq!(done, vec![json!({"type":"task","id":"n1","t":1797368405,"call":"toolu_1","task":"bvs","state":"done","note":"Background command \"Render it\" completed (exit code 0)"})]);
        let failed = events_from_line(&notice("<task-notification>\n<task-id>b2</task-id>\n<status>failed</status>\n<summary>Background command \"x\" failed with exit code 1</summary>\n</task-notification>"));
        assert_eq!(failed[0]["state"], "failed");
        let event = events_from_line(&notice("<task-notification>\n<task-id>b9n</task-id>\n<summary>Monitor event: \"release\"</summary>\n<event>4 Sign and notarize macOS binaries success</event>\n</task-notification>"));
        assert_eq!((event[0]["state"].as_str(), event[0]["note"].as_str()), (Some("event"), Some("4 Sign and notarize macOS binaries success")));
    }

    #[test]
    fn a_helpers_report_lands_on_its_task() {
        let body = "[Subagent hand-back] The text below is the final report of a subagent. The report follows:\n  I've written the game.\n  \n  It typechecks.";
        let rec = line(json!({"type":"user","uuid":"p1","timestamp":"2026-12-15T21:00:00Z","isMeta":true,
            "origin":{"kind":"peer","from":"ae82","body":body},"message":{"content":"Another Claude session sent a message: …"}}));
        let e = events_from_line(&rec);
        assert_eq!(e.len(), 1);
        assert_eq!((e[0]["task"].as_str(), e[0]["state"].as_str()), (Some("ae82"), Some("reported")));
        assert_eq!(e[0]["note"], "I've written the game.\n\nIt typechecks.");
    }

    #[test]
    fn a_helpers_steps_come_from_its_own_log() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("sess.jsonl");
        std::fs::write(&main, "").unwrap();
        std::fs::create_dir_all(dir.path().join("sess/subagents")).unwrap();
        let steps = [
            json!({"type":"user","uuid":"s0","message":{"content":"You're writing one file"}}),
            json!({"type":"assistant","uuid":"s1","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/a.swift"}}]}}),
            json!({"type":"user","uuid":"s2","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"struct A {}"}]}}),
            json!({"type":"assistant","uuid":"s3","message":{"content":[{"type":"text","text":"Done."}]}}),
        ].iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
        std::fs::write(dir.path().join("sess/subagents/agent-ae82.jsonl"), steps).unwrap();
        let got = agent_events(&main, "ae82").unwrap();
        let kinds: Vec<&str> = got.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["tool", "result", "reply"]);
        assert!(agent_events(&main, "../x").is_err());
        assert!(agent_events(&main, "nope").is_err());
    }

    /// Sending a finished helper more work starts it again: the phone should
    /// see it running, labelled by what it was sent.
    #[test]
    fn a_resumed_helper_runs_again() {
        let call = json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-15T10:00:00Z","message":{"content":[
            {"type":"tool_use","id":"tu1","name":"SendMessage","input":{"to":"ab06","summary":"Redo the barn view","message":"Please…"}}]}});
        let res = json!({"type":"user","uuid":"u1","timestamp":"2026-12-15T10:00:01Z",
            "toolUseResult":{"success":true,"resumedAgentId":"ab06"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"Resuming agent ab06"}]}});
        let evs: Vec<Value> = [call, res].iter().flat_map(|r| events_from_line(&line(r.clone()))).collect();
        let tool = evs.iter().find(|e| e["type"] == "tool").unwrap();
        assert_eq!(tool["summary"], "Redo the barn view");
        let task = evs.iter().find(|e| e["type"] == "task").unwrap();
        assert_eq!((task["task"].as_str(), task["kind"].as_str(), task["state"].as_str(), task["call"].as_str()),
                   (Some("ab06"), Some("agent"), Some("running"), Some("tu1")));
    }

    #[test]
    fn background_task_notices_are_never_messages() {
        let marked = line(json!({"type":"user","uuid":"u5","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification>\n<task-id>abc</task-id>\n<status>completed</status>\n</task-notification>"}}));
        assert!(events_from_line(&marked).iter().all(|e| e["type"] == "task"));
        let unmarked = line(json!({"type":"user","uuid":"u6","message":{"content":"<task-notification>\n<task-id>abc</task-id>\n</task-notification>"}}));
        assert!(events_from_line(&unmarked).iter().all(|e| e["type"] == "task"));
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
        let (e, end, rest) = read_from(&p, 0, false, events_from_line).unwrap();
        assert_eq!(e.len(), 1);
        assert!(!rest.is_empty());
        std::fs::write(&p, format!("{}\n{}\n", msg("a"), msg("b"))).unwrap();
        let (e, _, rest) = read_from(&p, end, false, events_from_line).unwrap();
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
        let (e, _, _) = read_from(&p, 5, true, events_from_line).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["id"], "b");
    }

    // ----- Grok updates -----

    fn grok(n: u32, method: &str, update: Value) -> String {
        json!({"timestamp":1798603656,"timestamp_us":1798603656780057u64 + n as u64,"method":method,
            "params":{"sessionId":"0a1b2c3d-0000-7000-8000-000000000001","update":update,
                "_meta":{"eventId":format!("0a1b2c3d-0000-7000-8000-000000000001-{n}")}}})
        .to_string()
    }

    #[test]
    fn a_grok_conversation_reads_as_the_same_events() {
        let typed = grok(4, "session/update", json!({"sessionUpdate":"user_message_chunk",
            "content":{"type":"text","text":"Mend the fence"},"_meta":{"promptIndex":0}}));
        let e = grok_events_from_line(&typed);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["type"], "message");
        assert_eq!(e[0]["from"], "window");
        assert_eq!(e[0]["text"], "Mend the fence");
        assert_eq!(e[0]["t"], 1798603656);
        assert_eq!(e[0]["id"], "0a1b2c3d-0000-7000-8000-000000000001-4");

        let sent = grok(5, "session/update", json!({"sessionUpdate":"user_message_chunk","content":{"type":"text",
            "text":"<ranch-message from=\"worm:nightly\" at=\"2026-12-14 14:40\">\nBuild failed.\n</ranch-message>"}}));
        let e = grok_events_from_line(&sent);
        assert_eq!(e[0]["from"], "worm:nightly");
        assert_eq!(e[0]["text"], "Build failed.");

        let reply = grok(16, "session/update", json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"Mended.\n\nTwo rails replaced."}}));
        let e = grok_events_from_line(&reply);
        assert_eq!(e[0]["type"], "reply");
        assert_eq!(e[0]["text"], "Mended.\n\nTwo rails replaced.");
    }

    /// Thoughts, hook runs and turn totals are Grok's own bookkeeping.
    #[test]
    fn grok_bookkeeping_is_left_out() {
        let thought = grok(7, "session/update", json!({"sessionUpdate":"agent_thought_chunk",
            "content":{"type":"text","text":"Working out which rail."}}));
        let hook = grok(2, "_x.ai/session/update", json!({"sessionUpdate":"hook_execution","event_name":"session_start","runs":[]}));
        let done = grok(28, "_x.ai/session/update", json!({"sessionUpdate":"turn_completed","stop_reason":"end_turn"}));
        for l in [thought, hook, done] {
            assert!(grok_events_from_line(&l).is_empty(), "{l}");
        }
        assert!(grok_events_from_line("not json").is_empty());
    }

    #[test]
    fn grok_tool_calls_and_results_pair_up_by_call() {
        let call = grok(17, "session/update", json!({"sessionUpdate":"tool_call","toolCallId":"call-a-0",
            "title":"run_terminal_command","rawInput":{"command":"ls rails","description":"List the rails"},
            "_meta":{"x.ai/tool":{"name":"run_terminal_command","kind":"execute"}}}));
        let e = grok_events_from_line(&call);
        assert_eq!(e[0]["type"], "tool");
        assert_eq!(e[0]["name"], "run_terminal_command");
        assert_eq!(e[0]["summary"], "List the rails");
        assert_eq!(e[0]["call"], "call-a-0");

        // An MCP tool goes through `use_tool`; the tool inside is the one shown.
        let mcp = grok(19, "session/update", json!({"sessionUpdate":"tool_call","toolCallId":"call-c-1","title":"use_tool",
            "rawInput":{"tool_name":"yeehaw__get_wiki_section","tool_input":{"project":"porch","path":"docs/rails.md"}},
            "_meta":{"x.ai/tool":{"name":"use_tool","kind":"use_tool"}}}));
        let e = grok_events_from_line(&mcp);
        assert_eq!(e[0]["name"], "yeehaw get_wiki_section");
        assert_eq!(e[0]["summary"], "docs/rails.md");

        // Redrawn while it runs: not a result yet.
        let running = grok(18, "session/update", json!({"sessionUpdate":"tool_call_update","toolCallId":"call-a-0",
            "kind":"execute","title":"Execute `ls rails`","content":[{"type":"content","content":{"type":"text","text":"List the rails"}}]}));
        assert!(grok_events_from_line(&running).is_empty());

        let ok = grok(21, "session/update", json!({"sessionUpdate":"tool_call_update","toolCallId":"call-a-0",
            "status":"completed","content":[{"type":"content","content":{"type":"text","text":"oak\npine\n"}}]}));
        let e = grok_events_from_line(&ok);
        assert_eq!(e[0]["type"], "result");
        assert_eq!(e[0]["call"], "call-a-0");
        assert_eq!(e[0]["error"], false);
        assert!(e[0]["text"].as_str().unwrap().contains("oak"));

        let mcp_done = grok(23, "session/update", json!({"sessionUpdate":"tool_call_update","toolCallId":"call-c-1",
            "status":"completed","rawOutput":{"type":"MCP","tool_name":"get_wiki_section","server_name":"yeehaw",
                "output":{"OkayOutput":"Rails are oak."}}}));
        assert_eq!(grok_events_from_line(&mcp_done)[0]["text"], "Rails are oak.");

        let compacted = grok(70, "_x.ai/session/update", json!({"sessionUpdate":"compaction_checkpoint",
            "checkpoint_id":"0a1b2c3d-0000-4000-8000-000000000002","prompt_index_at_compaction":5}));
        assert_eq!(grok_events_from_line(&compacted), vec![json!({"type":"compacted","t":1798603656})]);

        let refused = grok(22, "session/update", json!({"sessionUpdate":"tool_call_update","toolCallId":"call-b-0",
            "status":"failed","content":[{"type":"content","content":{"type":"text","text":"User rejected the execution"}}]}));
        assert_eq!(grok_events_from_line(&refused)[0]["error"], true);
    }

    #[test]
    fn groks_approval_menu_is_answered_by_number() {
        let menu = "┃  ›  List the rails\n┃  │ ls rails\n┃  → narrow scope\n┃\n┃  2 (●) Yes, proceed\n\
            ┃  3 (○) No, reject (type to add feedback)\n┃  4 (○) Never allow: ls\n\
            ┃    (○) Yes, and don't ask again for anything (always-approve mode)";
        assert_eq!(grok_menu_key(menu, true), Some('2'));
        assert_eq!(grok_menu_key(menu, false), Some('3'));
        // An MCP tool's menu puts "Always allow" first and numbers on from it.
        let tool = "┃  ›  Allow (Yeehaw) List Projects?\n┃  2 (○) Always allow: (Yeehaw) List Projects\n┃  3 (●) Yes\n\
            ┃  4 (○) No, reject (type to add feedback)\n┃  5 (○) Never allow: (Yeehaw) List Projects";
        assert_eq!(grok_menu_key(tool, true), Some('3'));
        assert_eq!(grok_menu_key(tool, false), Some('4'));
        // The input box, with something typed that looks like an option.
        assert_eq!(grok_menu_key("❯ 2 (●) Yes\n  Grok 4.7", true), None);
        assert_eq!(grok_menu_key("", false), None);
    }

    // ----- Codex rollouts -----

    fn codex(kind: &str, ordinal: u32, payload: Value) -> String {
        json!({"timestamp":"2026-12-14T21:40:21.656Z","ordinal":ordinal,"type":kind,"payload":payload}).to_string()
    }

    #[test]
    fn a_codex_conversation_reads_as_the_same_events() {
        let msg = codex("response_item", 9, json!({"type":"message","id":"msg_1","role":"user",
            "content":[{"type":"input_text","text":"<ranch-message from=\"worm:nightly\" at=\"2026-12-14 14:40\">\nBuild failed.\n</ranch-message>"}]}));
        let e = codex_events_from_line(&msg);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["type"], "message");
        assert_eq!(e[0]["from"], "worm:nightly");
        assert_eq!(e[0]["text"], "Build failed.");
        assert_eq!(e[0]["id"], "msg_1");
        assert_eq!(e[0]["t"], 1797284421);

        let typed = codex("response_item", 10, json!({"type":"message","id":"msg_2","role":"user",
            "content":[{"type":"input_text","text":"how's the disk?"}]}));
        assert_eq!(codex_events_from_line(&typed)[0]["from"], "window");

        let reply = codex("response_item", 12, json!({"type":"message","id":"msg_3","role":"assistant",
            "content":[{"type":"output_text","text":"Plenty free."}]}));
        let e = codex_events_from_line(&reply);
        assert_eq!((e[0]["type"].as_str(), e[0]["text"].as_str()), (Some("reply"), Some("Plenty free.")));
    }

    /// Codex's own context arrives as user and developer messages; none of
    /// it is the conversation.
    #[test]
    fn codex_context_messages_are_left_out() {
        for (role, text) in [
            ("user", "<environment_context>\n  <cwd>/tmp/example</cwd>\n</environment_context>"),
            ("user", "# AGENTS.md instructions for /tmp/example\n\n…"),
            ("developer", "<permissions instructions>…"),
        ] {
            let l = codex("response_item", 3, json!({"type":"message","id":"m","role":role,
                "content":[{"type":"input_text","text":text}]}));
            assert!(codex_events_from_line(&l).is_empty(), "{text}");
        }
        for kind in ["session_meta", "turn_context", "event_msg", "world_state"] {
            assert!(codex_events_from_line(&codex(kind, 1, json!({"type":"x"}))).is_empty(), "{kind}");
        }
        assert!(codex_events_from_line("not json").is_empty());
    }

    #[test]
    fn codex_tool_calls_and_results_pair_up_by_call() {
        let script = codex("response_item", 79, json!({"type":"custom_tool_call","id":"ctc_1","call_id":"call_a","name":"exec",
            "input":"text(await tools.exec_command({cmd:\"du -sh \\\"/tmp/my dir\\\"\",max_output_tokens:1000}));\n"}));
        let e = codex_events_from_line(&script);
        assert_eq!(e[0]["type"], "tool");
        assert_eq!(e[0]["name"], "exec");
        assert_eq!(e[0]["summary"], "du -sh \"/tmp/my dir\"");
        assert_eq!(e[0]["call"], "call_a");

        let func = codex("response_item", 80, json!({"type":"function_call","id":"fc_1","call_id":"call_b",
            "name":"mcp__yeehaw__list_projects","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls -la\"]}"}));
        let e = codex_events_from_line(&func);
        assert_eq!(e[0]["name"], "yeehaw list_projects");
        assert_eq!(e[0]["summary"], "ls -la");

        let out = codex("response_item", 81, json!({"type":"custom_tool_call_output","id":"ctco_1","call_id":"call_a",
            "output":"12K\t/tmp/my dir"}));
        let e = codex_events_from_line(&out);
        assert_eq!((e[0]["type"].as_str(), e[0]["call"].as_str()), (Some("result"), Some("call_a")));
        assert_eq!(e[0]["text"], "12K\t/tmp/my dir");

        let compacted = codex("compacted", 67, json!({"message":"","replacement_history":[]}));
        assert_eq!(codex_events_from_line(&compacted)[0]["type"], "compacted");
    }
}
