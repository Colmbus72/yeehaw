//! Session tools for the cowpoke: list, start, read, steer and stop the agent
//! sessions (Claude, Codex or Grok) in this machine's `yeehaw` tmux session, so the
//! cowpoke can hand long work to an ordinary, visible session and stay free
//! to talk.
//!
//! Codex sessions take text by the same rules (typed at an empty prompt, one
//! message per turn, the rest delivered from its hooks; Codex's Interrupt
//! counts as a turn's end) and differ in two places. A started session gets
//! its prompt on the command line, because Codex runs its `SessionStart` hook
//! at the first turn, not at launch, and nothing is typed into it until that
//! hook has been seen. And its conversation is read from its rollout file.
//!
//! Grok sessions take text exactly as Claude's do, read from Grok's own
//! input box. They get their prompt on the command line as Codex's do, their
//! conversation is read from the session's `updates.jsonl`, and a turn is
//! stopped with Ctrl+C.
//!
//! Guardrails, not raw tmux: a session is named by its pane id (`%12`) and
//! must be one of this machine's Claude windows (never the cowpoke's own).
//! Typing into or stopping a session the cowpoke didn't open needs
//! `owner_asked`. Text goes in only at the session's prompt, never over a
//! draft or into a permission prompt, the same rules as the cowpoke's inbox.
//!
//! A session the cowpoke opens carries `YEEHAW_SESSION_MAIL`, so its hooks
//! (see `hooks.rs`) deliver its queued mail when it reports in or ends a turn,
//! and otherwise tell the cowpoke it finished or is stuck on a permission
//! prompt. See `docs/plans/2026-12-16-cowpoke-sessions-design.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::config;
use crate::cowpoke;
use crate::harness::Harness;
use crate::signals::{self, SessionStatus};
use crate::tmux;

/// Window option marking who opened a session.
pub const OPENED_BY: &str = "@yeehaw_opened_by";
pub const BY_COWPOKE: &str = "cowpoke";
/// Set in a cowpoke-opened session's command; names the yeehaw binary its
/// hooks run for delivery and notices.
pub const MAIL_ENV: &str = "YEEHAW_SESSION_MAIL";

/// The most `read_session` returns, newest kept.
const READ_CAP: usize = 8000;

// ---------------------------------------------------------------------------
// Which sessions there are
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub index: u32,
    pub pane: String,
    pub name: String,
    pub window_type: String,
    pub project: String,
    pub barn: String,
    pub by_cowpoke: bool,
}

const LIST_FORMAT: &str = "#{window_index}\t#{pane_id}\t#{@yeehaw_type}\t#{@yeehaw_project}\t#{@yeehaw_barn}\t#{@yeehaw_opened_by}\t#{window_name}";

fn parse_line(line: &str) -> Option<Session> {
    let p: Vec<&str> = line.splitn(7, '\t').collect();
    if p.len() < 7 {
        return None;
    }
    Some(Session {
        index: p[0].parse().ok()?,
        pane: p[1].to_string(),
        window_type: p[2].to_string(),
        project: p[3].to_string(),
        barn: p[4].to_string(),
        by_cowpoke: p[5] == BY_COWPOKE,
        name: p[6].to_string(),
    })
}

/// Claude sessions this cowpoke may see: Claude windows in the yeehaw session,
/// not its own.
fn sessions_from(lines: &str) -> Vec<Session> {
    lines
        .lines()
        .filter_map(parse_line)
        .filter(|s| tmux::is_agent_type(&s.window_type) && s.window_type != cowpoke::WINDOW_TYPE)
        .collect()
}

pub fn list() -> Vec<Session> {
    let out = Command::new("tmux").args(["list-windows", "-t", tmux::YEEHAW_SESSION, "-F", LIST_FORMAT]).output();
    match out {
        Ok(o) if o.status.success() => sessions_from(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

fn valid_pane(id: &str) -> bool {
    id.len() >= 2 && id.len() <= 12 && id.starts_with('%') && id[1..].chars().all(|c| c.is_ascii_digit())
}

/// The session `id` names, or why it can't be used.
pub fn find(id: &str) -> Result<Session> {
    let id = id.trim();
    anyhow::ensure!(valid_pane(id), "'{id}' isn't a session id; ids look like %12 (see list_sessions)");
    list()
        .into_iter()
        .find(|s| s.pane == id)
        .with_context(|| format!("no agent session {id} on this barn (the cowpoke's own window isn't one); see list_sessions"))
}

// ---------------------------------------------------------------------------
// Guardrail
// ---------------------------------------------------------------------------

/// Whether the cowpoke may type into or stop `s`. Its own sessions, yes. One
/// its owner opened only when the owner explicitly asked (`owner_asked`).
pub fn may_touch(s: &Session, owner_asked: bool, verb: &str) -> Result<()> {
    if s.by_cowpoke || owner_asked {
        return Ok(());
    }
    anyhow::bail!(
        "{} ({}) wasn't opened by a cowpoke, so it isn't yours to {verb}. Only if your owner explicitly asked you to, call again with owner_asked: true.",
        s.pane,
        s.name
    )
}

// ---------------------------------------------------------------------------
// The event log: which conversation a pane is running
// ---------------------------------------------------------------------------

/// One line of `~/.yeehaw/events/*.jsonl`, as the hook writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// (file name, line number): the order events happened in.
    pub pos: (String, usize),
    pub t: u64,
    pub pane: String,
    pub event: String,
    pub status: String,
    pub tool: Option<String>,
    pub cwd: Option<String>,
    pub session: Option<String>,
}

pub fn parse_event(file: &str, line_no: usize, line: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(line).ok()?;
    let s = |k: &str| v[k].as_str().filter(|x| !x.is_empty()).map(str::to_string);
    Some(Event {
        pos: (file.to_string(), line_no),
        t: v["t"].as_u64().unwrap_or(0),
        pane: s("pane")?,
        event: s("event").unwrap_or_default(),
        status: s("status").unwrap_or_default(),
        tool: s("tool"),
        cwd: s("cwd"),
        session: s("session"),
    })
}

/// What the log says about one pane, newest wins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaneLog {
    pub session: Option<String>,
    pub cwd: Option<String>,
    /// The tool of its latest PreToolUse: what a permission prompt is about.
    pub tool: Option<String>,
}

pub fn pane_logs<'a>(events: impl IntoIterator<Item = &'a Event>) -> HashMap<String, PaneLog> {
    let mut out: HashMap<String, PaneLog> = HashMap::new();
    for e in events {
        let p = out.entry(e.pane.clone()).or_default();
        if e.session.is_some() {
            p.session = e.session.clone();
        }
        if e.cwd.is_some() {
            p.cwd = e.cwd.clone();
        }
        if e.event == "PreToolUse" && e.tool.is_some() {
            p.tool = e.tool.clone();
        }
    }
    out
}

/// When `start` opened the session now in `pane`. Events from before then
/// belong to an earlier session that had the same pane id (they come round
/// again after a tmux restart), and must not name this one's conversation.
fn started_at(pane: &str) -> Option<u64> {
    std::fs::read_to_string(mail_dir(pane).join(".started")).ok()?.trim().parse().ok()
}

/// What the log says about `pane`'s current session.
fn pane_log(pane: &str) -> PaneLog {
    let since = started_at(pane).unwrap_or(0);
    let events = read_events();
    pane_logs(events.iter().filter(|e| e.pane == pane && e.t >= since)).remove(pane).unwrap_or_default()
}

/// A session id safe to put in a path or hand to `codex`: a uuid's
/// characters only.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Grok's conversation for a session id: `sessions/<encoded cwd>/<id>/updates.jsonl`.
/// Found by name, without opening any file.
pub fn grok_updates_in(sessions: &Path, id: &str) -> Option<PathBuf> {
    if !valid_session_id(id) {
        return None;
    }
    std::fs::read_dir(sessions)
        .ok()?
        .flatten()
        .map(|group| group.path().join(id).join("updates.jsonl"))
        .find(|p| p.is_file())
}

/// Codex's rollout for a session id: `sessions/YYYY/MM/DD/rollout-…-<id>.jsonl`.
/// Found by name, without opening any file.
pub fn codex_rollout_in(sessions: &Path, id: &str) -> Option<PathBuf> {
    if !valid_session_id(id) {
        return None;
    }
    let suffix = format!("-{id}.jsonl");
    let mut dirs = vec![(sessions.to_path_buf(), 0u32)];
    while let Some((dir, depth)) = dirs.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = e.path();
            if depth < 3 && path.is_dir() {
                dirs.push((path, depth + 1));
            } else if e.file_name().to_string_lossy().starts_with("rollout-")
                && e.file_name().to_string_lossy().ends_with(&suffix)
            {
                return Some(path);
            }
        }
    }
    None
}

/// The last week of events, oldest first.
fn read_events() -> Vec<Event> {
    read_events_in(&config::yeehaw_dir().join("events"), 7)
}

fn read_events_in(dir: &Path, days: usize) -> Vec<Event> {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".jsonl"))
        .collect();
    files.sort();
    let skip = files.len().saturating_sub(days);
    let mut out = Vec::new();
    for f in &files[skip..] {
        let Ok(text) = std::fs::read_to_string(dir.join(f)) else { continue };
        out.extend(text.lines().enumerate().filter_map(|(i, l)| parse_event(f, i, l)));
    }
    out
}

/// Claude's transcript for a conversation: `<projects>/<encoded cwd>/<id>.jsonl`,
/// or, if the session moved directory, wherever a file of that id is.
pub fn transcript_in(projects: &Path, log: &PaneLog) -> Option<PathBuf> {
    let session = log.session.as_deref()?;
    // A session id is a uuid; anything else could walk out of the folder.
    if !valid_session_id(session) {
        return None;
    }
    let file = format!("{session}.jsonl");
    if let Some(folder) = log.cwd.as_deref().and_then(|c| cowpoke::conversation_folder(projects, Path::new(c))) {
        let p = folder.join(&file);
        if p.is_file() {
            return Some(p);
        }
    }
    std::fs::read_dir(projects).ok()?.flatten().map(|e| e.path().join(&file)).find(|p| p.is_file())
}

fn claude_projects() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".claude/projects"))
}

// ---------------------------------------------------------------------------
// list_sessions
// ---------------------------------------------------------------------------

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// `working`, `waiting`, `needs you`, `error` or `unknown`, and seconds since
/// its hook last reported.
fn status_of(pane: &str) -> (&'static str, Option<u64>) {
    match signals::read_signal_any_age(pane) {
        None => ("unknown", None),
        Some(s) => {
            let word = match s.status {
                SessionStatus::Working => "working",
                SessionStatus::Waiting | SessionStatus::Idle => "waiting",
                SessionStatus::Needs => "needs you",
                SessionStatus::Error => "error",
            };
            (word, Some(now().saturating_sub(s.updated)))
        }
    }
}

fn scope(s: &Session) -> String {
    match (s.project.is_empty(), s.barn.is_empty()) {
        (true, true) => "-".into(),
        (false, true) => s.project.clone(),
        (true, false) => format!("@{}", s.barn),
        (false, false) => format!("{}@{}", s.project, s.barn),
    }
}

/// One line per session: `%12 · porch-claude · porch@local · waiting 40s · cowpoke · /path`.
pub fn list_text() -> String {
    let sessions = list();
    if sessions.is_empty() {
        return "No agent sessions on this barn besides you.".into();
    }
    let logs = pane_logs(&read_events());
    let mut out = Vec::new();
    for s in &sessions {
        let (status, age) = status_of(&s.pane);
        let age = age.map(|a| format!(" {}", ago(a))).unwrap_or_default();
        let by = if s.by_cowpoke { "cowpoke" } else { "owner" };
        let cwd = logs.get(&s.pane).and_then(|l| l.cwd.clone()).unwrap_or_else(|| "-".into());
        out.push(format!("{} · {} · {} · {status}{age} · opened by {by} · {cwd}", s.pane, s.name, scope(s)));
    }
    out.join("\n")
}

fn ago(secs: u64) -> String {
    match secs {
        0..=119 => format!("{secs}s"),
        120..=7199 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

// ---------------------------------------------------------------------------
// start_session
// ---------------------------------------------------------------------------

/// A window name that is also a valid `from` for the cowpoke's inbox.
fn clean_name(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' })
        .take(40)
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "session".into() } else { s }
}

fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().to_string(),
        _ => path.to_string(),
    }
}

/// The project's directory on this barn, as the dashboard's `c` finds it.
pub fn project_dir(project: &str) -> Result<(crate::types::Project, String)> {
    let projects = config::load_projects();
    let p = projects
        .iter()
        .find(|p| p.name == project)
        .or_else(|| projects.iter().find(|p| p.name.eq_ignore_ascii_case(project)))
        .with_context(|| format!("no project named '{project}' (see list_projects)"))?
        .clone();
    anyhow::ensure!(
        !p.path.trim().is_empty(),
        "project '{}' has no local path on this barn, so a session can't open in it. Its path can be set with update_project.",
        p.name
    );
    let dir = expand_home(p.path.trim());
    anyhow::ensure!(Path::new(&dir).is_dir(), "project '{}' points at {dir}, which isn't a folder on this barn", p.name);
    Ok((p, dir))
}

/// The harness asked for: Claude unless told otherwise, and only one whose
/// CLI is installed here.
pub fn check_harness(harness: Option<&str>, offered: impl Fn(Harness) -> bool) -> Result<Harness> {
    let h = match harness.map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()) {
        None => Harness::Claude,
        Some(h) => Harness::parse(&h).with_context(|| format!("unknown harness '{h}'; use \"claude\", \"codex\" or \"grok\""))?,
    };
    anyhow::ensure!(offered(h), "{} isn't installed on this barn", h.label());
    Ok(h)
}

/// Open a session in `project` and queue `prompt` for it. Returns its id.
pub fn start(project: &str, prompt: &str, name: Option<&str>, harness: Option<&str>) -> Result<Session> {
    let harness = check_harness(harness, crate::harness::is_offered)?;
    anyhow::ensure!(!prompt.trim().is_empty(), "a session needs a prompt");
    let (p, dir) = project_dir(project)?;
    anyhow::ensure!(tmux::yeehaw_session_exists(), "the yeehaw tmux session isn't running on this barn");
    let name = clean_name(name.unwrap_or(&format!("{}-{}", p.name, harness.name())));
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "yeehaw".into());
    let ranch = config::yeehaw_dir().to_string_lossy().to_string();
    // The hooks find this binary and this ranch through these.
    let env = [(MAIL_ENV, exe.as_str()), ("YEEHAW_HOME", ranch.as_str())];
    let context = crate::context::build_project_context(&p);
    let model = crate::harness::configured_model(harness);
    // Codex and Grok take their prompt on the command line (see the module
    // note); Claude takes it from the mail its SessionStart hook delivers.
    let argv_prompt = (harness != Harness::Claude).then_some(prompt);
    // Taken before the window exists: anything its hooks log is from then on.
    let opened_at = now();
    let index =
        tmux::create_agent_window_with_prompt(harness, model.as_deref(), &dir, &name, &context, &env, argv_prompt)?;
    let target = format!("{}:{index}", tmux::YEEHAW_SESSION);
    let out = Command::new("tmux").args(["display-message", "-p", "-t", &target, "#{pane_id}"]).output()?;
    let pane = String::from_utf8_lossy(&out.stdout).trim().to_string();
    anyhow::ensure!(valid_pane(&pane), "opened window {index} but couldn't read its pane id");
    // A pane id can come round again after a tmux restart: start clean.
    let _ = std::fs::remove_dir_all(mail_dir(&pane));
    std::fs::create_dir_all(mail_dir(&pane))?;
    crate::store::write_atomic(&mail_dir(&pane).join(".started"), &opened_at.to_string())?;
    if harness == Harness::Claude {
        // Claude takes a moment to start, and only its SessionStart hook hands
        // over the prompt, so it's queued before anything can report in.
        queue(&pane, prompt)?;
    }
    tmux::set_window_scope(index, &p.name, None);
    let _ = Command::new("tmux").args(["set-option", "-w", "-t", &pane, OPENED_BY, BY_COWPOKE]).output();
    Ok(Session {
        index,
        pane,
        name,
        window_type: harness.name().into(),
        project: p.name.clone(),
        barn: tmux::window_barn_tag(None).to_string(),
        by_cowpoke: true,
    })
}

// ---------------------------------------------------------------------------
// Mail for a session
// ---------------------------------------------------------------------------

pub fn mail_dir(pane: &str) -> PathBuf {
    config::yeehaw_dir().join("session-mail").join(signals::sanitize_pane_id(pane))
}

pub fn pending(pane: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(mail_dir(pane)) else { return Vec::new() };
    let mut v: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "msg")).collect();
    v.sort();
    v
}

fn queue(pane: &str, text: &str) -> Result<PathBuf> {
    let dir = mail_dir(pane);
    std::fs::create_dir_all(&dir)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = dir.join(format!("{nanos:024}-{}.msg", std::process::id()));
    crate::store::write_atomic(&path, text.trim())?;
    Ok(path)
}

/// What happened to a message.
#[derive(Debug, PartialEq)]
pub enum Sent {
    Delivered,
    /// Waiting in the session's mail; goes in when it next reports in.
    Queued(String),
    /// Not delivered and not kept: try again later.
    NotNow(String),
    Empty,
}

impl Sent {
    pub fn describe(&self) -> String {
        match self {
            Sent::Delivered => "delivered".into(),
            Sent::Queued(why) => format!("queued: {why}"),
            Sent::NotNow(why) => format!("not delivered, try later: {why}"),
            Sent::Empty => "nothing to deliver".into(),
        }
    }
}

/// The harness a session window runs.
fn harness_of(s: &Session) -> Harness {
    Harness::parse(&s.window_type).unwrap_or_default()
}

/// Why the box can't take text right now, if it can't.
fn not_ready(pane: &str, read_box: fn(&str) -> Option<String>) -> Option<String> {
    match signals::read_signal_any_age(pane).map(|s| s.status) {
        Some(SessionStatus::Waiting) | Some(SessionStatus::Idle) => {}
        Some(SessionStatus::Needs) => return Some("it's waiting on a permission prompt".into()),
        Some(SessionStatus::Working) => return Some("it's busy with a turn".into()),
        _ => return Some("it hasn't reported in yet".into()),
    }
    let screen = cowpoke::capture_screen(pane).unwrap_or_default();
    if cowpoke::shows_session_list(&screen) {
        return Some("its window is showing Claude's list of sessions, not its conversation".into());
    }
    if read_box(&screen).is_some_and(|t| !t.is_empty()) {
        return Some("something is typed in its box".into());
    }
    None
}

/// Whether a session `start` opened with a command-line prompt is still on
/// that first prompt: no `SessionStart` logged for its pane since it opened.
/// Codex reports in only when that turn begins, and has no signal before it,
/// so without this an early message would be typed into the first turn and
/// steer it.
fn still_starting(pane: &str) -> bool {
    let Some(t0) = started_at(pane) else { return false };
    !read_events().iter().any(|e| e.pane == pane && e.t >= t0 && e.event == "SessionStart")
}

/// Type `text` in if the session is at its prompt. `Ok(None)` when it went in.
fn type_now(pane: &str, harness: Harness, text: &str) -> Result<Option<String>> {
    if harness == Harness::Codex {
        anyhow::ensure!(crate::harness::is_offered(Harness::Codex), "Codex isn't installed on this barn");
        if still_starting(pane) {
            return Ok(Some("it's still starting on its first prompt".into()));
        }
        let typed = cowpoke::type_into_codex(pane, text, false)?;
        if typed.is_none() {
            let _ = signals::write_status(pane, "working");
        }
        return Ok(typed);
    }
    // Grok goes the same way as Claude from here, reading its own box.
    let read_box = cowpoke::box_reader(harness);
    if let Some(why) = not_ready(pane, read_box) {
        return Ok(Some(why));
    }
    let before = signals::read_signal_any_age(pane).map(|s| s.updated).unwrap_or(0);
    cowpoke::type_into(pane, text, false)?;
    if !cowpoke::submitted(pane, before, read_box) {
        let _ = Command::new("tmux").args(["send-keys", "-t", pane, "Enter"]).output();
        if !cowpoke::submitted(pane, before, read_box) {
            return Ok(Some("couldn't confirm it took the text".into()));
        }
    }
    let _ = signals::write_status(pane, "working");
    Ok(None)
}

/// Hand the oldest queued message to the session if it's at its prompt. One
/// per call; the rest follow from its hooks, one per turn.
pub fn deliver(pane: &str) -> Result<Sent> {
    let Some(next) = pending(pane).into_iter().next() else { return Ok(Sent::Empty) };
    let Some(_lock) = Lock::take(&mail_dir(pane), ".deliver.lock") else {
        return Ok(Sent::Queued("another delivery is under way".into()));
    };
    let Some(s) = list().into_iter().find(|s| s.pane == pane) else {
        return Ok(Sent::Queued("the session's window is gone".into()));
    };
    let Ok(body) = std::fs::read_to_string(&next) else { return Ok(Sent::Empty) };
    match type_now(pane, harness_of(&s), &body)? {
        None => {
            let _ = std::fs::remove_file(&next);
            Ok(Sent::Delivered)
        }
        Some(why) => Ok(Sent::Queued(format!("{why}; it gets this when its turn ends"))),
    }
}

/// `send_to_session`: queue and deliver for a session the cowpoke opened;
/// deliver now or not at all for any other.
pub fn send(id: &str, text: &str, owner_asked: bool) -> Result<Sent> {
    anyhow::ensure!(!text.trim().is_empty(), "nothing to send");
    let s = find(id)?;
    may_touch(&s, owner_asked, "type into")?;
    if s.by_cowpoke {
        queue(&s.pane, text)?;
        let ahead = pending(&s.pane).len().saturating_sub(1);
        return match deliver(&s.pane)? {
            Sent::Delivered if ahead > 0 => Ok(Sent::Queued("an earlier queued message went in first; this one follows when that turn ends".into())),
            other => Ok(other),
        };
    }
    let Some(_lock) = Lock::take(&mail_dir(&s.pane), ".deliver.lock") else {
        return Ok(Sent::NotNow("another delivery is under way".into()));
    };
    Ok(match type_now(&s.pane, harness_of(&s), text.trim())? {
        None => Sent::Delivered,
        Some(why) => Sent::NotNow(why),
    })
}

/// `stop_session`: Escape (as in Claude, interrupts the turn), or close the window.
pub fn stop(id: &str, close: bool, owner_asked: bool) -> Result<String> {
    let s = find(id)?;
    may_touch(&s, owner_asked, if close { "close" } else { "stop" })?;
    if close {
        let out = Command::new("tmux").args(["kill-window", "-t", &s.pane]).output().context("tmux failed")?;
        tmux::check_tmux_ok(&out, "close the window")?;
        // Killed, Claude's SessionEnd hook may not get to run.
        signals::cleanup_signal(&s.pane);
        let _ = std::fs::remove_dir_all(mail_dir(&s.pane));
        return Ok(format!("closed {} ({})", s.pane, s.name));
    }
    // Grok cancels a turn with Ctrl+C; Escape there only opens the scrollback.
    let (key, shown) = if harness_of(&s) == Harness::Grok { ("C-c", "Ctrl+C") } else { ("Escape", "Escape") };
    let out = Command::new("tmux").args(["send-keys", "-t", &s.pane, key]).output().context("tmux failed")?;
    tmux::check_tmux_ok(&out, &format!("press {shown}"))?;
    Ok(format!("pressed {shown} in {} ({}); read_session to see where it stopped", s.pane, s.name))
}

// ---------------------------------------------------------------------------
// read_session
// ---------------------------------------------------------------------------

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max.saturating_sub(1)).collect::<String>())
    } else {
        s.to_string()
    }
}

fn one_line(s: &str, max: usize) -> String {
    clip(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// The last `turns` turns of a conversation's events, as compact lines.
pub fn summarize(events: &[Value], turns: usize) -> Vec<String> {
    let starts: Vec<usize> = events.iter().enumerate().filter(|(_, e)| e["type"] == "message").map(|(i, _)| i).collect();
    let from = if starts.len() > turns { starts[starts.len() - turns] } else { 0 };
    let last_reply = events.iter().rposition(|e| e["type"] == "reply");
    let mut out = Vec::new();
    for (i, e) in events.iter().enumerate().skip(from) {
        let text = e["text"].as_str().unwrap_or("");
        match e["type"].as_str() {
            Some("message") => out.push(format!("> {}", clip(text, 600))),
            Some("reply") => out.push(format!("< {}", clip(text, if Some(i) == last_reply { 2000 } else { 600 }))),
            Some("tool") => out.push(format!("  · {}: {}", e["name"].as_str().unwrap_or("tool"), e["summary"].as_str().unwrap_or(""))),
            Some("result") if e["error"] == true => out.push(format!("    ✗ {}", one_line(text, 160))),
            Some("compacted") => out.push("  (conversation compacted)".into()),
            _ => {}
        }
    }
    out
}

/// Keep the newest lines that fit in `cap` characters.
pub fn cap_newest(lines: &[String], cap: usize) -> String {
    let mut kept: Vec<&String> = Vec::new();
    let mut total = 0;
    for l in lines.iter().rev() {
        let n = l.chars().count() + 1;
        if total + n > cap {
            break;
        }
        total += n;
        kept.push(l);
    }
    kept.reverse();
    let mut text = kept.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n");
    if kept.len() < lines.len() {
        text = format!("(earlier lines cut)\n{text}");
    }
    text
}

fn transcript_events(path: &Path, parse: fn(&str) -> Vec<Value>) -> Vec<Value> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 2 * 1024 * 1024;
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    text.lines().skip(usize::from(start > 0)).flat_map(parse).collect()
}

/// The bottom of the screen, box-drawing stripped: what a prompt is asking.
fn screen_tail(pane: &str, lines: usize) -> Option<String> {
    let out = Command::new("tmux").args(["capture-pane", "-p", "-t", pane]).output().ok()?;
    let screen = String::from_utf8_lossy(&out.stdout);
    let kept: Vec<String> = screen
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || "│╭╮╰╯─┌┐└┘".contains(c)).to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let start = kept.len().saturating_sub(lines);
    Some(kept[start..].join("\n")).filter(|s| !s.is_empty())
}

pub fn read(id: &str, turns: Option<u32>) -> Result<String> {
    let s = find(id)?;
    let turns = turns.unwrap_or(3).clamp(1, 20) as usize;
    let log = pane_log(&s.pane);
    let (status, age) = status_of(&s.pane);
    let mut head = vec![format!(
        "{} · {} · {} · {status}{} · opened by {} · {}",
        s.pane,
        s.name,
        scope(&s),
        age.map(|a| format!(" {}", ago(a))).unwrap_or_default(),
        if s.by_cowpoke { "cowpoke" } else { "owner" },
        log.cwd.as_deref().unwrap_or("-"),
    )];
    let queued = pending(&s.pane).len();
    if queued > 0 {
        head.push(format!("{queued} message(s) queued for it"));
    }
    if let Some(q) = crate::cowpoke_ask::pending(&s.pane) {
        for q in &q.questions {
            head.push(format!("Open question: {} [{}]", one_line(&q.question, 300), q.options.join(" / ")));
        }
    } else if status == "needs you" {
        let tool = log.tool.as_deref().unwrap_or("a tool");
        head.push(format!("Waiting on a permission prompt ({tool}):\n{}", screen_tail(&s.pane, 14).unwrap_or_default()));
    }

    let transcript = if s.window_type == Harness::Codex.name() {
        log.session
            .as_deref()
            .and_then(|id| codex_rollout_in(&crate::harness::codex_home().join("sessions"), id))
            .map(|p| (p, crate::cowpoke_tail::codex_events_from_line as fn(&str) -> Vec<Value>))
    } else if s.window_type == Harness::Grok.name() {
        log.session
            .as_deref()
            .and_then(|id| grok_updates_in(&crate::harness::grok_home().join("sessions"), id))
            .map(|p| (p, crate::cowpoke_tail::grok_events_from_line as fn(&str) -> Vec<Value>))
    } else {
        claude_projects()
            .and_then(|p| transcript_in(&p, &log))
            .map(|p| (p, crate::cowpoke_tail::events_from_line as fn(&str) -> Vec<Value>))
    };
    let body = match transcript {
        Some((path, parse)) => {
            let lines = summarize(&transcript_events(&path, parse), turns);
            if lines.is_empty() { "(nothing in its conversation yet)".to_string() } else { cap_newest(&lines, READ_CAP) }
        }
        None => {
            let screen = screen_tail(&s.pane, 80).unwrap_or_default();
            let lines: Vec<String> = screen.lines().map(str::to_string).collect();
            format!("(no transcript yet; its screen:)\n{}", cap_newest(&lines, READ_CAP))
        }
    };
    Ok(format!("{}\n---\n{body}", head.join("\n")))
}

// ---------------------------------------------------------------------------
// Notices to the cowpoke
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Notice {
    /// Its turn ended (Stop).
    Done,
    /// It's on a permission prompt.
    Permission,
}

impl Notice {
    pub fn parse(event: &str) -> Option<Self> {
        match event {
            "Stop" => Some(Notice::Done),
            "Permission" | "needs" => Some(Notice::Permission),
            _ => None,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Notice::Done => "done",
            Notice::Permission => "permission",
        }
    }
    fn is_trigger(self, e: &Event) -> bool {
        match self {
            Notice::Done => e.event == "Stop",
            // Claude's `permission_prompt` notification, Codex's
            // PermissionRequest.
            Notice::Permission => {
                matches!(e.event.as_str(), "Notification" | "PermissionRequest") && e.status == "needs"
            }
        }
    }
}

fn is_work(e: &Event) -> bool {
    matches!(e.event.as_str(), "UserPromptSubmit" | "PreToolUse" | "PostToolUse")
}

/// The notice last sent for a pane: its kind and the event that caused it.
#[derive(Debug, Clone, PartialEq)]
pub struct LastNotice {
    pub kind: String,
    pub pos: (String, usize),
}

/// The event to send `kind` for, if one is due. `events` are one pane's, in
/// order. A transition is told once: not the same event twice, and not the
/// same kind again until the session has worked in between (a duplicate hook).
pub fn notice_due(events: &[Event], kind: Notice, last: Option<&LastNotice>) -> Option<(String, usize)> {
    let trigger = events.iter().rev().find(|e| kind.is_trigger(e))?;
    if let Some(last) = last {
        if trigger.pos <= last.pos {
            return None;
        }
        if last.kind == kind.key() && !events.iter().any(|e| e.pos > last.pos && e.pos < trigger.pos && is_work(e)) {
            return None;
        }
    }
    Some(trigger.pos.clone())
}

fn notice_file(pane: &str) -> PathBuf {
    mail_dir(pane).join(".notice")
}

fn read_last_notice(pane: &str) -> Option<LastNotice> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(notice_file(pane)).ok()?).ok()?;
    Some(LastNotice { kind: v["kind"].as_str()?.into(), pos: (v["file"].as_str()?.into(), v["line"].as_u64()? as usize) })
}

/// The cowpoke's message for a notice.
pub fn notice_text(kind: Notice, name: &str, pane: &str, tool: Option<&str>) -> String {
    match kind {
        Notice::Done => format!("{name} finished its turn. read_session {pane} to see it."),
        Notice::Permission => format!(
            "{name} is waiting on a permission prompt ({}). read_session {pane} to see it.",
            tool.unwrap_or("a tool")
        ),
    }
}

/// Run by a cowpoke-opened session's hook: tell the cowpoke, once, that the
/// session finished its turn or is stuck on a permission prompt.
pub fn notify(pane: &str, kind: Notice) -> Result<bool> {
    anyhow::ensure!(valid_pane(pane), "not a pane id: {pane}");
    let Some(s) = list().into_iter().find(|s| s.pane == pane) else { return Ok(false) };
    if !s.by_cowpoke || cowpoke::hired().is_none() {
        return Ok(false);
    }
    // Mail waiting means its turn is about to continue; no news yet.
    if kind == Notice::Done && !pending(pane).is_empty() {
        return Ok(false);
    }
    let dir = mail_dir(pane);
    std::fs::create_dir_all(&dir)?;
    let Some(_lock) = Lock::take(&dir, ".notice.lock") else { return Ok(false) };
    let events: Vec<Event> = read_events().into_iter().filter(|e| e.pane == pane).collect();
    let Some(pos) = notice_due(&events, kind, read_last_notice(pane).as_ref()) else { return Ok(false) };
    crate::store::write_atomic(&notice_file(pane), &json!({"kind": kind.key(), "file": pos.0, "line": pos.1}).to_string())?;
    let tool = pane_logs(&events).remove(pane).and_then(|l| l.tool);
    let text = notice_text(kind, &s.name, pane, tool.as_deref());
    cowpoke::say(&format!("session:{}", clean_name(&s.name)), &text)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Plumbing for the hook
// ---------------------------------------------------------------------------

/// Re-run this command detached, after a beat: Claude tidies up a hook's
/// processes when it returns, and the session must be back at its prompt.
fn later(args: &[&str]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().context("can't find the yeehaw binary")?;
    let mut full = vec!["session"];
    full.extend_from_slice(args);
    full.extend(["--after", "1"]);
    Command::new(exe)
        .args(&full)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .context("couldn't start it detached")?;
    Ok(())
}

/// `yeehaw session deliver|notify …`, run by the hook script. Not in `--help`.
pub fn handle_subcommand(args: &[String]) {
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str);
    let has = |name: &str| args.iter().any(|a| a == name);
    let pane = flag("--pane").unwrap_or("");
    if !valid_pane(pane) {
        eprintln!("usage: yeehaw session deliver --pane %N [--later] | notify --pane %N --event Stop|Permission [--later]");
        std::process::exit(1);
    }
    if let Some(secs) = flag("--after").and_then(|s| s.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs.min(30)));
    }
    let result = match args.get(2).map(String::as_str) {
        Some("deliver") if has("--later") => later(&["deliver", "--pane", pane]),
        Some("deliver") => deliver(pane).map(|d| println!("{}", d.describe())),
        Some("notify") => match flag("--event").and_then(Notice::parse) {
            None => Err(anyhow::anyhow!("--event must be Stop or Permission")),
            Some(_) if has("--later") => later(&["notify", "--pane", pane, "--event", flag("--event").unwrap_or("")]),
            Some(kind) => notify(pane, kind).map(|sent| println!("{}", if sent { "told the cowpoke" } else { "nothing to tell" })),
        },
        _ => Err(anyhow::anyhow!("unknown session command")),
    };
    if let Err(e) = result {
        eprintln!("\x1b[31mError:\x1b[0m {e}");
        std::process::exit(1);
    }
}

/// One at a time per pane. A lock older than 30s belongs to a process that
/// died and is taken over.
struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path, name: &str) -> Option<Self> {
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join(name);
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Some(Self(path)),
                Err(_) => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .map(|t| t.elapsed().unwrap_or_default() > std::time::Duration::from_secs(30))
                        .unwrap_or(true);
                    if !stale {
                        return None;
                    }
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        None
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(by_cowpoke: bool) -> Session {
        Session { pane: "%12".into(), name: "porch-claude".into(), window_type: "claude".into(), by_cowpoke, ..Default::default() }
    }

    #[test]
    fn the_cowpoke_may_steer_its_own_sessions_and_others_only_when_asked() {
        assert!(may_touch(&session(true), false, "type into").is_ok());
        let refused = may_touch(&session(false), false, "type into").unwrap_err().to_string();
        assert!(refused.contains("owner_asked") && refused.contains("%12"), "{refused}");
        assert!(may_touch(&session(false), true, "stop").is_ok());
    }

    #[test]
    fn only_agent_windows_are_sessions_and_never_the_cowpokes_own() {
        let lines = [
            "1\t%3\tclaude\tporch\tlocal\tcowpoke\tporch-claude",
            "2\t%4\tcowpoke\t\t\t\tcowpoke-dusty",
            "3\t%5\tshell\tporch\tlocal\t\tporch-shell",
            "4\t%6\tclaude\t\t\t\tname\twith a tab",
            "5\t%7\tcodex\tporch\tlocal\t\tporch-codex",
            "not a window line",
        ]
        .join("\n");
        let got = sessions_from(&lines);
        assert_eq!(got.iter().map(|s| s.pane.as_str()).collect::<Vec<_>>(), ["%3", "%6", "%7"]);
        assert!(got[0].by_cowpoke && !got[1].by_cowpoke);
        assert_eq!((got[0].project.as_str(), got[0].barn.as_str()), ("porch", "local"));
        assert_eq!(got[1].name, "name\twith a tab");
    }

    #[test]
    fn session_ids_are_pane_ids() {
        for ok in ["%0", "%12", "%12345"] {
            assert!(valid_pane(ok), "{ok}");
        }
        for bad in ["", "%", "12", "%1a", "%1;ls", "yeehaw:3", "%1234567890123"] {
            assert!(!valid_pane(bad), "{bad}");
        }
    }

    fn ev(file: &str, n: usize, pane: &str, event: &str, status: &str) -> Event {
        Event { pos: (file.into(), n), t: 0, pane: pane.into(), event: event.into(), status: status.into(), tool: None, cwd: None, session: None }
    }

    #[test]
    fn the_newest_event_lines_say_which_conversation_a_pane_runs() {
        let lines = [
            r#"{"v":1,"t":1,"pane":"%12","event":"SessionStart","status":"waiting","cwd":"/Users/alex/Sites/porch","session":"aaa-1"}"#,
            r#"{"v":1,"t":2,"pane":"%13","event":"SessionStart","status":"waiting","cwd":"/Users/alex/Sites/saddlebag","session":"bbb-2"}"#,
            "garbage",
            r#"{"v":1,"t":3,"pane":"%12","event":"PreToolUse","status":"working","tool":"Bash","cwd":"/Users/alex/Sites/porch","session":"ccc-3"}"#,
            r#"{"v":1,"t":4,"pane":"%12","event":"Stop","status":"waiting"}"#,
        ];
        let events: Vec<Event> = lines.iter().enumerate().filter_map(|(i, l)| parse_event("2026-12-16.jsonl", i, l)).collect();
        assert_eq!(events.len(), 4);
        let logs = pane_logs(&events);
        assert_eq!(logs["%12"], PaneLog { session: Some("ccc-3".into()), cwd: Some("/Users/alex/Sites/porch".into()), tool: Some("Bash".into()) });
        assert_eq!(logs["%13"].session.as_deref(), Some("bbb-2"));

        let projects = tempfile::tempdir().unwrap();
        let folder = projects.path().join("-Users-alex-Sites-porch");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(transcript_in(projects.path(), &logs["%12"]), None, "no file yet");
        std::fs::write(folder.join("ccc-3.jsonl"), "{}\n").unwrap();
        assert_eq!(transcript_in(projects.path(), &logs["%12"]), Some(folder.join("ccc-3.jsonl")));
        // Moved directory since: found by its id in another folder.
        let elsewhere = projects.path().join("-Users-alex-Sites-saddlebag");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("bbb-2.jsonl"), "{}\n").unwrap();
        let moved = PaneLog { session: Some("bbb-2".into()), cwd: Some("/Users/alex/Sites/porch".into()), tool: None };
        assert_eq!(transcript_in(projects.path(), &moved), Some(elsewhere.join("bbb-2.jsonl")));
        let sneaky = PaneLog { session: Some("../../etc/passwd".into()), cwd: None, tool: None };
        assert_eq!(transcript_in(projects.path(), &sneaky), None);
    }

    #[test]
    fn events_are_read_from_the_newest_days_in_order() {
        let d = tempfile::tempdir().unwrap();
        for (day, ev) in [("2026-12-14", "SessionStart"), ("2026-12-15", "Stop"), ("2026-12-16", "UserPromptSubmit")] {
            std::fs::write(d.path().join(format!("{day}.jsonl")), format!("{{\"t\":1,\"pane\":\"%1\",\"event\":\"{ev}\"}}\n")).unwrap();
        }
        let got: Vec<String> = read_events_in(d.path(), 2).into_iter().map(|e| e.event).collect();
        assert_eq!(got, ["Stop", "UserPromptSubmit"]);
    }

    #[test]
    fn a_transition_is_told_once() {
        let f = "2026-12-16.jsonl";
        let mut evs = vec![ev(f, 1, "%12", "UserPromptSubmit", "working"), ev(f, 2, "%12", "Stop", "waiting")];
        let first = notice_due(&evs, Notice::Done, None).unwrap();
        assert_eq!(first, (f.to_string(), 2));
        let last = LastNotice { kind: "done".into(), pos: first.clone() };
        assert_eq!(notice_due(&evs, Notice::Done, Some(&last)), None, "the same Stop again");
        // A second hook reporting the same Stop: no work in between.
        evs.push(ev(f, 3, "%12", "Stop", "waiting"));
        assert_eq!(notice_due(&evs, Notice::Done, Some(&last)), None, "a duplicate Stop");
        // A new turn, then a permission prompt, then its end: each told.
        evs.push(ev(f, 4, "%12", "UserPromptSubmit", "working"));
        evs.push(ev(f, 5, "%12", "PreToolUse", "working"));
        evs.push(ev(f, 6, "%12", "Notification", "needs"));
        let perm = notice_due(&evs, Notice::Permission, Some(&last)).unwrap();
        assert_eq!(perm.1, 6);
        let last = LastNotice { kind: "permission".into(), pos: perm };
        assert_eq!(notice_due(&evs, Notice::Permission, Some(&last)), None);
        assert_eq!(notice_due(&evs, Notice::Done, Some(&last)), None, "the only Stop is older than the last notice");
        evs.push(ev(f, 7, "%12", "PostToolUse", "working"));
        evs.push(ev(f, 8, "%12", "Stop", "waiting"));
        assert_eq!(notice_due(&evs, Notice::Done, Some(&last)).unwrap().1, 8);
        // Codex's approval prompt counts the same.
        let codex = [ev(f, 1, "%14", "UserPromptSubmit", "working"), ev(f, 2, "%14", "PermissionRequest", "needs")];
        assert_eq!(notice_due(&codex, Notice::Permission, None).unwrap().1, 2);
        // An idle reminder is not a permission prompt.
        assert_eq!(notice_due(&[ev(f, 1, "%12", "Notification", "waiting")], Notice::Permission, None), None);
        // Positions compare across days.
        let last = LastNotice { kind: "done".into(), pos: ("2026-12-15.jsonl".into(), 900) };
        let next_day = [ev(f, 0, "%12", "UserPromptSubmit", "working"), ev(f, 1, "%12", "Stop", "waiting")];
        assert!(notice_due(&next_day, Notice::Done, Some(&last)).is_some());
    }

    #[test]
    fn a_notice_is_short_and_names_the_session() {
        assert_eq!(notice_text(Notice::Done, "saddlebag-tests", "%12", None), "saddlebag-tests finished its turn. read_session %12 to see it.");
        assert!(notice_text(Notice::Permission, "saddlebag-tests", "%12", Some("Bash")).contains("permission prompt (Bash)"));
        assert!(cowpoke::valid_from(&format!("session:{}", clean_name("saddlebag tests <x>"))));
        assert_eq!(clean_name("  "), "session");
        assert_eq!(Notice::parse("Stop"), Some(Notice::Done));
        assert_eq!(Notice::parse("Permission"), Some(Notice::Permission));
        assert_eq!(Notice::parse("UserPromptSubmit"), None);
    }

    #[test]
    fn claude_by_default_and_codex_when_installed() {
        let all = |_: Harness| true;
        assert_eq!(check_harness(None, all).unwrap(), Harness::Claude);
        assert_eq!(check_harness(Some(" Claude "), all).unwrap(), Harness::Claude);
        assert_eq!(check_harness(Some("codex"), all).unwrap(), Harness::Codex);
        assert!(check_harness(Some("codex"), |h| h == Harness::Claude).unwrap_err().to_string().contains("isn't installed"));
        assert!(check_harness(None, |_| false).unwrap_err().to_string().contains("Claude isn't installed"));
        assert!(check_harness(Some("emacs"), all).unwrap_err().to_string().contains("unknown harness"));
    }

    #[test]
    fn a_project_without_a_local_path_says_so() {
        crate::testing::with_temp_ranch(|ranch| {
            let mut p: crate::types::Project = serde_yaml::from_str("name: porch\npath: ''").unwrap();
            config::save_project(&mut p).unwrap();
            assert!(project_dir("porch").unwrap_err().to_string().contains("no local path"));
            assert!(project_dir("saddlebag").unwrap_err().to_string().contains("no project named"));
            p.path = ranch.dir.path().to_string_lossy().to_string();
            config::save_project(&mut p).unwrap();
            assert_eq!(project_dir("Porch").unwrap().1, p.path);
        });
    }

    #[test]
    fn mail_queues_in_order_per_pane() {
        crate::testing::with_temp_ranch(|_| {
            queue("%12", "first").unwrap();
            queue("%12", "second").unwrap();
            queue("%13", "other").unwrap();
            let bodies: Vec<String> = pending("%12").iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
            assert_eq!(bodies, ["first", "second"]);
            assert!(mail_dir("%12").ends_with("session-mail/_12"), "the hook looks for this folder");
        });
    }

    #[test]
    fn reading_keeps_the_last_turns_and_the_newest_text() {
        let evs = vec![
            json!({"type":"message","text":"old ask"}),
            json!({"type":"reply","text":"old answer"}),
            json!({"type":"message","text":"run the tests"}),
            json!({"type":"tool","name":"Bash","summary":"cargo test"}),
            json!({"type":"result","text":"error: 2 failed\nmore","error":true}),
            json!({"type":"result","text":"fine","error":false}),
            json!({"type":"reply","text":"Two tests fail."}),
        ];
        let lines = summarize(&evs, 1);
        assert_eq!(lines, ["> run the tests", "  · Bash: cargo test", "    ✗ error: 2 failed more", "< Two tests fail."]);
        assert_eq!(summarize(&evs, 5).len(), 6);
        let many: Vec<String> = (0..100).map(|i| format!("line {i:03} {}", "x".repeat(90))).collect();
        let capped = cap_newest(&many, 1000);
        assert!(capped.chars().count() <= 1000 + 20);
        assert!(capped.starts_with("(earlier lines cut)") && capped.ends_with(&many[99]));
    }

    // ----- Codex -----

    #[test]
    fn groks_updates_are_found_by_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let id = "0a1b2c3d-0000-7000-8000-000000000001";
        let dir = tmp.path().join("%2Ftmp%2Fporch").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(grok_updates_in(tmp.path(), id), None, "a session folder with no conversation yet");
        std::fs::write(dir.join("updates.jsonl"), "").unwrap();
        assert_eq!(grok_updates_in(tmp.path(), id), Some(dir.join("updates.jsonl")));
        assert_eq!(grok_updates_in(tmp.path(), "0a1b2c3d-0000-7000-8000-000000000009"), None);
        assert_eq!(grok_updates_in(tmp.path(), "../etc"), None);
    }

    /// A Codex session's conversation is the rollout named by its id, found
    /// by file name alone; an id that could walk out of the folder finds
    /// nothing.
    #[test]
    fn a_codex_rollout_is_found_by_its_session_id() {
        let tmp = tempfile::tempdir().unwrap();
        let day = tmp.path().join("2026/12/16");
        std::fs::create_dir_all(&day).unwrap();
        let id = "0a1b2c3d-0000-7000-8000-000000000001";
        let file = day.join(format!("rollout-2026-12-16T10-00-00-{id}.jsonl"));
        std::fs::write(&file, "{}\n").unwrap();
        std::fs::write(day.join("rollout-2026-12-16T09-00-00-another.jsonl"), "{}\n").unwrap();

        assert_eq!(codex_rollout_in(tmp.path(), id), Some(file));
        assert_eq!(codex_rollout_in(tmp.path(), "0a1b2c3d-0000-7000-8000-000000000009"), None);
        assert_eq!(codex_rollout_in(tmp.path(), "../etc"), None);
        assert_eq!(codex_rollout_in(tmp.path(), ""), None);
    }

    /// A pane id comes round again after a tmux restart. The session `start`
    /// opened there must not be taken for the conversation the old one had:
    /// only events from after it started name its session.
    #[test]
    fn a_started_sessions_log_ignores_the_pane_ids_earlier_life() {
        crate::testing::with_temp_ranch(|ranch| {
            let events = ranch.dir.path().join("events");
            std::fs::create_dir_all(&events).unwrap();
            let line = |t: u64, session: &str| {
                format!("{{\"v\":1,\"t\":{t},\"pane\":\"%21\",\"event\":\"SessionStart\",\"status\":\"waiting\",\"cwd\":\"/tmp/example\",\"session\":\"{session}\"}}\n")
            };
            std::fs::write(events.join("2026-12-16.jsonl"), line(100, "old-session")).unwrap();
            assert_eq!(pane_log("%21").session.as_deref(), Some("old-session"), "an owner's window: the log as it stands");

            std::fs::create_dir_all(mail_dir("%21")).unwrap();
            std::fs::write(mail_dir("%21").join(".started"), "200").unwrap();
            assert_eq!(pane_log("%21").session, None, "nothing yet from the new session");

            let both = line(100, "old-session") + &line(250, "new-session");
            std::fs::write(events.join("2026-12-16.jsonl"), both).unwrap();
            assert_eq!(pane_log("%21").session.as_deref(), Some("new-session"));
        });
    }

    #[test]
    fn a_codex_session_is_refused_where_codex_is_not_installed() {
        let err = check_harness(Some("codex"), |h| h == Harness::Claude).unwrap_err().to_string();
        assert_eq!(err, "Codex isn't installed on this barn");
    }

    /// A Codex session opened with its prompt on the command line takes
    /// nothing typed until its first turn has reported in: before that a
    /// message would land in the middle of that turn and steer it.
    #[test]
    fn nothing_is_typed_into_a_codex_session_before_its_first_turn_reports_in() {
        crate::testing::with_temp_ranch(|ranch| {
            let events = ranch.dir.path().join("events");
            std::fs::create_dir_all(&events).unwrap();
            assert!(!still_starting("%22"), "a window start didn't open has no first prompt to wait on");

            std::fs::create_dir_all(mail_dir("%22")).unwrap();
            std::fs::write(mail_dir("%22").join(".started"), "200").unwrap();
            let line = |t: u64, event: &str| {
                format!("{{\"v\":1,\"t\":{t},\"pane\":\"%22\",\"event\":\"{event}\",\"status\":\"waiting\"}}\n")
            };
            std::fs::write(events.join("2026-12-16.jsonl"), line(150, "SessionStart")).unwrap();
            assert!(still_starting("%22"), "a SessionStart from the pane's earlier life doesn't count");

            let both = line(150, "SessionStart") + &line(205, "SessionStart");
            std::fs::write(events.join("2026-12-16.jsonl"), both).unwrap();
            assert!(!still_starting("%22"));
        });
    }
}
