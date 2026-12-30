use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::config;

// Embedded skill file
const SKILL_BYTES: &[u8] = include_bytes!("../skills/yeehaw-project-setup.skill");

const HOOK_SCRIPT_NAME: &str = "claude-hook";

const HOOK_SCRIPT_CONTENT: &str = r#"#!/bin/bash
# Yeehaw Claude Hook - writes session status for the CLI to read, and appends
# one line per event to the ranch's event log for `yeehaw ranch watch`.
#
#   claude-hook STATUS [RANCH_DIR] [EVENT] [PANE]
#
# EVENT is the Claude Code hook name. Sessions launched before the event log
# existed pass only two arguments; they keep writing their signal and simply
# log nothing.
STATUS="$1"
# Which ranch to report into, most specific first. $2 is what sessions Yeehaw
# launches pass: the hook runs in the tmux *server's* environment, which is not
# the environment the yeehaw process was started with, so YEEHAW_HOME does not
# reliably survive the trip and the launcher writes the answer into the command.
# The env var and the $HOME default are for sessions started by hand.
RANCH_DIR="${2:-${YEEHAW_HOME:-$HOME/.yeehaw}}"
EVENT="${3:-}"
# PANE is the window Claude was launched in, written into the command at launch
# (see `claude_settings_json`).
PANE_ID="${4:-${TMUX_PANE:-unknown}}"
SIGNAL_DIR="$RANCH_DIR/session-signals"
SIGNAL_FILE="$SIGNAL_DIR/${PANE_ID//[^a-zA-Z0-9]/_}.json"
# The question Claude is asking (AskUserQuestion) while its dialog is open, so
# the phone can offer the real choices. Claude writes the call to its
# transcript only once it's answered, so this is the one place it can be read.
ASK_FILE="$SIGNAL_DIR/${PANE_ID//[^a-zA-Z0-9]/_}.ask"
NOW=$(date +%s)

# Claude sends the hook's input as JSON on stdin. Only short, known fields are
# logged: never the prompt, never a tool's input. tool_name, cwd and session_id
# all sit near the start of the object, so the first 4KB is enough for them; a
# question's options need more.
INPUT=""
if [ -n "$EVENT" ] && [ ! -t 0 ]; then
  if [ "$EVENT" = "PreToolUse" ]; then
    INPUT=$(head -c 65536 2>/dev/null)
  else
    INPUT=$(head -c 4096 2>/dev/null)
  fi
fi
field() {
  printf '%s' "$INPUT" | grep -o "\"$1\" *: *\"[^\"]*\"" | head -n 1 \
    | sed -e 's/^[^:]*: *"//' -e 's/"$//' -e 's/\\*$//'
}
# Claude and Codex name these in snake_case, Grok in camelCase.
TOOL=$(field tool_name)
[ -n "$TOOL" ] || TOOL=$(field toolName)
SID=$(field session_id)
[ -n "$SID" ] || SID=$(field sessionId)

# Claude Code can move a conversation out of its window into a background
# daemon. There it has no TMUX_PANE and a new session id, and its environment
# is that of whichever session started the daemon, so the YEEHAW_ variables may
# be another window's. PANE still names the right window, and WINDOW_FILE, which
# the window's own session writes when it starts, holds the rest: the id of the
# moved conversation, then the two variables.
WINDOW_FILE="$SIGNAL_DIR/${PANE_ID//[^a-zA-Z0-9]/_}.window"
note_window() {
  mkdir -p "$SIGNAL_DIR"
  printf '%s\n' "$1" "${YEEHAW_COWPOKE:-}" "${YEEHAW_SESSION_MAIL:-}" > "$WINDOW_FILE"
}
if [ -n "${4:-}" ] && [ -n "${TMUX_PANE:-}" ]; then
  [ "$EVENT" = "SessionStart" ] && note_window ""
elif [ -n "${4:-}" ]; then
  MOVED_SID="" YEEHAW_COWPOKE="" YEEHAW_SESSION_MAIL=""
  [ -f "$WINDOW_FILE" ] && { read -r MOVED_SID; read -r YEEHAW_COWPOKE; read -r YEEHAW_SESSION_MAIL; } < "$WINDOW_FILE"
  if [ "$EVENT" = "SessionStart" ]; then
    # `fork` is the move itself, which may be mid-turn, and `clear` gives the
    # conversation another id. Neither changes what it is doing.
    case "$(field source)" in fork|clear) note_window "$SID" ;; esac
    exit 0
  fi
  # The daemon runs other conversations with these same settings.
  [ -n "$SID" ] && [ "$SID" = "$MOVED_SID" ] || exit 0
  # The window outlives the conversation's process.
  [ "$STATUS" = "ended" ] && STATUS="waiting"
fi

if [ "$TOOL" = "AskUserQuestion" ]; then
  if [ "$EVENT" = "PreToolUse" ]; then
    mkdir -p "$SIGNAL_DIR"
    (umask 077 && printf '%s' "$INPUT" > "$ASK_FILE.tmp") && mv -f "$ASK_FILE.tmp" "$ASK_FILE"
  elif [ "$EVENT" = "PostToolUse" ]; then
    rm -f "$ASK_FILE"
  fi
fi
if [ "$EVENT" = "SessionStart" ] || [ "$STATUS" = "ended" ]; then
  rm -f "$ASK_FILE"
fi

# PostToolUse fires after every tool call. It only means something when it ends
# a wait on a permission prompt, so anything else leaves no trace.
if [ "$EVENT" = "PostToolUse" ]; then
  grep -q '"needs"' "$SIGNAL_FILE" 2>/dev/null || exit 0
fi

# Grok runs SessionStart alongside the first prompt's UserPromptSubmit when
# the prompt came on its command line, and either may finish first. So its
# SessionStart waits a beat, and a session that started working in that time
# is not put back to waiting.
if [ "$EVENT" = "SessionStart" ] && [ -n "${YEEHAW_GROK:-}" ]; then
  sleep 0.5
  LATER=$(date +%s)
  if grep -Eq "\"working\",\"updated\":($LATER|$((LATER - 1))|$((LATER - 2)))\}" "$SIGNAL_FILE" 2>/dev/null; then
    STATUS="working"
  fi
fi

mkdir -p "$SIGNAL_DIR"
if [ "$STATUS" = "ended" ]; then
  rm -f "$SIGNAL_FILE"
else
  printf '{"status":"%s","updated":%s}\n' "$STATUS" "$NOW" > "$SIGNAL_FILE"
fi

# The cowpoke's own turn just ended (Stop, or when it was cut short or failed:
# Codex's Interrupt, Grok's StopCancelled and StopFailure) or it just started:
# hand it the next
# queued message. YEEHAW_COWPOKE is set only in the cowpoke's window and names
# the yeehaw binary that launched it. `--later` detaches a delivery that waits
# a beat, so Claude is back at its prompt before anything is typed and the
# delivery outlives this hook.
if [ -n "${YEEHAW_COWPOKE:-}" ] && { [ "$EVENT" = "Stop" ] || [ "$EVENT" = "SessionStart" ] || [ "$EVENT" = "Interrupt" ] || [ "$EVENT" = "StopCancelled" ] || [ "$EVENT" = "StopFailure" ]; } \
   && ls "$RANCH_DIR/cowpoke/inbox/"*.msg >/dev/null 2>&1; then
  YEEHAW_HOME="$RANCH_DIR" "$YEEHAW_COWPOKE" cowpoke deliver --later </dev/null >/dev/null 2>&1
fi

[ -n "$EVENT" ] || exit 0

LINE="{\"v\":1,\"t\":$NOW,\"pane\":\"$PANE_ID\",\"event\":\"$EVENT\",\"status\":\"$STATUS\""
CWD=$(field cwd)
[ -n "$TOOL" ] && LINE="$LINE,\"tool\":\"$TOOL\""
[ -n "$CWD" ] && LINE="$LINE,\"cwd\":\"$CWD\""
[ -n "$SID" ] && LINE="$LINE,\"session\":\"$SID\""

EVENTS_DIR="$RANCH_DIR/events"
mkdir -p "$EVENTS_DIR"
# One short line per append: O_APPEND keeps concurrent hooks from interleaving.
printf '%s}\n' "$LINE" >> "$EVENTS_DIR/$(date +%Y-%m-%d).jsonl"

# ---- Sessions a cowpoke opened (start_session) -----------------------------
# YEEHAW_SESSION_MAIL is set only in those windows and names the yeehaw binary
# that opened them. When one reports in or ends a turn with mail queued, it
# gets the next message. Otherwise, when its turn ends or it hits a permission
# prompt (Claude's Notification, Codex's PermissionRequest), the cowpoke is
# told (once). Both detach: Claude kills a hook's
# children, and the session must be back at its prompt first. Last in the
# script so the event above is already in the log.
if [ -n "${YEEHAW_SESSION_MAIL:-}" ]; then
  SESSION_MAIL_DIR="$RANCH_DIR/session-mail/${PANE_ID//[^a-zA-Z0-9]/_}"
  SESSION_NOTICE=""
  if { [ "$EVENT" = "Stop" ] || [ "$EVENT" = "SessionStart" ] || [ "$EVENT" = "Interrupt" ] || [ "$EVENT" = "StopCancelled" ] || [ "$EVENT" = "StopFailure" ]; } \
     && ls "$SESSION_MAIL_DIR/"*.msg >/dev/null 2>&1; then
    YEEHAW_HOME="$RANCH_DIR" "$YEEHAW_SESSION_MAIL" session deliver --pane "$PANE_ID" --later </dev/null >/dev/null 2>&1
  elif [ "$EVENT" = "Stop" ]; then
    SESSION_NOTICE="Stop"
  elif { [ "$EVENT" = "Notification" ] || [ "$EVENT" = "PermissionRequest" ]; } && [ "$STATUS" = "needs" ]; then
    SESSION_NOTICE="Permission"
  fi
  if [ -n "$SESSION_NOTICE" ]; then
    YEEHAW_HOME="$RANCH_DIR" "$YEEHAW_SESSION_MAIL" session notify --pane "$PANE_ID" --event "$SESSION_NOTICE" --later </dev/null >/dev/null 2>&1
  fi
fi
"#;

pub fn hooks_dir() -> PathBuf {
    config::yeehaw_dir().join("bin")
}

pub fn hook_script_path() -> PathBuf {
    hooks_dir().join(HOOK_SCRIPT_NAME)
}

/// Install the Claude hook script to ~/.yeehaw/bin/
pub fn install_hook_script() -> anyhow::Result<PathBuf> {
    let dir = hooks_dir();
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }

    let signals_dir = config::signals_dir();
    if !signals_dir.exists() {
        fs::create_dir_all(&signals_dir)?;
    }

    let path = hook_script_path();
    // Write temp → chmod the temp → rename. The mode travels with the inode, so
    // the name never resolves to a script that exists and is not yet executable.
    //
    // This used to be `fs::write` + `set_permissions`, justified by being
    // reachable only from the one-shot `yeehaw hooks install`, where nothing
    // races the write. `ensure_config_dirs` now installs it too, so it runs on
    // every process start — a TUI, an mcp-server and a `yeehaw connect` can be in
    // here at once, and a claude hook firing in that window would exec a
    // half-written or non-executable file.
    crate::store::write_atomic_with_mode(&path, HOOK_SCRIPT_CONTENT.as_bytes(), 0o755)?;

    Ok(path)
}

/// Check if hook script exists
#[cfg(test)]
pub fn hook_script_exists() -> bool {
    hook_script_path().exists()
}

/// Whether the installed hook script is this version's.
pub fn hook_script_current() -> bool {
    fs::read(hook_script_path()).is_ok_and(|b| b == HOOK_SCRIPT_CONTENT.as_bytes())
}

/// One entry in an event's hook list.
///
/// Claude Code's settings schema wants an **object** here — `{"type":
/// "command", "command": "..."}` — not the bare command string this used to
/// emit. A bare string is not an error you get told about: `claude`'s own
/// `--help` says settings that fail validation "are silently ignored" in
/// non-interactive mode, so the malformed config cost nothing at startup and
/// simply never fired. That is why the dashboard's working/waiting display
/// looked like a feature nobody had finished rather than a broken one.
fn hook_command(status: &str, event: &str, pane: &str) -> serde_json::Value {
    serde_json::json!({ "type": "command", "command": format!("{}{pane}", hook_command_line(status, event)) })
}

/// The shell command one hook runs: `claude-hook STATUS RANCH EVENT`.
///
/// Shared by Claude's settings and Codex's profile (`crate::harness`), which
/// run the same script: it reads only `TMUX_PANE` and a few JSON fields both
/// CLIs send (`session_id`, `cwd`, `tool_name`).
pub(crate) fn hook_command_line(status: &str, event: &str) -> String {
    // Both paths are interpolated into a string a shell runs, so both are
    // quoted: a home directory with a space in it would otherwise arrive as two
    // arguments and the ranch would be read as a status. `status` and `event`
    // are fixed identifiers from this module and `crate::harness`.
    format!(
        "{} {} {} {}",
        crate::tmux::single_quote(&hook_script_path().to_string_lossy()),
        status,
        crate::tmux::single_quote(&config::yeehaw_dir().to_string_lossy()),
        event,
    )
}

/// Get the Claude settings hooks configuration as JSON.
///
/// Printed by `yeehaw hooks install` for sessions the user starts themselves.
/// Those Yeehaw launches get [`claude_settings_json`].
pub fn get_claude_hooks_config() -> serde_json::Value {
    hooks_config("")
}

/// The config, with `pane` at the end of every command.
fn hooks_config(pane: &str) -> serde_json::Value {
    let hook_command = |status, event| hook_command(status, event, pane);
    serde_json::json!({
        "hooks": {
            // No matcher: every way a session starts (startup, resume, clear,
            // compact) leaves it waiting for a prompt.
            "SessionStart": [{
                "hooks": [hook_command("waiting", "SessionStart")],
            }],
            "UserPromptSubmit": [{
                "hooks": [hook_command("working", "UserPromptSubmit")],
            }],
            // `*` is the match-everything matcher for a tool event: any tool
            // call means the session is doing something.
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [hook_command("working", "PreToolUse")],
            }],
            // The only event that follows an approved permission prompt. The
            // script ignores it unless the session is sitting at "needs", so
            // it costs one `grep` per tool call and writes nothing otherwise.
            "PostToolUse": [{
                "matcher": "*",
                "hooks": [hook_command("working", "PostToolUse")],
            }],
            // Notification takes a matcher keyed on the notification kind.
            // `permission_prompt` is Claude asking to run something, which used
            // to read as "working" because PreToolUse had fired just before.
            // `idle_prompt` means the turn is over and it wants a prompt.
            "Notification": [
                {
                    "matcher": "permission_prompt",
                    "hooks": [hook_command("needs", "Notification")],
                },
                {
                    "matcher": "idle_prompt",
                    "hooks": [hook_command("waiting", "Notification")],
                },
            ],
            // Deliberately no `matcher`. Stop is one of the events that takes
            // none — it fires once, when the turn ends, and there is nothing to
            // discriminate on.
            "Stop": [{
                "hooks": [hook_command("waiting", "Stop")],
            }],
            "SessionEnd": [{
                "hooks": [hook_command("ended", "SessionEnd")],
            }],
        }
    })
}

/// The hooks config as the single argument `claude --settings` takes.
///
/// `--settings` accepts "a settings JSON file or a JSON string", so this goes
/// on the command line inline, the way `--mcp-config` already does. A file
/// would have to be written somewhere, kept alive for the life of the session,
/// and cleaned up after a session that may outlive the process that launched
/// it; the string has none of that and is a few hundred bytes.
///
/// Each command ends with [`PANE_MARK`]. The launch command has the shell put
/// the pane's id there: Claude keeps these settings with a conversation it
/// moves to its daemon, where the environment no longer says which pane it was.
pub fn claude_settings_json() -> String {
    hooks_config(&format!(" {PANE_MARK}")).to_string()
}

/// Where `tmux::compose_claude_command` puts the pane's id.
pub(crate) const PANE_MARK: &str = "@YEEHAW_PANE@";

/// Install the bundled yeehaw-project-setup skill to ~/.yeehaw/skills/
pub fn install_skill() -> anyhow::Result<PathBuf> {
    let skills_dir = config::yeehaw_dir().join("skills");
    if !skills_dir.exists() {
        fs::create_dir_all(&skills_dir)?;
    }

    let path = skills_dir.join("yeehaw-project-setup.skill");
    // Temp-and-rename, not a bare write. `ensure_config_dirs()` calls this only
    // when the file is absent — it is guarded by `skill_installed()`, an
    // existence check — so in practice it runs on a fresh ranch or an explicit
    // `yeehaw skills install`, not on every load. The rename still earns its
    // keep: two processes hitting that first run at once would otherwise have
    // one truncate-in-place while the other's `read_skill_markdown` unzips the
    // same path, handing it a corrupt archive.
    crate::store::write_atomic_bytes(&path, SKILL_BYTES)?;
    Ok(path)
}

/// Check if the skill file exists
pub fn skill_installed() -> bool {
    config::yeehaw_dir().join("skills").join("yeehaw-project-setup.skill").exists()
}

/// Extract and cache the SKILL.md body from the embedded yeehaw-project-setup.skill archive.
///
/// The .skill file is a ZIP archive; we pull `yeehaw-project-setup/SKILL.md` out of it on
/// first call and stash the result in a process-wide cache. Used by the MCP prompt handler
/// to serve the skill content on demand.
pub fn read_skill_markdown() -> anyhow::Result<&'static str> {
    static CACHE: OnceLock<String> = OnceLock::new();
    if let Some(s) = CACHE.get() {
        return Ok(s.as_str());
    }
    let cursor = std::io::Cursor::new(SKILL_BYTES);
    let mut archive = zip::ZipArchive::new(cursor)?;
    let mut file = archive.by_name("yeehaw-project-setup/SKILL.md")?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    // If another thread won the race, prefer their copy — both are identical anyway.
    let _ = CACHE.set(content);
    Ok(CACHE.get().expect("cache populated above").as_str())
}

#[cfg(test)]
mod tests {
    /// A session launched from Yeehaw points its hook config at
    /// `bin/claude-hook`. If the script is not there the hook execs nothing, no
    /// signal is ever written, and every claude window falls back to a relative
    /// timestamp — the working/waiting/idle display looks removed rather than
    /// unconfigured. `ensure_config_dirs` is the only thing every entry point
    /// shares, so it is where the script has to land.
    #[test]
    fn opening_the_config_installs_the_claude_hook_script() {
        crate::testing::with_temp_ranch(|_| {
            assert!(!super::hook_script_exists(), "fixture should start clean");

            crate::config::ensure_config_dirs();

            let path = super::hook_script_path();
            assert!(path.exists(), "a session's hook would exec a missing file");

            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "the hook must be executable to be a hook");
        });
    }

    /// Running sessions call the script by path, so an older one left by a
    /// previous yeehaw is replaced, and the new hook reaches them at once.
    #[test]
    fn an_older_hook_script_is_replaced() {
        crate::testing::with_temp_ranch(|_| {
            crate::config::ensure_config_dirs();
            let path = super::hook_script_path();
            std::fs::write(&path, "#!/bin/bash\n# an older yeehaw's hook\n").unwrap();
            assert!(!super::hook_script_current());

            crate::config::ensure_config_dirs();

            assert!(super::hook_script_current());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), super::HOOK_SCRIPT_CONTENT);
        });
    }

    /// The script is rewritten by whichever process starts first, and a TUI, an
    /// mcp-server and a `yeehaw connect` can all be in here at once. Temp-then-
    /// rename is what keeps a concurrent hook from exec'ing a partial file.
    #[test]
    fn reinstalling_leaves_no_window_where_the_hook_is_unusable() {
        crate::testing::with_temp_ranch(|_| {
            crate::config::ensure_config_dirs();
            let path = super::hook_script_path();
            let first = std::fs::read_to_string(&path).unwrap();

            super::install_hook_script().unwrap();

            assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
            let leftovers: Vec<String> = std::fs::read_dir(crate::config::bin_dir())
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n != super::HOOK_SCRIPT_NAME)
                .collect();
            assert!(leftovers.is_empty(), "temp files left behind: {:?}", leftovers);
        });
    }

    /// Claude Code's settings schema puts **objects** in the inner `hooks`
    /// array — `{"type": "command", "command": "..."}` — not bare command
    /// strings. A bare string is not a schema violation Claude complains
    /// about: `claude -p` "silently ignores" settings that fail validation
    /// (its own `--help` says so), so the hook simply never ran and every
    /// session fell back to a relative timestamp.
    #[test]
    fn every_hook_entry_is_the_command_object_claude_code_parses() {
        crate::testing::with_temp_ranch(|_| {
            let config = super::get_claude_hooks_config();
            let events = config["hooks"].as_object().expect("hooks is an object");
            assert!(!events.is_empty(), "no events configured");

            for (event, entries) in events {
                for entry in entries.as_array().expect("each event holds an array") {
                    let hooks = entry["hooks"]
                        .as_array()
                        .unwrap_or_else(|| panic!("{event}: entry has no hooks array"));
                    assert!(!hooks.is_empty(), "{event}: no hooks");
                    for hook in hooks {
                        assert_eq!(
                            hook["type"].as_str(),
                            Some("command"),
                            "{event}: a hook needs type=command, got {hook}",
                        );
                        assert!(
                            hook["command"].as_str().is_some_and(|c| !c.is_empty()),
                            "{event}: a hook needs a command string, got {hook}",
                        );
                    }
                }
            }
        });
    }

    /// `Stop` is one of the events that takes no matcher at all. These events
    /// are what the dashboard's status and the event log are built on, so if
    /// one were renamed out from under us the status would go quiet without
    /// anything failing.
    #[test]
    fn the_events_are_the_ones_claude_code_emits() {
        crate::testing::with_temp_ranch(|_| {
            let config = super::get_claude_hooks_config();
            let events = config["hooks"].as_object().unwrap();

            let mut names: Vec<&str> = events.keys().map(|k| k.as_str()).collect();
            names.sort_unstable();
            assert_eq!(
                names,
                [
                    "Notification",
                    "PostToolUse",
                    "PreToolUse",
                    "SessionEnd",
                    "SessionStart",
                    "Stop",
                    "UserPromptSubmit",
                ]
            );

            assert_eq!(events["PreToolUse"][0]["matcher"].as_str(), Some("*"));
            assert_eq!(events["PostToolUse"][0]["matcher"].as_str(), Some("*"));
            let matchers: Vec<&str> = events["Notification"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| e["matcher"].as_str())
                .collect();
            assert_eq!(matchers, ["permission_prompt", "idle_prompt"]);
            for event in ["Stop", "SessionStart", "SessionEnd", "UserPromptSubmit"] {
                assert!(events[event][0].get("matcher").is_none(), "{event} takes no matcher");
            }
        });
    }

    /// A permission prompt is the one moment a session is blocked on the
    /// human, and it has to be told apart from an ordinary end of turn.
    #[test]
    fn a_permission_prompt_reports_needs_and_an_idle_prompt_reports_waiting() {
        crate::testing::with_temp_ranch(|_| {
            let config = super::get_claude_hooks_config();
            for entry in config["hooks"]["Notification"].as_array().unwrap() {
                let command = entry["hooks"][0]["command"].as_str().unwrap();
                let status = command.split(' ').nth(1).unwrap();
                match entry["matcher"].as_str().unwrap() {
                    "permission_prompt" => assert_eq!(status, "needs"),
                    "idle_prompt" => assert_eq!(status, "waiting"),
                    other => panic!("unexpected matcher {other}"),
                }
            }
        });
    }

    /// The hook runs in whatever environment the tmux *server* was started
    /// with, which is not the environment that launched the yeehaw process —
    /// so `YEEHAW_HOME` does not reliably survive the trip. The ranch the
    /// dashboard actually reads is therefore written into the command itself,
    /// and both it and the script path are quoted: a home directory with a
    /// space in it would otherwise split into two arguments.
    #[test]
    fn the_command_names_the_ranch_the_dashboard_reads() {
        crate::testing::with_temp_ranch(|ranch| {
            let config = super::get_claude_hooks_config();
            let command = config["hooks"]["Stop"][0]["hooks"][0]["command"]
                .as_str()
                .expect("Stop hook has a command")
                .to_string();

            let expected = format!(
                "{} waiting {} Stop",
                crate::tmux::single_quote(&super::hook_script_path().to_string_lossy()),
                crate::tmux::single_quote(&ranch.dir.path().to_string_lossy()),
            );
            assert_eq!(command, expected);
        });
    }

    /// End of the chain: the script the command names has to actually land a
    /// file where `signals::read_signal` looks for it, with a body
    /// `signals::parse_signal` accepts. A file that exists but does not parse
    /// is the same as no file at all.
    #[test]
    fn running_the_installed_script_writes_a_signal_the_dashboard_can_read() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let ranch_dir = ranch.dir.path().to_string_lossy().to_string();

            let out = std::process::Command::new(super::hook_script_path())
                .args(["working", &ranch_dir])
                // The script falls back to `$HOME/.yeehaw` when it is given no
                // ranch. Pointing HOME at the fixture too means a regression
                // that ignores the argument writes here, not into the
                // developer's real ranch.
                .env("HOME", ranch.dir.path())
                .env_remove("YEEHAW_HOME")
                .env("TMUX_PANE", "%7")
                .output()
                .expect("the installed hook should be runnable");
            assert!(out.status.success(), "hook exited {:?}", out.status);

            let signal = crate::signals::read_signal("%7")
                .expect("the dashboard should be able to read the signal just written");
            assert_eq!(signal.status, crate::signals::SessionStatus::Working);
        });
    }

    fn run_hook(ranch_dir: &std::path::Path, status: &str, event: &str, stdin: &str) {
        use std::io::Write;
        let mut child = std::process::Command::new(super::hook_script_path())
            .args([status, &ranch_dir.to_string_lossy(), event])
            .env("HOME", ranch_dir)
            .env_remove("YEEHAW_HOME")
            .env("TMUX_PANE", "%7")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("the installed hook should be runnable");
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    /// Grok's SessionStart can land after the UserPromptSubmit of a prompt
    /// given on its command line; it must not put a working session back to
    /// waiting. Anywhere else SessionStart means what it says.
    #[test]
    fn groks_late_session_start_leaves_a_working_session_working() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let signal = dir.join("session-signals/_7.json");
            let late_start = |grok: bool| {
                let mut cmd = std::process::Command::new(hook_script_path());
                cmd.args(["waiting", &dir.to_string_lossy(), "SessionStart"]).env("TMUX_PANE", "%7");
                if grok {
                    cmd.env("YEEHAW_GROK", "1");
                } else {
                    cmd.env_remove("YEEHAW_GROK");
                }
                assert!(cmd.stdin(std::process::Stdio::null()).status().unwrap().success());
                std::fs::read_to_string(&signal).unwrap()
            };
            run_hook(dir, "working", "UserPromptSubmit", r#"{"sessionId":"abc-123"}"#);
            assert!(late_start(true).contains("working"));
            run_hook(dir, "working", "UserPromptSubmit", r#"{"session_id":"abc-123"}"#);
            assert!(late_start(false).contains("waiting"));
            // A signal left from long ago is no reason to skip a real start.
            std::fs::write(&signal, "{\"status\":\"working\",\"updated\":1000}\n").unwrap();
            assert!(late_start(true).contains("waiting"));
        });
    }

    /// A hook as Claude's background daemon runs it: no tmux in the
    /// environment, the window's pane in the command, and variables that
    /// belong to whichever session started the daemon.
    fn run_moved_hook(ranch_dir: &std::path::Path, status: &str, event: &str, stdin: &str) {
        run_launched_hook(ranch_dir, status, event, stdin, &[("YEEHAW_COWPOKE", "/another/windows/yeehaw")]);
    }

    fn run_launched_hook(ranch_dir: &std::path::Path, status: &str, event: &str, stdin: &str, env: &[(&str, &str)]) {
        use std::io::Write;
        let mut child = std::process::Command::new(super::hook_script_path())
            .args([status, &ranch_dir.to_string_lossy(), event, "%7"])
            .env("HOME", ranch_dir)
            .env_remove("YEEHAW_HOME")
            .env_remove("TMUX_PANE")
            .env_remove("YEEHAW_COWPOKE")
            .env_remove("YEEHAW_SESSION_MAIL")
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("the installed hook should be runnable");
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn status_of_7() -> Option<crate::signals::SessionStatus> {
        crate::signals::read_signal("%7").map(|s| s.status)
    }

    /// Claude Code can move a conversation into its background daemon. The
    /// move gives it a new session id and drops `TMUX_PANE`, and the window's
    /// status used to stay whatever it was at that moment.
    #[test]
    fn a_moved_conversation_keeps_reporting_for_its_window() {
        crate::testing::with_temp_ranch(|ranch| {
            use crate::signals::SessionStatus::*;
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            run_launched_hook(dir, "waiting", "SessionStart", r#"{"session_id":"a1","source":"startup"}"#, &[("TMUX_PANE", "%7")]);
            run_launched_hook(dir, "working", "PreToolUse", r#"{"session_id":"a1","tool_name":"Bash"}"#, &[("TMUX_PANE", "%7")]);

            run_moved_hook(dir, "waiting", "SessionStart", r#"{"session_id":"b2","source":"fork"}"#);
            assert_eq!(status_of_7(), Some(Working), "moving mid-turn does not end the turn");
            run_moved_hook(dir, "waiting", "Stop", r#"{"session_id":"b2"}"#);
            assert_eq!(status_of_7(), Some(Waiting));
            assert_eq!(event_lines(dir).last().unwrap()["pane"], "%7");

            // `/clear` changes the id again.
            run_moved_hook(dir, "ended", "SessionEnd", r#"{"session_id":"b2","reason":"clear"}"#);
            assert_eq!(status_of_7(), Some(Waiting), "the window is still there");
            run_moved_hook(dir, "waiting", "SessionStart", r#"{"session_id":"c3","source":"clear"}"#);
            run_moved_hook(dir, "working", "UserPromptSubmit", r#"{"session_id":"c3"}"#);
            assert_eq!(status_of_7(), Some(Working));
        });
    }

    /// The daemon also starts a spare session with the same settings, and
    /// more when a new task is typed into its list. None is the window's.
    #[test]
    fn another_conversation_in_the_daemon_does_not_speak_for_the_window() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            run_launched_hook(dir, "waiting", "SessionStart", r#"{"session_id":"a1","source":"startup"}"#, &[("TMUX_PANE", "%7")]);
            run_moved_hook(dir, "waiting", "SessionStart", r#"{"session_id":"b2","source":"fork"}"#);
            run_moved_hook(dir, "working", "UserPromptSubmit", r#"{"session_id":"b2"}"#);

            run_moved_hook(dir, "waiting", "SessionStart", r#"{"session_id":"z9","source":"startup"}"#);
            run_moved_hook(dir, "waiting", "Stop", r#"{"session_id":"z9"}"#);
            run_moved_hook(dir, "ended", "SessionEnd", r#"{"session_id":"z9","reason":"other"}"#);

            assert_eq!(status_of_7(), Some(crate::signals::SessionStatus::Working));
            assert!(event_lines(dir).iter().all(|e| e["session"] != "z9"));
        });
    }

    /// Which binary delivers the cowpoke's mail is read from its own window,
    /// not from the daemon's environment, which may be another window's.
    #[test]
    fn a_moved_conversation_delivers_mail_only_if_its_own_window_is_the_cowpokes() {
        crate::testing::with_temp_ranch(|ranch| {
            use std::os::unix::fs::PermissionsExt;
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let fake = |name: &str| {
                let path = dir.join(name);
                std::fs::write(&path, format!("#!/bin/sh\necho \"$@\" >> '{}.ran'\n", path.display())).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path.to_string_lossy().into_owned()
            };
            let (mine, other) = (fake("mine"), fake("other"));
            let ran = |p: &str| std::path::Path::new(&format!("{p}.ran")).exists();
            std::fs::create_dir_all(dir.join("cowpoke/inbox")).unwrap();
            std::fs::write(dir.join("cowpoke/inbox/1.msg"), "hi").unwrap();
            let moved_stop = || {
                run_moved_hook(dir, "waiting", "SessionStart", r#"{"session_id":"b2","source":"fork"}"#);
                run_launched_hook(dir, "waiting", "Stop", r#"{"session_id":"b2"}"#, &[("YEEHAW_COWPOKE", &other)]);
            };

            // An ordinary window, in a daemon the cowpoke started.
            run_launched_hook(dir, "waiting", "SessionStart", r#"{"session_id":"a1"}"#, &[("TMUX_PANE", "%7")]);
            moved_stop();
            assert!(!ran(&other), "an ordinary session is not the cowpoke");

            // The cowpoke's window, in a daemon someone else started.
            run_launched_hook(dir, "waiting", "SessionStart", r#"{"session_id":"a1"}"#, &[("TMUX_PANE", "%7"), ("YEEHAW_COWPOKE", &mine)]);
            std::fs::remove_file(format!("{mine}.ran")).unwrap();
            moved_stop();
            assert!(ran(&mine) && !ran(&other));
        });
    }

    fn event_lines(ranch_dir: &std::path::Path) -> Vec<serde_json::Value> {
        let dir = ranch_dir.join("events");
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            for line in std::fs::read_to_string(entry.path()).unwrap().lines() {
                out.push(serde_json::from_str(line).unwrap_or_else(|e| panic!("bad line {line}: {e}")));
            }
        }
        out
    }

    /// The event log is what `ranch watch` and the window read. Each line has
    /// to parse on its own, carry the pane and the tool, and never carry the
    /// prompt — the hook's stdin holds it, and the log is not the place for it.
    #[test]
    fn a_hook_appends_one_parseable_line_without_the_prompt() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            run_hook(
                dir,
                "working",
                "UserPromptSubmit",
                r#"{"session_id":"abc-123","cwd":"/tmp/proj","prompt":"my secret plan"}"#,
            );
            run_hook(
                dir,
                "working",
                "PreToolUse",
                r#"{"session_id":"abc-123","cwd":"/tmp/proj","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
            );

            let lines = event_lines(dir);
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert_eq!(lines[0]["event"], "UserPromptSubmit");
            assert_eq!(lines[0]["pane"], "%7");
            assert_eq!(lines[0]["session"], "abc-123");
            assert_eq!(lines[0]["cwd"], "/tmp/proj");
            assert_eq!(lines[1]["tool"], "Bash");
            let raw = std::fs::read_dir(dir.join("events"))
                .unwrap()
                .flatten()
                .map(|e| std::fs::read_to_string(e.path()).unwrap())
                .collect::<String>();
            assert!(!raw.contains("secret"), "the prompt leaked into the log");
            assert!(!raw.contains("\"command\""), "tool input leaked into the log");
        });
    }

    /// PostToolUse fires after every tool call. It only clears a permission
    /// wait; otherwise it must not touch the signal or the log.
    #[test]
    fn post_tool_use_only_counts_after_a_permission_prompt() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();

            run_hook(dir, "working", "PostToolUse", "{}");
            assert!(event_lines(dir).is_empty(), "an ordinary PostToolUse was logged");

            run_hook(dir, "needs", "Notification", "{}");
            assert_eq!(
                crate::signals::read_signal("%7").unwrap().status,
                crate::signals::SessionStatus::Needs,
            );

            run_hook(dir, "working", "PostToolUse", "{}");
            assert_eq!(
                crate::signals::read_signal("%7").unwrap().status,
                crate::signals::SessionStatus::Working,
                "approving the prompt should put the session back to work",
            );
            assert_eq!(event_lines(dir).len(), 2);
        });
    }

    /// Claude writes an AskUserQuestion call to its transcript only once it's
    /// answered, so the hook keeps the open question beside the signal for
    /// the phone, and drops it once it's answered. Other tools leave it be:
    /// a helper's tool calls fire hooks in the same pane while it's open.
    #[test]
    fn an_open_question_is_kept_until_it_is_answered() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let ask = dir.join("session-signals/_7.ask");
            let options: Vec<String> = (0..4)
                .map(|i| format!(r#"{{"label":"Choice {i}","description":"{}"}}"#, "long words ".repeat(120)))
                .collect();
            let input = format!(
                r#"{{"session_id":"s1","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{{"questions":[{{"question":"Which?","header":"Pick","multiSelect":false,"options":[{}]}}]}},"tool_use_id":"toolu_01abc"}}"#,
                options.join(",")
            );
            assert!(input.len() > 4096, "a question longer than the 4KB the other events read");
            run_hook(dir, "working", "PreToolUse", &input);
            let saved = std::fs::read_to_string(&ask).expect("the question is kept");
            assert_eq!(saved, input);
            let log = std::fs::read_dir(dir.join("events")).unwrap().flatten()
                .map(|e| std::fs::read_to_string(e.path()).unwrap()).collect::<String>();
            assert!(!log.contains("Choice"), "the question leaked into the event log");

            run_hook(dir, "working", "PreToolUse", r#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#);
            run_hook(dir, "working", "PostToolUse", r#"{"tool_name":"Bash"}"#);
            assert!(ask.exists(), "another tool call dropped the open question");

            run_hook(dir, "working", "PostToolUse", r#"{"tool_name":"AskUserQuestion","tool_use_id":"toolu_01abc"}"#);
            assert!(!ask.exists(), "the answered question is still on file");

            run_hook(dir, "working", "PreToolUse", &input);
            run_hook(dir, "waiting", "SessionStart", "{}");
            assert!(!ask.exists(), "a restarted session keeps an old question");
        });
    }

    /// Codex runs this same script from its profile (`crate::harness`), with
    /// its own events and its own stdin. Fed the JSON Codex sends, a turn
    /// that stops for approval has to read `needs` until it is approved, and
    /// the log line has to carry Codex's session id like Claude's.
    #[test]
    fn codex_events_drive_the_same_signal() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let base = r#""session_id":"019b-example","transcript_path":"/tmp/rollout.jsonl","cwd":"/tmp/proj","model":"example-model","permission_mode":"default""#;
            let status = |event: &str| {
                crate::harness::CODEX_HOOK_EVENTS
                    .iter()
                    .find(|(e, _)| *e == event)
                    .map(|(_, s)| *s)
                    .unwrap()
            };
            let fire = |event: &str, extra: &str| {
                let stdin = format!(r#"{{{base},"hook_event_name":"{event}"{extra}}}"#);
                run_hook(dir, status(event), event, &stdin);
            };
            let now = || crate::signals::read_signal("%7").map(|s| s.status);

            fire("SessionStart", r#","source":"startup""#);
            assert_eq!(now(), Some(crate::signals::SessionStatus::Waiting));
            fire("UserPromptSubmit", r#","turn_id":"t1","prompt":"my secret plan""#);
            assert_eq!(now(), Some(crate::signals::SessionStatus::Working));
            fire("PermissionRequest", r#","turn_id":"t1","tool_name":"shell""#);
            assert_eq!(now(), Some(crate::signals::SessionStatus::Needs));
            fire("PostToolUse", r#","turn_id":"t1","tool_name":"shell""#);
            assert_eq!(now(), Some(crate::signals::SessionStatus::Working));
            fire("Stop", r#","turn_id":"t1","stop_hook_active":false,"last_assistant_message":"done""#);
            assert_eq!(now(), Some(crate::signals::SessionStatus::Waiting));
            fire("SessionEnd", "");
            assert_eq!(now(), None);

            let lines = event_lines(dir);
            assert!(lines.iter().all(|l| l["session"] == "019b-example"), "{lines:?}");
            let raw = serde_json::to_string(&lines).unwrap();
            assert!(!raw.contains("secret"), "the prompt leaked into the log");
        });
    }

    /// A session that ends takes its signal with it, so the dashboard stops
    /// reporting a status for a pane that no longer runs claude.
    #[test]
    fn session_end_removes_the_signal_and_logs_the_end() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            run_hook(dir, "waiting", "SessionStart", "{}");
            assert!(crate::signals::read_signal("%7").is_some());
            run_hook(dir, "ended", "SessionEnd", "{}");
            assert!(crate::signals::read_signal("%7").is_none());
            let events: Vec<String> = event_lines(dir)
                .iter()
                .map(|l| l["event"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(events, ["SessionStart", "SessionEnd"]);
        });
    }

    /// Sessions launched by an older Yeehaw pass two arguments. They must keep
    /// working exactly as before: a signal, and no log.
    #[test]
    fn a_two_argument_call_still_writes_a_signal_and_no_log() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let out = std::process::Command::new(super::hook_script_path())
                .args(["waiting", &dir.to_string_lossy()])
                .env("HOME", dir)
                .env("TMUX_PANE", "%7")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(out.status.success());
            assert!(crate::signals::read_signal("%7").is_some());
            assert!(!dir.join("events").exists());
        });
    }

    /// Only the cowpoke's own window carries YEEHAW_COWPOKE. When its turn
    /// ends with mail waiting, the hook runs that binary's `cowpoke deliver`
    /// against the same ranch; with no mail, or in any other window, nothing.
    #[test]
    fn the_cowpokes_stop_hook_hands_over_queued_mail() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let marker = dir.join("delivered");
            let fake = dir.join("fake-yeehaw");
            std::fs::write(&fake, format!("#!/bin/sh\necho \"$* $YEEHAW_HOME\" > '{}'\n", marker.display())).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let run = |event: &str, cowpoke: bool| {
                let mut c = std::process::Command::new(super::hook_script_path());
                c.args(["waiting", &dir.to_string_lossy(), event])
                    .env("HOME", dir)
                    .env("TMUX_PANE", "%9")
                    .env_remove("YEEHAW_COWPOKE")
                    .stdin(std::process::Stdio::null());
                if cowpoke {
                    c.env("YEEHAW_COWPOKE", &fake);
                }
                assert!(c.output().unwrap().status.success());
            };
            let wait = || {
                for _ in 0..40 {
                    if marker.exists() {
                        return true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                false
            };

            run("Stop", true);
            assert!(!wait(), "no mail, no delivery");

            let inbox = dir.join("cowpoke/inbox");
            std::fs::create_dir_all(&inbox).unwrap();
            std::fs::write(inbox.join("1-1.msg"), "hi").unwrap();
            run("Stop", false);
            run("UserPromptSubmit", true);
            assert!(!wait(), "only the cowpoke's own Stop or SessionStart delivers");

            run("Stop", true);
            assert!(wait(), "the cowpoke's Stop hook should deliver");
            let _ = std::fs::remove_file(&marker);
            run("Interrupt", true);
            assert!(wait(), "a Codex turn cut short delivers too");
            let got = std::fs::read_to_string(&marker).unwrap();
            assert_eq!(got.trim(), format!("cowpoke deliver --later {}", dir.display()));
        });
    }

    /// Only windows a cowpoke opened carry YEEHAW_SESSION_MAIL. In those, a
    /// turn's end hands over queued mail, or with none tells the cowpoke; a
    /// permission prompt tells it too. Without the variable, nothing runs.
    #[test]
    fn a_cowpoke_opened_session_gets_its_mail_and_reports_back() {
        crate::testing::with_temp_ranch(|ranch| {
            crate::config::ensure_config_dirs();
            let dir = ranch.dir.path();
            let calls = dir.join("calls");
            let fake = dir.join("fake-yeehaw");
            std::fs::write(&fake, format!("#!/bin/sh\necho \"$* $YEEHAW_HOME\" >> '{}'\n", calls.display())).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let run = |status: &str, event: &str, mail: bool| {
                let _ = std::fs::remove_file(&calls);
                let mut c = std::process::Command::new(super::hook_script_path());
                c.args([status, &dir.to_string_lossy(), event])
                    .env("HOME", dir)
                    .env("TMUX_PANE", "%9")
                    .env_remove("YEEHAW_COWPOKE")
                    .env_remove("YEEHAW_SESSION_MAIL")
                    .stdin(std::process::Stdio::null());
                if mail {
                    c.env("YEEHAW_SESSION_MAIL", &fake);
                }
                assert!(c.output().unwrap().status.success());
                std::fs::read_to_string(&calls).unwrap_or_default().trim().to_string()
            };
            let d = dir.display();

            assert_eq!(run("waiting", "Stop", false), "", "an ordinary session runs nothing");
            assert_eq!(run("needs", "Notification", false), "");
            assert_eq!(run("waiting", "Stop", true), format!("session notify --pane %9 --event Stop --later {d}"));
            assert_eq!(run("needs", "Notification", true), format!("session notify --pane %9 --event Permission --later {d}"));
            assert_eq!(
                run("needs", "PermissionRequest", true),
                format!("session notify --pane %9 --event Permission --later {d}"),
                "Codex's approval prompt is a permission prompt too",
            );
            assert_eq!(run("waiting", "Notification", true), "", "an idle reminder is no news");
            assert_eq!(run("working", "UserPromptSubmit", true), "");
            assert_eq!(run("waiting", "SessionStart", true), "", "nothing queued, nothing to hand over");

            let mail = dir.join("session-mail/_9");
            std::fs::create_dir_all(&mail).unwrap();
            std::fs::write(mail.join("1-1.msg"), "run the tests").unwrap();
            assert_eq!(run("waiting", "SessionStart", true), format!("session deliver --pane %9 --later {d}"));
            assert_eq!(run("waiting", "Stop", true), format!("session deliver --pane %9 --later {d}"), "mail first; no notice yet");
            assert_eq!(
                run("waiting", "Interrupt", true),
                format!("session deliver --pane %9 --later {d}"),
                "a Codex turn cut short takes its mail too",
            );
            assert_eq!(run("waiting", "Stop", false), "");
        });
    }

    /// `hooks install` prints the config for the user to paste, then checks
    /// whether it is already there. Reading it back with the wrong shape means
    /// the check reports "not configured" forever and the user pastes a
    /// duplicate every time.
    #[test]
    fn the_installed_check_recognizes_the_config_this_module_prints() {
        crate::testing::with_temp_ranch(|_| {
            let config = super::get_claude_hooks_config();
            assert!(
                super::settings_contain_yeehaw_hooks(&config),
                "the config we tell users to paste is not recognized once pasted",
            );
            assert!(
                !super::settings_contain_yeehaw_hooks(&serde_json::json!({})),
                "empty settings must not count as configured",
            );
        });
    }

    use super::*;

    #[test]
    fn skill_markdown_extracts_from_embedded_archive() {
        let md = read_skill_markdown().expect("should extract SKILL.md from embedded skill");
        assert!(
            md.contains("yeehaw-project-setup"),
            "skill markdown should reference its own name in frontmatter",
        );
        assert!(
            md.contains("# Yeehaw Project Setup"),
            "skill markdown should contain the H1 title",
        );
    }

    #[test]
    fn skill_markdown_is_cached() {
        let a = read_skill_markdown().unwrap();
        let b = read_skill_markdown().unwrap();
        // Same static slice on second call — pointer equality proves the cache hit.
        assert!(std::ptr::eq(a.as_ptr(), b.as_ptr()));
    }
}

/// Check if Claude hooks are already configured in ~/.claude/settings.json
pub fn check_claude_hooks_installed() -> bool {
    let claude_settings = dirs::home_dir()
        .map(|h| h.join(".claude").join("settings.json"))
        .unwrap_or_default();

    if !claude_settings.exists() {
        return false;
    }

    let content = match fs::read_to_string(&claude_settings) {
        Ok(c) => c,
        Err(_) => return false,
    };

    let settings: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return false,
    };

    settings_contain_yeehaw_hooks(&settings)
}

/// Does this settings document already point `PreToolUse` at our hook?
///
/// Reads the `{"type": "command", "command": ...}` form, and still recognizes
/// the bare string this module used to emit. Not for the user's sake — that
/// config never worked — but so someone who pasted it years ago is told their
/// hooks are present and then finds them replaced, rather than being handed a
/// second copy to paste alongside the dead one.
pub(crate) fn settings_contain_yeehaw_hooks(settings: &serde_json::Value) -> bool {
    settings["hooks"]["PreToolUse"]
        .as_array()
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["hooks"].as_array().is_some_and(|hooks| {
                    hooks.iter().any(|hook| {
                        let command = hook["command"].as_str().or_else(|| hook.as_str());
                        // The script's *name*, not "yeehaw": the ranch it lives
                        // under moves with `YEEHAW_HOME`, and matching the
                        // directory would report "not configured" for anyone
                        // who relocated it.
                        command.is_some_and(|s| s.contains(HOOK_SCRIPT_NAME))
                    })
                })
            })
        })
}
