//! `yeehaw window`: install and open Cowpoke for desktop (it was the Ranch
//! window), the app that draws the ranch and talks to the cowpokes.
//!
//! The app is built, signed and notarized by the release trail and attached to
//! the same GitHub release as the CLI, as `Cowpoke-macos.zip` (universal: Apple
//! silicon and Intel). `install` fetches the one from *this* CLI's release so
//! the two always match, checks it against the release's `SHA256SUMS`, and puts
//! it in `~/Applications`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

const REPO: &str = "Colmbus72/yeehaw";
const ASSET: &str = "Cowpoke-macos.zip";
const APP: &str = "Cowpoke.app";

/// Where `install` puts the app.
pub fn install_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Applications")
}

/// An installed copy, user-level first.
pub fn installed() -> Option<PathBuf> {
    [install_dir().join(APP), PathBuf::from("/Applications").join(APP)]
        .into_iter()
        .find(|p| p.join("Contents/Info.plist").exists())
}

fn release_url(version: &str, file: &str) -> String {
    format!("https://github.com/{REPO}/releases/download/v{version}/{file}")
}

/// The SHA-256 listed for `file` in a `SHA256SUMS` body (`<hex>  <name>`).
fn listed_sha(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let sha = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == file && sha.len() == 64).then(|| sha.to_lowercase())
    })
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let out = cmd.output().with_context(|| format!("couldn't run {what}"))?;
    if !out.status.success() {
        bail!("{what} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn download(url: &str, to: &Path) -> Result<()> {
    run(Command::new("curl").args(["-fLsS", "--retry", "2", "-o"]).arg(to).arg(url), &format!("download of {url}"))
}

fn sha256(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path)?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

/// A scratch folder removed when dropped.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(format!("yeehaw-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Download, verify and install the Cowpoke app that matches this CLI.
pub fn install(version: &str) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        bail!("Cowpoke for desktop is a macOS app for now");
    }
    let tmp = Scratch::new().context("couldn't make a temp folder")?;
    let zip = tmp.path().join(ASSET);
    let sums = tmp.path().join("SHA256SUMS");
    println!(":: downloading Cowpoke {version}");
    download(&release_url(version, ASSET), &zip).with_context(|| {
        format!("release v{version} has no Cowpoke app; it ships with yeehaw v0.1.31 and later. Update yeehaw first")
    })?;
    download(&release_url(version, "SHA256SUMS"), &sums)?;
    let want = listed_sha(&std::fs::read_to_string(&sums)?, ASSET).context("SHA256SUMS doesn't list the Cowpoke app")?;
    let got = sha256(&zip)?;
    if got != want {
        bail!("the download doesn't match the release's checksum (got {got}, expected {want})");
    }

    let unpacked = tmp.path().join("unpacked");
    run(Command::new("ditto").args(["-x", "-k"]).arg(&zip).arg(&unpacked), "unzip")?;
    let new_app = unpacked.join(APP);
    if !new_app.join("Contents/Info.plist").exists() {
        bail!("the download doesn't contain {APP}");
    }

    // Quit a running copy so the old one isn't left running from a deleted path.
    // A signal, not AppleScript: `tell application … to quit` from a terminal
    // needs the Automation permission, and the first time it waits on a
    // macOS consent dialog (up to two minutes with nobody at the screen).
    let _ = Command::new("pkill").args(["-TERM", "-f", "Cowpoke.app/Contents/MacOS/cowpoke-desktop"]).output();
    // The process takes a moment to go. Opening the new copy while the old one
    // is still on its way out just reactivates the old one, which then exits,
    // and nothing is left running.
    for _ in 0..50 {
        let running = Command::new("pgrep")
            .args(["-f", "Cowpoke.app/Contents/MacOS/cowpoke-desktop"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !running {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let dir = install_dir();
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(APP);
    // Move the old copy aside first, so a failed move leaves something behind.
    let old = dir.join(".Cowpoke.app.old");
    let _ = std::fs::remove_dir_all(&old);
    if dest.exists() {
        std::fs::rename(&dest, &old).context("couldn't move the old Cowpoke.app aside")?;
    }
    if let Err(e) = run(Command::new("ditto").arg(&new_app).arg(&dest), "copy into ~/Applications") {
        if old.exists() {
            let _ = std::fs::rename(&old, &dest);
        }
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&old);
    retire_ranch_window(&dir);
    Ok(dest)
}

/// Cowpoke replaced the Ranch window: quit the old app and remove the copy
/// `install` put in ~/Applications, so there aren't two.
fn retire_ranch_window(dir: &Path) {
    let _ = Command::new("pkill").args(["-TERM", "-f", "Ranch.app/Contents/MacOS/ranch-window"]).output();
    let ranch = dir.join("Ranch.app");
    if ranch.join("Contents/MacOS/ranch-window").exists() {
        let _ = std::fs::remove_dir_all(&ranch);
    }
}

pub fn open(app: &Path) -> Result<()> {
    run(Command::new("open").arg(app), "open")
}

pub fn handle_subcommand(args: &[String]) {
    let fail = |e: anyhow::Error| -> ! {
        eprintln!("\x1b[31mError:\x1b[0m {e:#}");
        std::process::exit(1);
    };
    let version = env!("CARGO_PKG_VERSION");
    match args.get(2).map(|s| s.as_str()) {
        Some("install") | Some("update") => match install(version) {
            Ok(app) => {
                println!("\x1b[32m✓\x1b[0m installed {}", app.display());
                if !args.iter().any(|a| a == "--no-open") {
                    let _ = open(&app);
                }
            }
            Err(e) => fail(e),
        },
        None | Some("open") => match installed() {
            Some(app) => {
                if let Err(e) = open(&app) {
                    fail(e)
                }
            }
            None => fail(anyhow::anyhow!("Cowpoke isn't installed. Run: yeehaw window install")),
        },
        Some("path") => match installed() {
            Some(app) => println!("{}", app.display()),
            None => std::process::exit(1),
        },
        _ => {
            eprintln!("Usage: yeehaw window [open|install|update|path]");
            eprintln!("  install   download Cowpoke for this version into ~/Applications and open it");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_read_for_the_right_file_only() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  yeehaw-aarch64-apple-darwin.tar.xz\n{b}  Cowpoke-macos.zip\n");
        assert_eq!(listed_sha(&sums, "Cowpoke-macos.zip"), Some("b".repeat(64)));
        assert_eq!(listed_sha(&format!("{b} *Cowpoke-macos.zip"), "Cowpoke-macos.zip"), Some("b".repeat(64)), "binary-mode marker");
        assert_eq!(listed_sha(&sums, "Cowpoke-macos.zip.sig"), None);
        assert_eq!(listed_sha("short  Cowpoke-macos.zip", "Cowpoke-macos.zip"), None);
    }

    #[test]
    fn downloads_come_from_this_versions_release() {
        assert_eq!(
            release_url("0.1.23", ASSET),
            "https://github.com/Colmbus72/yeehaw/releases/download/v0.1.23/Cowpoke-macos.zip"
        );
    }
}
