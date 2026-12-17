//! Agent harnesses: which coding-agent CLI a key starts.
//!
//! `c` on a project or livestock row has always started Claude Code there.
//! A harness is the CLI behind such a key, and the user maps keys to harnesses
//! on the Harnesses page (`a` on the dashboard). Out of the box the only
//! mapping is `c → claude`; Codex is offered once the user adds it there.
//! Either is offered only while its CLI is on PATH.
//!
//! Accounts are each CLI's own business. Yeehaw starts the CLI with its MCP
//! server, its status hooks and a short project context; signing in (`codex
//! login`) and model defaults stay with the CLI's own config.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};

use crate::tmux::single_quote;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    #[default]
    Claude,
    Codex,
}

impl Harness {
    pub fn is_claude(&self) -> bool {
        *self == Harness::Claude
    }

    /// The harness named `s` (`claude`, `Codex`), for typed input.
    pub fn parse(s: &str) -> Option<Harness> {
        Harness::ALL.into_iter().find(|h| h.name().eq_ignore_ascii_case(s.trim()))
    }

    /// Every harness, in the order the Harnesses page lists them.
    pub const ALL: [Harness; 2] = [Harness::Claude, Harness::Codex];

    /// The config spelling, and also the tmux window type and the suffix of
    /// the window name (`api-claude`, `api-codex`).
    pub fn name(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Harness::Claude => "Claude",
            Harness::Codex => "Codex",
        }
    }

    /// The executable looked for on PATH.
    pub fn binary(self) -> &'static str {
        self.name()
    }

    /// The key a harness gets when it is switched on without one.
    pub fn default_key(self) -> char {
        match self {
            Harness::Claude => 'c',
            Harness::Codex => 'o',
        }
    }
}

/// One `harnesses:` entry in config.yaml.
///
/// `key` is a string rather than a `char` so that a hand-edited `key: cc`
/// costs that one entry, not the whole config: see [`deserialize_bindings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessBinding {
    pub key: String,
    pub harness: Harness,
    /// Passed as the CLI's model flag. Absent means the CLI's own default,
    /// which for Codex is whatever the user's `~/.codex/config.toml` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// What a config with no `harnesses:` key means: `c` starts Claude, exactly
/// as before harnesses existed.
pub fn default_bindings() -> Vec<HarnessBinding> {
    vec![HarnessBinding { key: "c".into(), harness: Harness::Claude, model: None }]
}

/// Read `harnesses:` one entry at a time, dropping any entry that does not
/// parse.
///
/// `load_config` ends in `unwrap_or_default()`, so a field that fails to
/// deserialize does not fail loudly: the *whole* config reverts to defaults,
/// this machine's barn name and cowpoke included. A typo like `harness: codx`
/// must not be able to do that, so the damage is kept to the entry itself.
pub(crate) fn deserialize_bindings<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<HarnessBinding>, D::Error> {
    Ok(match serde_yaml::Value::deserialize(d)? {
        serde_yaml::Value::Sequence(items) => items
            .into_iter()
            .filter_map(|v| serde_yaml::from_value(v).ok())
            .collect(),
        _ => default_bindings(),
    })
}

/// Keys that already do something on a row where a harness key is read, so a
/// harness cannot be bound to them.
///
/// The union of the dashboard (`q` `v` `a`, and `n` `d` `j` `k` `g` on its
/// projects panel), a project's page (`w` `i` `e`, and `s` `n` `j` `k` `g` on
/// its livestock panel) and a livestock's page (`e` `l`, `s` `j` `k`, and `n`
/// `d` on its trails panel). A key bound over one of these would either never
/// fire or take the existing action away.
pub const RESERVED_KEYS: &[char] = &['a', 'd', 'e', 'g', 'i', 'j', 'k', 'l', 'n', 'q', 's', 'v', 'w'];

/// Check a key against the rules that hold whatever the other harnesses use:
/// one lowercase letter, not one the rows already answer to.
pub fn check_key(key: &str) -> Result<char, String> {
    let mut chars = key.chars();
    let c = match (chars.next(), chars.next()) {
        (Some(c), None) => c,
        _ => return Err(format!("a key is one letter, not {:?}", key)),
    };
    if !c.is_ascii_lowercase() {
        return Err(format!("'{}' is not a lowercase letter", c));
    }
    if RESERVED_KEYS.contains(&c) {
        return Err(format!("'{}' already does something on those rows", c));
    }
    Ok(c)
}

/// [`check_key`], and not a key another harness holds.
pub fn validate_key(key: &str, harness: Harness, bindings: &[HarnessBinding]) -> Result<char, String> {
    let c = check_key(key)?;
    if let Some(other) = bindings.iter().find(|b| b.harness != harness && b.key == key) {
        return Err(format!("'{}' already opens {}", c, other.harness.label()));
    }
    Ok(c)
}

/// A key the views act on: a valid binding for a harness this machine has.
#[derive(Debug, Clone, PartialEq)]
pub struct HarnessKey {
    pub key: char,
    pub harness: Harness,
    pub model: Option<String>,
}

/// The keys the dashboard, project and livestock views start with, before the
/// app has read the config.
pub fn default_keys() -> Vec<HarnessKey> {
    vec![HarnessKey { key: 'c', harness: Harness::Claude, model: None }]
}

/// The bindings that are actually offered, given which harnesses are present.
///
/// An entry is skipped when its key breaks a rule (hand edits get no other
/// check), when an earlier entry already took its key or its harness, or when
/// `offered` says the harness is not available here.
pub fn usable_keys(bindings: &[HarnessBinding], offered: impl Fn(Harness) -> bool) -> Vec<HarnessKey> {
    let mut out: Vec<HarnessKey> = Vec::new();
    for b in bindings {
        let Ok(key) = validate_key(&b.key, b.harness, &[]) else { continue };
        if out.iter().any(|k| k.key == key || k.harness == b.harness) || !offered(b.harness) {
            continue;
        }
        out.push(HarnessKey { key, harness: b.harness, model: b.model.clone() });
    }
    out
}

/// Whether `harness` can be offered on this machine: its CLI is on PATH.
///
/// The same rule for every harness, Claude included. A key that opens a
/// window only for the shell in it to say "command not found" is worse than
/// no key — the same reason agent keys are not drawn for livestock on another
/// barn.
pub fn is_offered(harness: Harness) -> bool {
    is_installed(harness)
}

/// Whether the harness's executable is on PATH. One `which`, so call it when
/// the config is read, not per frame.
pub fn is_installed(harness: Harness) -> bool {
    Command::new("which")
        .arg(harness.binary())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The keys to offer, from config.yaml and PATH.
pub fn load_keys() -> Vec<HarnessKey> {
    usable_keys(&crate::config::load_config().harnesses, is_offered)
}

/// The binding for `harness`, if it has one, for the window and splash that
/// follow a key press.
pub fn key_for(keys: &[HarnessKey], harness: Harness) -> Option<&HarnessKey> {
    keys.iter().find(|k| k.harness == harness)
}

/// The model config.yaml sets for `harness`, if any.
pub fn configured_model(harness: Harness) -> Option<String> {
    crate::config::load_config()
        .harnesses
        .into_iter()
        .find(|b| b.harness == harness)
        .and_then(|b| b.model)
        .filter(|m| !m.trim().is_empty())
}

/// The harness a key press on an agent row starts, if any.
pub fn harness_for(keys: &[HarnessKey], key: char) -> Option<Harness> {
    keys.iter().find(|k| k.key == key).map(|k| k.harness)
}

/// `[c] claude  [o] codex` row actions, one per key.
pub fn row_actions(keys: &[HarnessKey]) -> Vec<crate::components::list::RowAction> {
    keys.iter()
        .map(|k| crate::components::list::RowAction {
            key: k.key.to_string(),
            label: k.harness.name().to_string(),
        })
        .collect()
}

// ============================================================================
// Codex
// ============================================================================

/// The Codex profile Yeehaw launches with: `codex -p yeehaw` layers
/// `$CODEX_HOME/yeehaw.config.toml` over the user's own `config.toml`.
///
/// A profile file rather than flags because the MCP server and the hooks are
/// tables, and `-c` (the only flag that could carry them) is deprecated.
/// Yeehaw owns that one file and nothing else under `$CODEX_HOME`.
pub const CODEX_PROFILE: &str = "yeehaw";

pub(crate) fn codex_home() -> PathBuf {
    match std::env::var("CODEX_HOME") {
        Ok(h) if !h.trim().is_empty() => PathBuf::from(h),
        _ => dirs::home_dir().unwrap_or_default().join(".codex"),
    }
}

pub fn codex_profile_path() -> PathBuf {
    codex_home().join(format!("{}.config.toml", CODEX_PROFILE))
}

/// Codex hook event → the status the shared hook script records for it.
///
/// The same statuses Claude's hooks produce, so a Codex window reads exactly
/// like a Claude one on the dashboard, the grid and the phone.
/// `PermissionRequest` fires when Codex is about to ask for approval — the
/// counterpart of Claude's `permission_prompt` notification — and the
/// `PostToolUse` after it is what clears that (the script ignores it
/// otherwise). `Interrupt` ends a turn the user cut short, which no `Stop`
/// follows.
pub const CODEX_HOOK_EVENTS: &[(&str, &str)] = &[
    ("SessionStart", "waiting"),
    ("UserPromptSubmit", "working"),
    ("PreToolUse", "working"),
    ("PermissionRequest", "needs"),
    ("PostToolUse", "working"),
    ("Stop", "waiting"),
    ("Interrupt", "waiting"),
    ("SessionEnd", "ended"),
];

/// `s` as a TOML basic string, quotes included.
///
/// Used for every value in the profile and for the `-c` override, which Codex
/// parses as TOML. Every character a basic string cannot hold raw is escaped,
/// so a project summary with quotes, backslashes or newlines arrives intact.
pub(crate) fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The profile's text: the yeehaw MCP server, its tools auto-approved (what
/// `--allowedTools` does for Claude), and one hook per entry of `hooks`.
///
/// The server is given `YEEHAW_HOME` explicitly: Codex starts MCP servers with
/// a cleaned environment, so a ranch other than `~/.yeehaw` would otherwise be
/// lost on the way and the tools would read the default one.
pub(crate) fn codex_profile_toml(mcp_command: &str, ranch: &str, hooks: &[(&str, String)]) -> String {
    let mut s = String::from(
        "# Written by Yeehaw before every Codex session it starts, and\n\
         # overwritten each time. Your own settings belong in config.toml.\n\n",
    );
    s.push_str("[mcp_servers.yeehaw]\n");
    s.push_str(&format!("command = {}\n", toml_string(mcp_command)));
    s.push_str("args = [\"mcp-server\"]\n");
    s.push_str("default_tools_approval_mode = \"approve\"\n");
    s.push_str(&format!("env = {{ YEEHAW_HOME = {} }}\n", toml_string(ranch)));
    for (event, command) in hooks {
        s.push_str(&format!("\n[[hooks.{event}]]\n[[hooks.{event}.hooks]]\n"));
        s.push_str("type = \"command\"\n");
        s.push_str(&format!("command = {}\n", toml_string(command)));
    }
    s
}

/// Write the profile for this ranch. Rewritten before every launch so it
/// always names the yeehaw binary and ranch of whoever launched last; a
/// session reads it once, at startup.
fn write_codex_profile() -> Result<()> {
    let hooks: Vec<(&str, String)> = CODEX_HOOK_EVENTS
        .iter()
        .map(|(event, status)| (*event, crate::hooks::hook_command_line(status, event)))
        .collect();
    let ranch = crate::config::yeehaw_dir().to_string_lossy().to_string();
    let toml = codex_profile_toml(&crate::tmux::mcp_server_path(), &ranch, &hooks);
    let path = codex_profile_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    }
    crate::store::write_atomic(&path, &toml)
        .with_context(|| format!("couldn't write {}", path.display()))
}

/// The shell command a Codex window runs, split from the profile write so
/// the quoting can be tested through a real shell.
///
/// `--dangerously-bypass-hook-trust`: Codex runs a hook only once it has been
/// reviewed and trusted, interactively, in `/hooks`. These hooks are the ones
/// Yeehaw just wrote into its own profile, so the review would be the user
/// approving Yeehaw's script to Yeehaw — and without it the session reports
/// no status at all. The flag applies to this invocation only.
///
/// The context goes in as `developer_instructions`, which Codex adds to its
/// own instructions rather than replacing them. `-c` is the only way to set it
/// per session; the profile is shared by every session, so it cannot hold one
/// session's project.
///
/// With `spill`, a long context is passed through a file there (see
/// [`shell_arg`]) instead of inline.
pub(crate) fn compose_codex_command(model: Option<&str>, context: &str, spill: Option<&Path>) -> Result<String> {
    let mut parts: Vec<String> = vec![
        "codex".into(),
        "-p".into(),
        single_quote(CODEX_PROFILE),
        "--dangerously-bypass-hook-trust".into(),
    ];
    if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
        parts.push("-m".into());
        parts.push(single_quote(m));
    }
    if !context.is_empty() {
        parts.push("-c".into());
        parts.push(shell_arg(&format!("developer_instructions={}", toml_string(context)), spill)?);
    }
    Ok(parts.join(" "))
}

/// `cmd` (a Codex command line) with `prompt` as its first message: after
/// `--`, so a prompt that starts with `-` is still a prompt, not a flag. A
/// long one goes through a file in `spill`, as in [`shell_arg`].
pub(crate) fn with_initial_prompt(cmd: &str, prompt: Option<&str>, spill: Option<&Path>) -> Result<String> {
    Ok(match prompt.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{cmd} -- {}", shell_arg(p, spill)?),
        None => cmd.to_string(),
    })
}

/// Longest value put on a tmux command line as it is.
///
/// tmux refuses a `new-window` command much past 16KB ("command too long"),
/// and a project context plus a task prompt can pass that.
pub(crate) const INLINE_MAX: usize = 4096;

/// `value` as one shell word for a window command. Short values are quoted
/// inline. A longer one, given a `spill` folder, is written to a private file
/// there and read back by the shell that runs the command:
/// `"$(cat 'f' && rm -f 'f')"`, which is the value byte for byte (bar
/// trailing newlines) and leaves no file behind once read.
pub(crate) fn shell_arg(value: &str, spill: Option<&Path>) -> Result<String> {
    let Some(dir) = spill.filter(|_| value.len() > INLINE_MAX) else { return Ok(single_quote(value)) };
    std::fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("arg-{nanos}-{}-{seq}.txt", std::process::id()));
    crate::store::write_atomic_with_mode(&path, value.as_bytes(), 0o600)?;
    let f = single_quote(&path.to_string_lossy());
    Ok(format!("\"$(cat {f} && rm -f {f})\""))
}

/// Where [`shell_arg`] puts long values: a private folder in the ranch.
pub(crate) fn spill_dir() -> PathBuf {
    crate::config::yeehaw_dir().join("tmp")
}

/// Write the profile, then return the command that uses it.
pub fn codex_session_command(model: Option<&str>, context: &str) -> Result<String> {
    write_codex_profile()?;
    compose_codex_command(model, context, Some(&spill_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(key: &str, harness: Harness) -> HarnessBinding {
        HarnessBinding { key: key.into(), harness, model: None }
    }

    #[test]
    fn a_key_is_one_lowercase_letter_nothing_else_uses() {
        let bindings = vec![binding("c", Harness::Claude)];
        assert_eq!(validate_key("o", Harness::Codex, &bindings), Ok('o'));
        for bad in ["", "oo", "O", "1", "/", "é"] {
            assert!(validate_key(bad, Harness::Codex, &bindings).is_err(), "{bad:?} was accepted");
        }
        for reserved in RESERVED_KEYS {
            assert!(
                validate_key(&reserved.to_string(), Harness::Codex, &bindings).is_err(),
                "{reserved} is already bound on those rows",
            );
        }
        let taken = validate_key("c", Harness::Codex, &bindings).unwrap_err();
        assert!(taken.contains("Claude"), "{taken}");
        // A harness keeping its own key is not a clash with itself.
        assert_eq!(validate_key("c", Harness::Claude, &bindings), Ok('c'));
    }

    #[test]
    fn only_valid_bindings_for_present_harnesses_are_offered() {
        let bindings = vec![
            binding("c", Harness::Claude),
            binding("o", Harness::Codex),
            binding("x", Harness::Codex), // second entry for a harness
            binding("s", Harness::Claude), // reserved
        ];
        let all = usable_keys(&bindings, |_| true);
        assert_eq!(
            all.iter().map(|k| (k.key, k.harness)).collect::<Vec<_>>(),
            vec![('c', Harness::Claude), ('o', Harness::Codex)],
        );
        let no_codex = usable_keys(&bindings, |h| h == Harness::Claude);
        assert_eq!(no_codex.iter().map(|k| k.key).collect::<Vec<_>>(), vec!['c']);

        let dup = vec![binding("c", Harness::Claude), binding("c", Harness::Codex)];
        assert_eq!(usable_keys(&dup, |_| true).len(), 1, "two harnesses on one key");
    }

    #[test]
    fn key_lookup_and_row_actions_follow_the_bindings() {
        let keys = usable_keys(&[binding("c", Harness::Claude), binding("o", Harness::Codex)], |_| true);
        assert_eq!(harness_for(&keys, 'o'), Some(Harness::Codex));
        assert_eq!(harness_for(&keys, 'c'), Some(Harness::Claude));
        assert_eq!(harness_for(&keys, 'x'), None);
        let actions: Vec<(String, String)> =
            row_actions(&keys).into_iter().map(|a| (a.key, a.label)).collect();
        assert_eq!(
            actions,
            vec![("c".into(), "claude".into()), ("o".into(), "codex".into())],
        );
    }

    #[test]
    fn toml_strings_round_trip_through_a_toml_parser() {
        for s in [
            "plain",
            "say \"hi\"",
            "back\\slash",
            "two\nlines\r\n\ttabbed",
            "bell\u{7}del\u{7f}",
            "'single' and \"double\" and $(id)",
            "日本語",
        ] {
            let doc = format!("v = {}", toml_string(s));
            let parsed: toml::Table = toml::from_str(&doc).unwrap_or_else(|e| panic!("{doc}: {e}"));
            assert_eq!(parsed["v"].as_str(), Some(s));
        }
    }

    /// The profile is the only thing that gives a Codex session the yeehaw
    /// tools and the status hooks, and Codex does not complain about a table
    /// it cannot use. So the text is read back with a real TOML parser and
    /// checked for the exact shape Codex reads.
    #[test]
    fn the_codex_profile_parses_with_the_server_and_every_hook() {
        let hooks: Vec<(&str, String)> = CODEX_HOOK_EVENTS
            .iter()
            .map(|(e, s)| (*e, format!("'/Users/o'\\''brien/my ranch/bin/claude-hook' {s} '/r' {e}")))
            .collect();
        let text = codex_profile_toml("/opt/example/bin/yeehaw", "/srv/example ranch", &hooks);
        let doc: toml::Table = toml::from_str(&text).unwrap_or_else(|e| panic!("{text}\n{e}"));

        let server = &doc["mcp_servers"]["yeehaw"];
        assert_eq!(server["command"].as_str(), Some("/opt/example/bin/yeehaw"));
        assert_eq!(server["args"].as_array().unwrap()[0].as_str(), Some("mcp-server"));
        assert_eq!(server["default_tools_approval_mode"].as_str(), Some("approve"));
        assert_eq!(server["env"]["YEEHAW_HOME"].as_str(), Some("/srv/example ranch"), "the server keeps this ranch");

        for (event, command) in &hooks {
            let entry = &doc["hooks"][*event].as_array().unwrap()[0];
            let hook = &entry["hooks"].as_array().unwrap()[0];
            assert_eq!(hook["type"].as_str(), Some("command"), "{event}");
            assert_eq!(hook["command"].as_str(), Some(command.as_str()), "{event}");
        }
    }

    #[test]
    fn a_permission_request_reads_as_needing_the_user() {
        let status = |e: &str| CODEX_HOOK_EVENTS.iter().find(|(ev, _)| *ev == e).map(|(_, s)| *s);
        assert_eq!(status("PermissionRequest"), Some("needs"));
        assert_eq!(status("UserPromptSubmit"), Some("working"));
        assert_eq!(status("Stop"), Some("waiting"));
        assert_eq!(status("SessionEnd"), Some("ended"));
    }

    /// Split the command the way tmux's shell will and return codex's argv.
    fn sh_argv(cmd: &str) -> Vec<String> {
        let args = cmd.strip_prefix("codex ").expect("command starts with codex");
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("set -- {}; printf '%s\\0' \"$@\"", args)])
            .output()
            .expect("sh should be runnable");
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    }

    /// The context is a project's name, summary and wiki titles — free text —
    /// and it goes through two parsers on the way in: tmux's shell, then
    /// Codex's TOML. Quotes, `$(...)` and newlines must reach Codex as the
    /// one `-c` value they started as, and that value must parse back to the
    /// original text.
    #[test]
    fn the_codex_command_reaches_codex_as_intact_arguments() {
        let ctx = "Project: it's \"api\"\nSummary: $(id) `id` \\ back\n  - Wiki";
        let argv = sh_argv(&compose_codex_command(Some("example-model"), ctx, None).unwrap());
        assert_eq!(&argv[..5], ["-p", "yeehaw", "--dangerously-bypass-hook-trust", "-m", "example-model"]);
        assert_eq!(argv[5], "-c");
        assert_eq!(argv.len(), 7, "{argv:?}");
        let value = argv[6].strip_prefix("developer_instructions=").expect("the override names its key");
        let parsed: toml::Table = toml::from_str(&format!("v = {}", value)).unwrap();
        assert_eq!(parsed["v"].as_str(), Some(ctx));
    }

    /// A started session's first prompt rides on the command line, after
    /// `--`, so one that starts with a dash or holds quotes stays one prompt.
    #[test]
    fn an_initial_prompt_reaches_codex_as_its_last_argument() {
        let base = compose_codex_command(None, "", None).unwrap();
        for prompt in ["run the tests", "--help me with it's \"quotes\"\nand lines"] {
            let argv = sh_argv(&with_initial_prompt(&base, Some(prompt), None).unwrap());
            assert_eq!(&argv[argv.len() - 2..], ["--", prompt]);
        }
        assert_eq!(with_initial_prompt(&base, Some("  "), None).unwrap(), base, "a blank prompt adds nothing");
        assert_eq!(with_initial_prompt(&base, None, None).unwrap(), base);
    }

    /// tmux refuses a window command past about 16KB. A long context and
    /// prompt go through files, which the window's shell reads back intact
    /// and removes; the command itself stays short.
    #[test]
    fn a_long_context_and_prompt_travel_by_file_and_arrive_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let spill = tmp.path().join("tmp");
        let ctx = format!("Project: it's \"api\"\n{}", "- a wiki section $(id) `id`\n".repeat(800));
        let prompt = format!("--{}and done", "do the thing, carefully; ".repeat(900));
        assert!(ctx.len() > 16 * 1024 && prompt.len() > 16 * 1024);

        let cmd = compose_codex_command(None, &ctx, Some(&spill)).unwrap();
        let cmd = with_initial_prompt(&cmd, Some(&prompt), Some(&spill)).unwrap();
        assert!(cmd.len() < 1024, "the command stays short: {} bytes", cmd.len());
        use std::os::unix::fs::PermissionsExt;
        for f in std::fs::read_dir(&spill).unwrap().flatten() {
            assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600, "private to the user");
        }

        let argv = sh_argv(&cmd);
        assert_eq!(&argv[argv.len() - 2..], ["--", prompt.as_str()]);
        let value = argv[argv.len() - 3].strip_prefix("developer_instructions=").expect("the context");
        let parsed: toml::Table = toml::from_str(&format!("v = {}", value)).unwrap();
        assert_eq!(parsed["v"].as_str(), Some(ctx.as_str()));
        assert_eq!(std::fs::read_dir(&spill).unwrap().count(), 0, "read once, then gone");

        // Short values stay inline, with no file at all.
        assert_eq!(shell_arg("short", Some(&spill)).unwrap(), "'short'");
    }

    #[test]
    fn with_no_model_or_context_codex_gets_only_the_profile() {
        assert_eq!(
            sh_argv(&compose_codex_command(None, "", None).unwrap()),
            vec!["-p", "yeehaw", "--dangerously-bypass-hook-trust"],
        );
    }

    #[test]
    fn the_profile_lives_under_codex_home() {
        // Read-only on the environment: the variable's effect is checked by
        // comparing against whatever it currently is.
        let path = codex_profile_path();
        assert!(path.ends_with("yeehaw.config.toml"), "{}", path.display());
        match std::env::var("CODEX_HOME") {
            Ok(h) if !h.trim().is_empty() => assert!(path.starts_with(h)),
            _ => assert!(path.parent().unwrap().ends_with(".codex")),
        }
    }
}
