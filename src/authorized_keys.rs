//! What the phone's `gate` line and cowpoke mail's `receive` lines share
//! about `~/.ssh/authorized_keys`: quoting a forced command the way sshd reads
//! it, reading and rewriting the file without ever losing the owner's lines,
//! and naming a yeehaw that survives upgrades.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::tmux::single_quote;

/// `command="<exe> <args>"`, quoted for sshd and then for the shell it runs
/// the command with.
///
/// `exe` is sh-quoted (`'…'`, with `'\''` for an apostrophe). sshd's
/// `command="…"` value unescapes only `\"` (OpenSSH's `opt_dequote`); every
/// other backslash reaches the shell as written. So only `"` is escaped here:
/// doubling backslashes too would break the `'\''` sequences. A newline can't
/// be written at all, as the file is one key per line.
pub fn forced_command(exe: &Path, args: &str) -> Result<String> {
    let command = format!("{} {args}", single_quote(&exe.display().to_string()));
    if command.contains(['\n', '\r', '\0']) {
        bail!("can't write a forced command for {}: the path holds a line break", exe.display());
    }
    Ok(format!("command=\"{}\"", command.replace('"', "\\\"")))
}

/// The forced command of an `authorized_keys` line, unescaped as sshd does,
/// and the rest of the line after its closing quote.
pub fn read_forced_command(line: &str) -> Option<(String, &str)> {
    let rest = line.strip_prefix("command=\"")?;
    let mut cmd = String::new();
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(|&(_, n)| n == '"') => {
                chars.next();
                cmd.push('"');
            }
            '"' => return Some((cmd, &rest[i + 1..])),
            c => cmd.push(c),
        }
    }
    None
}

/// The first word of a shell command, as sh reads it: enough for the
/// `'…'` / `'\''` quoting [`forced_command`] writes, and plain words.
pub fn first_word(cmd: &str) -> Option<String> {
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

/// The file's text. Only a missing file reads as empty: one that can't be
/// read (permissions, not UTF-8) is an error, never a reason to rewrite it
/// with only our own lines.
pub fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("couldn't read {}; left it as it is", path.display())),
    }
}

/// Creates the file's folder (0700, like `~/.ssh`) if it isn't there.
pub fn ensure_dir(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir)?;
            set_mode(dir, 0o700)?;
        }
    }
    Ok(())
}

pub fn set_mode(p: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// An exclusive `flock` on a file beside `path` (`<path>.yeehaw-lock`), held
/// until dropped. Two yeehaws editing the same file (a pairing and a phone
/// joining, say) take turns rather than one undoing the other.
pub struct Lock(#[allow(dead_code)] File);

impl Lock {
    pub fn take(path: &Path) -> Result<Lock> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        ensure_dir(path)?;
        let mut name = path.as_os_str().to_owned();
        name.push(".yeehaw-lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&name)
            .with_context(|| format!("couldn't open {}", Path::new(&name).display()))?;
        // SAFETY: flock on a descriptor this File owns; released when it closes.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| format!("couldn't lock {}", path.display()));
        }
        Ok(Lock(file))
    }
}

// ---------------------------------------------------------------------------
// A yeehaw that survives upgrades
// ---------------------------------------------------------------------------

/// The yeehaw a forced command should run.
pub fn stable_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("couldn't find this yeehaw binary")?;
    let home = dirs::home_dir().unwrap_or_default();
    let brew = [PathBuf::from("/opt/homebrew/bin/yeehaw"), PathBuf::from("/usr/local/bin/yeehaw")];
    Ok(stable_exe_for(&exe, &home, &brew))
}

/// `current_exe` can be a versioned path (a Homebrew Cellar, a cargo build)
/// that an upgrade removes, and the forced command then fails silently. So,
/// in order:
///
/// - `~/.local/bin/yeehaw` when it is this very binary (the same file, or a
///   link to it): the path `install.sh` keeps replacing in place. Not merely
///   any yeehaw there: an older one left behind by an earlier install may not
///   know the command the line runs. Asking it its version would mean
///   running another binary on every trust, which this avoids.
/// - for a Cellar build, its prefix's `bin/yeehaw` link (else the first of
///   `brew_bins` that is a yeehaw), which `brew upgrade` repoints.
/// - else `exe` itself.
pub fn stable_exe_for(exe: &Path, home: &Path, brew_bins: &[PathBuf]) -> PathBuf {
    let local = home.join(".local/bin/yeehaw");
    if same_file(&local, exe) {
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

/// Both paths, links followed, are the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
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

/// Test support: the argv sshd would run for a `command="…"` line,
/// unescaped exactly as OpenSSH's `opt_dequote` does (only `\"`), then run
/// through `sh -c`.
#[cfg(test)]
pub fn sshd_argv(line: &str) -> Vec<String> {
    use std::process::Command;
    // opt_dequote, transcribed: copy bytes up to the first unescaped `"`,
    // dropping the backslash of `\"` and of nothing else.
    let s = line.strip_prefix("command=\"").unwrap().as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() && s[i] != b'"' {
        if s[i] == b'\\' && s.get(i + 1) == Some(&b'"') {
            i += 1;
        }
        out.push(s[i]);
        i += 1;
    }
    let cmd = String::from_utf8(out).unwrap();
    let script = format!("set -- {cmd}; for a; do printf '%s\\0' \"$a\"; done");
    let out = Command::new("sh").arg("-c").arg(script).output().unwrap();
    assert!(out.status.success(), "sh couldn't read {cmd}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().split('\0').filter(|s| !s.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ODD: [&str; 6] = [
        "/home/alex/.local/bin/yeehaw",
        "/Apps/my \"yee\" haw/yeehaw",
        "/opt/it's here/yeehaw",
        "/x/back\\slash/yeehaw",
        "/x/a\\\"b/yeehaw",
        "/x/$HOME/`id`/it's \"all\" \\'here'/yeehaw",
    ];

    #[test]
    fn sshd_and_sh_read_back_exactly_the_path_written() {
        for exe in ODD {
            let opt = forced_command(Path::new(exe), "gate").unwrap();
            assert_eq!(sshd_argv(&opt), [exe, "gate"], "{opt}");
            let line = format!("{opt},restrict k");
            let (cmd, rest) = read_forced_command(&line).unwrap();
            assert_eq!(rest, ",restrict k");
            assert_eq!(first_word(&cmd).as_deref(), Some(exe));
        }
        // Ordinary paths come out as they always have.
        assert_eq!(forced_command(Path::new("/Users/x/.local/bin/yeehaw"), "gate").unwrap(), "command=\"'/Users/x/.local/bin/yeehaw' gate\"");
        assert!(forced_command(Path::new("/x/line\nbreak/yeehaw"), "gate").is_err());
    }

    #[test]
    fn only_a_missing_file_reads_as_empty() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        assert_eq!(read(&d.path().join("none")).unwrap(), "");
        let bad = d.path().join("latin1");
        std::fs::write(&bad, b"ssh-ed25519 AAAA caf\xe9\n").unwrap();
        assert!(read(&bad).is_err());
        let locked = d.path().join("locked");
        std::fs::write(&locked, "x\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything; the point stands for everyone else.
        if std::fs::read(&locked).is_err() {
            assert!(read(&locked).is_err());
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn the_lock_is_exclusive() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("ssh/authorized_keys");
        let held = Lock::take(&f).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let f2 = f.clone();
        let t = std::thread::spawn(move || {
            let _l = Lock::take(&f2).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "taken while held");
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("taken once released");
        t.join().unwrap();
    }

    fn make_yeehaw(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "#!/bin/sh\n").unwrap();
        set_mode(p, 0o755).unwrap();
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
        assert_eq!(stable_exe_for(&build, &home, &none), build);
        // A Cellar build whose prefix has no bin/yeehaw: the fallbacks, else itself.
        assert_eq!(stable_exe_for(&cellar, &home, &none), cellar);
        let other_bin = root.join("usr-local/bin/yeehaw");
        std::fs::create_dir_all(other_bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&cellar, &other_bin).unwrap();
        assert_eq!(stable_exe_for(&cellar, &home, &[root.join("nope/bin/yeehaw"), other_bin.clone()]), other_bin);
        // The prefix's own bin/yeehaw link comes first.
        let brew_bin = prefix.join("bin/yeehaw");
        std::fs::create_dir_all(brew_bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("../Cellar/yeehaw/0.1.32/bin/yeehaw", &brew_bin).unwrap();
        assert_eq!(stable_exe_for(&cellar, &home, &[other_bin.clone()]), brew_bin);
        // Run through the link, current_exe may already be the link: same answer.
        assert_eq!(stable_exe_for(&brew_bin, &home, &none), brew_bin);

        // ~/.local/bin/yeehaw counts only when it is this binary.
        let local = home.join(".local/bin/yeehaw");
        make_yeehaw(&local);
        assert_eq!(stable_exe_for(&cellar, &home, &none), brew_bin, "another yeehaw, maybe older");
        assert_eq!(stable_exe_for(&build, &home, &none), build);
        assert_eq!(stable_exe_for(&local, &home, &none), local, "run from there");
        std::fs::remove_file(&local).unwrap();
        std::os::unix::fs::symlink(&build, &local).unwrap();
        assert_eq!(stable_exe_for(&build, &home, &none), local, "a link to this build");
        std::fs::remove_file(&local).unwrap();
        std::fs::hard_link(&cellar, &local).unwrap();
        assert_eq!(stable_exe_for(&cellar, &home, &none), local, "the same file under another name");

        assert_eq!(cellar_prefix(Path::new("/opt/homebrew/Cellar/yeehaw/0.1.32/bin/yeehaw")), Some(PathBuf::from("/opt/homebrew")));
        assert_eq!(cellar_prefix(Path::new("/home/alex/.cargo/bin/yeehaw")), None);
    }
}
