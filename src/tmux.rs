use std::collections::HashSet;
use std::fs;
use std::process::Command;
use anyhow::{Context, Result};

use crate::config;
use crate::types::Barn;

pub const YEEHAW_SESSION: &str = "yeehaw";

/// Prefix every connected-barn session name carries. Emitted by
/// [`barn_session_name`] and matched by [`connected_barn_sessions`] — the two
/// must agree or the connected indicator silently reports nothing.
pub const BARN_SESSION_PREFIX: &str = "yh-barn-";

/// tmux key table a barn session runs in. Must match the table named in the
/// `bind-key -T` line of [`generate_tmux_config`], which cannot interpolate
/// (it is a raw string literal containing `#{...}` tmux formats).
pub const REMOTE_KEY_TABLE: &str = "yeehaw-remote";

/// tmux key table a **viewer** session runs in, on the barn.
///
/// Deliberately a table nothing ever binds into: `generate_tmux_config` names
/// only [`REMOTE_KEY_TABLE`], and a name tmux has never heard of is created
/// empty on first use (`server_client_set_key_table` passes `create = 1`). Empty
/// is the whole point — every key the user types has to reach the remote pane,
/// and the one binding [`REMOTE_KEY_TABLE`] carries would be resolved by the
/// *barn's* server. See [`viewer_script`].
pub const VIEWER_KEY_TABLE: &str = "yeehaw-viewer";

/// `@yeehaw_type` a local window that is a viewer onto a barn's session wears.
///
/// Not one of [`crate::views::session_grid::WINDOW_TYPES`], and that is what
/// keeps the grid from drawing this window as a local cell beside the remote
/// cell for the very session it is showing. See [`open_barn_window`].
pub const VIEWER_WINDOW_TYPE: &str = "barn-view";

#[derive(Debug, Clone, Default)]
pub struct TmuxWindow {
    pub index: u32,
    pub name: String,
    pub active: bool,
    pub pane_id: String,
    pub pane_title: String,
    pub pane_current_command: String,
    pub window_activity: u64,
    pub window_type: String,
    /// Project this window was spawned from (`@yeehaw_project`). Empty if untagged.
    pub project: String,
    /// Barn this window runs on (`@yeehaw_barn`). Empty if untagged.
    pub barn: String,
    /// For a [`VIEWER_WINDOW_TYPE`] window only: **which** window on
    /// [`Self::barn`] it is a view of (`@yeehaw_remote_window`).
    ///
    /// `@yeehaw_barn` alone says a window points at a barn — an `ssh` window
    /// and a shell on the ranch house carry it too — and that is not enough to
    /// recognise the one remote session a viewer is showing. Without this, the
    /// dashboard cannot tell the barn-view of `granary:4` from the barn-view of
    /// `granary:7`, and every remote row of that barn would read as open the
    /// moment any one of them was.
    ///
    /// `None` for every window that is not a viewer, and for viewers opened
    /// before the tag existed — those degrade to "not open here", which greys
    /// a row that is in fact open rather than claiming a window that is not.
    pub remote_window: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionStatus {
    Working,
    Idle,
    Waiting,
    Error,
}

#[derive(Debug, Clone)]
pub struct WindowStatusInfo {
    pub text: String,
    pub status: SessionStatus,
    pub icon: String,
}

pub fn has_tmux() -> bool {
    Command::new("which")
        .arg("tmux")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn is_inside_yeehaw_session() -> bool {
    if std::env::var("TMUX").is_err() {
        return false;
    }
    Command::new("tmux")
        .args(["display-message", "-p", "#{session_name}"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == YEEHAW_SESSION)
        .unwrap_or(false)
}

pub fn yeehaw_session_exists() -> bool {
    Command::new("tmux")
        .args(["has-session", "-t", YEEHAW_SESSION])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn tmux_config_path() -> std::path::PathBuf {
    config::yeehaw_dir().join("tmux.conf")
}

fn generate_tmux_config() -> String {
    r##"# Yeehaw tmux configuration
# Auto-generated - do not edit manually

# Scrollback and mouse support
set -g mouse on
set -g history-limit 50000

# macOS clipboard support
# Enable copying to system clipboard when selecting with mouse
set -g set-clipboard on
bind-key -T copy-mode MouseDragEnd1Pane send-keys -X copy-pipe-and-cancel "pbcopy"
bind-key -T copy-mode-vi MouseDragEnd1Pane send-keys -X copy-pipe-and-cancel "pbcopy"
# Also support keyboard-based copy (Enter key in copy mode)
bind-key -T copy-mode Enter send-keys -X copy-pipe-and-cancel "pbcopy"
bind-key -T copy-mode-vi Enter send-keys -X copy-pipe-and-cancel "pbcopy"
# Use y to yank in vi mode
bind-key -T copy-mode-vi y send-keys -X copy-pipe-and-cancel "pbcopy"

# Yeehaw keybindings
bind-key -n C-y select-window -t :0    # Return to dashboard
bind-key -n C-h previous-window        # Go left one window
bind-key -n C-l next-window            # Go right one window
bind-key -n C-p run-shell 'echo "#{pane_id}" > ~/.yeehaw/vault-trigger' \; select-window -t :0  # Password vault

# Barn connect: inside a barn session the key-table is 'yeehaw-remote', which
# holds exactly one binding, so every root binding is out of the way and all
# other keys reach the remote yeehaw untouched.
#
# The key table does NOT disable the prefix. tmux's
# server_client_is_default_key_table() compares the current table against the
# *session's* key-table option, so with both set to 'yeehaw-remote' it returns
# true and the prefix check still runs — C-b c would create a local window
# inside the barn session. connect_to_barn() therefore also sets
# 'prefix None' on the session, which is what actually delivers full
# pass-through. Both are per-session; neither touches the local ranch.
#
# C-q chosen over C-g (vault generate, vault_view.rs:442), C-o (nvim
# jump-back), C-\ (SIGQUIT), C-^ (nvim alternate file) — all collide with
# something that runs on a barn. C-q is historically XON/XOFF flow control,
# but tmux and every TUI run the tty in raw mode with IXON off.
#
# '=yeehaw', not 'yeehaw': a bare -t target is a prefix pattern (rule 3), so
# with no 'yeehaw' session and a 'yeehaw-scratch' present this would land the
# user in the scratch session instead of the local ranch.
bind-key -T yeehaw-remote C-q switch-client -t =yeehaw

# Status bar styling (Yeehaw brand colors)
set -g status-style "bg=#b8860b,fg=#1a1a1a"
set -g status-left "#[bold] YEEHAW "
set -g status-left-length 20
set -g status-right " C-p: vault  C-y: dashboard "
set -g status-right-length 40

# Window status format
set -g window-status-format " #I:#W "
set -g window-status-current-format "#[bg=#daa520,fg=#1a1a1a,bold] #I:#W "

# Pane border styling
set -g pane-border-style "fg=#b8860b"
set -g pane-active-border-style "fg=#daa520"

# Message styling
set -g message-style "bg=#b8860b,fg=#1a1a1a""##.to_string()
}

/// Regenerate `~/.yeehaw/tmux.conf` and source it into the running tmux server.
///
/// Safe to call repeatedly. Everything in the generated config is a `set -g` or
/// a `bind-key`, both of which are last-write-wins: re-sourcing overwrites the
/// same globals with the same values and rebinds the same keys, so `list-keys
/// -T yeehaw-remote` still reports exactly one `C-q`. Session-local options —
/// the `status off` on the yeehaw session (`setup_status_bar_hooks`) and the red
/// bar plus `key-table`/`prefix` on a barn session (`connect_to_barn`) — are not
/// touched, because a session-local value shadows the global one.
///
/// Returns tmux's own stderr on failure. `connect_to_barn` must not create a
/// barn session unless this succeeded — see [`ensure_remote_key_table`].
fn write_and_source_tmux_config() -> Result<()> {
    let path = tmux_config_path();
    let content = generate_tmux_config();
    fs::write(&path, &content)
        .with_context(|| format!("failed to write {}", path.display()))?;

    let output = Command::new("tmux")
        .args(["source-file", &path.to_string_lossy()])
        .output()
        .context("failed to run tmux source-file")?;
    check_tmux_ok(&output, "source the yeehaw tmux config")
}

/// Best-effort re-source of the generated config, for callers that want the
/// running server brought up to date but must not fail if it cannot be.
///
/// Used at TUI startup so an in-place upgrade picks up new bindings instead of
/// running on whatever the previously installed version bound. Callers that
/// depend on a specific binding existing want [`ensure_remote_key_table`].
pub fn refresh_tmux_config() {
    let _ = write_and_source_tmux_config();
}

/// Guarantee the `yeehaw-remote` key table exists on the running tmux server.
///
/// tmux key tables live in the **server's memory**, not in the config file, and
/// the config is only sourced when the yeehaw session is first created
/// (`create_yeehaw_session`, reached from `main.rs` only when the session does
/// not already exist). Upgrading yeehaw in place therefore leaves a server that
/// has never seen the `bind-key -T yeehaw-remote` line: `list-keys -T
/// yeehaw-remote` reports "table yeehaw-remote doesn't exist" and C-q is dead.
///
/// Because a barn session also sets `prefix None`, a missing table is not a dead
/// key but a session with no way out at all. So this re-sources the config and
/// then *verifies* the table is really there, and every failure is fatal to the
/// caller.
pub fn ensure_remote_key_table() -> Result<()> {
    write_and_source_tmux_config()?;

    // `list-keys -T <table>` exits non-zero for a table that does not exist.
    // Checking is cheap (~1ms, no network) and turns "we hope sourcing worked"
    // into "the escape hatch is bound right now".
    let output = Command::new("tmux")
        .args(["list-keys", "-T", REMOTE_KEY_TABLE])
        .output()
        .context("failed to run tmux list-keys")?;
    check_tmux_ok(
        &output,
        &format!("confirm the '{}' key table exists", REMOTE_KEY_TABLE),
    )
}

/// Turn a finished tmux command into a `Result`, the way
/// [`parse_new_window_index`] does.
///
/// `Command::status()`/`output()` return `Err` only when the process cannot be
/// **spawned**; a tmux that ran and exited 1 is `Ok`. Every call that matters
/// has to look at `status.success()` itself or the failure vanishes.
pub(crate) fn check_tmux_ok(output: &std::process::Output, what: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        anyhow::bail!("tmux failed to {}", what);
    }
    anyhow::bail!("tmux failed to {}: {}", what, stderr)
}

pub fn create_yeehaw_session() -> Result<()> {
    // Write the tmux config
    config::ensure_config_dirs();
    let config_path = tmux_config_path();
    let _ = fs::write(&config_path, generate_tmux_config());

    // Create the session with window 0 named "yeehaw", running yeehaw directly
    let status = Command::new("tmux")
        .args([
            "new-session", "-d",
            "-s", YEEHAW_SESSION,
            "-n", "yeehaw",
            "yeehaw",
        ])
        .status()
        .context("Failed to create tmux session")?;

    if !status.success() {
        anyhow::bail!("tmux new-session failed");
    }

    // Source the config and set up hooks. Best-effort here: the session already
    // exists at this point, and a ranch with unstyled keybindings is better than
    // a startup that bails. `connect_to_barn` re-sources and *does* check, so the
    // one binding that must exist before it can strand a user always does.
    let _ = write_and_source_tmux_config();
    setup_status_bar_hooks();
    Ok(())
}

/// The footer's rule, as one tmux command: the dashboard (window 0) wears no
/// status bar and every other window wears one.
const STATUS_CHECK: &str =
    "if-shell -F \"#{==:#{window_index},0}\" \"set status off\" \"set status on\"";

/// [`STATUS_CHECK`] as `after-new-window` has to phrase it.
///
/// A creation hook's target is the window that was just **created**, not the one
/// on screen: measured on a throwaway server, `new-window -d` fires
/// `after-new-window` with `#{window_index}` set to the new window while the
/// client is still on window 0. Reusing [`STATUS_CHECK`] here would therefore
/// raise the footer over the dashboard every time a background window opened,
/// and every claude and worm window passes `-d`.
///
/// So the question asked is "is the window that just opened the one now on
/// screen, and is it not the dashboard?" — `#{window_active}`, which the window
/// list format already leans on, rather than `#{active_window_index}`, which is
/// a much newer format.
///
/// One branch, no `else`: a `-d` window fails the guard, and an `else` would
/// then turn the footer *off* under a user sitting on window 5. Leaving the
/// option alone is the correct answer for a window the user cannot see.
const NEW_WINDOW_STATUS_CHECK: &str =
    "if-shell -F \"#{&&:#{window_active},#{!=:#{window_index},0}}\" \"set status on\"";

/// Every hook that re-asks the footer's question, and the command it runs.
///
/// `after-new-window` is in here because auto-selection is not a
/// `select-window`: tmux selects the window `new-window` made without running
/// the command that `after-select-window` hooks, so a viewer window
/// ([`open_barn_window`], the one caller that deliberately omits `-d`) opened
/// with the dashboard's `status off` still in force and kept it until the user
/// happened to press C-h. Hooking creation fixes that for any future caller too,
/// rather than leaving every no-`-d` `new-window` owing a `switch_to_window`.
pub(crate) fn status_bar_hooks() -> Vec<(&'static str, &'static str)> {
    vec![
        ("after-select-window", STATUS_CHECK),
        ("after-new-window", NEW_WINDOW_STATUS_CHECK),
        ("window-unlinked", STATUS_CHECK),
        ("pane-focus-in", STATUS_CHECK),
        ("client-attached", STATUS_CHECK),
    ]
}

fn setup_status_bar_hooks() {
    // Start with status off
    let _ = Command::new("tmux")
        .args(["set", "-t", YEEHAW_SESSION, "status", "off"])
        .output();

    for (hook, command) in status_bar_hooks() {
        let _ = Command::new("tmux")
            .args(["set-hook", "-t", YEEHAW_SESSION, hook, command])
            .output();
    }
}

pub fn attach_to_yeehaw() {
    let _ = Command::new("tmux")
        .args(["attach-session", "-t", YEEHAW_SESSION])
        .status();
    std::process::exit(0);
}

pub fn ensure_correct_status_bar() {
    if let Ok(output) = Command::new("tmux")
        .args(["display-message", "-p", "#{window_index}"])
        .output()
    {
        let idx = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if idx == "0" {
            let _ = Command::new("tmux")
                .args(["set", "-t", YEEHAW_SESSION, "status", "off"])
                .output();
        } else {
            let _ = Command::new("tmux")
                .args(["set", "-t", YEEHAW_SESSION, "status", "on"])
                .output();
        }
    }
}

/// The `list-windows -F` format both the local grid and the remote frame
/// protocol use. `crate::remote_grid` embeds this verbatim in the script it runs
/// on the barn so both sides share [`parse_window_line`]; one extra field here
/// shifts every remote field silently, which
/// `remote_grid::tests::the_remote_window_format_is_byte_identical_to_the_local_one`
/// catches.
pub(crate) const WINDOW_LIST_FORMAT: &str = "#{window_index}\t#{window_name}\t#{window_active}\t#{pane_id}\t#{pane_title}\t#{pane_current_command}\t#{window_activity}\t#{@yeehaw_type}\t#{@yeehaw_project}\t#{@yeehaw_barn}\t#{@yeehaw_remote_window}";

/// The window option [`TmuxWindow::remote_window`] is read from.
///
/// Appended to the **end** of [`WINDOW_LIST_FORMAT`], which is the only place a
/// field may be added: every existing field keeps its position, so a barn
/// running the frame script cannot shift one tag into another's slot.
pub(crate) const REMOTE_WINDOW_OPTION: &str = "@yeehaw_remote_window";

/// Parse one `list-windows -F WINDOW_LIST_FORMAT` line.
///
/// Trailing user-option fields are empty strings when the option is unset, so
/// windows created before tagging existed degrade to empty tags rather than
/// failing to parse.
/// Shared with `crate::remote_grid`, which parses the same format coming back
/// over ssh. Returning `None` for a line that is not in the format is what keeps
/// a barn's login banner out of the window list.
pub(crate) fn parse_window_line(line: &str) -> Option<TmuxWindow> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 7 {
        return None;
    }
    Some(TmuxWindow {
        index: parts[0].parse().unwrap_or(0),
        name: parts[1].to_string(),
        active: parts[2] == "1",
        pane_id: parts[3].to_string(),
        pane_title: parts.get(4).unwrap_or(&"").to_string(),
        pane_current_command: parts.get(5).unwrap_or(&"").to_string(),
        window_activity: parts.get(6).and_then(|s| s.parse().ok()).unwrap_or(0),
        window_type: parts.get(7).unwrap_or(&"").to_string(),
        project: parts.get(8).unwrap_or(&"").to_string(),
        barn: parts.get(9).unwrap_or(&"").to_string(),
        // Unset, empty, or anything that is not a number is `None`: a viewer
        // opened before the tag existed must read as "not open here", never as
        // a claim on window 0.
        remote_window: parts.get(10).and_then(|s| s.trim().parse().ok()),
    })
}

pub fn list_yeehaw_windows() -> Vec<TmuxWindow> {
    let output = Command::new("tmux")
        .args([
            "list-windows", "-t", YEEHAW_SESSION,
            "-F", WINDOW_LIST_FORMAT,
        ])
        .output();

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return vec![],
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .filter(|l| !l.is_empty())
        .filter_map(parse_window_line)
        .collect()
}

/// Sentinel printed between panes when capturing several in one tmux call.
/// Uses control characters that cannot appear in rendered pane output.
const CAPTURE_SENTINEL: &str = "\u{1}\u{2}YHGRID\u{2}\u{1}";

/// Split the concatenated stdout of a batched capture back into per-pane screens.
fn split_captures(raw: &str, count: usize) -> Vec<Vec<String>> {
    let mut panes: Vec<Vec<String>> = raw
        .split(CAPTURE_SENTINEL)
        .map(|chunk| {
            chunk
                .trim_matches('\n')
                .lines()
                .map(|l| l.to_string())
                .collect()
        })
        .collect();
    // A pane that produced no output still owes us a slot.
    panes.resize(count, Vec::new());
    panes.truncate(count);
    panes
}

/// Capture the visible screen of several panes in a single tmux invocation.
///
/// Read-only: this does not attach a client, so it cannot resize or otherwise
/// disturb the panes being watched. One process spawn regardless of pane count.
/// Returns one entry per requested pane, in order.
pub fn capture_panes(pane_ids: &[String]) -> Vec<Vec<String>> {
    if pane_ids.is_empty() {
        return vec![];
    }

    let mut args: Vec<String> = Vec::with_capacity(pane_ids.len() * 8);
    for (i, pane) in pane_ids.iter().enumerate() {
        if i > 0 {
            args.push(";".to_string());
            args.push("display-message".to_string());
            args.push("-p".to_string());
            args.push(CAPTURE_SENTINEL.to_string());
            args.push(";".to_string());
        }
        // -e keeps SGR colour. capture-pane emits a rendered screen, so SGR is
        // the only escape class present; the grid decodes it before truncating.
        args.push("capture-pane".to_string());
        args.push("-p".to_string());
        args.push("-e".to_string());
        args.push("-t".to_string());
        args.push(pane.clone());
    }

    let output = match Command::new("tmux").args(&args).output() {
        Ok(o) if o.status.success() => o,
        _ => return vec![Vec::new(); pane_ids.len()],
    };

    split_captures(&String::from_utf8_lossy(&output.stdout), pane_ids.len())
}

pub fn switch_to_window(window_index: u32) {
    let target = format!("{}:{}", YEEHAW_SESSION, window_index);
    let _ = Command::new("tmux")
        .args(["select-window", "-t", &target])
        .output();
}

pub fn detach_from_session() {
    let _ = Command::new("tmux")
        .args(["detach-client"])
        .output();
}

pub fn kill_yeehaw_session() {
    // Exact target. A bare "yeehaw" falls through to tmux's rule-3 prefix match
    // if the session is already gone, which would kill a user session named
    // "yeehaw-anything" instead. Safe today only because rule 2 (exact) is tried
    // first and the session normally exists — not a guarantee worth relying on.
    let _ = Command::new("tmux")
        .args(["kill-session", "-t", &exact_target(YEEHAW_SESSION)])
        .output();
}

pub fn restart_yeehaw() {
    let target = format!("{}:0", YEEHAW_SESSION);
    let _ = Command::new("tmux")
        .args(["respawn-window", "-k", "-t", &target, "yeehaw"])
        .output();
}

pub fn create_shell_window(working_dir: &str, window_name: &str) -> Result<u32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
    let shell_cmd = format!("{} -l", shell);

    // `-P -F '#{window_index}'` returns the new window's index directly. A
    // separate `display-message` read races the client's active window.
    let output = Command::new("tmux")
        .args([
            "new-window", "-a",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            "-c", working_dir,
            &shell_cmd,
        ])
        .output()
        .context("Failed to create shell window")?;

    let idx = parse_new_window_index(&output, "shell")?;

    set_window_type(idx, "shell");
    Ok(idx)
}

/// Read the index `new-window -P -F '#{window_index}'` printed.
///
/// Never falls back to 0. Window 0 is the yeehaw dashboard, so a failed
/// `new-window` that silently produced 0 would make the caller retag and jump
/// to the dashboard as though the requested window had opened.
pub(crate) fn parse_new_window_index(output: &std::process::Output, kind: &str) -> Result<u32> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        if stderr.is_empty() {
            anyhow::bail!("tmux new-window failed for {} window", kind);
        }
        anyhow::bail!("tmux new-window failed for {} window: {}", kind, stderr);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.trim().parse::<u32>().map_err(|_| {
        anyhow::anyhow!(
            "tmux did not report a window index for {} window (got {:?})",
            kind,
            stdout.trim()
        )
    })
}

pub fn create_ssh_window(window_name: &str, barn: &Barn, remote_path: &str) -> Result<u32> {
    let remote_cmd = format!("cd {} && exec $SHELL -l", shell_escape(remote_path));

    // tmux runs this string through a shell, so every argv element is quoted
    // exactly once by `shell_escape`, which quotes unconditionally. A barn whose
    // host, user, or identity file contains `;`, `|`, `&`, or a newline is
    // therefore inert here — those values come from MCP callers, k8s node
    // addresses, and terraform state, none of which are trusted input.
    let mut parts = vec!["ssh".to_string()];
    parts.extend(crate::ssh::ssh_args(barn, crate::ssh::Opts { tty: true, ..Default::default() })?);
    parts.push(remote_cmd);
    let ssh_cmd = parts.iter().map(|p| shell_escape(p)).collect::<Vec<_>>().join(" ");

    crate::ssh::ensure_control_dir();

    let output = Command::new("tmux")
        .args([
            "new-window", "-a",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            &ssh_cmd,
        ])
        .output()
        .context("Failed to create ssh window")?;

    let idx = parse_new_window_index(&output, "ssh")?;

    set_window_type(idx, "ssh");
    Ok(idx)
}

/// The `claude` invocation every Yeehaw-launched session starts from, before
/// each caller appends its own tail (`-p <prompt>`, `--system-prompt <ctx>`).
///
/// Every claude window has to go through here. `--settings` is what tells
/// Claude Code to run the status hook, and a window launched without it reports
/// nothing: `signals::read_signal` finds no file, and the dashboard falls back
/// to a relative timestamp for the life of the session.
fn claude_base_command() -> String {
    compose_claude_command(
        &build_mcp_config(),
        &build_allowed_tools(),
        &crate::hooks::claude_settings_json(),
    )
}

/// Split from [`claude_base_command`] so the quoting can be tested against a
/// real shell without `build_mcp_config` going out to `which yeehaw` first.
fn compose_claude_command(mcp_config: &str, allowed_tools: &str, settings: &str) -> String {
    format!(
        "claude --mcp-config {} --allowedTools {} --settings {}",
        shell_escape(mcp_config),
        shell_escape(allowed_tools),
        // `single_quote`, not `shell_escape`: the settings blob is JSON, not a
        // path, so the leading-`~` expansion `shell_escape` performs has no
        // business anywhere near it.
        single_quote(settings),
    )
}

pub fn create_claude_window(working_dir: &str, window_name: &str) -> Result<u32> {
    let claude_cmd = claude_base_command();

    let output = Command::new("tmux")
        .args([
            "new-window", "-a", "-d",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            "-c", working_dir,
            &claude_cmd,
        ])
        .output()
        .context("Failed to create claude window")?;

    let idx = parse_new_window_index(&output, "claude")?;

    set_window_type(idx, "claude");
    Ok(idx)
}

pub fn create_claude_window_with_context(
    working_dir: &str,
    window_name: &str,
    context: &str,
) -> Result<u32> {
    let claude_cmd = if context.is_empty() {
        claude_base_command()
    } else {
        format!(
            "{} --system-prompt {}",
            claude_base_command(),
            shell_escape(context),
        )
    };

    let output = Command::new("tmux")
        .args([
            "new-window", "-a", "-d",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            "-c", working_dir,
            &claude_cmd,
        ])
        .output()
        .context("Failed to create claude window")?;

    let idx = parse_new_window_index(&output, "claude")?;

    set_window_type(idx, "claude");
    Ok(idx)
}

pub fn create_worm_window(
    window_name: &str,
    command: &str,
    working_dir: &str,
) -> Result<u32> {
    let expanded = if working_dir.starts_with("~/") {
        if let Some(home) = dirs::home_dir() {
            home.join(&working_dir[2..]).to_string_lossy().to_string()
        } else {
            working_dir.to_string()
        }
    } else {
        working_dir.to_string()
    };

    let output = Command::new("tmux")
        .args([
            "new-window", "-a", "-d",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            "-c", &expanded,
            command,
        ])
        .output()
        .context("Failed to create worm window")?;

    let idx = parse_new_window_index(&output, "worm")?;

    set_window_type(idx, "worm");
    Ok(idx)
}

pub fn create_claude_worm_window(
    window_name: &str,
    prompt: &str,
    working_dir: &str,
) -> Result<u32> {
    let claude_cmd = format!(
        "{} -p {}",
        claude_base_command(),
        shell_escape(prompt),
    );

    let output = Command::new("tmux")
        .args([
            "new-window", "-a", "-d",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", window_name,
            "-c", working_dir,
            &claude_cmd,
        ])
        .output()
        .context("Failed to create claude worm window")?;

    let idx = parse_new_window_index(&output, "claude worm")?;

    set_window_type(idx, "worm");
    Ok(idx)
}

pub fn kill_window(window_index: u32) {
    let target = format!("{}:{}", YEEHAW_SESSION, window_index);
    let _ = Command::new("tmux")
        .args(["kill-window", "-t", &target])
        .output();
}

pub fn update_status_bar(project_name: Option<&str>) {
    let left = match project_name {
        Some(name) => format!("#[bold] YEEHAW | {} ", name),
        None => "#[bold] YEEHAW ".to_string(),
    };

    let _ = Command::new("tmux")
        .args(["set", "-t", YEEHAW_SESSION, "status-left", &left])
        .output();
}

fn set_window_type(window_index: u32, window_type: &str) {
    set_window_option(window_index, "@yeehaw_type", window_type);
}

/// The `@yeehaw_barn` value for a window whose work points at `barn`.
///
/// `None` — which is what [`config::resolve_livestock_barn`] answers for a
/// livestock on this machine — tags `local`. That spelling is deliberately
/// *not* the machine's real barn name after adoption: it is the tag that stays
/// the same on both sides of the migration, so windows opened before it keep
/// matching the ones opened after and the grid does not split one machine's
/// sessions in two.
pub(crate) fn window_barn_tag(barn: Option<&str>) -> &str {
    barn.filter(|b| !b.is_empty()).unwrap_or(config::LOCAL_BARN_NAME)
}

/// Tag a window with the project and barn it belongs to, so the session grid can
/// filter by scope without resorting to window-name prefix matching.
///
/// Pass an empty barn to default to the local barn.
pub fn set_window_scope(window_index: u32, project: &str, barn: Option<&str>) {
    if !project.is_empty() {
        set_window_option(window_index, "@yeehaw_project", project);
    }
    set_window_option(window_index, "@yeehaw_barn", window_barn_tag(barn));
}

fn set_window_option(window_index: u32, option: &str, value: &str) {
    let target = format!("{}:{}", YEEHAW_SESSION, window_index);
    let _ = Command::new("tmux")
        .args(["set-option", "-w", "-t", &target, option, value])
        .output();
}

/// All MCP tool names for auto-approval in Claude sessions
pub const YEEHAW_MCP_TOOLS: &[&str] = &[
    // Project management
    "mcp__yeehaw__list_projects",
    "mcp__yeehaw__get_project",
    "mcp__yeehaw__create_project",
    "mcp__yeehaw__update_project",
    "mcp__yeehaw__delete_project",
    // Livestock management
    "mcp__yeehaw__add_livestock",
    "mcp__yeehaw__remove_livestock",
    "mcp__yeehaw__read_livestock_logs",
    "mcp__yeehaw__read_livestock_env",
    // Barn management
    "mcp__yeehaw__list_barns",
    "mcp__yeehaw__get_barn",
    "mcp__yeehaw__create_barn",
    "mcp__yeehaw__update_barn",
    "mcp__yeehaw__delete_barn",
    // Critter management
    "mcp__yeehaw__add_critter",
    "mcp__yeehaw__remove_critter",
    "mcp__yeehaw__read_critter_logs",
    "mcp__yeehaw__discover_critters",
    // Wiki management
    "mcp__yeehaw__get_wiki",
    "mcp__yeehaw__get_wiki_section",
    "mcp__yeehaw__add_wiki_section",
    "mcp__yeehaw__update_wiki_section",
    "mcp__yeehaw__delete_wiki_section",
    // Herd management
    "mcp__yeehaw__list_herds",
    "mcp__yeehaw__get_herd",
    "mcp__yeehaw__create_herd",
    "mcp__yeehaw__delete_herd",
    "mcp__yeehaw__add_livestock_to_herd",
    "mcp__yeehaw__remove_livestock_from_herd",
    "mcp__yeehaw__add_critter_to_herd",
    "mcp__yeehaw__remove_critter_from_herd",
    // Worm management
    "mcp__yeehaw__list_worms",
    "mcp__yeehaw__get_worm",
    "mcp__yeehaw__create_worm",
    "mcp__yeehaw__update_worm",
    "mcp__yeehaw__delete_worm",
    "mcp__yeehaw__toggle_worm",
    "mcp__yeehaw__list_worm_runs",
    "mcp__yeehaw__read_worm_run_log",
    "mcp__yeehaw__run_worm_now",
    // RanchHand management
    "mcp__yeehaw__list_ranchhands",
    "mcp__yeehaw__get_ranchhand",
    "mcp__yeehaw__create_ranchhand",
    "mcp__yeehaw__delete_ranchhand",
    "mcp__yeehaw__discover_ranchhand_resources",
    "mcp__yeehaw__select_ranchhand_herds",
    "mcp__yeehaw__sync_ranchhand",
    "mcp__yeehaw__assign_ranchhand_resource_to_herd",
    "mcp__yeehaw__get_kubectl_contexts",
    "mcp__yeehaw__list_terraform_state_files",
];

fn mcp_server_path() -> String {
    // Prefer `which yeehaw` to find the installed binary.
    // Avoids baking in a cargo target/ path (unsigned dev builds trigger
    // syspolicyd loops on macOS).
    if let Ok(output) = Command::new("which").arg("yeehaw").output() {
        if output.status.success() {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !path.is_empty() {
                return path;
            }
        }
    }
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "yeehaw".to_string())
}

/// Path to *this* running yeehaw binary, for spawning a child that must be the
/// same build as the parent.
///
/// Deliberately the opposite preference to [`mcp_server_path`], and the two must
/// not be merged. `mcp_server_path` prefers `which yeehaw` because its result is
/// baked into an MCP config that Claude re-spawns for the life of a session, and
/// on macOS a `target/debug` path there means an unsigned binary that sends
/// syspolicyd into a re-verification loop on every spawn.
///
/// Here the child is `yeehaw connect <barn>`, a subcommand that only exists in
/// builds new enough to have it. Resolving through PATH means a dev build spawns
/// whatever release happens to be installed — an older `~/.local/bin/yeehaw`
/// does not know `connect`, falls through to launching the TUI, and the barn
/// session shows a second local dashboard instead of the remote ranch. Same
/// build as the parent is the only answer that is always right.
fn current_exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "yeehaw".to_string())
}

fn build_mcp_config() -> String {
    let server_path = mcp_server_path();
    serde_json::json!({
        "mcpServers": {
            "yeehaw": {
                "command": server_path,
                "args": ["mcp-server"]
            }
        }
    }).to_string()
}

fn build_allowed_tools() -> String {
    YEEHAW_MCP_TOOLS.join(",")
}

/// tmux session **name** for a connected barn. Use with `new-session -s`.
///
/// For any `-t` target use [`barn_session_target`] instead — a bare target is a
/// prefix pattern to tmux, not a name.
///
/// Barn names are free-form and currently include spaces and capitals
/// (`cabana pi`, `BIG BOX`), so the readable part is reduced to `[a-z0-9-]`.
/// That reduction is lossy and many-to-one — `cabana pi` and `cabana-pi` share a
/// slug — so an FNV-1a hash of the *original* name is always appended. Two barns
/// therefore never share a session, which would otherwise mean connecting to one
/// and landing on the other's host.
pub fn barn_session_name(barn_name: &str) -> String {
    let mut slug = String::with_capacity(barn_name.len());
    for c in barn_name.chars() {
        let c = if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' };
        if c == '-' && slug.ends_with('-') {
            continue;
        }
        slug.push(c);
    }
    let slug = slug.trim_matches('-');

    // FNV-1a over the original name, so names differing only in separators,
    // case, or non-ASCII characters still get distinct sessions.
    let h: u32 = barn_name
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));

    // `x` keeps the name well-formed when the slug is empty (a name that is
    // entirely punctuation or non-ASCII).
    let base = if slug.is_empty() { "x" } else { slug };
    format!("{}{}-{:08x}", BARN_SESSION_PREFIX, base, h)
}

/// tmux **target** for a connected barn's session, for every `-t` use.
///
/// The `=` prefix forces exact matching. Without it tmux falls through to rule 3
/// of target resolution — "the start of a session name" — so `-t yh-barn-granary`
/// resolves to `yh-barn-granary-2` when the former does not exist. That turns
/// connect into a wrong-host attach and disconnect into a wrong-session kill.
pub fn barn_session_target(barn_name: &str) -> String {
    exact_target(&barn_session_name(barn_name))
}

/// Turn a session **name** into an exact `-t` target.
///
/// Same `=` rule as [`barn_session_target`], for the case where the name is
/// already known — a name read back out of `list-sessions`, which cannot be fed
/// to `barn_session_target` because that hashes a *barn* name and the session
/// name is not invertible back into one.
pub fn exact_target(session_name: &str) -> String {
    format!("={}", session_name)
}

/// Filter a list of tmux session names down to connected barn sessions.
pub fn connected_barn_sessions(names: &[String]) -> HashSet<String> {
    names
        .iter()
        .filter(|n| n.starts_with(BARN_SESSION_PREFIX))
        .cloned()
        .collect()
}

/// Every live local tmux session name. Local call, ~1ms, no network.
pub fn list_session_names() -> Vec<String> {
    Command::new("tmux")
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Connect to a barn: spawn the session if needed, style it, and switch to it.
/// Idempotent — calling twice yields one session and an instant switch.
///
/// Every `-t` below is [`barn_session_target`] (or `target` plus a `:` for the
/// option calls, whose `-t` is a target-pane), never the bare `session`. A bare
/// target is a prefix pattern to tmux, so `-t yh-barn-granary` attaches to (or
/// kills) `yh-barn-granary-2` — a different production host.
pub fn connect_to_barn(barn: &Barn) -> Result<()> {
    let session = barn_session_name(&barn.name); // bare: for `new-session -s`
    let target = barn_session_target(&barn.name); // '='-prefixed: for every `-t`

    // Before anything can strand a user: the `yeehaw-remote` table holds the only
    // key that leaves a barn session, it lives in the tmux server's memory rather
    // than on disk, and the config that defines it is otherwise sourced only when
    // the yeehaw session is first created. Upgrading in place leaves a server
    // without it. Fatal, and first — a barn session sets `prefix None`, so
    // entering one with no table bound is a session with no way out.
    ensure_remote_key_table()?;

    let exists = Command::new("tmux")
        .args(["has-session", "-t", &target])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !exists {
        // `current_exe_path`, not `mcp_server_path`: the child must be this same
        // build. `which yeehaw` can resolve to an installed release with no
        // `connect` subcommand, which falls through to launching the TUI.
        let exe = current_exe_path();

        // `single_quote`, not `shell_escape`: a barn *name* is an argument, not a
        // path, so a name of `~` or `~/thing` must stay those literal bytes rather
        // than expanding to the home directory and connecting to some other barn.
        let runner = format!("{} connect {}", shell_escape(&exe), single_quote(&barn.name));

        // `.output()`, not `.status()`. `status()` returns Err only when tmux
        // cannot be *spawned*; a tmux that ran and exited 1 is Ok, so the old code
        // fell through a failed new-session, fell through a failed switch-client,
        // and returned Ok(()) — the caller set no error and `c` was a silent
        // no-op. Same shape as `parse_new_window_index`.
        let output = Command::new("tmux")
            .args(["new-session", "-d", "-s", &session, &runner])
            .output()
            .context("failed to run tmux new-session")?;
        check_tmux_ok(&output, "create the barn session")?;

        // `set-option -t` takes a *target-pane*, not a target-session, so the
        // session has to be an explicit `session:` component — `-t =yh-barn-x`
        // errors with "no such session: =yh-barn-x" and every option below would
        // be dropped, leaving the session in the root key table with no C-q home.
        // The trailing colon means "current window of that session". The `=` still
        // forces exact matching in this form (verified on tmux 3.6a:
        // `-t =yh-barn-granary:` errors rather than resolving to yh-barn-granary-2,
        // while bare `-t yh-barn-granary` hits it).
        let opt_target = format!("{}:", target);

        for opt in barn_session_options(barn) {
            let result = Command::new("tmux")
                .args(["set", "-t", &opt_target, opt.name, &opt.value])
                .output()
                .with_context(|| format!("failed to run tmux set {}", opt.name))
                .and_then(|o| check_tmux_ok(&o, &format!("set {} on the barn session", opt.name)));

            if let Err(e) = result {
                if !opt.required {
                    // Cosmetics. A missing red bar is a worse-looking session, not
                    // an unsafe one, and is not worth refusing the connection over.
                    continue;
                }
                // The session is unsafe to enter and, worse, would be *reused* on
                // the next `c` — `has-session` would succeed, this whole block
                // would be skipped, and switch-client would drop the user into a
                // session with no key table and possibly no prefix. Tear it down
                // so the next attempt builds it again from scratch.
                disconnect_barn(&barn.name);
                // Flattened with `{:#}` rather than `.context()`: the caller
                // renders this with Display, which shows only the outermost layer
                // of a context chain — and the layer worth reading is tmux's own
                // stderr underneath.
                anyhow::bail!(
                    "refusing to connect to '{}' — the barn session could not be isolated: {:#}",
                    barn.name,
                    e
                );
            }
        }
    }

    let output = Command::new("tmux")
        .args(["switch-client", "-t", &target])
        .output()
        .context("failed to run tmux switch-client")?;
    check_tmux_ok(&output, "switch to the barn session")
}

/// A single `set -t` applied to a freshly created barn session.
pub(crate) struct BarnSessionOption {
    pub name: &'static str,
    pub value: String,
    /// Whether failing to apply this makes the session unsafe to enter.
    pub required: bool,
}

/// Every session option a barn session needs, in the order they must be applied.
///
/// Split into two classes:
///
/// - **Required** — `key-table` and `prefix`. Together they are the entire
///   isolation contract: `key-table` moves the session off `root` so the local
///   C-y/C-h/C-l/C-p do not eat the remote yeehaw's own navigation, and `prefix
///   None` stops C-b from acting on the *local* server (C-b c creating a local
///   window, C-b d detaching the client, C-b & killing the barn session). A
///   session missing either is not a cosmetic problem, it is a session that lies
///   about where the user's keystrokes are going.
/// - **Best-effort** — the red status bar and its lengths. If they fail the
///   session still behaves correctly; it just looks like the local ranch.
///
/// Order matters as much as the classification. `key-table` is applied *before*
/// `prefix`, so that a failure at any point never leaves a session where the
/// prefix has been removed but C-q is not yet bound — that ordering is the
/// difference between a degraded session and a locked one.
pub(crate) fn barn_session_options(barn: &Barn) -> Vec<BarnSessionOption> {
    let who = format!(
        " {}@{} ",
        barn.user.as_deref().unwrap_or("root"),
        barn.host.as_deref().unwrap_or("?")
    );

    let required = |name, value: &str| BarnSessionOption {
        name,
        value: value.to_string(),
        required: true,
    };
    let cosmetic = |name, value: String| BarnSessionOption {
        name,
        value,
        required: false,
    };

    vec![
        required("key-table", REMOTE_KEY_TABLE),
        // A custom key-table does NOT disable the prefix, whatever nested-tmux
        // folklore says. tmux's server_client_is_default_key_table() compares the
        // client's current table against the *session's* key-table option, so with
        // both set to `yeehaw-remote` it returns true and the prefix check runs
        // anyway. Verified on tmux 3.6a: inside a barn session with only
        // `key-table` set, C-b c creates a local window and C-b & kills the barn
        // session. `prefix None` is what actually delivers the pass-through the
        // design promises, and it is per-session — the local ranch keeps C-b.
        required("prefix", "None"),
        cosmetic("detach-on-destroy", "off".into()),
        cosmetic("status", "on".into()),
        cosmetic("status-style", "bg=#8b1a1a,fg=#f0f0f0,bold".into()),
        cosmetic("status-left", format!(" REMOTE {} ", barn.name)),
        cosmetic("status-left-length", "40".into()),
        cosmetic("status-right", format!("{}· C-q: local ranch ", who)),
        cosmetic("status-right-length", "60".into()),
    ]
}

/// The script a viewer runs **on the barn**: build a session grouped with the
/// barn's `yeehaw`, make it inert, point it at `window_index`, and attach.
///
/// Grouped (`new-session -t`), never `attach-session -t =yeehaw`. A plain attach
/// makes the viewer and whoever is already sitting on the barn two clients of
/// one session, which has exactly one current window: every window the viewer
/// moved to would drag the barn's own view along with it, and vice versa. A
/// group shares the *windows* and keeps the current window per session —
/// measured on tmux 3.6a: selecting window 2 in the group member left the source
/// session on window 1.
///
/// `=yeehaw`, for the reason [`crate::remote_grid::select_window_target`] spells
/// out: a bare `-t` target is a prefix pattern, so on a barn with no `yeehaw`
/// session and a `yeehaw-scratch` present it would silently group onto the
/// scratch session.
///
/// **The three isolation options are what make the inner tmux inert**, and all
/// three are per-session, so a user attached to the barn's own `yeehaw` sees
/// none of them:
///
/// - `key-table` is the table the barn's client looks every key up in. What the
///   *local* server binds — C-b, and the `-n` C-y/C-h/C-l/C-p — is consumed on
///   this machine and never leaves it, which is why the local rotation still
///   works inside a viewer window; everything else travels. On the barn the
///   default table is `root`, and `root` is not empty there: a barn runs a
///   yeehaw ranch too, so its own generated config has bound those same keys
///   into it, and tmux's mouse bindings live there as well. An empty table is
///   what makes a viewer a *view* — nothing is interpreted, everything is
///   delivered to the pane. The table named is [`VIEWER_KEY_TABLE`], which
///   nothing binds into: **not** [`REMOTE_KEY_TABLE`], whose single binding is
///   `C-q switch-client -t =yeehaw` and which is resolved by whichever server
///   the client is on — here the barn, so C-q would mean *that barn's* ranch
///   session, not the home the user pressed it for.
/// - `prefix None`, because a key table does not disable the prefix:
///   `server_client_is_default_key_table()` compares the client's current table
///   with the *session's* `key-table` option and returns true when they match,
///   so C-b would go on acting — on the barn, against the session being viewed.
/// - `status off`, or the barn's status bar stacks under the local ranch's
///   inside one window.
///
/// `destroy-unattached on` rides the **attach**, as a second command in the same
/// tmux command list, and that ordering is not a style choice: measured on tmux
/// 3.6a, setting it on a session with no client collects the session
/// immediately, and the attach that followed failed with "can't find session".
/// Set after the client is in place, it collects the viewer the moment the local
/// window closes, so a barn does not accumulate one session per jump.
///
/// A session that is created and then abandoned — an option that failed, a
/// window that vanished between the frame and the keypress — cannot be collected
/// that way, because nothing ever attached to it. Hence the explicit
/// `kill-session` on the failure path, the same discipline `connect_to_barn`
/// applies to a barn session it could not isolate.
///
/// The viewer's own `select-window` is what lands the jump. A grouped session
/// does **not** inherit the source session's current window — measured: with the
/// barn's `yeehaw` on window 1, a fresh group member came up on window 0, the
/// dashboard.
///
/// `$$` is the remote shell's pid, so two viewers onto one barn cannot collide
/// on a session name. The script holds no single quote, so
/// [`viewer_remote_command`] nests it with no escaping beyond the wrapper.
fn viewer_script(window_index: u32) -> String {
    format!(
        "V=yh-view-$$; \
         tmux new-session -d -t {group} -s \"$V\" || exit 1; \
         {{ tmux set-option -t \"=$V:\" key-table {table} \
         && tmux set-option -t \"=$V:\" prefix None \
         && tmux set-option -t \"=$V:\" status off \
         && tmux select-window -t \"=$V:{index}\"; }} \
         || {{ tmux kill-session -t \"=$V\"; exit 1; }}; \
         exec tmux attach-session -t \"=$V\" \\; \
         set-option -t \"=$V:\" destroy-unattached on",
        group = exact_target(YEEHAW_SESSION),
        table = VIEWER_KEY_TABLE,
        index = window_index,
    )
}

/// [`viewer_script`] as the single argv element to hand `ssh`.
///
/// `bash -lc`, matching [`crate::ssh`]'s probe, [`crate::connect`]'s attach and
/// [`crate::remote_grid::frame_command`]. sshd hands a remote command to a
/// non-login, non-interactive shell whose PATH has neither Homebrew nor
/// `~/.local/bin`, so `tmux` is simply absent on exactly the barns whose cells
/// are streaming happily — bug B of the barn-connect work.
fn viewer_remote_command(window_index: u32) -> String {
    format!("bash -lc {}", single_quote(&viewer_script(window_index)))
}

/// The local shell command a viewer window runs: one `ssh`, one remote script.
///
/// Built as a string rather than a `Command` because tmux runs a window's
/// command through a shell. Every argv element is quoted exactly once by
/// `shell_escape`, which quotes unconditionally, so a barn whose host, user or
/// identity file holds `;`, `|`, `&` or a newline is inert here — those values
/// arrive from MCP callers, k8s node addresses and terraform state.
///
/// `tty`, because a viewer renders. **Not** `batch`, unlike
/// [`crate::remote_grid`]'s one-shot select: that one runs behind a full-screen
/// TUI where a passphrase prompt is invisible and unanswerable, while this runs
/// in a window of its own where the user can see it and type the answer —
/// the same reasoning as [`crate::connect`]'s attach.
fn viewer_window_command(barn: &Barn, window_index: u32) -> Result<String> {
    let mut parts = vec!["ssh".to_string()];
    parts.extend(crate::ssh::ssh_args(barn, crate::ssh::Opts { tty: true, ..Default::default() })?);
    parts.push(viewer_remote_command(window_index));
    Ok(parts.iter().map(|p| shell_escape(p)).collect::<Vec<_>>().join(" "))
}

/// Open a **local** window onto window `window_index` of the barn's ranch.
///
/// This is what a number key on a barn's cell does. The user stays in the local
/// yeehaw session, so C-h/C-l/C-y keep meaning the local rotation and the remote
/// session sits in it beside local work — where [`connect_to_barn`] instead
/// hands the whole terminal to a sibling session running the barn's own TUI, and
/// every key from then on belongs to the remote.
///
/// Tagged [`VIEWER_WINDOW_TYPE`], not `ssh`, and scoped to the barn. Without the
/// tag the grid would draw this window as a local cell showing the very session
/// it already draws as that barn's remote cell — the same work, twice, under two
/// numbers. [`VIEWER_WINDOW_TYPE`] is not one of
/// [`crate::views::session_grid::WINDOW_TYPES`], so the grid's type filter
/// leaves it out.
///
/// No `-d`: the window is the thing the user just asked for, so it opens
/// selected. Failure returns before anything is tagged — a window that opened
/// but could not be identified is worse than no window.
///
/// Auto-selection is not a `select-window`, so the footer is raised by the
/// `after-new-window` hook rather than by anything here — see
/// [`status_bar_hooks`]. This was the one caller the missing hook showed up in:
/// every other one either passes `-d` or follows itself with a
/// `switch_to_window`.
pub fn open_barn_window(barn: &Barn, window_index: u32) -> Result<()> {
    let cmd = viewer_window_command(barn, window_index)?;
    let name = format!("{}-{}", barn.name, window_index);

    crate::ssh::ensure_control_dir();

    let output = Command::new("tmux")
        .args([
            "new-window", "-a",
            "-P", "-F", "#{window_index}",
            "-t", YEEHAW_SESSION,
            "-n", &name,
            &cmd,
        ])
        .output()
        .context("failed to run tmux new-window")?;

    let idx = parse_new_window_index(&output, "barn view")?;

    for (option, value) in viewer_window_tags(&barn.name, window_index) {
        set_window_option(idx, option, &value);
    }
    Ok(())
}

/// Every window option a viewer window is tagged with.
///
/// One list rather than three calls at the open site, because the tags and the
/// thing that reads them back ([`views_remote_window`]) have to agree exactly,
/// and a test can hold both ends of that at once — where the `set-option` calls
/// themselves cannot be run in a test at all without touching the tmux session
/// the developer is sitting in.
pub(crate) fn viewer_window_tags(barn: &str, window_index: u32) -> Vec<(&'static str, String)> {
    vec![
        ("@yeehaw_type", VIEWER_WINDOW_TYPE.to_string()),
        ("@yeehaw_barn", window_barn_tag(Some(barn)).to_string()),
        (REMOTE_WINDOW_OPTION, window_index.to_string()),
    ]
}

/// Is this local window a viewer onto window `window_index` of `barn`?
///
/// All three parts are asked. The type alone would match a viewer onto a
/// different barn; the barn alone would match an `ssh` window or a shell; and
/// the pair without the index would mark every one of a barn's rows open as
/// soon as any one of them was.
pub fn views_remote_window(window: &TmuxWindow, barn: &str, window_index: u32) -> bool {
    window.window_type == VIEWER_WINDOW_TYPE
        && window.barn == barn
        && window.remote_window == Some(window_index)
}

/// Is this local window a view onto some barn's session rather than work of its
/// own?
pub fn is_barn_view(window: &TmuxWindow) -> bool {
    window.window_type == VIEWER_WINDOW_TYPE
}

/// Tear down a barn's local session. The remote ranch is unaffected.
pub fn disconnect_barn(barn_name: &str) {
    let target = barn_session_target(barn_name);
    let _ = Command::new("tmux")
        .args(["kill-session", "-t", &target])
        .output();
}

/// Tear down every local barn session. Remote ranches are unaffected — only the
/// local windows onto them close.
///
/// Called before [`kill_yeehaw_session`] on quit: barn sessions are siblings of
/// the yeehaw session, not children of it, so killing yeehaw alone leaves every
/// `yh-barn-*` running with no dashboard left to reach it from.
///
/// `connected_barn_sessions` yields names exactly as `list-sessions` prints
/// them, bare, so each one is put through [`exact_target`] before it reaches
/// `-t`. A bare target is a prefix pattern to tmux, and quitting is not the
/// moment to have `-t yh-barn-granary` also take out `yh-barn-granary-2`.
pub fn kill_all_barn_sessions() {
    for name in connected_barn_sessions(&list_session_names()) {
        let target = exact_target(&name);
        let _ = Command::new("tmux")
            .args(["kill-session", "-t", &target])
            .output();
    }
}

/// Wrap `s` in single quotes so a POSIX shell reproduces it byte for byte.
///
/// Unconditional by design. There is no "does it look dangerous" character
/// class to keep in sync — inside single quotes every byte is literal, so `;`
/// `|` `&` `>` `<` `(` `)` `*` `?` `[` `]` `#` `!` `$`, backticks, backslashes,
/// and newlines are all inert. Embedded single quotes are closed, escaped, and
/// reopened (`'\''`), which is the only sequence single quotes cannot contain.
///
/// A leading `~/` (or a bare `~`) is the one deliberate exception: `cd '~/app'`
/// would target a literal directory named `~`. The tilde is emitted as
/// `"$HOME"` — double-quoted, so it stays one word even when the home path
/// contains spaces — and the remainder is single-quoted as usual:
/// `~/sites/my app` becomes `"$HOME"'/sites/my app'`. Only a *leading* tilde is
/// treated this way, matching what the shell itself does; `a~b` stays literal.
///
/// The `$HOME` that results expands in whichever shell finally runs the string.
/// For a remote path the caller re-escapes the whole command before handing it
/// to tmux, so the `$HOME` is protected locally and expands on the remote host.
pub fn shell_escape(s: &str) -> String {
    if s == "~" {
        return "\"$HOME\"".to_string();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return format!("\"$HOME\"{}", single_quote(&format!("/{}", rest)));
    }
    single_quote(s)
}

/// `shell_escape` without the leading-tilde exception.
///
/// Use this for values that are *not* paths — a grep pattern, a systemd unit
/// name — where a leading `~/` must stay the two literal bytes the caller wrote
/// rather than expanding to the home directory.
pub(crate) fn single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn format_relative_time(timestamp: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let diff = now.saturating_sub(timestamp);

    if diff < 60 { return "now".to_string(); }
    if diff < 3600 { return format!("{}m", diff / 60); }
    if diff < 86400 { return format!("{}h", diff / 3600); }
    format!("{}d", diff / 86400)
}

fn is_claude_working(pane_title: &str) -> bool {
    let spinner_chars = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏', '⠂', '⠐', '⠈'];
    spinner_chars.iter().any(|&c| pane_title.starts_with(c))
}

pub fn get_window_status(window: &TmuxWindow) -> WindowStatusInfo {
    let is_claude = window.window_type == "claude";
    let relative_time = format_relative_time(window.window_activity);

    // Claude sessions - check signals first
    if is_claude {
        // Try reading signal file for more accurate status
        if let Some(signal) = crate::signals::read_signal(&window.pane_id) {
            let icon = crate::signals::get_status_icon(&signal.status).to_string();
            let status = match signal.status {
                crate::signals::SessionStatus::Working => SessionStatus::Working,
                crate::signals::SessionStatus::Waiting => SessionStatus::Waiting,
                crate::signals::SessionStatus::Idle => SessionStatus::Idle,
                crate::signals::SessionStatus::Error => SessionStatus::Error,
            };
            let text = if !window.pane_title.is_empty() {
                window.pane_title.clone()
            } else {
                match signal.status {
                    crate::signals::SessionStatus::Working => "working".to_string(),
                    crate::signals::SessionStatus::Waiting => "waiting for input".to_string(),
                    crate::signals::SessionStatus::Idle => "idle".to_string(),
                    crate::signals::SessionStatus::Error => "error".to_string(),
                }
            };
            return WindowStatusInfo { text, status, icon };
        }

        // Fallback to heuristic-based detection
        if !window.pane_title.is_empty() {
            if is_claude_working(&window.pane_title) {
                return WindowStatusInfo {
                    text: window.pane_title.clone(),
                    status: SessionStatus::Working,
                    icon: "◐".to_string(),
                };
            }
            let text = if relative_time != "now" && relative_time != "1m" {
                format!("{} ({})", window.pane_title, relative_time)
            } else {
                window.pane_title.clone()
            };
            return WindowStatusInfo {
                text,
                status: SessionStatus::Idle,
                icon: "○".to_string(),
            };
        }
        let text = if relative_time == "now" {
            "active".to_string()
        } else {
            format!("idle {}", relative_time)
        };
        return WindowStatusInfo {
            text: format!("○ {}", text),
            status: SessionStatus::Idle,
            icon: "○".to_string(),
        };
    }

    // Worm sessions
    if window.window_type == "worm" {
        let cmd = &window.pane_current_command;
        if cmd.is_empty() || cmd == "sleep" {
            return WindowStatusInfo {
                text: "completed".to_string(),
                status: SessionStatus::Idle,
                icon: "○".to_string(),
            };
        }
        return WindowStatusInfo {
            text: "running".to_string(),
            status: SessionStatus::Working,
            icon: "◐".to_string(),
        };
    }

    // Dead pane
    if window.pane_current_command.is_empty() {
        return WindowStatusInfo {
            text: "✖ disconnected".to_string(),
            status: SessionStatus::Error,
            icon: "✖".to_string(),
        };
    }

    // Shell with running command
    let cmd = &window.pane_current_command;
    let idle_shells = ["zsh", "bash", "sh", "fish"];
    if !idle_shells.contains(&cmd.as_str()) {
        return WindowStatusInfo {
            text: cmd.clone(),
            status: SessionStatus::Working,
            icon: "◐".to_string(),
        };
    }

    // At shell prompt
    let text = if relative_time == "now" {
        "ready".to_string()
    } else {
        format!("idle {}", relative_time)
    };
    WindowStatusInfo {
        text: format!("○ {}", text),
        status: SessionStatus::Idle,
        icon: "○".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(fields: &[&str]) -> String {
        fields.join("\t")
    }

    fn livestock_on(barn: Option<&str>) -> crate::types::Livestock {
        crate::types::Livestock {
            name: "web".into(),
            path: "/tmp/web".into(),
            barn: barn.map(str::to_string),
            repo: None,
            branch: None,
            log_path: None,
            env_path: None,
            source: None,
            k8s_metadata: None,
            trails: vec![],
        }
    }

    /// The tag the session grid filters on. `local` is the spelling that is
    /// stable across adoption: a window opened before `adopt_this_machine` ran
    /// and one opened after must carry the same tag, or the grid splits one
    /// machine's sessions across two cells and a `local` filter loses half of
    /// them. Tagging with the machine's real name instead would also silently
    /// orphan every window already open when the migration ran.
    #[test]
    fn a_window_for_a_livestock_here_is_tagged_local_on_both_sides_of_adoption() {
        let _ranch = crate::testing::temp_ranch();

        fn tag(ls: &crate::types::Livestock) -> String {
            window_barn_tag(config::resolve_livestock_barn(ls)).to_string()
        }

        assert_eq!(tag(&livestock_on(None)), "local");
        assert_eq!(tag(&livestock_on(Some("local"))), "local");
        assert_eq!(tag(&livestock_on(Some("pi"))), "pi");

        crate::migrate::adopt_this_machine("imac").unwrap();

        assert_eq!(
            tag(&livestock_on(Some("imac"))),
            "local",
            "adoption must not retag this machine's windows"
        );
        assert_eq!(tag(&livestock_on(None)), "local");
        assert_eq!(tag(&livestock_on(Some("pi"))), "pi");
    }

    #[test]
    fn parses_a_fully_tagged_window() {
        let w = parse_window_line(&line(&[
            "4", "Granary Pages-claude", "1", "%18", "* building", "node", "1700",
            "claude", "Granary Pages", "local",
        ]))
        .expect("should parse");

        assert_eq!(w.index, 4);
        assert_eq!(w.name, "Granary Pages-claude");
        assert!(w.active);
        assert_eq!(w.pane_id, "%18");
        assert_eq!(w.window_type, "claude");
        assert_eq!(w.project, "Granary Pages");
        assert_eq!(w.barn, "local");
    }

    // === which remote window a viewer is showing ============================
    //
    // `@yeehaw_barn` says a window *points at* a barn — an `ssh` window and a
    // shell on the ranch house carry it too. Recognising the one remote session
    // a viewer is showing needs the window index as well, or the dashboard
    // cannot tell a view of `granary:4` from a view of `granary:7`.

    /// The tag has to be the **last** field. Every other position is already
    /// spoken for on both sides of `crate::remote_grid`'s wire, and inserting
    /// anywhere else shifts a barn's tags into the wrong slots silently.
    #[test]
    fn the_remote_window_tag_is_asked_for_last_so_no_field_shifts() {
        assert!(
            WINDOW_LIST_FORMAT.ends_with(&format!("#{{{}}}", REMOTE_WINDOW_OPTION)),
            "{WINDOW_LIST_FORMAT}"
        );
        assert_eq!(
            WINDOW_LIST_FORMAT.matches(REMOTE_WINDOW_OPTION).count(),
            1,
            "asked for twice is a shifted field somewhere"
        );
    }

    #[test]
    fn a_viewer_window_line_says_which_remote_window_it_shows() {
        let w = parse_window_line(&line(&[
            "9", "granary-4", "0", "%21", "", "ssh", "1700", VIEWER_WINDOW_TYPE, "", "granary", "4",
        ]))
        .expect("should parse");

        assert_eq!(w.remote_window, Some(4));
        assert_eq!(w.barn, "granary");
        assert!(is_barn_view(&w));
    }

    /// Everything that is not a viewer, and every viewer opened before the tag
    /// existed. Absent must read as "not open here" rather than as window 0.
    #[test]
    fn a_window_with_no_remote_tag_claims_no_remote_window() {
        let w = parse_window_line(&line(&[
            "2", "api-claude", "0", "%3", "", "node", "1700", "claude", "api", "local",
        ]))
        .expect("should parse");

        assert_eq!(w.remote_window, None);
        assert!(!is_barn_view(&w));
    }

    // === the footer's hooks ================================================
    //
    // Asserted against the generated command strings, not a running server:
    // `set-hook -t yeehaw` would rewrite the hooks of the session the developer
    // is sitting in. The behaviour of the two strings below was measured on a
    // throwaway server (`tmux -L … -f /dev/null`) once; what a test can keep
    // honest from here is which hooks exist and what they say.

    /// The footer vanished in a barn-view window. `open_barn_window` uses
    /// `new-window` *without* `-d`, so tmux auto-selects the new window and no
    /// `select-window` command ever runs — `after-select-window` never fires and
    /// the `status off` carried over from the dashboard stays on screen until
    /// C-h/C-l happens to fire it. Hooking the creation itself is what makes
    /// that true of *every* window rather than of the call sites that happen to
    /// follow themselves with a `switch_to_window`.
    #[test]
    fn a_window_that_opens_selected_gets_the_footer_check_without_a_select() {
        let hooks: Vec<&str> = status_bar_hooks().iter().map(|(h, _)| *h).collect();

        assert!(
            hooks.contains(&"after-new-window"),
            "a window that opens selected never re-asks the footer's question: {hooks:?}"
        );
        // The four that were always there stay there: creation is an extra
        // trigger, not a replacement for the ones that catch every other way a
        // client's window can change.
        for had in ["after-select-window", "window-unlinked", "pane-focus-in", "client-attached"] {
            assert!(hooks.contains(&had), "{had} was dropped: {hooks:?}");
        }
    }

    /// `after-new-window`'s hook target is the window that was just **created**,
    /// not the one on screen. Measured: `new-window -d` fires the hook with
    /// `#{window_index}` set to the new window while `#{active_window_index}` is
    /// still 0. So this hook cannot reuse [`STATUS_CHECK`] — every background
    /// claude and worm window (`create_claude_window`, `create_worm_window` and
    /// friends all pass `-d`) would raise the footer over the dashboard.
    #[test]
    fn a_background_window_does_not_raise_the_footer_over_the_dashboard() {
        let check = status_bar_hooks()
            .into_iter()
            .find(|(hook, _)| *hook == "after-new-window")
            .map(|(_, command)| command)
            .expect("after-new-window must be hooked");

        assert!(
            check.contains("#{window_active}"),
            "the creation hook asks about the new window, not the visible one: {check}"
        );
        assert_ne!(check, STATUS_CHECK, "the creation hook reused the select check");
        // One branch only. An `else` here would fire on a `-d` window and turn
        // the footer *off* under a user sitting on window 5.
        assert!(
            !check.contains("set status off"),
            "a window created behind the user's back can switch the footer off: {check}"
        );
    }

    /// The write side and the read side, held together. Tagging a window and
    /// then listing it has to come back out as the same claim — the one thing a
    /// test can check without running tmux.
    #[test]
    fn a_viewer_tagged_by_the_open_path_is_recognised_by_the_read_path() {
        let tags = viewer_window_tags("granary", 4);
        let value = |k: &str| {
            tags.iter().find(|(o, _)| *o == k).map(|(_, v)| v.clone())
        };

        // Exactly what `list-windows` would print back for a window carrying
        // those options, in WINDOW_LIST_FORMAT order.
        let w = parse_window_line(&line(&[
            "9",
            "granary-4",
            "0",
            "%21",
            "",
            "ssh",
            "1700",
            &value("@yeehaw_type").unwrap_or_default(),
            "",
            &value("@yeehaw_barn").unwrap_or_default(),
            &value(REMOTE_WINDOW_OPTION).unwrap_or_default(),
        ]))
        .expect("should parse");

        assert!(views_remote_window(&w, "granary", 4), "{w:?}");
    }

    /// The whole point of carrying the index: a barn's other rows must not read
    /// as open because one of them is.
    #[test]
    fn a_viewer_onto_one_window_is_not_a_viewer_onto_its_neighbours() {
        let w = parse_window_line(&line(&[
            "9", "granary-4", "0", "%21", "", "ssh", "1700", VIEWER_WINDOW_TYPE, "", "granary", "4",
        ]))
        .expect("should parse");

        assert!(views_remote_window(&w, "granary", 4));
        assert!(!views_remote_window(&w, "granary", 7), "one viewer opened the whole barn");
        assert!(!views_remote_window(&w, "slate-mac", 4), "the barn was not checked");
    }

    /// An `ssh` window into a barn is tagged with that barn and is *not* a view
    /// of any of its sessions.
    #[test]
    fn an_ssh_window_into_a_barn_is_not_a_view_of_one_of_its_sessions() {
        let w = parse_window_line(&line(&[
            "3", "barn-granary", "0", "%8", "", "ssh", "1700", "ssh", "", "granary", "4",
        ]))
        .expect("should parse");

        assert!(!views_remote_window(&w, "granary", 4), "an ssh window read as a viewer");
    }

    #[test]
    fn untagged_window_degrades_to_empty_tags_rather_than_failing() {
        // Windows created before scope tagging existed emit empty trailing fields.
        let w = parse_window_line(&line(&[
            "2", "old-window", "0", "%3", "title", "bash", "1700", "", "", "",
        ]))
        .expect("should still parse");

        assert_eq!(w.window_type, "");
        assert_eq!(w.project, "");
        assert_eq!(w.barn, "");
    }

    #[test]
    fn tolerates_lines_truncated_before_the_optional_tag_fields() {
        let w = parse_window_line(&line(&[
            "2", "old-window", "0", "%3", "title", "bash", "1700",
        ]))
        .expect("seven fields is enough");

        assert_eq!(w.index, 2);
        assert_eq!(w.window_type, "");
        assert_eq!(w.project, "");
    }

    #[test]
    fn rejects_lines_missing_required_fields() {
        assert!(parse_window_line("4\tname\t1").is_none());
        assert!(parse_window_line("").is_none());
    }

    #[test]
    fn splits_a_batched_capture_into_one_screen_per_pane() {
        let raw = format!(
            "pane one line a\npane one line b\n{s}\npane two only line\n{s}\npane three",
            s = CAPTURE_SENTINEL
        );
        let panes = split_captures(&raw, 3);

        assert_eq!(panes.len(), 3);
        assert_eq!(panes[0], vec!["pane one line a", "pane one line b"]);
        assert_eq!(panes[1], vec!["pane two only line"]);
        assert_eq!(panes[2], vec!["pane three"]);
    }

    #[test]
    fn split_captures_preserves_slots_for_panes_that_produced_nothing() {
        let raw = format!("{s}\nonly the middle pane spoke\n{s}", s = CAPTURE_SENTINEL);
        let panes = split_captures(&raw, 3);

        assert_eq!(panes.len(), 3);
        assert!(panes[0].is_empty());
        assert_eq!(panes[1], vec!["only the middle pane spoke"]);
        assert!(panes[2].is_empty());
    }

    #[test]
    fn split_captures_always_returns_exactly_the_requested_count() {
        assert_eq!(split_captures("", 4).len(), 4);
        assert_eq!(split_captures("just one pane", 1).len(), 1);
    }

    #[test]
    fn sentinel_never_leaks_into_captured_output() {
        let raw = format!("alpha\n{s}\nbeta", s = CAPTURE_SENTINEL);
        for pane in split_captures(&raw, 2) {
            for l in pane {
                assert!(!l.contains(CAPTURE_SENTINEL), "sentinel leaked: {l:?}");
            }
        }
    }

    #[test]
    fn barn_session_name_slugifies_spaces_and_case() {
        assert!(barn_session_name("cabana pi").starts_with("yh-barn-cabana-pi-"));
        assert!(barn_session_name("BIG BOX").starts_with("yh-barn-big-box-"));
    }

    #[test]
    fn barn_session_name_strips_every_character_tmux_treats_specially() {
        // ':' and '.' are target separators; '$', '%', '@' are ID sigils; '=' forces
        // exact match; '*', '?', '[' are glob metacharacters honored by rule 4.
        for name in ["prod:web.1", "a/b\\c", "$a%b@c=d", "x*y?z[0]"] {
            let s = barn_session_name(name);
            let body = s.strip_prefix("yh-barn-").expect("prefix");
            assert!(
                body.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{name} produced {s}, which leaves a character tmux would interpret"
            );
        }
    }

    #[test]
    fn barn_session_name_collapses_and_trims_separators() {
        assert!(barn_session_name("  green   pro  ").starts_with("yh-barn-green-pro-"));
        assert!(barn_session_name("--x--").starts_with("yh-barn-x-"));
    }

    #[test]
    fn barn_session_name_distinguishes_names_that_slugify_identically() {
        // These four reduce to the same slug. Without the hash suffix they would be
        // one session, so connecting to one would land you on another's host.
        let names = ["cabana pi", "cabana-pi", "cabana_pi", "Cabana Pi"];
        let mut seen = std::collections::HashSet::new();
        for n in names {
            assert!(seen.insert(barn_session_name(n)), "{n} collided with an earlier name");
        }
    }

    #[test]
    fn barn_session_name_distinguishes_names_that_slugify_to_nothing() {
        assert_ne!(barn_session_name("!!!"), barn_session_name("???"));
        assert_ne!(barn_session_name("!!!"), barn_session_name(""));
    }

    #[test]
    fn barn_session_name_is_stable_across_releases() {
        // Pins the hash. Changing it orphans every live yh-barn-* session: has-session
        // misses, a duplicate spawns, and the old one leaks until Q.
        assert_eq!(barn_session_name("granary"), "yh-barn-granary-df511ffd");
        assert_eq!(barn_session_name(""), "yh-barn-x-811c9dc5");
    }

    #[test]
    fn no_barn_session_name_is_a_prefix_of_another() {
        // tmux rule 3 resolves a bare target by prefix, so a prefix relationship
        // between two names is a wrong-host connect. The '=' target form is the real
        // defense; this asserts the names are well-shaped independently of it.
        let names = ["granary", "granary-2", "cabana pi", "BIG BOX", "grove-prod",
                     "grove", "juniper-demo", "juniper", "a", ""];
        let sessions: Vec<String> = names.iter().map(|n| barn_session_name(n)).collect();
        for (i, a) in sessions.iter().enumerate() {
            for (j, b) in sessions.iter().enumerate() {
                if i != j {
                    assert!(!b.starts_with(a.as_str()), "{a} is a prefix of {b}");
                }
            }
        }
    }

    #[test]
    fn barn_session_target_forces_exact_matching() {
        // Without the '=', 'tmux kill-session -t yh-barn-granary' kills yh-barn-granary-2.
        let t = barn_session_target("granary");
        assert!(t.starts_with('='));
        assert_eq!(&t[1..], barn_session_name("granary"));
    }

    #[test]
    fn exact_target_prefixes_a_session_name_read_back_from_tmux() {
        // The quit path only has session names, never barn names — the hash in
        // barn_session_name is one-way, so barn_session_target cannot be reached
        // from here. Every such name still has to become an exact target before
        // it is handed to kill-session.
        for name in connected_barn_sessions(&[
            barn_session_name("granary"),
            barn_session_name("granary-2"),
        ]) {
            let t = exact_target(&name);
            assert!(t.starts_with('='), "{t} would prefix-match a sibling session");
            assert_eq!(&t[1..], name);
        }
    }

    #[test]
    fn exact_target_and_barn_session_target_agree() {
        assert_eq!(
            barn_session_target("cabana pi"),
            exact_target(&barn_session_name("cabana pi"))
        );
    }

    #[test]
    fn identifies_connected_barn_sessions_from_a_session_list() {
        let names = ["yeehaw", "yh-barn-granary", "yh-barn-cabana-pi", "other"];
        let connected = connected_barn_sessions(&names.map(String::from));

        assert!(connected.contains("yh-barn-granary"));
        assert!(connected.contains("yh-barn-cabana-pi"));
        assert!(!connected.contains("yeehaw"));
        assert!(!connected.contains("other"));
    }

    #[test]
    fn connected_set_membership_is_exact_not_prefix() {
        // NOTE: this asserts a property of the in-memory HashSet only. It does NOT
        // protect the live tmux path — `tmux -t <bare name>` prefix-matches
        // regardless of what this set contains. That defense is barn_session_target()'s
        // '=' prefix, asserted in Task 1 and used by every -t call site below.
        let names = [barn_session_name("granary-2")];
        let connected = connected_barn_sessions(&names);

        assert!(connected.contains(&barn_session_name("granary-2")));
        assert!(!connected.contains(&barn_session_name("granary")));
    }

    // === barn session isolation =========================================

    fn test_barn(name: &str) -> Barn {
        Barn {
            name: name.into(),
            host: Some("203.0.113.10".into()),
            user: Some("forge".into()),
            port: Some(2222),
            identity_file: None,
            critters: vec![],
            ..Default::default()
        }
    }

    fn option_named<'a>(opts: &'a [BarnSessionOption], name: &str) -> &'a BarnSessionOption {
        opts.iter()
            .find(|o| o.name == name)
            .unwrap_or_else(|| panic!("barn sessions must set '{name}'"))
    }

    fn position_of(opts: &[BarnSessionOption], name: &str) -> usize {
        opts.iter().position(|o| o.name == name).expect(name)
    }

    #[test]
    fn barn_session_moves_off_the_root_key_table() {
        let opts = barn_session_options(&test_barn("granary"));
        let table = option_named(&opts, "key-table");
        assert_eq!(table.value, REMOTE_KEY_TABLE);
        assert!(
            table.required,
            "without key-table the local C-y/C-h/C-l/C-p eat the remote yeehaw's own navigation"
        );
    }

    #[test]
    fn barn_session_disables_the_prefix() {
        // A custom key-table does NOT disable the prefix: tmux's
        // server_client_is_default_key_table() compares the current table against
        // the *session's* key-table option, so with both set to 'yeehaw-remote' it
        // returns true and the prefix check still runs. Verified on tmux 3.6a —
        // with key-table alone, C-b c creates a local window inside the barn
        // session and C-b & kills it. 'prefix None' is the part that works.
        let opts = barn_session_options(&test_barn("granary"));
        let prefix = option_named(&opts, "prefix");
        assert_eq!(prefix.value, "None");
        assert!(prefix.required, "a live C-b inside a barn session acts on the LOCAL server");
    }

    #[test]
    fn key_table_is_applied_before_the_prefix_is_removed() {
        // Ordering is a safety property, not a style choice. If 'prefix None' were
        // applied first and 'key-table' then failed, the session would have no
        // prefix and no C-q — a lockout. This way the escape hatch is always
        // bound before the fallback is taken away.
        let opts = barn_session_options(&test_barn("granary"));
        assert!(position_of(&opts, "key-table") < position_of(&opts, "prefix"));
    }

    #[test]
    fn only_isolation_options_are_required_styling_is_best_effort() {
        // A missing red bar is a worse-looking session; a missing key-table or
        // prefix is a session that lies about where keystrokes are going. Only the
        // second kind may refuse a connection.
        let opts = barn_session_options(&test_barn("granary"));
        let required: Vec<&str> = opts.iter().filter(|o| o.required).map(|o| o.name).collect();
        assert_eq!(required, vec!["key-table", "prefix"]);
    }

    #[test]
    fn barn_session_status_bar_names_the_barn_and_its_host() {
        let opts = barn_session_options(&test_barn("cabana pi"));
        assert!(option_named(&opts, "status-left").value.contains("cabana pi"));
        assert!(option_named(&opts, "status-right").value.contains("forge@203.0.113.10"));
    }

    #[test]
    fn barn_session_status_bar_survives_a_barn_with_no_user_or_host() {
        let mut b = test_barn("granary");
        b.user = None;
        b.host = None;
        let opts = barn_session_options(&b);
        assert!(option_named(&opts, "status-right").value.contains("root@?"));
    }

    // === generated tmux config ==========================================

    fn remote_table_bindings() -> Vec<String> {
        generate_tmux_config()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| l.starts_with(&format!("bind-key -T {}", REMOTE_KEY_TABLE)))
            .collect()
    }

    #[test]
    fn the_remote_key_table_reserves_exactly_one_key() {
        // The whole promise of a barn session is that one key is taken and every
        // other one reaches the remote. A second binding here breaks that silently.
        let bindings = remote_table_bindings();
        assert_eq!(bindings.len(), 1, "expected one binding, got {bindings:?}");
        assert!(bindings[0].contains(" C-q "), "the reserved key must be C-q: {}", bindings[0]);
    }

    #[test]
    fn the_escape_binding_targets_the_yeehaw_session_exactly() {
        // A bare '-t yeehaw' is a prefix pattern (tmux target rule 3), so with no
        // 'yeehaw' session and a 'yeehaw-scratch' present, C-q would drop the user
        // into the scratch session instead of the local ranch. Same hazard the
        // rest of this feature exists to avoid.
        let binding = &remote_table_bindings()[0];
        assert!(binding.ends_with("switch-client -t =yeehaw"), "{binding}");
    }

    #[test]
    fn the_generated_config_defines_the_table_connect_to_barn_requires() {
        // ensure_remote_key_table() sources this file and then asserts the table
        // exists. If the constant and the config literal ever drift apart, that
        // check fails at connect time instead of here.
        assert!(generate_tmux_config().contains(&format!("bind-key -T {} ", REMOTE_KEY_TABLE)));
    }

    // === the barn viewer window =========================================
    //
    // A jump to a barn's cell opens a *local* window that ssh's into a session
    // grouped with the barn's `yeehaw`. Every property below was measured on
    // tmux 3.6a against an isolated server (`tmux -L`), never the ranch.
    //
    // Nothing here runs tmux or ssh: the assertions are on the generated
    // command, exactly as `remote_grid`'s `frame_command` and
    // `select_window_command` are tested. Running `open_barn_window` in a test
    // would open a window in whatever tmux the developer is sitting in.

    /// A barn for the viewer tests: TEST-NET-1 (RFC 5737, unroutable),
    /// advertising nothing.
    ///
    /// `addresses` is empty *deliberately*. [`crate::ssh::dial_host`] falls back
    /// to it when `host` is absent, so a fixture carrying a real address is one
    /// stray `.output()` away from opening an ssh to a machine on the user's
    /// actual ranch.
    fn viewer_barn(name: &str) -> Barn {
        Barn {
            name: name.into(),
            host: Some("192.0.2.1".into()),
            user: Some("alex".into()),
            port: Some(22),
            identity_file: None,
            critters: vec![],
            addresses: vec![],
            ..Default::default()
        }
    }

    /// The control for every test below: the fixture cannot reach anything real,
    /// with or without the `addresses` fallback.
    #[test]
    fn the_viewer_fixture_dials_test_net_and_advertises_nothing() {
        let b = viewer_barn("granary");
        assert!(b.addresses.is_empty(), "the fixture must advertise nothing");
        assert_eq!(crate::ssh::dial_host(&b), Some("192.0.2.1"));

        let mut hostless = viewer_barn("granary");
        hostless.host = None;
        assert_eq!(
            crate::ssh::dial_host(&hostless),
            None,
            "with no host and no addresses there must be nothing to dial"
        );
    }

    #[test]
    fn a_viewer_groups_a_new_session_rather_than_attaching_to_the_barns_own() {
        // The behavioural core. A plain `attach -t =yeehaw` makes the viewer and
        // whoever is sitting on the barn two clients of *one* session with one
        // current window, so every window the viewer moves to drags the barn's
        // own view along with it. `new-session -t` shares the windows and keeps
        // the current window per session — measured: selecting window 2 in the
        // group member left the source session on window 1.
        let script = viewer_script(3);
        assert!(
            script.contains(&format!("new-session -d -t {} -s \"$V\"", exact_target(YEEHAW_SESSION))),
            "the viewer must be a grouped session: {script}"
        );
        assert!(
            !script.contains(&format!("attach-session -t {}", exact_target(YEEHAW_SESSION))),
            "the viewer attached to the barn's own session: {script}"
        );
    }

    #[test]
    fn the_group_target_is_anchored_so_a_scratch_session_cannot_win() {
        // Same rule `select_window_target` and `barn_session_target` document: a
        // bare `-t yeehaw` is a prefix pattern, so on a barn with no `yeehaw`
        // session and a `yeehaw-scratch` present it groups onto the scratch
        // session and the user views someone else's windows.
        let script = viewer_script(3);
        assert!(script.contains("-t =yeehaw "), "{script}");
        assert!(
            !script.contains("-t yeehaw"),
            "an unanchored session target is a prefix match: {script}"
        );
    }

    #[test]
    fn the_viewer_session_is_inert_so_the_keys_reach_the_remote_pane() {
        // Three per-session options, and each one is load-bearing:
        //
        // `key-table` moves the viewer's client off `root`, which on a barn is
        // not empty: a barn is a yeehaw ranch too, so its own config has bound
        // C-y/C-h/C-l/C-p there, and tmux's mouse bindings live there as well.
        // Whatever the local server does not consume is looked up in this table,
        // and a viewer promises delivery, not interpretation.
        //
        // `prefix None` because a key table does not disable the prefix:
        // server_client_is_default_key_table() compares the current table with
        // the *session's* key-table option and returns true when they match, so
        // C-b still acts, on the barn, against the session the user is viewing.
        //
        // `status off` or two status bars stack — the barn's and the local
        // ranch's — inside one local window.
        let script = viewer_script(3);
        for (opt, value) in [
            ("key-table", VIEWER_KEY_TABLE),
            ("prefix", "None"),
            ("status", "off"),
        ] {
            assert!(
                script.contains(&format!("set-option -t \"=$V:\" {} {}", opt, value)),
                "the viewer session must set {opt} {value}, per session: {script}"
            );
        }
    }

    #[test]
    fn the_viewer_key_table_is_not_the_one_a_barn_session_runs_in() {
        // `yeehaw-remote` holds exactly one binding, `C-q switch-client -t
        // =yeehaw`, and it is resolved by whichever server the client is on. In
        // a viewer that server is the *barn*, so C-q — the key the user has
        // learned means "home" — would switch them to the barn's own ranch
        // session instead. An empty table is the only table with nothing to get
        // wrong.
        assert_ne!(VIEWER_KEY_TABLE, REMOTE_KEY_TABLE);
        let script = viewer_script(3);
        assert!(
            !script.contains(REMOTE_KEY_TABLE),
            "the viewer reused the barn session's key table: {script}"
        );
        assert!(
            !generate_tmux_config().contains(&format!("-T {} ", VIEWER_KEY_TABLE)),
            "the viewer's table must stay empty — a binding in it is a key the \
             remote never sees"
        );
    }

    #[test]
    fn the_viewer_is_told_to_destroy_itself_only_once_a_client_has_attached() {
        // Order, not presence. Measured on tmux 3.6a: `destroy-unattached on`
        // set on a session with no client collects it *immediately* — the
        // session was gone before the next command ran, and the attach then
        // failed with "can't find session". So it rides the attach itself, as a
        // second command in the same tmux command list, which runs with the
        // client already in place.
        let script = viewer_script(3);
        let attach = script
            .find("attach-session")
            .expect("a viewer has to attach to something");
        let destroy = script
            .find("destroy-unattached on")
            .unwrap_or_else(|| panic!("viewer sessions would accumulate on the barn: {script}"));
        assert!(
            destroy > attach,
            "destroy-unattached is set before the attach; the session is collected \
             before anyone can reach it: {script}"
        );
    }

    #[test]
    fn the_viewer_selects_the_jumped_to_window_in_its_own_session() {
        // A grouped session does **not** inherit the source session's current
        // window — measured: with the barn's `yeehaw` on window 1, a fresh group
        // member came up on window 0, the dashboard. The caller's pre-flight
        // select on the barn cannot land this; only this one does.
        let script = viewer_script(7);
        assert!(
            script.contains("select-window -t \"=$V:7\""),
            "the viewer must select the target window in its own session: {script}"
        );
    }

    #[test]
    fn a_viewer_that_cannot_be_isolated_leaves_no_session_behind_on_the_barn() {
        // The leak this shape exists to prevent: `destroy-unattached` cannot be
        // set until the attach, so a session created and then abandoned — an
        // option that failed, a window that vanished between the frame and the
        // jump — would sit on the user's production box forever, one per
        // keypress. Same discipline as `connect_to_barn`, which tears its own
        // session down rather than reuse an unsafe one.
        let script = viewer_script(3);
        assert!(
            script.contains("kill-session -t \"=$V\""),
            "a half-built viewer is never cleaned up: {script}"
        );
    }

    #[test]
    fn the_remote_half_runs_under_a_login_shell() {
        // Bug B of the barn-connect work, and the reason `ssh::PROBE_CMD`,
        // `connect`'s attach and `remote_grid::frame_command` all say `bash -lc`:
        // sshd hands a remote command to a non-login, non-interactive shell whose
        // PATH has neither Homebrew nor ~/.local/bin, so `tmux` is simply absent
        // on exactly the barns whose cells are streaming happily.
        let cmd = viewer_remote_command(3);
        assert!(cmd.starts_with("bash -lc '"), "{cmd}");
        assert!(cmd.ends_with('\''), "the script must be one quoted word: {cmd}");
    }

    #[test]
    fn the_local_window_runs_one_ssh_with_a_tty_and_the_script_as_one_word() {
        let _ranch = crate::testing::temp_ranch();
        let cmd = viewer_window_command(&viewer_barn("granary"), 3).expect("a dialable barn");

        // `shell_escape` quotes unconditionally, `ssh` itself included.
        assert!(cmd.starts_with("'ssh' "), "{cmd}");
        assert!(
            cmd.split(' ').any(|w| w == "'-t'"),
            "a viewer renders, so ssh needs a remote tty: {cmd}"
        );
        // tmux runs this string through a shell, so the whole `bash -lc '...'`
        // has to arrive as a single argv element. Quoted once by `shell_escape`,
        // the inner quotes come back as `'\''`.
        assert!(
            cmd.contains(r#"'bash -lc '\''"#),
            "the remote command is not one shell word: {cmd}"
        );
        assert!(
            cmd.contains("'alex@192.0.2.1'"),
            "the destination is not the fixture's: {cmd}"
        );
    }

    #[test]
    fn a_viewer_for_a_barn_with_nothing_to_dial_is_an_error_not_a_window() {
        let _ranch = crate::testing::temp_ranch();
        let mut barn = viewer_barn("granary");
        barn.host = None;
        assert_eq!(crate::ssh::dial_host(&barn), None, "control: nothing to dial");

        assert!(
            viewer_window_command(&barn, 3).is_err(),
            "a barn with no host must fail before a local window is opened"
        );
    }

    // === shell_escape ===================================================
    //
    // These run the escaped text through a real `sh`. Asserting that the shell
    // hands `printf` back exactly the original bytes is an end-to-end proof that
    // nothing was interpreted, rather than a restatement of the implementation.

    /// `printf %s <escaped>` under sh, with an optional HOME override.
    fn sh_expand(escaped: &str, home: Option<&str>) -> String {
        let script = format!("printf %s {}", escaped);
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", &script]);
        if let Some(h) = home {
            cmd.env("HOME", h);
        }
        let out = cmd.output().expect("sh should be runnable");
        assert!(
            out.status.success(),
            "sh could not even parse {script:?} (stderr: {})",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "sh wrote to stderr for {script:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// The escaped form of `input` must expand back to `input`, byte for byte.
    fn assert_sh_roundtrip(input: &str) {
        let escaped = shell_escape(input);
        assert_eq!(
            sh_expand(&escaped, None),
            input,
            "{input:?} escaped to {escaped:?}, which sh did not reproduce verbatim"
        );
    }

    #[test]
    fn shell_metacharacters_survive_a_real_shell_unchanged() {
        // Every one of these passed through raw before escaping became
        // unconditional, so a barn host of "1.2.3.4;reboot" ran reboot locally.
        for input in [
            "1.2.3.4;id",
            "host|nc",
            "host&&id",
            "host>/tmp/pwn",
            "/opt/app;reboot",
            "host<in",
            "$(id)",
            "`id`",
            "a&b",
            "x(1)",
            "*",
            "?",
            "[abc]",
            "#comment",
            "!!",
            "a\nb",
            "a\tb",
            "~not/leading/../a~b",
            "",
            " ",
            "/var/www/html",
            "--kubeconfig=/etc/k.yaml",
        ] {
            assert_sh_roundtrip(input);
        }
    }

    #[test]
    fn quotes_and_backslashes_survive_a_real_shell_unchanged() {
        for input in [
            "it's",
            "''",
            "'",
            "a'b'c",
            "'; id; '",
            "\"",
            "say \"hi\"",
            "mixed \"a\" and 'b'",
            "back\\slash",
            "a\\'b",
            "$HOME",
            "${HOME}",
            "100$",
            "back`tick`",
        ] {
            assert_sh_roundtrip(input);
        }
    }

    #[test]
    fn a_json_mcp_config_survives_a_real_shell_unchanged() {
        // build_mcp_config produces this shape and it is passed to --mcp-config
        // through the same single shell tmux runs.
        assert_sh_roundtrip(
            r#"{"mcpServers":{"yeehaw":{"command":"/usr/local/bin/yeehaw","args":["mcp-server"]}}}"#,
        );
    }

    /// tmux hands the window command to a shell, so what `claude` actually
    /// receives is whatever that shell splits the string into. Quoting the
    /// settings JSON wrong does not fail loudly — `claude -p` "silently
    /// ignores" settings it cannot parse — so the only way to know is to run
    /// the real thing through a real shell and read back the argv.
    #[test]
    fn the_claude_command_reaches_claude_as_three_intact_arguments() {
        let mcp = r#"{"mcpServers":{"yeehaw":{"command":"/usr/local/bin/yeehaw","args":["mcp-server"]}}}"#;
        let tools = "mcp__yeehaw__list_projects,mcp__yeehaw__get_project";
        // A hook path with a space and an apostrophe in it: both are legal in a
        // macOS home directory, and both are what would split this into extra
        // words if the JSON were interpolated bare.
        let settings = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"'/Users/o'\''brien/my ranch/bin/claude-hook' waiting"}]}]}}"#;

        assert_eq!(
            sh_argv(&compose_claude_command(mcp, tools, settings)),
            vec!["--mcp-config", mcp, "--allowedTools", tools, "--settings", settings],
        );
    }

    /// Split a window command the way tmux's shell will, and hand back the
    /// argv `claude` itself would see (its own name dropped).
    ///
    /// Reading the quoting back out of the string by hand is not good enough
    /// here: the settings JSON *contains* single quotes — it quotes the hook
    /// path inside the command it asks Claude to run — so the outer layer is
    /// full of `'\''` seams that only a shell unpicks correctly.
    fn sh_argv(cmd: &str) -> Vec<String> {
        let args = cmd.strip_prefix("claude ").expect("command starts with claude");
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("set -- {}; printf '%s\\n' \"$@\"", args)])
            .output()
            .expect("sh should be runnable");
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .split('\n')
            .map(|s| s.to_string())
            .collect()
    }

    /// The point of the flag is the hook, and the hook is only reachable if the
    /// config names the script inside *this* ranch. A launched window that
    /// carries no `--settings` writes no signal file, which the dashboard
    /// cannot tell apart from a session that never started.
    #[test]
    fn a_launched_claude_session_is_told_to_run_this_ranchs_status_hook() {
        crate::testing::with_temp_ranch(|ranch| {
            let argv = sh_argv(&claude_base_command());
            let at = argv
                .iter()
                .position(|a| a == "--settings")
                .expect("the launch command carries --settings");
            let settings = argv.get(at + 1).expect("--settings has a value");

            let parsed: serde_json::Value =
                serde_json::from_str(settings).expect("the settings argument is JSON");
            let command = parsed["hooks"]["Stop"][0]["hooks"][0]["command"]
                .as_str()
                .expect("a Stop hook with a command");

            let expected = ranch.dir.path().join("bin").join("claude-hook");
            assert!(
                command.contains(&expected.to_string_lossy().to_string()),
                "the hook points outside this ranch: {command}",
            );
        });
    }

    #[test]
    fn injected_commands_do_not_run() {
        // The roundtrip above proves this, but state it directly: if `id` ran,
        // its output would appear and the payload text would not.
        let escaped = shell_escape("1.2.3.4;id");
        let out = sh_expand(&escaped, None);
        assert_eq!(out, "1.2.3.4;id");
        assert!(!out.contains("uid="), "the injected `id` executed: {out:?}");
    }

    #[test]
    fn every_escaped_value_is_a_single_shell_word() {
        // Splitting into two words is as damaging as injection: `ssh -i my key`
        // silently reads a different file and takes `key` as the destination.
        for input in ["a b", "a\nb", "*", "", "one'two three", "~/my dir/x"] {
            let script = format!("set -- {}; printf %s $#", shell_escape(input));
            let out = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .expect("sh should be runnable");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "1",
                "{input:?} escaped to more (or fewer) than one word"
            );
        }
    }

    #[test]
    fn escaping_is_unconditional_even_for_innocuous_input() {
        // The old implementation returned plain strings unquoted and so had to
        // enumerate every dangerous character. Pin the "no character class"
        // property so a future edit cannot reintroduce that decision.
        assert_eq!(shell_escape("plain"), "'plain'");
        assert_eq!(shell_escape("/var/log/app.log"), "'/var/log/app.log'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("1.2.3.4;id"), "'1.2.3.4;id'");
    }

    #[test]
    fn a_leading_tilde_still_expands_to_home() {
        // create_ssh_window passes a bare "~" for "connect to the barn's home",
        // and livestock paths are frequently "~/sites/app". Quoting these
        // literally would cd into a directory actually named "~".
        assert_eq!(sh_expand(&shell_escape("~"), Some("/home/forge")), "/home/forge");
        assert_eq!(
            sh_expand(&shell_escape("~/sites/app"), Some("/home/forge")),
            "/home/forge/sites/app"
        );
    }

    #[test]
    fn a_tilde_path_stays_one_word_when_home_contains_a_space() {
        // "$HOME" is double-quoted for exactly this reason; bare $HOME would
        // split "/Users/alex smith/x" into two arguments.
        let script = format!("set -- {}; printf '%s|%s' \"$#\" \"$1\"", shell_escape("~/my dir/x"));
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .env("HOME", "/home/first last")
            .output()
            .expect("sh should be runnable");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "1|/home/first last/my dir/x"
        );
    }

    #[test]
    fn a_tilde_path_is_still_safe_after_expansion() {
        // The remainder after "~/" is single-quoted like anything else, so a
        // path of "~/app;reboot" must not inject.
        assert_eq!(
            sh_expand(&shell_escape("~/app;reboot"), Some("/home/forge")),
            "/home/forge/app;reboot"
        );
        assert_eq!(
            sh_expand(&shell_escape("~/it's here"), Some("/home/forge")),
            "/home/forge/it's here"
        );
    }

    #[test]
    fn only_a_leading_tilde_is_special() {
        // The previous code did a global replace of "~" with "$HOME", which
        // corrupted every non-leading tilde. sh does not expand those either.
        for input in ["/opt/a~b", "a~", "~~", "x/~/y", "~user/dir"] {
            assert_sh_roundtrip(input);
        }
    }

    #[test]
    fn a_tilde_only_expands_in_the_shell_that_finally_runs_it() {
        // create_ssh_window escapes the remote path, folds it into a command
        // string, then escapes that whole string again for the local shell.
        // The local pass must leave $HOME untouched so it expands remotely.
        let remote_cmd = format!("cd {} && exec $SHELL -l", shell_escape("~/sites/app"));
        let for_tmux = shell_escape(&remote_cmd);
        assert_eq!(
            sh_expand(&for_tmux, Some("/local/home")),
            "cd \"$HOME\"'/sites/app' && exec $SHELL -l",
            "the local shell expanded a variable meant for the remote host"
        );
    }

    // === parse_new_window_index =========================================

    fn output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn reads_the_index_tmux_printed() {
        assert_eq!(parse_new_window_index(&output(0, "7\n", ""), "ssh").unwrap(), 7);
    }

    #[test]
    fn a_failed_new_window_is_an_error_not_window_zero() {
        // Window 0 is the yeehaw dashboard. Falling back to 0 made the caller
        // retag it as an ssh window and jump to it, as though the connection
        // had opened.
        let err = parse_new_window_index(&output(1, "", "no space for new window"), "ssh")
            .expect_err("a failed new-window must not yield an index");
        assert!(err.to_string().contains("no space for new window"));
    }

    #[test]
    fn a_failure_with_no_stderr_still_produces_a_message() {
        let err = parse_new_window_index(&output(1, "", "\n"), "shell").unwrap_err();
        assert!(!err.to_string().trim().is_empty());
        assert!(err.to_string().contains("shell"));
    }

    #[test]
    fn unparseable_output_is_an_error_not_window_zero() {
        // A success exit with junk (or empty) stdout used to parse to 0 too.
        for stdout in ["", "\n", "not-a-number", "%12", "-1"] {
            assert!(
                parse_new_window_index(&output(0, stdout, ""), "ssh").is_err(),
                "{stdout:?} should not have produced a window index"
            );
        }
    }

    // === check_tmux_ok ==================================================

    #[test]
    fn a_tmux_command_that_succeeded_is_ok() {
        assert!(check_tmux_ok(&output(0, "", ""), "do the thing").is_ok());
    }

    #[test]
    fn a_nonzero_exit_is_an_error_carrying_tmux_stderr() {
        // This is the whole point. Command::status()/output() return Err only when
        // tmux cannot be *spawned* — a tmux that ran and exited 1 is Ok. connect
        // used to only check the spawn, so a failed new-session and a failed
        // switch-client both fell through and connect_to_barn returned Ok(()):
        // pressing `c` moved nothing and reported nothing.
        let err = check_tmux_ok(&output(1, "", "no such session: =yh-barn-granary"), "switch")
            .expect_err("a non-zero tmux exit must be an error");
        let msg = err.to_string();
        assert!(msg.contains("no such session"), "{msg}");
        assert!(msg.contains("switch"), "{msg}");
    }

    #[test]
    fn a_silent_failure_still_names_what_was_attempted() {
        let err = check_tmux_ok(&output(1, "", "  \n"), "create the barn session").unwrap_err();
        assert!(err.to_string().contains("create the barn session"));
    }
}
