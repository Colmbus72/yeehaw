//! `yeehaw ranch watch`: the ranch as a stream of JSON lines, for anything that
//! wants to draw it without being Yeehaw.
//!
//! Two kinds of line, one JSON object each:
//!
//! - `{"type":"ranch", ...}` — the whole picture: this machine, every barn it is
//!   connected to right now, and the sessions, critters and livestock on each.
//!   Printed once on start and again whenever anything in it changes, so a
//!   reader only ever has to replace its state, never merge it.
//! - `{"type":"event", ...}` — one line from this machine's hook event log
//!   (`~/.yeehaw/events/*.jsonl`) as it is written, for readers that animate
//!   moments (a tool call, a prompt, a session ending) rather than states.
//!
//! "Connected" means exactly what it means to the rest of Yeehaw: a local
//! `yh-barn-*` tmux session exists for the barn. A connected barn's sessions come
//! from the same one-frame-a-second ssh stream the session grid uses
//! ([`RemoteStreams`]), so this adds no new way of talking to a barn.
//!
//! Read-only. Nothing here writes to the ranch or to tmux.

use std::collections::HashMap;
use std::io::{BufRead, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::style::Color;
use serde_json::{json, Value};

use crate::config;
use crate::remote_grid::{RemoteFrame, RemoteStreams};
use crate::signals::{self, SessionSignal, SessionStatus};
use crate::tmux::{self, TmuxWindow};
use crate::types::{Barn, Project};

/// Bumped when a field changes meaning or goes away. Adding one does not.
pub const PROTOCOL_VERSION: u64 = 1;

const TICK: Duration = Duration::from_secs(1);
/// Config files change rarely and are read from disk; once every few ticks is
/// plenty for a new livestock or a recoloured project to show up.
const CONFIG_EVERY_TICKS: u32 = 5;

pub fn handle_subcommand(args: &[String]) {
    match args.get(2).map(|s| s.as_str()) {
        Some("watch") => {
            if let Err(e) = watch() {
                eprintln!("\x1b[31mError:\x1b[0m {}", e);
                std::process::exit(1);
            }
        }
        Some("snapshot") => {
            let mut streams = RemoteStreams::new();
            let ranch = Ranch::load();
            println!("{}", ranch.snapshot(&mut streams, now_secs()));
        }
        Some("peek") => match args.get(3).map(|p| peek(p)) {
            Some(Ok(text)) => print!("{text}"),
            Some(Err(e)) => {
                eprintln!("\x1b[31mError:\x1b[0m {}", e);
                std::process::exit(1);
            }
            None => {
                eprintln!("Usage: yeehaw ranch peek <pane>");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("Usage: yeehaw ranch <watch|snapshot|peek>");
            eprintln!();
            eprintln!("  watch     Stream the ranch as JSON lines until stdout closes");
            eprintln!("  snapshot  Print this machine's part of the ranch once and exit");
            eprintln!("  peek      Print what one session's window shows, with some history");
            std::process::exit(1);
        }
    }
}

/// Everything read from config, held between ticks.
/// A tmux pane id: `%` and a few digits.
pub fn valid_pane(pane: &str) -> bool {
    pane.strip_prefix('%').is_some_and(|d| (1..=6).contains(&d.len()) && d.chars().all(|c| c.is_ascii_digit()))
}

/// What a session window on this machine shows, plus up to 200 lines above
/// it, as plain text. Only Yeehaw's own session windows, never the dashboard
/// or anything else in tmux.
fn peek(pane: &str) -> anyhow::Result<String> {
    anyhow::ensure!(valid_pane(pane), "not a pane id: {pane}");
    let known = tmux::list_yeehaw_windows().iter().any(|w| w.pane_id == pane && w.index != 0);
    anyhow::ensure!(known, "no session window {pane} on this barn");
    let out = std::process::Command::new("tmux")
        .args(["capture-pane", "-p", "-J", "-S", "-200", "-t", pane])
        .output()?;
    anyhow::ensure!(out.status.success(), "couldn't read {pane}");
    Ok(trim_screen(&String::from_utf8_lossy(&out.stdout)))
}

/// Trailing spaces off each line and blank lines off the end.
fn trim_screen(s: &str) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim_end).collect();
    let end = lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    lines[..end].join("\n") + "\n"
}

struct Ranch {
    barns: Vec<Barn>,
    projects: Vec<Project>,
    this_barn: String,
    /// This barn's cowpoke's name, if hired. Other barns' cowpokes are known
    /// only by their window, which the reader finds by its `type`.
    cowpoke: Option<String>,
}

impl Ranch {
    fn load() -> Self {
        Ranch {
            barns: config::load_barns(),
            projects: config::load_projects(),
            this_barn: config::this_machine_label().unwrap_or_else(|| "local".to_string()),
            cowpoke: crate::cowpoke::hired().map(|c| c.name),
        }
    }

    /// Barns other than this machine with a live connect session, in config order.
    fn connected(&self) -> Vec<Barn> {
        let sessions = tmux::connected_barn_sessions(&tmux::list_session_names());
        self.barns
            .iter()
            .filter(|b| !config::barn_is_this_machine(b))
            .filter(|b| sessions.contains(&tmux::barn_session_name(&b.name)))
            .cloned()
            .collect()
    }

    /// Reconcile the streams, collect what they have, and build the ranch line.
    fn snapshot(&self, streams: &mut RemoteStreams, now: u64) -> Value {
        let connected = self.connected();
        streams.reconcile(&connected);
        streams.drain();

        let local = tmux::list_yeehaw_windows();
        let stale = streams.stale();
        let remote: Vec<RemoteBarn> = connected
            .iter()
            .map(|b| RemoteBarn {
                barn: b,
                frame: streams.frames().get(&b.name),
                stale: stale.contains(b.name.as_str()),
            })
            .collect();
        build_snapshot(self, &local, read_local_signal, &remote, now)
    }
}

struct RemoteBarn<'a> {
    barn: &'a Barn,
    frame: Option<&'a RemoteFrame>,
    stale: bool,
}

fn read_local_signal(pane: &str) -> Option<SessionSignal> {
    signals::read_signal(pane)
}

/// The ranch line, from inputs that have already been read. Pure, so the shape
/// of the protocol can be tested without tmux or ssh.
fn build_snapshot(
    ranch: &Ranch,
    local_windows: &[TmuxWindow],
    local_signal: impl Fn(&str) -> Option<SessionSignal>,
    remote: &[RemoteBarn],
    now: u64,
) -> Value {
    let colors: HashMap<&str, &str> = ranch
        .projects
        .iter()
        .filter_map(|p| Some((p.name.as_str(), p.color.as_deref()?)))
        .collect();

    let this_record = ranch.barns.iter().find(|b| config::barn_is_this_machine(b));
    let mut home = barn_json(
        &ranch.this_barn,
        this_record,
        true,
        false,
        local_windows
            .iter()
            .filter(|w| w.index != 0)
            .map(|w| {
                let sig = tmux::is_claude_type(&w.window_type).then(|| local_signal(&w.pane_id)).flatten();
                session_json(w, sig.as_ref(), 0, &colors)
            })
            .collect(),
    );
    home["cowpoke"] = json!(ranch.cowpoke);
    home["worms"] = config::load_worms().iter().map(worm_json).collect();
    let mut barns = vec![home];

    for r in remote {
        let sessions = match r.frame {
            Some(frame) => {
                // The barn's clock and ours disagree. Times are moved onto ours
                // by the gap between them, rounded to ten seconds so that a
                // frame built a second later does not look like a change.
                let skew = round_to(now as i64 - frame.barn_now as i64, 10);
                frame
                    .windows
                    .iter()
                    .map(|w| {
                        let sig = tmux::is_claude_type(&w.window_type)
                            .then(|| frame.fresh_signal(&w.pane_id).cloned())
                            .flatten();
                        session_json(w, sig.as_ref(), skew, &colors)
                    })
                    .collect()
            }
            None => Vec::new(),
        };
        let mut b = barn_json(&r.barn.name, Some(r.barn), false, r.stale, sessions);
        b["reachable"] = json!(r.frame.is_some());
        barns.push(b);
    }

    json!({
        "type": "ranch",
        "v": PROTOCOL_VERSION,
        "t": now,
        "this_barn": ranch.this_barn,
        "barns": barns,
    })
}

fn barn_json(name: &str, record: Option<&Barn>, local: bool, stale: bool, sessions: Vec<Value>) -> Value {
    let critters: Vec<Value> = record
        .map(|b| {
            b.critters
                .iter()
                .map(|c| json!({ "name": c.name, "service": c.service }))
                .collect()
        })
        .unwrap_or_default();
    let livestock: Vec<Value> = config::get_livestock_for_barn(name)
        .iter()
        .map(|(p, l)| {
            let mut v = json!({ "project": p.name, "name": l.name, "color": p.color });
            // Trails run from the machine they're kept on, so only this
            // machine knows how its own livestock's last walk went.
            if local {
                v["trails"] = l.trails.iter().map(|t| trail_json(&l.name, t)).collect();
            }
            v
        })
        .collect();
    json!({
        "name": name,
        "local": local,
        "color": hex(crate::barn_color::resolve(name, record.and_then(|b| b.color.as_deref()))),
        "stale": stale,
        "reachable": true,
        "critters": critters,
        "livestock": livestock,
        "sessions": sessions,
    })
}

/// A trail a livestock walks, with how its latest run went: running (and on
/// which step), success, failed or cancelled. A run whose runner is gone is
/// "stopped", not running.
fn trail_json(livestock: &str, trail: &str) -> Value {
    let run = latest_trail_run(livestock, trail).map(|r| {
        let status = if r.status == "running" && !crate::jobs::run_is_live(&r) { "stopped" } else { r.status.as_str() };
        let step = r.steps.iter().position(|s| s.status == "running");
        json!({
            "status": status,
            "started": epoch(&r.started_at),
            "finished": r.finished_at.as_deref().and_then(epoch),
            "steps": r.steps.len(),
            "done": r.steps.iter().filter(|s| s.status == "success").count(),
            "step": step.map(|i| r.steps[i].name.as_str()),
        })
    });
    json!({ "name": trail, "run": run })
}

/// Only the newest run is read. Run folders are named
/// `<livestock>--<trail>--<started>`, so the newest sorts last.
fn latest_trail_run(livestock: &str, trail: &str) -> Option<crate::trails::TrailRun> {
    let prefix = format!("{livestock}--{trail}--");
    let newest = std::fs::read_dir(config::trail_runs_dir())
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&prefix))
        .max()?;
    let text = std::fs::read_to_string(config::trail_runs_dir().join(newest).join("run.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// A scheduled job on this machine and how its newest run went.
fn worm_json(w: &crate::types::Worm) -> Value {
    let newest = std::fs::read_dir(config::worm_runs_for(&w.name))
        .ok()
        .and_then(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".yaml"))
                .max()
        })
        .and_then(|n| std::fs::read_to_string(config::worm_runs_for(&w.name).join(n)).ok())
        .and_then(|t| serde_yaml::from_str::<crate::types::WormRun>(&t).ok());
    json!({
        "name": w.name,
        "schedule": w.schedule,
        "enabled": w.enabled,
        "project": w.project,
        "command": w.command,
        "last": newest.map(|r| json!({
            "status": r.status.as_deref().unwrap_or(if r.finished_at.is_some() { "done" } else { "running" }),
            "started": epoch(&r.started_at),
            "finished": r.finished_at.as_deref().and_then(epoch),
            "exit": r.exit_code,
        })),
    })
}

fn epoch(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp())
}

fn session_json(w: &TmuxWindow, sig: Option<&SessionSignal>, skew: i64, colors: &HashMap<&str, &str>) -> Value {
    let (status, since) = match sig {
        Some(s) => (status_name(&s.status), s.updated),
        None => (fallback_status(w), w.window_activity),
    };
    json!({
        "pane": w.pane_id,
        "window": w.index,
        "name": w.name,
        "type": if w.window_type.is_empty() { "shell" } else { w.window_type.as_str() },
        "project": (!w.project.is_empty()).then_some(w.project.as_str()),
        "color": colors.get(w.project.as_str()),
        "status": status,
        "since": (since as i64 + skew).max(0),
        "title": w.pane_title,
    })
}

fn status_name(s: &SessionStatus) -> &'static str {
    match s {
        SessionStatus::Working => "working",
        SessionStatus::Waiting => "waiting",
        SessionStatus::Needs => "needs",
        SessionStatus::Idle => "idle",
        SessionStatus::Error => "error",
    }
}

/// A window with no fresh hook signal: a shell, a worm, or a claude session
/// whose last hook is too old to trust. Same rules the dashboard uses.
fn fallback_status(w: &TmuxWindow) -> &'static str {
    match tmux::get_window_status(w).status {
        tmux::SessionStatus::Working => "working",
        tmux::SessionStatus::Waiting => "waiting",
        tmux::SessionStatus::Needs => "needs",
        tmux::SessionStatus::Idle => "idle",
        tmux::SessionStatus::Error => "error",
    }
}

fn round_to(n: i64, step: i64) -> i64 {
    ((n as f64 / step as f64).round() as i64) * step
}

fn hex(c: Color) -> Option<String> {
    match c {
        Color::Rgb(r, g, b) => Some(format!("#{:02x}{:02x}{:02x}", r, g, b)),
        _ => None,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Follows today's event log from wherever it ended when watching began.
///
/// Starts at the end, not the beginning: a reader wants what happens from now
/// on, and yesterday's tool calls replayed as animations would be noise. A new
/// day is a new file, read from its start.
struct EventTail {
    dir: PathBuf,
    file: Option<PathBuf>,
    offset: u64,
}

impl EventTail {
    fn new(dir: PathBuf, today: &str) -> Self {
        let file = dir.join(format!("{today}.jsonl"));
        let offset = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        EventTail { dir, file: Some(file), offset }
    }

    /// Complete lines appended since the last call. A partial line at the end
    /// is left for next time.
    fn poll(&mut self, today: &str) -> Vec<Value> {
        let file = self.dir.join(format!("{today}.jsonl"));
        if self.file.as_deref() != Some(file.as_path()) {
            self.file = Some(file.clone());
            self.offset = 0;
        }
        read_lines_from(&file, &mut self.offset)
    }
}

fn read_lines_from(path: &Path, offset: &mut u64) -> Vec<Value> {
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < *offset {
        // Truncated or replaced: start over rather than seek past the end.
        *offset = 0;
    }
    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut reader = std::io::BufReader::new(f);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if !line.ends_with('\n') {
                    break;
                }
                *offset += n as u64;
                if let Ok(v) = serde_json::from_str::<Value>(line.trim_end()) {
                    out.push(v);
                }
            }
        }
    }
    out
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn watch() -> anyhow::Result<()> {
    let mut streams = RemoteStreams::new();
    let mut ranch = Ranch::load();
    let mut tail = EventTail::new(config::yeehaw_dir().join("events"), &today());
    let mut last = String::new();
    let mut ticks: u32 = 0;
    let stdout = std::io::stdout();

    loop {
        if ticks > 0 && ticks % CONFIG_EVERY_TICKS == 0 {
            ranch = Ranch::load();
        }
        ticks = ticks.wrapping_add(1);

        let mut out = stdout.lock();
        // `t` changes every tick, so it is left out of the comparison.
        let mut snap = ranch.snapshot(&mut streams, now_secs());
        let t = snap["t"].take();
        let body = snap.to_string();
        if body != last {
            snap["t"] = t;
            writeln!(out, "{}", snap)?;
            last = body;
        }
        for mut ev in tail.poll(&today()) {
            if let Some(obj) = ev.as_object_mut() {
                obj.insert("type".into(), json!("event"));
                obj.insert("barn".into(), json!(ranch.this_barn));
            }
            writeln!(out, "{}", ev)?;
        }
        // A closed pipe surfaces here as an error, which ends the watch and
        // drops the streams — killing their ssh children — on the way out.
        out.flush()?;
        drop(out);
        // A reader that dies without closing our stdout (a crashed window)
        // leaves us reparented to launchd/init. Writes only happen on change,
        // so without this the watch — and its ssh streams — could outlive it
        // for hours.
        if unsafe { libc::getppid() } == 1 {
            return Ok(());
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(index: u32, name: &str, pane: &str, kind: &str, project: &str) -> TmuxWindow {
        TmuxWindow {
            index,
            name: name.into(),
            pane_id: pane.into(),
            pane_current_command: "claude".into(),
            window_type: kind.into(),
            project: project.into(),
            window_activity: 1_000,
            ..Default::default()
        }
    }

    fn project(name: &str, color: &str) -> Project {
        serde_yaml::from_str(&format!("name: {name}\npath: /tmp/{name}\ncolor: '{color}'\n")).unwrap()
    }

    fn ranch() -> Ranch {
        Ranch {
            barns: vec![],
            projects: vec![project("Tulip", "#1a6e3a")],
            this_barn: "studio-air".into(),
            cowpoke: Some("Dusty".into()),
        }
    }

    /// Window 0 is the Yeehaw TUI itself, not a session. The barn stream drops
    /// it on the far side; the local list has to match.
    #[test]
    fn the_dashboard_window_is_not_a_session() {
        crate::testing::with_temp_ranch(|_| {
            let wins = [window(0, "yeehaw", "%0", "", ""), window(1, "api", "%1", "claude", "Tulip")];
            let snap = build_snapshot(&ranch(), &wins, |_| None, &[], 2_000);
            let sessions = snap["barns"][0]["sessions"].as_array().unwrap();
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0]["pane"], "%1");
        });
    }

    /// The window draws a camp in the project's colour and the fire from the
    /// status, so both have to come through for a tagged claude session.
    #[test]
    fn a_claude_session_carries_its_project_colour_and_hook_status() {
        crate::testing::with_temp_ranch(|_| {
            let wins = [window(3, "api", "%3", "claude", "Tulip")];
            let sig = |p: &str| {
                (p == "%3").then(|| SessionSignal { status: SessionStatus::Needs, updated: 1_500 })
            };
            let snap = build_snapshot(&ranch(), &wins, sig, &[], 2_000);
            let s = &snap["barns"][0]["sessions"][0];
            assert_eq!(s["project"], "Tulip");
            assert_eq!(s["color"], "#1a6e3a");
            assert_eq!(s["status"], "needs");
            assert_eq!(s["since"], 1_500);
            assert_eq!(snap["this_barn"], "studio-air");
            assert_eq!(snap["barns"][0]["local"], true);
            assert_eq!(snap["barns"][0]["cowpoke"], "Dusty");
            assert_eq!(snap["v"], PROTOCOL_VERSION);
        });
    }

    /// The barn view draws each trail's last walk and each worm's last run,
    /// so both come through for this machine, newest run only.
    #[test]
    fn this_barn_reports_trail_walks_and_worms() {
        crate::testing::with_temp_ranch(|_| {
            let mut p = project("Tulip", "#1a6e3a");
            p.livestock = vec![serde_yaml::from_str("name: web\npath: /tmp/web\nbarn: studio-air\ntrails: [deploy]\n").unwrap()];
            config::save_project(&mut p).unwrap();
            for (at, status) in [("2026-12-01T10-00-00", "success"), ("2026-12-02T10-00-00", "failed")] {
                let dir = config::trail_runs_dir().join(format!("web--deploy--{at}"));
                std::fs::create_dir_all(&dir).unwrap();
                let run = json!({"livestock":"web","trail":"deploy","started_at":"2026-12-02T10:00:00+00:00","finished_at":null,
                    "status":status,"steps":[{"name":"build","status":"success","exit_code":0,"started_at":null,"duration_ms":null},
                    {"name":"ship","status":"failed","exit_code":1,"started_at":null,"duration_ms":null}]});
                std::fs::write(dir.join("run.json"), run.to_string()).unwrap();
            }
            let mut worm: crate::types::Worm = serde_yaml::from_str("name: nightly\ncommand: echo hi\nschedule: 0 4 * * *\ntype: shell\nenabled: true\nproject: null\nworking_dir: null\n").unwrap();
            config::save_worm(&mut worm).unwrap();

            let snap = build_snapshot(&ranch(), &[], |_| None, &[], 2_000);
            let home = &snap["barns"][0];
            let trail = &home["livestock"][0]["trails"][0];
            assert_eq!(trail["name"], "deploy");
            assert_eq!(trail["run"]["status"], "failed");
            assert_eq!(trail["run"]["steps"], 2);
            assert_eq!(trail["run"]["done"], 1);
            assert_eq!(trail["run"]["started"], 1_796_205_600);
            assert_eq!(home["worms"][0]["name"], "nightly");
            assert_eq!(home["worms"][0]["schedule"], "0 4 * * *");
            assert_eq!(home["worms"][0]["last"], Value::Null);
        });
    }

    #[test]
    fn a_peek_is_trimmed_and_pane_ids_are_checked() {
        assert_eq!(trim_screen("a  \nb\n\n   \n"), "a\nb\n");
        assert!(valid_pane("%3") && valid_pane("%123456"));
        assert!(!valid_pane("3") && !valid_pane("%") && !valid_pane("%1x") && !valid_pane("%1234567"));
    }

    /// A shell is never asked for a hook signal: only claude writes them, and
    /// a stray file for a reused pane id would otherwise give a shell a status.
    #[test]
    fn a_shell_ignores_any_signal_for_its_pane() {
        crate::testing::with_temp_ranch(|_| {
            let mut sh = window(2, "logs", "%2", "shell", "");
            sh.pane_current_command = "zsh".into();
            let sig = |_: &str| Some(SessionSignal { status: SessionStatus::Needs, updated: 1_500 });
            let snap = build_snapshot(&ranch(), &[sh], sig, &[], 2_000);
            let s = &snap["barns"][0]["sessions"][0];
            assert_eq!(s["status"], "idle");
            assert_eq!(s["project"], Value::Null);
        });
    }

    /// A connected barn is listed even before its first frame arrives — that
    /// is when the reader most needs to show it exists and is not answering.
    #[test]
    fn a_connected_barn_without_a_frame_is_listed_unreachable() {
        crate::testing::with_temp_ranch(|_| {
            let barn: Barn = serde_yaml::from_str("name: granary\nhost: example.invalid\n").unwrap();
            let remote = [RemoteBarn { barn: &barn, frame: None, stale: true }];
            let snap = build_snapshot(&ranch(), &[], |_| None, &remote, 2_000);
            let b = &snap["barns"][1];
            assert_eq!(b["name"], "granary");
            assert_eq!(b["local"], false);
            assert_eq!(b["reachable"], false);
            assert_eq!(b["stale"], true);
            assert!(b["color"].as_str().unwrap().starts_with('#'));
        });
    }

    /// A barn's times are moved onto this machine's clock, so "stuck for three
    /// minutes" means the same thing whichever barn it is on.
    #[test]
    fn remote_times_are_moved_onto_the_local_clock() {
        crate::testing::with_temp_ranch(|_| {
            let barn: Barn = serde_yaml::from_str("name: granary\n").unwrap();
            let mut frame = RemoteFrame {
                barn: "granary".into(),
                windows: vec![window(1, "api", "%1", "claude", "Tulip")],
                captures: HashMap::new(),
                signals: HashMap::new(),
                barn_now: 10_000,
            };
            frame
                .signals
                .insert("_1".into(), SessionSignal { status: SessionStatus::Working, updated: 9_990 });
            let remote = [RemoteBarn { barn: &barn, frame: Some(&frame), stale: false }];
            // Our clock is 300s ahead of the barn's.
            let snap = build_snapshot(&ranch(), &[], |_| None, &remote, 10_301);
            let s = &snap["barns"][1]["sessions"][0];
            assert_eq!(s["status"], "working");
            assert_eq!(s["since"], 10_290);
            assert_eq!(snap["barns"][1]["reachable"], true);
        });
    }

    #[test]
    fn the_tail_starts_at_the_end_and_skips_partial_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-12-13.jsonl");
        std::fs::write(&file, "{\"event\":\"old\"}\n").unwrap();
        let mut tail = EventTail::new(dir.path().to_path_buf(), "2026-12-13");
        assert!(tail.poll("2026-12-13").is_empty(), "history was replayed");

        let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        write!(f, "{{\"event\":\"new\"}}\n{{\"event\":\"hal").unwrap();
        let got = tail.poll("2026-12-13");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["event"], "new");

        write!(f, "f\"}}\n").unwrap();
        let got = tail.poll("2026-12-13");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["event"], "half");
    }

    #[test]
    fn a_new_day_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut tail = EventTail::new(dir.path().to_path_buf(), "2026-12-13");
        std::fs::write(dir.path().join("2026-12-14.jsonl"), "{\"event\":\"a\"}\n").unwrap();
        let got = tail.poll("2026-12-14");
        assert_eq!(got.len(), 1);
    }
}
