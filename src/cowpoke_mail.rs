//! Cowpoke-to-cowpoke mail over SSH.
//!
//! Each cowpoke has its own key, `~/.yeehaw/cowpoke/id_ed25519`, separate
//! from its owner's. Another machine lets that key in only behind a forced
//! command:
//!
//! ```text
//! command="'<yeehaw>' cowpoke receive --from cowpoke@<name>",restrict <key> yeehaw-cowpoke:<name>
//! ```
//!
//! so whatever the sender asks to run, sshd runs `cowpoke receive`, which
//! reads one message from stdin and queues it like `cowpoke say`. The sender's
//! name comes only from that line, written when the key was trusted: nothing
//! the client sends can change it, and `SSH_ORIGINAL_COMMAND` is never read.
//!
//! The sending side keeps a small `neighbors` file (name → `user@host[:port]`)
//! and runs ssh with only its own key, its own `known_hosts`, and no user ssh
//! config. `cowpoke pair` does both sides at once when the owner's own ssh
//! already reaches the other machine, and otherwise prints the one line to run
//! there.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};

use crate::config;
use crate::cowpoke;
use crate::tmux::single_quote;

/// The largest message one cowpoke sends another. Mail is for words; a file
/// travels as a path or a link.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// The comment that marks a trusted cowpoke's line in `authorized_keys`.
const COMMENT_PREFIX: &str = "yeehaw-cowpoke:";

/// What a sender asks the receiving side to run. sshd runs the forced command
/// instead, so it is never used there. It is inert on purpose: should the key
/// ever sit in `authorized_keys` without its forced command, the remote shell
/// looks for a program by this name and finds none. (Sending no command at all
/// would be worse: a shell would read the message on stdin as a script.)
const REMOTE_COMMAND: &str = "yeehaw-cowpoke-mail";

/// Names that already mean another kind of sender, or this barn's owner.
const RESERVED: [&str; 5] = ["owner", "session", "worm", "cowpoke", "yeehaw"];

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A cowpoke's name on another machine: lowercase letters, digits and `-`,
/// at most 40, not one that reads as another kind of sender.
///
/// Mail arrives as `from="cowpoke@<name>"`, which can never equal `owner` or
/// `session@…`; the charset (no `:`, `@`, spaces or quotes) and the reserved
/// list keep a name from even looking like one.
pub fn valid_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 40 {
        bail!("a cowpoke name is 1 to 40 characters: {name:?}");
    }
    if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        bail!("a cowpoke name may only hold a-z, 0-9 and -: {name:?}");
    }
    if name.starts_with('-') || name.ends_with('-') {
        bail!("a cowpoke name can't start or end with -: {name:?}");
    }
    if RESERVED.contains(&name) {
        bail!("{name:?} is reserved; pick another name");
    }
    Ok(())
}

/// Who mail from `name` says it is from.
pub fn sender(name: &str) -> String {
    format!("cowpoke@{name}")
}

/// `text` as a cowpoke name: lowercase, runs of anything else as one `-`.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.truncate(40);
    out.trim_matches('-').to_string()
}

/// What other cowpokes call this one: this barn's name in the ranch (its
/// hostname until it is adopted), the same `<barn>` messages from it already
/// carry as `cowpoke@<barn>`. Then the hired cowpoke's own name, if the barn's
/// name won't do as one.
pub fn local_name() -> String {
    let barn = config::this_machine_label().map(|l| slug(&l));
    let hired = cowpoke::hired().map(|c| slug(&c.name));
    [barn, hired]
        .into_iter()
        .flatten()
        .find(|n| valid_name(n).is_ok())
        .unwrap_or_else(|| "barn".into())
}

// ---------------------------------------------------------------------------
// The cowpoke's own key
// ---------------------------------------------------------------------------

pub fn key_path() -> PathBuf {
    cowpoke::dir().join("id_ed25519")
}

fn known_hosts_path() -> PathBuf {
    cowpoke::dir().join("known_hosts")
}

/// This cowpoke's public key line, made on first use: ed25519, no passphrase
/// (nobody is there to type one), 0600.
pub fn ensure_key() -> Result<String> {
    let key = key_path();
    let public = key.with_extension("pub");
    if !key.exists() {
        std::fs::create_dir_all(cowpoke::dir())?;
        let out = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C"])
            .arg(format!("yeehaw-cowpoke@{}", local_name()))
            .arg("-f")
            .arg(&key)
            .stdin(Stdio::null())
            .output()
            .context("couldn't run ssh-keygen")?;
        if !out.status.success() {
            bail!("ssh-keygen failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
    }
    set_mode(&key, 0o600)?;
    if !public.exists() {
        let out = Command::new("ssh-keygen").arg("-y").arg("-f").arg(&key).output().context("couldn't run ssh-keygen")?;
        if !out.status.success() {
            bail!("couldn't read the cowpoke's key: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        std::fs::write(&public, &out.stdout)?;
    }
    let line = std::fs::read_to_string(&public)?;
    Ok(line.trim().to_string())
}

/// `ssh-ed25519 <base64>`, the comment dropped. Only ed25519: it is what a
/// cowpoke makes.
fn parse_key(text: &str) -> Result<String> {
    let line = text.lines().find(|l| l.trim_start().starts_with("ssh-")).unwrap_or(text);
    crate::invite::parse_phone_key(line.trim()).map_err(|e| anyhow!("not a cowpoke's public key: {e}"))
}

/// A key given as `ssh-ed25519 AAAA…` or as the path of a `.pub` file.
pub fn read_key_arg(arg: &str) -> Result<String> {
    let path = Path::new(arg);
    if !arg.starts_with("ssh-") && path.is_file() {
        let text = std::fs::read_to_string(path).with_context(|| format!("couldn't read {arg}"))?;
        return parse_key(&text);
    }
    parse_key(arg)
}

// ---------------------------------------------------------------------------
// Trust: the receiving side's authorized_keys
// ---------------------------------------------------------------------------

/// The `authorized_keys` line that lets `name`'s key in, and only to
/// `cowpoke receive`. Quoted like the phone's (`invite::authorized_line`):
/// sh-quoted for the shell sshd runs it with, then escaped for the option's
/// double quotes.
pub fn authorized_line(exe: &Path, key: &str, name: &str) -> String {
    let sh_quoted = single_quote(&exe.display().to_string());
    let command = format!("{sh_quoted} cowpoke receive --from {}", sender(name))
        .replace('\\', r"\\")
        .replace('"', "\\\"");
    format!("command=\"{command}\",restrict {key} {COMMENT_PREFIX}{name}")
}

/// The trusted cowpoke a line belongs to, by its comment.
fn line_name(line: &str) -> Option<&str> {
    line.split_whitespace().last()?.strip_prefix(COMMENT_PREFIX)
}

fn has_key(line: &str, blob: &str) -> bool {
    line.split_whitespace().any(|w| w == blob)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Trust {
    Added,
    /// The same line was already there.
    Unchanged,
    /// `name` had another key, or this key had another name; the old line went.
    Replaced,
}

/// Let `key` in as `name`. Any other cowpoke line for the name or the key is
/// replaced; everything else in the file is kept as it was. The file is
/// copied to `<file>.yeehaw-backup` before it changes.
///
/// Refused when the key already has a line of someone else's (the owner's own
/// login, say): rewriting it would lock them out, and leaving it would let the
/// cowpoke past its forced command.
pub fn trust_in(path: &Path, exe: &Path, key: &str, name: &str) -> Result<Trust> {
    valid_name(name)?;
    let key = parse_key(key)?;
    let blob = key.split_whitespace().nth(1).unwrap_or_default().to_string();
    let line = authorized_line(exe, &key, name);
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.lines().any(|l| l == line) {
        return Ok(Trust::Unchanged);
    }
    if existing.lines().any(|l| has_key(l, &blob) && line_name(l).is_none()) {
        bail!(
            "that key already has a line in {} that isn't a cowpoke's; remove it first if it should only reach the cowpoke",
            path.display()
        );
    }
    let mut kept = Vec::new();
    let mut replaced = false;
    for l in existing.lines() {
        if line_name(l) == Some(name) || (line_name(l).is_some() && has_key(l, &blob)) {
            replaced = true;
        } else {
            kept.push(l);
        }
    }
    kept.push(&line);
    write_authorized(path, &existing, &kept)?;
    Ok(if replaced { Trust::Replaced } else { Trust::Added })
}

/// Stop letting `name` in. `false` when it wasn't trusted.
pub fn untrust_in(path: &Path, name: &str) -> Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let kept: Vec<&str> = existing.lines().filter(|l| line_name(l) != Some(name)).collect();
    if kept.len() == existing.lines().count() {
        return Ok(false);
    }
    write_authorized(path, &existing, &kept)?;
    Ok(true)
}

/// A trusted cowpoke's line in `authorized_keys`, and what may be wrong with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trusted {
    pub name: String,
    /// `SHA256:…`, or `?` when the key doesn't read.
    pub fingerprint: String,
    /// 1-based line number.
    pub line: usize,
    /// The yeehaw its forced command runs.
    pub exe: Option<String>,
    /// `exe` is gone (an upgrade moved it, say): mail from it fails.
    pub exe_missing: bool,
    /// The first other, non-cowpoke line with the same key (added by hand).
    pub also_on: Option<usize>,
}

impl Trusted {
    /// What the owner should know about this line, one sentence each.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.exe_missing {
            w.push(format!(
                "its forced command runs {}, which no longer exists, so its mail fails. Fix: run `yeehaw cowpoke pair {}` again, or `yeehaw cowpoke trust <its key> --as {}` here.",
                self.exe.as_deref().unwrap_or("?"),
                self.name,
                self.name
            ));
        }
        if let Some(other) = self.also_on {
            let (first, which) = if other < self.line {
                (other, "the other line, so this key gets past the forced command")
            } else {
                (self.line, "the cowpoke line, so the other line does nothing for this key")
            };
            w.push(format!(
                "its key is also on line {other}, which isn't a cowpoke's. sshd uses whichever line comes first: line {first}, {which}. Remove one of them."
            ));
        }
        w
    }
}

/// The trusted cowpokes in an `authorized_keys` file.
pub fn trusted_in(path: &Path) -> Vec<Trusted> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = existing.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let name = line_name(l)?;
            let key = l.split_whitespace().skip_while(|w| *w != "ssh-ed25519").take(2).collect::<Vec<_>>().join(" ");
            let fingerprint = crate::invite::fingerprint(&key).map(|f| format!("SHA256:{f}")).unwrap_or_else(|_| "?".into());
            let exe = forced_program(l);
            let exe_missing = exe.as_deref().is_some_and(|e| !Path::new(e).exists());
            let blob = key.split_whitespace().nth(1).unwrap_or_default();
            let also_on = lines
                .iter()
                .enumerate()
                .find(|(j, o)| *j != i && !blob.is_empty() && has_key(o, blob) && line_name(o).is_none() && !o.trim_start().starts_with('#'))
                .map(|(j, _)| j + 1);
            Some(Trusted { name: name.to_string(), fingerprint, line: i + 1, exe, exe_missing, also_on })
        })
        .collect()
}

/// The program a line's `command="…"` runs: its first shell word, unquoted.
/// Reads what [`authorized_line`] writes, and plain unquoted paths.
fn forced_program(line: &str) -> Option<String> {
    let rest = &line[line.find("command=\"")? + "command=\"".len()..];
    // The option's value, its `\"` and `\\` escapes undone.
    let mut cmd = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '\\' => cmd.push(chars.next()?),
            '"' => break,
            c => cmd.push(c),
        }
    }
    // Its first word, as sh reads it.
    let mut word = String::new();
    let mut chars = cmd.trim_start().chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    q => word.push(q),
                }
            },
            '\\' => word.push(chars.next()?),
            c if c.is_whitespace() => break,
            c => word.push(c),
        }
    }
    (!word.is_empty()).then_some(word)
}

fn write_authorized(path: &Path, before: &str, lines: &[&str]) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir)?;
            set_mode(dir, 0o700)?;
        }
    }
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".yeehaw-backup");
        crate::store::write_atomic_with_mode(Path::new(&backup), before.as_bytes(), 0o600)?;
    }
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    crate::store::write_atomic_with_mode(path, text.as_bytes(), 0o600)
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

pub fn authorized_keys() -> PathBuf {
    crate::invite::authorized_keys_path()
}

/// The yeehaw a forced command should run: a path that survives upgrades.
fn this_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("couldn't find this yeehaw binary")?;
    let home = dirs::home_dir().unwrap_or_default();
    let brew = [PathBuf::from("/opt/homebrew/bin/yeehaw"), PathBuf::from("/usr/local/bin/yeehaw")];
    Ok(stable_exe(&exe, &home, &brew))
}

/// `current_exe` can be a versioned path (a Homebrew Cellar, a cargo build)
/// that an upgrade removes, and the forced command then fails silently. So,
/// in order: `~/.local/bin/yeehaw` if it is or points to a yeehaw; for a
/// Cellar build, its prefix's `bin/yeehaw` (else the first of `brew_bins`
/// that exists); else `exe` itself.
fn stable_exe(exe: &Path, home: &Path, brew_bins: &[PathBuf]) -> PathBuf {
    let local = home.join(".local/bin/yeehaw");
    if is_a_yeehaw(&local) {
        return local;
    }
    let real = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    if let Some(prefix) = cellar_prefix(&real).or_else(|| cellar_prefix(exe)) {
        let candidates = std::iter::once(prefix.join("bin/yeehaw")).chain(brew_bins.iter().cloned());
        if let Some(bin) = candidates.into_iter().find(|b| is_a_yeehaw(b)) {
            return bin;
        }
    }
    exe.to_path_buf()
}

/// An executable file, or a link to one, named `yeehaw`.
fn is_a_yeehaw(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(real) = p.canonicalize() else { return false };
    real.file_name().is_some_and(|n| n == "yeehaw")
        && std::fs::metadata(&real).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `<prefix>` of `<prefix>/Cellar/<formula>/<version>/bin/yeehaw`.
fn cellar_prefix(exe: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = exe.components().collect();
    let at = parts.iter().rposition(|c| c.as_os_str() == "Cellar")?;
    Some(parts[..at].iter().collect())
}

pub fn trust(key: &str, name: &str) -> Result<Trust> {
    trust_in(&authorized_keys(), &this_exe()?, key, name)
}

// ---------------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------------

/// Reads one message, refusing one over [`MAX_MESSAGE`] rather than cutting
/// it short.
pub fn read_message(input: &mut impl Read) -> Result<String> {
    let mut buf = Vec::new();
    input.take(MAX_MESSAGE as u64 + 1).read_to_end(&mut buf).context("couldn't read the message")?;
    if buf.len() > MAX_MESSAGE {
        bail!("message too long: the most a cowpoke takes is {} KB; send a shorter one, or a path or link to the rest", MAX_MESSAGE / 1024);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// `cowpoke receive --from cowpoke@<name>`, the forced command of a trusted
/// cowpoke's key. Its only input is `args` (the forced command's, written at
/// trust time) and stdin; the command the client asked for is never looked
/// at. An empty message is a ping: it answers `ready` and queues nothing.
pub fn receive(args: &[String], input: &mut impl Read) -> Result<String> {
    receive_with(args, input, |from, text| Ok(cowpoke::say(from, text)?.line()))
}

/// [`receive`], handing an accepted message to `say` (which queues it and
/// wakes the cowpoke).
fn receive_with(args: &[String], input: &mut impl Read, say: impl FnOnce(&str, &str) -> Result<String>) -> Result<String> {
    let from = match args {
        [flag, who] if flag == "--from" => who,
        _ => bail!("usage: yeehaw cowpoke receive --from cowpoke@<name>  (the message on stdin)"),
    };
    let name = from.strip_prefix("cowpoke@").ok_or_else(|| anyhow!("receive only takes mail from cowpoke@<name>"))?;
    valid_name(name)?;
    let text = read_message(input)?;
    if text.trim().is_empty() {
        anyhow::ensure!(cowpoke::hired().is_some(), "no cowpoke hired on this barn");
        return Ok("ready".into());
    }
    let waiting = queued_from(from);
    if waiting >= MAX_QUEUED_PER_SENDER {
        bail!(
            "{waiting} of your messages are still waiting for this cowpoke (the most is {MAX_QUEUED_PER_SENDER}); try again once it has read some"
        );
    }
    say(from, &text)
}

/// How many undelivered messages one sender may leave in the inbox. Another
/// machine's cowpoke stuck in a loop shouldn't bury this one's owner.
pub const MAX_QUEUED_PER_SENDER: usize = 20;

/// Undelivered messages in the inbox from `from`, read from each envelope.
fn queued_from(from: &str) -> usize {
    let head = format!("<ranch-message from=\"{from}\"");
    cowpoke::pending()
        .iter()
        .filter(|p| {
            let mut first = [0u8; 160];
            std::fs::File::open(p).and_then(|mut f| f.read(&mut first)).is_ok_and(|n| first[..n].starts_with(head.as_bytes()))
        })
        .count()
}

/// sshd gives a forced command a thin PATH and no locale. The cowpoke's
/// window is found and started through tmux, which needs both (see
/// `gate::utf8_locale`). Set once, at the start of a single-threaded process.
pub fn prepare_forced_env() {
    std::env::set_var("PATH", crate::gate::child_path());
    if let Some(locale) = crate::gate::utf8_locale(|k| std::env::var(k).ok()) {
        std::env::set_var("LC_ALL", locale);
    }
}

// ---------------------------------------------------------------------------
// Neighbors: the cowpokes this one can reach
// ---------------------------------------------------------------------------

/// Where a neighbor's cowpoke is: `[user@]host[:port]`, IPv6 in brackets
/// when a port follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl Address {
    pub fn parse(s: &str) -> Result<Address> {
        let s = s.trim();
        let bad = || anyhow!("not a user@host[:port]: {s:?}");
        let (user, rest) = match s.split_once('@') {
            Some((u, r)) => (Some(u.to_string()), r),
            None => (None, s),
        };
        let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
            let (host, after) = inner.split_once(']').ok_or_else(bad)?;
            let port = match after {
                "" => None,
                p => Some(p.strip_prefix(':').ok_or_else(bad)?),
            };
            (host, port)
        } else {
            match rest.matches(':').count() {
                0 => (rest, None),
                1 => {
                    let (h, p) = rest.split_once(':').ok_or_else(bad)?;
                    (h, Some(p))
                }
                // A bare IPv6 address: no port.
                _ => (rest, None),
            }
        };
        let port = match port {
            None => None,
            Some(p) => Some(p.parse::<u16>().ok().filter(|&n| n > 0).ok_or_else(|| anyhow!("not a port: {p:?}"))?),
        };
        // Nothing an ssh argument or a shell would read specially, and no
        // leading `-`, which ssh would take for an option.
        let word = |w: &str, extra: &str| {
            !w.is_empty() && w.len() <= 253 && !w.starts_with('-') && w.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c) || extra.contains(c))
        };
        if user.as_deref().is_some_and(|u| !word(u, "")) || !word(host, ":%") {
            return Err(bad());
        }
        let ip = host.split('%').next().unwrap_or_default();
        if host.contains(':') && !ip.chars().all(|c| c.is_ascii_hexdigit() || ".:".contains(c)) {
            return Err(bad());
        }
        Ok(Address { user, host: host.to_string(), port })
    }

    /// `user@host`, as ssh takes it (the port goes in `-p`).
    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(u) = &self.user {
            write!(f, "{u}@")?;
        }
        match self.port {
            Some(p) if self.host.contains(':') => write!(f, "[{}]:{p}", self.host),
            Some(p) => write!(f, "{}:{p}", self.host),
            None => write!(f, "{}", self.host),
        }
    }
}

fn neighbors_path() -> PathBuf {
    cowpoke::dir().join("neighbors")
}

/// One `<name> <user@host[:port]>` per line; `#` starts a comment. A line
/// that doesn't read is skipped rather than failing the rest.
pub fn parse_neighbors(text: &str) -> Vec<(String, Address)> {
    text.lines()
        .filter_map(|l| {
            let l = l.split('#').next()?.trim();
            let mut words = l.split_whitespace();
            let (name, addr) = (words.next()?, words.next()?);
            if words.next().is_some() || valid_name(name).is_err() {
                return None;
            }
            Some((name.to_string(), Address::parse(addr).ok()?))
        })
        .collect()
}

fn format_neighbors(list: &[(String, Address)]) -> String {
    let mut out = String::from("# Cowpokes this one can reach: <name> <user@host[:port]>. See `yeehaw cowpoke neighbor`.\n");
    for (name, addr) in list {
        out.push_str(&format!("{name} {addr}\n"));
    }
    out
}

pub fn neighbors() -> Vec<(String, Address)> {
    parse_neighbors(&std::fs::read_to_string(neighbors_path()).unwrap_or_default())
}

pub fn neighbor(name: &str) -> Option<Address> {
    neighbors().into_iter().find(|(n, _)| n == name).map(|(_, a)| a)
}

/// Add `name`, or move it to `addr`.
pub fn add_neighbor(name: &str, addr: &Address) -> Result<()> {
    valid_name(name)?;
    let mut list: Vec<_> = neighbors().into_iter().filter(|(n, _)| n != name).collect();
    list.push((name.to_string(), addr.clone()));
    list.sort_by(|a, b| a.0.cmp(&b.0));
    crate::store::write_atomic(&neighbors_path(), &format_neighbors(&list))
}

pub fn remove_neighbor(name: &str) -> Result<bool> {
    let list = neighbors();
    let kept: Vec<_> = list.iter().filter(|(n, _)| n != name).cloned().collect();
    if kept.len() == list.len() {
        return Ok(false);
    }
    crate::store::write_atomic(&neighbors_path(), &format_neighbors(&kept))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// ssh's arguments for reaching `addr` as this cowpoke: its own key and
/// nothing else, its own `known_hosts` (a new host is remembered, a changed
/// one refused), and no user or system ssh config, so the owner's
/// `IdentityFile`s are never offered on the cowpoke's behalf.
pub fn ssh_args(key: &Path, known_hosts: &Path, addr: &Address) -> Vec<String> {
    let mut args: Vec<String> = vec!["-F".into(), "/dev/null".into(), "-T".into(), "-i".into(), key.display().to_string()];
    for opt in [
        "IdentitiesOnly=yes".to_string(),
        "BatchMode=yes".into(),
        "ConnectTimeout=10".into(),
        format!("UserKnownHostsFile={}", known_hosts.display()),
        "StrictHostKeyChecking=accept-new".into(),
        "LogLevel=ERROR".into(),
    ] {
        args.push("-o".into());
        args.push(opt);
    }
    if let Some(p) = addr.port {
        args.push("-p".into());
        args.push(p.to_string());
    }
    args.push("--".into());
    args.push(addr.destination());
    args.push(REMOTE_COMMAND.into());
    args
}

/// Drops ANSI escapes from what the other side printed.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for p in chars.by_ref() {
                if p.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Hand `text` to `name`'s cowpoke and return its answer (`✓ delivered`,
/// `queued: …`, or `ready` for an empty ping). Who it's from is not sent: the
/// other side's line for this key decides that.
fn deliver_to(name: &str, text: &str) -> Result<String> {
    valid_name(name)?;
    anyhow::ensure!(text.len() <= MAX_MESSAGE, "message too long: the most a cowpoke takes is {} KB", MAX_MESSAGE / 1024);
    let addr = neighbor(name).ok_or_else(|| anyhow!("no neighbor called {name}: yeehaw cowpoke pair {name} <user@host[:port]>"))?;
    let public = ensure_key()?;
    let mut child = Command::new("ssh")
        .args(ssh_args(&key_path(), &known_hosts_path(), &addr))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't run ssh")?;
    if let Some(mut input) = child.stdin.take() {
        // A refused connection closes the pipe early; ssh's status says why.
        let _ = input.write_all(text.as_bytes());
    }
    let out = child.wait_with_output()?;
    let stdout = plain(&String::from_utf8_lossy(&out.stdout));
    let stderr = plain(&String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        return Ok(stdout);
    }
    if stderr.contains("Permission denied") {
        bail!(
            "{name} ({addr}) doesn't let this cowpoke in. On {name}, run: yeehaw cowpoke trust {} --as {}",
            single_quote(&parse_key(&public).unwrap_or(public)),
            local_name()
        );
    }
    // The shell sshd runs the forced command with found nothing to run: the
    // yeehaw it names is gone, usually moved by an upgrade.
    if out.status.code() == Some(127) {
        bail!(
            "{name} lets this cowpoke in but can't run its yeehaw ({}). On {name}, `yeehaw cowpoke trusted` shows the fix",
            last_line(&stderr)
        );
    }
    if out.status.code() == Some(255) {
        bail!("couldn't reach {name} at {addr}: {}", last_line(&stderr));
    }
    let why = stderr.trim_start_matches("Error:").trim();
    bail!("{name} refused it: {}", if why.is_empty() { "no reason given" } else { why })
}

fn last_line(s: &str) -> &str {
    s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no answer").trim()
}

/// Send `text` to the neighbor `name`.
pub fn send(name: &str, text: &str) -> Result<String> {
    anyhow::ensure!(!text.trim().is_empty(), "nothing to say");
    deliver_to(name, text)
}

/// Check that `name` lets this cowpoke in and has a cowpoke to take mail.
pub fn ping(name: &str) -> Result<String> {
    deliver_to(name, "")
}

/// For `list_cowpokes` and `yeehaw cowpoke neighbor list`.
pub fn list_text() -> String {
    let mut out = format!("This cowpoke is \"{}\" to the others.\n", local_name());
    let n = neighbors();
    if n.is_empty() {
        out.push_str("\nNo neighbors yet: no other cowpoke can be reached from here. Your owner adds one with `yeehaw cowpoke pair <name> <user@host>`.\n");
    } else {
        out.push_str("\nNeighbors (send_to_cowpoke reaches these):\n");
        for (name, addr) in &n {
            out.push_str(&format!("- {name}: {addr}\n"));
        }
    }
    let t = trusted_in(&authorized_keys());
    if t.is_empty() {
        out.push_str("\nNo other cowpoke can send mail here yet.\n");
    } else {
        out.push_str("\nTrusted here (their mail arrives as from=\"cowpoke@<name>\"):\n");
        for c in &t {
            out.push_str(&format!("- {} ({})\n", c.name, c.fingerprint));
            for w in c.warnings() {
                out.push_str(&format!("  warning: {w}\n"));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

/// A pairing's target: a ranch barn's name, or `user@host[:port]`. A barn
/// brings its ssh key along for the owner's own ssh.
fn resolve_target(target: &str) -> Result<(Address, Option<String>)> {
    if !target.contains('@') {
        let barn = config::load_barns()
            .into_iter()
            .find(|b| b.name == target && !config::is_local_barn(b) && b.host.as_deref().is_some_and(|h| !h.is_empty()));
        if let Some(b) = barn {
            let host = b.host.unwrap_or_default();
            let mut addr = Address::parse(&host)?;
            addr.user = b.user.or(addr.user);
            addr.port = b.port.filter(|&p| p != 22).or(addr.port);
            return Ok((addr, b.identity_file));
        }
    }
    Ok((Address::parse(target)?, None))
}

/// How another machine reaches this one, when the owner hasn't said: this
/// barn's own host in the ranch if it has one, else what the other side saw
/// this machine connect from (`seen`), else its hostname.
fn back_address(given: Option<&str>, seen: Option<&str>) -> Result<Address> {
    if let Some(g) = given {
        return Address::parse(g);
    }
    let user = Some(crate::invite::user_name());
    let own = config::this_barn_name().and_then(|n| config::load_barns().into_iter().find(|b| b.name == n)).and_then(|b| {
        let host = b.host.filter(|h| !h.is_empty())?;
        let mut a = Address::parse(&host).ok()?;
        a.user = b.user.or_else(|| user.clone());
        a.port = b.port.filter(|&p| p != 22);
        Some(a)
    });
    if let Some(a) = own {
        return Ok(a);
    }
    let host = seen.filter(|s| !s.is_empty()).map(str::to_string).or_else(full_hostname).ok_or_else(|| anyhow!("can't tell this machine's address; pass --back user@host[:port]"))?;
    Ok(Address { user, host, port: None })
}

fn full_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `len` bytes into the buffer.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let h = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!h.is_empty()).then_some(h)
}

/// Runs `cmd` on `addr` with the owner's own ssh, never prompting.
fn owner_ssh(addr: &Address, identity: Option<&str>, cmd: &str) -> Result<std::process::Output> {
    let mut c = Command::new("ssh");
    c.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
    if let Some(p) = addr.port {
        c.args(["-p", &p.to_string()]);
    }
    if let Some(i) = identity {
        c.args(["-i", i]);
    }
    c.arg("--").arg(addr.destination()).arg(cmd).stdin(Stdio::null());
    c.output().context("couldn't run ssh")
}

/// Finds the other machine's yeehaw, by absolute path: sshd runs commands
/// with a thin PATH that usually lacks `~/.local/bin`. Wrapped in `sh -c`
/// because the login shell over there may not be a POSIX one.
const FIND_YEEHAW: &str = r#"sh -c 'y="$HOME/.local/bin/yeehaw"; [ -x "$y" ] || y=$("${SHELL:-/bin/sh}" -lc "command -v yeehaw" </dev/null 2>/dev/null | tail -n 1); echo "yeehaw=$y"; echo "from=${SSH_CONNECTION%% *}"'"#;

/// The options of `yeehaw cowpoke pair`.
pub struct Pair {
    /// What this machine calls the other cowpoke.
    pub name: String,
    /// A barn name, or `user@host[:port]`.
    pub target: String,
    /// How the other machine reaches this one.
    pub back: Option<String>,
    /// The other cowpoke's public key, when pairing by hand.
    pub key: Option<String>,
    /// What the other machine calls this one, when pairing by hand.
    pub called: Option<String>,
}

/// Pair with another machine's cowpoke so each can mail the other.
///
/// With the other side's key in hand (`--key`, the line printed by a pairing
/// that couldn't reach here), it trusts that key and adds the neighbor, and
/// prints what to run back there. Otherwise, when the owner's own ssh reaches
/// the target, it does both sides: fetches that cowpoke's key, has it trust
/// this one's and add this machine as a neighbor, does the same here, and
/// pings each way. When it can't reach, it adds the neighbor here and prints
/// the one line to run there.
pub fn pair(p: &Pair) -> Result<String> {
    valid_name(&p.name)?;
    let (addr, identity) = resolve_target(&p.target)?;
    let me = match &p.called {
        Some(c) => {
            valid_name(c)?;
            c.clone()
        }
        None => local_name(),
    };
    let my_key = parse_key(&ensure_key()?)?;

    if let Some(key) = &p.key {
        let t = trust(&read_key_arg(key)?, &p.name)?;
        add_neighbor(&p.name, &addr)?;
        return Ok(format!(
            "{} {}'s cowpoke here, reached at {addr}.\nTo finish, run this on {}:\n\n  yeehaw cowpoke trust {} --as {me}\n",
            trust_word(&t),
            p.name,
            p.name,
            single_quote(&my_key)
        ));
    }

    let found = owner_ssh(&addr, identity.as_deref(), FIND_YEEHAW)?;
    if found.status.code() == Some(255) {
        add_neighbor(&p.name, &addr)?;
        let back = back_address(p.back.as_deref(), None)?;
        return Ok(format!(
            "Your own ssh can't reach {addr} ({}), so this side is done by hand.\n\
             Added {} as a neighbor here. Now run this on {}, then the line it prints back here:\n\n  \
             yeehaw cowpoke pair {me} {} --key {} --called {}\n\n\
             If {} reaches this machine some other way than {back}, change that part.\n",
            last_line(&plain(&String::from_utf8_lossy(&found.stderr))),
            p.name,
            p.name,
            single_quote(&back.to_string()),
            single_quote(&my_key),
            p.name,
            p.name,
        ));
    }
    let report = String::from_utf8_lossy(&found.stdout);
    let field = |k: &str| report.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let yeehaw = field("yeehaw=")
        .filter(|y| y.starts_with('/'))
        .ok_or_else(|| anyhow!("reached {addr} but found no yeehaw there (tried ~/.local/bin/yeehaw and a login shell's PATH); install it first"))?;
    let back = back_address(p.back.as_deref(), field("from=").as_deref())?;
    let remote = |args: &str| -> Result<String> {
        let out = owner_ssh(&addr, identity.as_deref(), &format!("{} {args}", single_quote(&yeehaw)))?;
        let text = plain(&String::from_utf8_lossy(&out.stdout));
        if out.status.success() {
            Ok(text)
        } else {
            let err = plain(&String::from_utf8_lossy(&out.stderr));
            bail!("on {}, `yeehaw {args}` failed: {}", p.name, last_line(&err))
        }
    };
    let their_key = remote("cowpoke key")
        .map_err(|e| anyhow!("{e}\nThe yeehaw there ({yeehaw}) may be too old for cowpoke mail; update it there and try again"))
        .and_then(|k| parse_key(&k))?;
    remote(&format!("cowpoke pair {me} {} --key {} --called {}", single_quote(&back.to_string()), single_quote(&my_key), p.name))?;
    let t = trust(&their_key, &p.name)?;
    add_neighbor(&p.name, &addr)?;

    let mut out = format!(
        "On {}: trusts this cowpoke as \"{me}\" and reaches it at {back}.\nHere: {} \"{}\", reached at {addr}.\n",
        p.name,
        trust_word(&t).to_lowercase(),
        p.name
    );
    match ping(&p.name) {
        Ok(a) => out.push_str(&format!("\x1b[32m✓\x1b[0m {me} → {}: {a}\n", p.name)),
        Err(e) => out.push_str(&format!("\x1b[31m✗\x1b[0m {me} → {}: {e}\n", p.name)),
    }
    match remote(&format!("cowpoke ping {me}")) {
        // `cowpoke ping` answers `<name>: <answer>`; the arrow already names it.
        Ok(a) => {
            let a = a.strip_prefix(&format!("{me}: ")).unwrap_or(&a);
            out.push_str(&format!("\x1b[32m✓\x1b[0m {} → {me}: {a}\n", p.name))
        }
        Err(e) => out.push_str(&format!(
            "\x1b[31m✗\x1b[0m {} → {me}: {e}\n  If {} reaches this machine some other way, on {} run: yeehaw cowpoke neighbor add {me} <user@host[:port]>\n",
            p.name, p.name, p.name
        )),
    }
    Ok(out)
}

fn trust_word(t: &Trust) -> &'static str {
    match t {
        Trust::Added => "Trusted",
        Trust::Unchanged => "Already trusted",
        Trust::Replaced => "Trusted (replacing an older key)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAgZ0/jQfMh50+aIvi0pw3fdRr3rpcU1TeMfBwvRhVgC";
    const KEY2: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFKT4kNEyZsy18pGCBtV8+LKVXGZgrRImYVp+gJyuw9d";

    #[test]
    fn names_are_short_plain_and_never_another_sender() {
        for ok in ["porch", "saddlebag", "loft-air-2", "a", &"x".repeat(40)] {
            assert!(valid_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "owner", "session", "worm", "cowpoke", "yeehaw", "Porch", "session:3", "session@porch", "cowpoke@porch",
            "worm:nightly", "a b", "-porch", "porch-", "porch\"", "por.ch", "pörch", "owner\n", &"x".repeat(41),
        ] {
            assert!(valid_name(bad).is_err(), "should refuse {bad:?}");
        }
        assert_eq!(sender("porch"), "cowpoke@porch");
        assert!(cowpoke::valid_from(&sender("saddlebag")));
    }

    #[test]
    fn this_cowpoke_is_named_after_its_barn() {
        assert_eq!(slug("Loft Air"), "loft-air");
        assert_eq!(slug("porch.local"), "porch-local");
        assert_eq!(slug("  --Dusty's  Mac--"), "dusty-s-mac");
        assert_eq!(slug(&"a".repeat(60)).len(), 40);
    }

    /// Runs the forced command through `sh`, as sshd does, and returns argv.
    fn argv_of(line: &str) -> Vec<String> {
        let opt = line.strip_prefix("command=\"").unwrap();
        let (cmd, _) = opt.split_once("\",restrict ").unwrap();
        let unescaped = cmd.replace("\\\"", "\"").replace("\\\\", "\\");
        let out = Command::new("sh").arg("-c").arg(format!("for a in {unescaped}; do printf '%s\\0' \"$a\"; done")).output().unwrap();
        String::from_utf8(out.stdout).unwrap().split('\0').filter(|s| !s.is_empty()).map(String::from).collect()
    }

    #[test]
    fn the_key_line_forces_receive_with_the_name() {
        let line = authorized_line(Path::new("/home/alex/.local/bin/yeehaw"), KEY, "porch");
        assert_eq!(
            line,
            format!("command=\"'/home/alex/.local/bin/yeehaw' cowpoke receive --from cowpoke@porch\",restrict {KEY} yeehaw-cowpoke:porch")
        );
        assert_eq!(argv_of(&line), ["/home/alex/.local/bin/yeehaw", "cowpoke", "receive", "--from", "cowpoke@porch"]);
    }

    #[test]
    fn odd_paths_survive_the_quoting() {
        for exe in ["/Apps/my \"yee\" haw/yeehaw", "/opt/it's here/yeehaw", "/x/back\\slash/$HOME/`id`/yeehaw"] {
            let line = authorized_line(Path::new(exe), KEY, "saddlebag");
            assert_eq!(argv_of(&line), [exe, "cowpoke", "receive", "--from", "cowpoke@saddlebag"], "{line}");
            assert!(line.ends_with(&format!(",restrict {KEY} yeehaw-cowpoke:saddlebag")));
        }
    }

    #[test]
    fn trusting_twice_changes_nothing_and_untrust_takes_only_that_line() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("ssh/authorized_keys");
        let exe = Path::new("/x/yeehaw");
        assert_eq!(trust_in(&f, exe, KEY, "porch").unwrap(), Trust::Added);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

        // The owner's own key and options stay exactly as they were.
        let mine = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwner alex@example.com";
        let text = format!("{mine}\n{}", std::fs::read_to_string(&f).unwrap());
        std::fs::write(&f, &text).unwrap();
        assert_eq!(trust_in(&f, exe, &format!("{KEY} some comment"), "porch").unwrap(), Trust::Unchanged);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), text);

        assert_eq!(trust_in(&f, exe, KEY2, "saddlebag").unwrap(), Trust::Added);
        let backup = d.path().join("ssh/authorized_keys.yeehaw-backup");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text, "backed up before the change");
        // A new key for porch replaces its old line.
        assert_eq!(trust_in(&f, exe, KEY2, "porch").unwrap(), Trust::Replaced);
        let now = std::fs::read_to_string(&f).unwrap();
        assert_eq!(now.lines().count(), 2, "{now}");
        assert!(now.starts_with(mine) && now.contains("yeehaw-cowpoke:porch") && !now.contains("yeehaw-cowpoke:saddlebag"));
        assert_eq!(trusted_in(&f).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["porch"]);
        assert!(trusted_in(&f)[0].fingerprint.starts_with("SHA256:"));

        assert!(untrust_in(&f, "porch").unwrap());
        assert!(!untrust_in(&f, "porch").unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), format!("{mine}\n"));
    }

    #[test]
    fn a_key_with_a_line_of_its_own_is_not_taken_over() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("authorized_keys");
        std::fs::write(&f, format!("{KEY} alex@example.com\n")).unwrap();
        assert!(trust_in(&f, Path::new("/x/yeehaw"), KEY, "porch").is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), format!("{KEY} alex@example.com\n"));
        assert!(trust_in(&f, Path::new("/x/yeehaw"), "ssh-rsa AAAAB3Nza", "porch").is_err());
        assert!(trust_in(&f, Path::new("/x/yeehaw"), KEY2, "owner").is_err());
    }

    fn make_yeehaw(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_forced_command_runs_a_yeehaw_that_survives_upgrades() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let home = root.join("home/alex");
        std::fs::create_dir_all(&home).unwrap();
        let prefix = root.join("brew");
        let cellar = prefix.join("Cellar/yeehaw/0.1.32/bin/yeehaw");
        make_yeehaw(&cellar);
        let none: [PathBuf; 0] = [];

        // A cargo build, with nothing else installed: itself.
        let build = root.join("src/yeehaw/target/release/yeehaw");
        make_yeehaw(&build);
        assert_eq!(stable_exe(&build, &home, &none), build);
        // A Cellar build whose prefix has no bin/yeehaw: the fallbacks, else itself.
        assert_eq!(stable_exe(&cellar, &home, &none), cellar);
        let other_bin = root.join("usr-local/bin/yeehaw");
        std::os::unix::fs::symlink(&cellar, {
            std::fs::create_dir_all(other_bin.parent().unwrap()).unwrap();
            &other_bin
        })
        .unwrap();
        assert_eq!(stable_exe(&cellar, &home, &[root.join("nope/bin/yeehaw"), other_bin.clone()]), other_bin);
        // The prefix's own bin/yeehaw link comes first.
        let brew_bin = prefix.join("bin/yeehaw");
        std::fs::create_dir_all(brew_bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("../Cellar/yeehaw/0.1.32/bin/yeehaw", &brew_bin).unwrap();
        assert_eq!(stable_exe(&cellar, &home, &[other_bin.clone()]), brew_bin);
        // Run through the link, current_exe may already be the link: same answer.
        assert_eq!(stable_exe(&brew_bin, &home, &none), brew_bin);

        // ~/.local/bin/yeehaw that isn't a yeehaw (a link to something else,
        // or not executable) doesn't count.
        let local = home.join(".local/bin/yeehaw");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        let other = root.join("other-tool");
        make_yeehaw(&other);
        std::os::unix::fs::symlink(&other, &local).unwrap();
        assert_eq!(stable_exe(&cellar, &home, &none), brew_bin);
        std::fs::remove_file(&local).unwrap();
        std::fs::write(&local, "not executable").unwrap();
        assert_eq!(stable_exe(&build, &home, &none), build);
        // A real one, as a file or a link, wins over everything.
        std::fs::remove_file(&local).unwrap();
        make_yeehaw(&local);
        assert_eq!(stable_exe(&cellar, &home, &none), local);
        assert_eq!(stable_exe(&build, &home, &none), local);
        std::fs::remove_file(&local).unwrap();
        std::os::unix::fs::symlink(&cellar, &local).unwrap();
        assert_eq!(stable_exe(&build, &home, &none), local);

        assert_eq!(cellar_prefix(Path::new("/opt/homebrew/Cellar/yeehaw/0.1.32/bin/yeehaw")), Some(PathBuf::from("/opt/homebrew")));
        assert_eq!(cellar_prefix(Path::new("/home/alex/.cargo/bin/yeehaw")), None);
    }

    #[test]
    fn the_forced_program_reads_back_from_any_line_we_write() {
        for exe in ["/home/alex/.local/bin/yeehaw", "/Apps/my \"yee\" haw/yeehaw", "/opt/it's here/yeehaw", "/x/back\\slash/$HOME/yeehaw"] {
            let line = authorized_line(Path::new(exe), KEY, "porch");
            assert_eq!(forced_program(&line).as_deref(), Some(exe), "{line}");
        }
        assert_eq!(forced_program(&format!("command=\"/usr/bin/yeehaw cowpoke receive --from cowpoke@porch\" {KEY}")).as_deref(), Some("/usr/bin/yeehaw"));
        assert_eq!(forced_program(&format!("{KEY} alex@example.com")), None);
    }

    #[test]
    fn trusted_flags_a_yeehaw_that_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("authorized_keys");
        let here = d.path().join("bin/yeehaw");
        make_yeehaw(&here);
        let gone = d.path().join("Cellar/yeehaw/0.1.31/bin/yeehaw");
        trust_in(&f, &here, KEY, "porch").unwrap();
        trust_in(&f, &gone, KEY2, "saddlebag").unwrap();
        let t = trusted_in(&f);
        assert!(t[0].warnings().is_empty(), "{:?}", t[0]);
        assert!(t[1].exe_missing);
        let w = t[1].warnings().join(" ");
        assert!(w.contains("no longer exists") && w.contains(&gone.display().to_string()) && w.contains("yeehaw cowpoke pair saddlebag"), "{w}");
        // Trusting again from a yeehaw that exists fixes it.
        assert_eq!(trust_in(&f, &here, KEY2, "saddlebag").unwrap(), Trust::Replaced);
        assert!(trusted_in(&f).iter().all(|c| c.warnings().is_empty()));
    }

    #[test]
    fn trusted_says_which_line_sshd_uses_when_a_key_is_on_two() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("authorized_keys");
        let exe = d.path().join("yeehaw");
        make_yeehaw(&exe);
        trust_in(&f, &exe, KEY, "porch").unwrap();
        let cowpoke_line = std::fs::read_to_string(&f).unwrap();
        let by_hand = format!("{KEY} alex@example.com\n");

        // Added by hand after it: the cowpoke line comes first and wins.
        std::fs::write(&f, format!("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOwner alex@example.com\n{cowpoke_line}{by_hand}")).unwrap();
        let t = trusted_in(&f);
        assert_eq!((t[0].line, t[0].also_on), (2, Some(3)));
        let w = t[0].warnings().join(" ");
        assert!(w.contains("also on line 3") && w.contains("whichever line comes first: line 2, the cowpoke line"), "{w}");

        // Added by hand before it: the unrestricted line wins.
        std::fs::write(&f, format!("{by_hand}{cowpoke_line}")).unwrap();
        let w = trusted_in(&f)[0].warnings().join(" ");
        assert!(w.contains("also on line 1") && w.contains("line 1, the other line, so this key gets past the forced command"), "{w}");

        // A commented-out copy isn't a line sshd reads.
        std::fs::write(&f, format!("# {by_hand}{cowpoke_line}")).unwrap();
        assert!(trusted_in(&f)[0].warnings().is_empty());
    }

    #[test]
    fn one_sender_may_leave_at_most_twenty_messages_waiting() {
        crate::testing::with_temp_ranch(|_| {
            let mut cfg = config::load_config();
            cfg.cowpoke = Some(crate::types::CowpokeConfig { name: "Dusty".into(), harness: Default::default() });
            config::save_config(&cfg).unwrap();
            let inbox = cowpoke::inbox_dir();
            std::fs::create_dir_all(&inbox).unwrap();
            let put = |i: usize, from: &str| {
                std::fs::write(inbox.join(format!("{i:024}-1.msg")), cowpoke::envelope(from, "2026-01-01 09:00", "hi")).unwrap();
            };
            for i in 0..MAX_QUEUED_PER_SENDER {
                put(i, "cowpoke@porch");
            }
            // Others' mail doesn't count against porch, nor porch's against them;
            // a name that only starts the same is someone else.
            put(100, "alex");
            put(101, "cowpoke@porch-2");
            assert_eq!(queued_from("cowpoke@porch"), 20);
            assert_eq!(queued_from("cowpoke@porch-2"), 1);

            let args = |w: &str| vec!["--from".to_string(), w.to_string()];
            // Queues without waking anything: no tmux from a unit test.
            let n = std::cell::Cell::new(200);
            let receive = |a: &[String], text: &str| {
                receive_with(a, &mut text.as_bytes(), |from, text| {
                    n.set(n.get() + 1);
                    put(n.get(), from);
                    let _ = text;
                    Ok("queued".into())
                })
            };
            let err = receive(&args("cowpoke@porch"), "one more").unwrap_err().to_string();
            assert!(err.contains("20 of your messages are still waiting"), "{err}");
            assert_eq!(cowpoke::pending().len(), 22, "nothing queued");
            // A ping still answers; another sender still gets through to the queue.
            assert_eq!(receive(&args("cowpoke@porch"), "").unwrap(), "ready");
            assert_eq!(receive(&args("cowpoke@saddlebag"), "howdy").unwrap(), "queued");
            assert_eq!(queued_from("cowpoke@saddlebag"), 1);

            // Once one is read, porch can send again.
            std::fs::remove_file(inbox.join(format!("{:024}-1.msg", 0))).unwrap();
            assert_eq!(receive(&args("cowpoke@porch"), "one more").unwrap(), "queued");
            assert_eq!(queued_from("cowpoke@porch"), 20);
        });
    }

    #[test]
    fn a_message_over_the_cap_is_refused_whole() {
        let ok = "x".repeat(MAX_MESSAGE);
        assert_eq!(read_message(&mut ok.as_bytes()).unwrap().len(), MAX_MESSAGE);
        let big = "x".repeat(MAX_MESSAGE + 1);
        let err = read_message(&mut big.as_bytes()).unwrap_err().to_string();
        assert!(err.contains("too long") && err.contains("64 KB"), "{err}");
    }

    #[test]
    fn receive_takes_its_sender_only_from_its_own_arguments() {
        crate::testing::with_temp_ranch(|_| {
            let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            for bad in [
                args(&["--from", "owner"]),
                args(&["--from", "cowpoke@owner"]),
                args(&["--from", "session@porch:3"]),
                args(&["--from", "cowpoke@porch", "--from", "owner"]),
                args(&["--from"]),
                args(&[]),
            ] {
                assert!(receive(&bad, &mut "hi".as_bytes()).is_err(), "{bad:?}");
            }
            // Past the arguments, nothing is hired here, so it stops there.
            let err = receive(&args(&["--from", "cowpoke@porch"]), &mut "hi".as_bytes()).unwrap_err().to_string();
            assert!(err.contains("no cowpoke hired"), "{err}");
            let big = "x".repeat(MAX_MESSAGE + 1);
            assert!(receive(&args(&["--from", "cowpoke@porch"]), &mut big.as_bytes()).unwrap_err().to_string().contains("too long"));
        });
    }

    #[test]
    fn addresses_read_with_and_without_ports() {
        let a = Address::parse("alex@saddlebag.example.com").unwrap();
        assert_eq!((a.user.as_deref(), a.host.as_str(), a.port), (Some("alex"), "saddlebag.example.com", None));
        let a = Address::parse("dusty@192.0.2.10:2222").unwrap();
        assert_eq!((a.host.as_str(), a.port), ("192.0.2.10", Some(2222)));
        assert_eq!(a.to_string(), "dusty@192.0.2.10:2222");
        assert_eq!(a.destination(), "dusty@192.0.2.10");
        let a = Address::parse("alex@[2001:db8::7]:2200").unwrap();
        assert_eq!((a.host.as_str(), a.port), ("2001:db8::7", Some(2200)));
        assert_eq!(a.to_string(), "alex@[2001:db8::7]:2200");
        assert_eq!(Address::parse("alex@2001:db8::7").unwrap().port, None);
        assert_eq!(Address::parse("porch.example.com").unwrap().user, None);
        for bad in [
            "", "alex@", "@host", "alex@-oProxyCommand=sh", "-x@host", "alex@host:0", "alex@host:99999", "alex@host:x",
            "alex@ho st", "alex@host;id", "a@b@c", "alex@[2001:db8::7", "alex@[::1]x", "alex@$(id)", "alex@host'",
        ] {
            assert!(Address::parse(bad).is_err(), "should refuse {bad:?}");
        }
    }

    #[test]
    fn the_neighbors_file_reads_ports_and_skips_junk() {
        let text = "# comment\nsaddlebag alex@saddlebag.example.com\nporch dusty@203.0.113.5:2222  # the porch\n\
                    bad name x@y\nowner alex@198.51.100.1\nloft alex@[2001:db8::2]:22\nbroken alex@host:nope\n";
        let got = parse_neighbors(text);
        let names: Vec<_> = got.iter().map(|(n, a)| format!("{n}={a}")).collect();
        assert_eq!(names, ["saddlebag=alex@saddlebag.example.com", "porch=dusty@203.0.113.5:2222", "loft=alex@[2001:db8::2]:22"]);
        assert_eq!(parse_neighbors(&format_neighbors(&got)), got, "round-trips");
    }

    #[test]
    fn neighbors_are_added_moved_and_removed() {
        crate::testing::with_temp_ranch(|_| {
            add_neighbor("saddlebag", &Address::parse("alex@192.0.2.4").unwrap()).unwrap();
            add_neighbor("porch", &Address::parse("alex@192.0.2.5:2222").unwrap()).unwrap();
            add_neighbor("saddlebag", &Address::parse("alex@192.0.2.6").unwrap()).unwrap();
            assert_eq!(neighbor("saddlebag").unwrap().host, "192.0.2.6");
            assert_eq!(neighbors().len(), 2);
            assert!(remove_neighbor("porch").unwrap());
            assert!(!remove_neighbor("porch").unwrap());
            assert!(add_neighbor("owner", &Address::parse("alex@192.0.2.7").unwrap()).is_err());
        });
    }

    #[test]
    fn ssh_uses_only_the_cowpokes_key_and_known_hosts() {
        let a = ssh_args(Path::new("/r/cowpoke/id_ed25519"), Path::new("/r/cowpoke/known_hosts"), &Address::parse("alex@[2001:db8::3]:2200").unwrap());
        let s = a.join(" ");
        for want in [
            "-F /dev/null", "-T", "-i /r/cowpoke/id_ed25519", "-o IdentitiesOnly=yes", "-o BatchMode=yes", "-o ConnectTimeout=10",
            "-o UserKnownHostsFile=/r/cowpoke/known_hosts", "-o StrictHostKeyChecking=accept-new", "-p 2200",
        ] {
            assert!(s.contains(want), "missing {want}: {s}");
        }
        assert_eq!(a[a.len() - 3..], ["--", "alex@2001:db8::3", REMOTE_COMMAND]);
        assert!(!s.contains("owner") && !s.contains("cowpoke@"), "the sender's name is never sent: {s}");
        let a = ssh_args(Path::new("/k"), Path::new("/h"), &Address::parse("alex@porch.example.com").unwrap());
        assert!(!a.contains(&"-p".to_string()));
    }

    #[test]
    fn a_hand_pairing_finds_the_key_in_a_file_or_a_line() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("id_ed25519.pub");
        std::fs::write(&f, format!("{KEY} yeehaw-cowpoke@porch\n")).unwrap();
        assert_eq!(read_key_arg(&f.display().to_string()).unwrap(), KEY);
        assert_eq!(read_key_arg(&format!("{KEY} yeehaw-cowpoke@porch")).unwrap(), KEY);
        assert!(read_key_arg("/no/such/file").is_err());
    }

    #[test]
    fn what_the_other_side_prints_loses_its_colours() {
        assert_eq!(plain("\x1b[32m✓\x1b[0m delivered\n"), "✓ delivered");
        assert_eq!(plain("\x1b[31mError:\x1b[0m message too long"), "Error: message too long");
    }
}
