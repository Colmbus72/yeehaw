//! `yeehaw invite`: let one phone join this barn by scanning a code.
//!
//! Checks Remote Login and Tailscale, opens a one-time join listener on this
//! barn's Tailscale address, and shows a QR code for
//! `https://yeehaw.cool/join#…`. The phone sends its public key and the
//! one-time code; the key goes into `~/.ssh/authorized_keys` behind
//! `yeehaw gate`, so it can only talk to the cowpoke. One invite, one phone,
//! one barn. See docs/plans/2026-12-14-invite-design.md.

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use rand::Rng;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MAX_BAD_CODES: u32 = 5;
const DEFAULT_MINUTES: u64 = 10;

/// Everything the phone needs, as it goes into the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub barn: String,
    pub host: Ipv4Addr,
    pub user: String,
    pub ssh_port: u16,
    /// The ed25519 host key's SHA256 fingerprint, without the `SHA256:` prefix.
    pub host_key: String,
    pub join_port: u16,
    pub code: String,
}

impl Invite {
    pub fn link(&self) -> String {
        let mut s = format!(
            "https://yeehaw.cool/join#v=1&n={}&h={}&u={}&k={}&j={}&c={}",
            pct(&self.barn),
            self.host,
            pct(&self.user),
            pct(&self.host_key),
            self.join_port,
            self.code
        );
        if self.ssh_port != 22 {
            s.push_str(&format!("&p={}", self.ssh_port));
        }
        s
    }
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
fn pct(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 100 random bits as 20 lowercase base32 characters.
fn new_code() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut rng = rand::rngs::OsRng;
    (0..20).map(|_| ALPHABET[rng.gen_range(0..32)] as char).collect()
}

/// OpenSSH's fingerprint of an `ssh-ed25519 AAAA…` line, without the prefix.
pub fn fingerprint(pub_line: &str) -> Result<String> {
    let b64 = pub_line.split_whitespace().nth(1).ok_or_else(|| anyhow!("not a public key line"))?;
    let blob = base64::engine::general_purpose::STANDARD.decode(b64).context("public key isn't base64")?;
    Ok(base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&blob)))
}

/// Checks that `line` is exactly one ed25519 public key and returns it as
/// `ssh-ed25519 <base64>`, dropping any comment.
pub fn parse_phone_key(line: &str) -> Result<String> {
    let mut parts = line.split_whitespace();
    let (kind, b64) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if kind != "ssh-ed25519" {
        bail!("only ssh-ed25519 keys can join");
    }
    let blob = base64::engine::general_purpose::STANDARD.decode(b64).context("the key isn't base64")?;
    // string "ssh-ed25519" then string <32 bytes>
    let ok = blob.len() == 4 + 11 + 4 + 32 && blob[..4] == [0, 0, 0, 11] && &blob[4..15] == b"ssh-ed25519" && blob[15..19] == [0, 0, 0, 32];
    if !ok {
        bail!("that isn't an ed25519 public key");
    }
    Ok(format!("ssh-ed25519 {b64}"))
}

/// A phone name safe for an authorized_keys comment.
fn comment_name(name: &str) -> String {
    let s: String = name
        .chars()
        .filter_map(|c| match c {
            c if c.is_ascii_alphanumeric() || "._-".contains(c) => Some(c),
            ' ' => Some('-'),
            _ => None,
        })
        .take(40)
        .collect();
    if s.is_empty() { "phone".into() } else { s }
}

/// The phone's name for messages: printable, short.
fn display_name(name: &str) -> String {
    let s: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let s = s.trim().to_string();
    if s.is_empty() { "A phone".into() } else { s }
}

/// The authorized_keys line for a phone: forced through `yeehaw gate`.
pub fn authorized_line(exe: &Path, key: &str, name: &str, date: &str) -> String {
    let sh_quoted = format!("'{}'", exe.display().to_string().replace('\'', r"'\''"));
    let command = format!("{sh_quoted} gate").replace('\\', r"\\").replace('"', "\\\"");
    format!("command=\"{command}\",restrict {key} yeehaw-phone:{}:{date}", comment_name(name))
}

/// Adds `line` to the file, replacing any line that has the same key.
pub fn add_authorized(path: &Path, key: &str, line: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir)?;
            set_mode(dir, 0o700)?;
        }
    }
    let blob = key.split_whitespace().nth(1).unwrap_or(key);
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<&str> = existing.lines().filter(|l| !l.split_whitespace().any(|w| w == blob)).collect();
    out.push(line);
    let tmp = path.with_extension("yeehaw-tmp");
    std::fs::write(&tmp, out.join("\n") + "\n")?;
    set_mode(&tmp, 0o600)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

// MARK: the join exchange

#[derive(Deserialize)]
struct JoinRequest {
    #[serde(default)]
    code: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    name: String,
}

pub enum Outcome {
    Joined { name: String },
    Expired,
    TooManyTries,
}

/// What happened to one connection.
enum Step {
    Joined(String),
    BadCode,
    Rejected,
}

fn reply(s: &mut TcpStream, v: serde_json::Value) {
    let _ = s.write_all((v.to_string() + "\n").as_bytes());
    let _ = s.flush();
}

fn error(s: &mut TcpStream, msg: &str) {
    reply(s, serde_json::json!({"ok": false, "error": msg}));
}

/// Same answer time whatever the guess, so the code can't be found a letter at a time.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn handle(mut s: TcpStream, invite: &Invite, keys: &Path, exe: &Path, last_try: bool) -> Step {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    let read = BufReader::new((&s).take(4096)).read_line(&mut line);
    if read.is_err() || line.is_empty() {
        return Step::Rejected;
    }
    let req: JoinRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(_) => {
            error(&mut s, "That didn't look like a Cowpoke invite.");
            return Step::Rejected;
        }
    };
    if !same(&req.code, &invite.code) {
        let msg = if last_try {
            "That invite code didn't match too many times, so the invite closed. Run yeehaw invite again."
        } else {
            "That invite code doesn't match. Scan the code again."
        };
        error(&mut s, msg);
        return Step::BadCode;
    }
    let key = match parse_phone_key(&req.key) {
        Ok(k) => k,
        Err(e) => {
            error(&mut s, &format!("{e}."));
            return Step::Rejected;
        }
    };
    let name = display_name(&req.name);
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    if let Err(e) = add_authorized(keys, &key, &authorized_line(exe, &key, &name, &date)) {
        error(&mut s, &format!("{} couldn't save this phone's key: {e}", invite.barn));
        return Step::Rejected;
    }
    reply(&mut s, serde_json::json!({"ok": true, "barn": invite.barn, "user": invite.user}));
    Step::Joined(name)
}

/// Serves the invite until one phone joins, it expires, or too many wrong codes.
pub fn serve(listener: &TcpListener, invite: &Invite, keys: &Path, exe: &Path, until: Instant) -> Result<Outcome> {
    listener.set_nonblocking(true)?;
    let mut bad = 0;
    loop {
        if Instant::now() >= until {
            return Ok(Outcome::Expired);
        }
        match listener.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false)?;
                match handle(s, invite, keys, exe, bad + 1 >= MAX_BAD_CODES) {
                    Step::Joined(name) => return Ok(Outcome::Joined { name }),
                    Step::BadCode => {
                        bad += 1;
                        if bad >= MAX_BAD_CODES {
                            return Ok(Outcome::TooManyTries);
                        }
                    }
                    Step::Rejected => {}
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.into()),
        }
    }
}

// MARK: this barn

pub struct Tailnet {
    pub ip: Ipv4Addr,
    /// Phones on the tailnet: (name, online).
    pub phones: Vec<(String, bool)>,
}

fn tailscale_cli() -> Option<PathBuf> {
    let mut c: Vec<PathBuf> = vec![
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale".into(),
        "/usr/local/bin/tailscale".into(),
        "/opt/homebrew/bin/tailscale".into(),
        "/usr/bin/tailscale".into(),
    ];
    if let Ok(path) = std::env::var("PATH") {
        c.splice(0..0, std::env::split_paths(&path).map(|d| d.join("tailscale")));
    }
    c.into_iter().find(|p| p.is_file())
}

pub fn tailnet() -> Result<Tailnet> {
    let cli = tailscale_cli().ok_or_else(|| anyhow!("Tailscale isn't installed here. Install it from tailscale.com and sign in."))?;
    let out = Command::new(&cli).args(["status", "--json"]).output().context("couldn't run tailscale")?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| anyhow!("Tailscale isn't running here. Open Tailscale and sign in."))?;
    if v["BackendState"] != "Running" {
        bail!("Tailscale isn't connected here ({}). Open Tailscale and sign in.", v["BackendState"].as_str().unwrap_or("stopped"));
    }
    let ip = v["Self"]["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str()?.parse::<Ipv4Addr>().ok())
        .next()
        .ok_or_else(|| anyhow!("Tailscale has no IPv4 address here."))?;
    let mut phones: Vec<(String, bool)> = v["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter(|p| matches!(p["OS"].as_str(), Some("iOS")))
        .map(|p| {
            let dns = p["DNSName"].as_str().unwrap_or("").split('.').next().unwrap_or("").to_string();
            let host = p["HostName"].as_str().unwrap_or("").to_string();
            let name = if !dns.is_empty() { dns } else { host };
            (name, p["Online"].as_bool().unwrap_or(false))
        })
        .collect();
    phones.sort();
    Ok(Tailnet { ip, phones })
}

fn remote_login_on(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(1)).is_ok()
}

fn host_key() -> Result<String> {
    let line = std::fs::read_to_string("/etc/ssh/ssh_host_ed25519_key.pub").context("couldn't read this machine's ssh host key (/etc/ssh/ssh_host_ed25519_key.pub)")?;
    fingerprint(&line)
}

fn user_name() -> String {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| {
        // SAFETY: getpwuid returns a pointer into static storage or null.
        unsafe {
            let pw = libc::getpwuid(libc::getuid());
            if pw.is_null() {
                return "user".into();
            }
            std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
        }
    })
}

fn authorized_keys_path() -> PathBuf {
    std::env::var_os("YEEHAW_AUTHORIZED_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".ssh/authorized_keys"))
}

// MARK: showing the code

pub fn qr(link: &str) -> Result<qrcode::QrCode> {
    Ok(qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::H)?)
}

/// Rows of the code, `true` = dark, without a quiet zone.
pub fn modules(code: &qrcode::QrCode) -> Vec<Vec<bool>> {
    let w = code.width();
    let colors = code.to_colors();
    (0..w).map(|y| (0..w).map(|x| colors[y * w + x] == qrcode::Color::Dark).collect()).collect()
}

/// The code in half-blocks, two rows of modules per line, dark on light
/// whatever the terminal's theme, with a 2-module quiet zone.
pub fn terminal_qr(m: &[Vec<bool>], color: bool) -> String {
    let q = 2usize;
    let n = m.len();
    let at = |x: isize, y: isize| -> bool {
        x >= 0 && y >= 0 && (x as usize) < n && (y as usize) < n && m[y as usize][x as usize]
    };
    let mut out = String::new();
    let (on, off) = if color { ("\x1b[38;5;16;48;5;231m", "\x1b[0m") } else { ("", "") };
    let mut y = -(q as isize);
    while y < (n + q) as isize {
        out.push_str("  ");
        out.push_str(on);
        for x in -(q as isize)..(n + q) as isize {
            out.push(match (at(x, y), at(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push_str(off);
        out.push('\n');
        y += 2;
    }
    out
}

/// Deletes the poster's folder when the invite ends.
pub struct Poster {
    pub dir: PathBuf,
    pub file: PathBuf,
}

impl Drop for Poster {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn write_poster(invite: &Invite, m: &[Vec<bool>], closes: &str) -> Result<Poster> {
    let dir = std::env::temp_dir().join(format!("yeehaw-invite-{}", &invite.code[..8]));
    std::fs::create_dir_all(&dir)?;
    set_mode(&dir, 0o700)?;
    let file = dir.join("invite.html");
    std::fs::write(&file, crate::invite_poster::html(invite, m, closes))?;
    set_mode(&file, 0o600)?;
    Ok(Poster { dir, file })
}

fn open_file(p: &Path) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = Command::new(opener).arg(p).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

// MARK: the command

fn usage() -> ! {
    println!(
        "yeehaw invite [--show] [--minutes N]\n\n\
         Shows a code that lets one phone join this barn in the Cowpoke app.\n\
         The phone can then talk to this barn's cowpoke, and nothing else.\n\n\
         --show       also open the code as a page on this screen\n\
         --minutes N  how long the invite stays open (default {DEFAULT_MINUTES})"
    );
    std::process::exit(0)
}

pub fn handle_subcommand(args: &[String]) {
    let rest = &args[2.min(args.len())..];
    if rest.iter().any(|a| a == "-h" || a == "--help" || a == "help") {
        usage();
    }
    let show = rest.iter().any(|a| a == "--show");
    let minutes = rest
        .iter()
        .position(|a| a == "--minutes")
        .and_then(|i| rest.get(i + 1))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_MINUTES)
        .clamp(1, 60);
    match run(show, minutes) {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {e:#}");
            std::process::exit(1);
        }
    }
}

fn run(show: bool, minutes: u64) -> Result<bool> {
    let ssh_port = 22;
    if !remote_login_on(ssh_port) {
        bail!(
            "Remote Login is off, so a phone can't connect.\n  \
             Turn it on: System Settings → General → Sharing → Remote Login."
        );
    }
    let net = tailnet()?;
    let barn = crate::config::this_machine_label().unwrap_or_else(|| "this-mac".into());
    let listener = TcpListener::bind((net.ip, 0)).with_context(|| format!("couldn't listen on {}", net.ip))?;
    let invite = Invite {
        barn: barn.clone(),
        host: net.ip,
        user: user_name(),
        ssh_port,
        host_key: host_key()?,
        join_port: listener.local_addr()?.port(),
        code: new_code(),
    };
    let link = invite.link();
    let code = qr(&link)?;
    let m = modules(&code);
    let until = Instant::now() + Duration::from_secs(minutes * 60);
    let closes = (chrono::Local::now() + chrono::Duration::minutes(minutes as i64)).format("%H:%M").to_string();

    let tty = std::io::stdout().is_terminal();
    println!("\nInvite a phone to {barn}\n");
    print!("{}", terminal_qr(&m, tty));
    println!("\n  Scan it with the iPhone's Camera, or in Cowpoke: Add a barn → Scan.");
    println!("  Or send the phone this link:\n  {link}\n");
    match net.phones.as_slice() {
        [] => println!("  No iPhone on your tailnet yet: install Tailscale on the phone and sign in to the same account."),
        phones => {
            let names: Vec<String> = phones.iter().map(|(n, on)| if *on { n.clone() } else { format!("{n} (offline)") }).collect();
            println!("  On your tailnet: {}", names.join(", "));
        }
    }
    let _poster = if show {
        let p = write_poster(&invite, &m, &closes)?;
        open_file(&p.file);
        println!("  Opened the code on this screen.");
        Some(p)
    } else {
        None
    };
    println!("  Waiting for a phone… (open until {closes})");
    let _ = std::io::stdout().flush();

    let exe = std::env::current_exe().context("couldn't find this yeehaw binary")?;
    match serve(&listener, &invite, &authorized_keys_path(), &exe, until)? {
        Outcome::Joined { name } => {
            println!("\x1b[32m✓\x1b[0m {name} joined {barn}. It can talk to {barn}'s cowpoke.");
            Ok(true)
        }
        Outcome::Expired => {
            println!("The invite closed after {minutes} minutes. Run yeehaw invite again when the phone is ready.");
            Ok(false)
        }
        Outcome::TooManyTries => {
            println!("The invite closed after {MAX_BAD_CODES} wrong codes.");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Invite {
        Invite {
            barn: "studio air".into(),
            host: Ipv4Addr::new(100, 111, 52, 50),
            user: "alex".into(),
            ssh_port: 22,
            host_key: "ab+c/d".into(),
            join_port: 54123,
            code: "abcdefghijklmnopqrst".into(),
        }
    }

    // A real ed25519 public key (generated for this test only).
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEgChyZJpftc5F21m4v65OLHWQcW7ZjJBKdnWiTHhhtK";

    #[test]
    fn the_link_carries_everything_in_the_fragment() {
        assert_eq!(
            sample().link(),
            "https://yeehaw.cool/join#v=1&n=studio%20air&h=100.64.0.50&u=alex&k=ab%2Bc%2Fd&j=54123&c=abcdefghijklmnopqrst"
        );
        let mut i = sample();
        i.ssh_port = 2222;
        assert!(i.link().ends_with("&p=2222"));
    }

    #[test]
    fn codes_are_100_random_bits() {
        let (a, b) = (new_code(), new_code());
        assert_eq!(a.len(), 20);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_lowercase() || ('2'..='7').contains(&c)));
    }

    #[test]
    fn fingerprints_match_ssh_keygen() {
        // ssh-keygen -lf on KEY prints this fingerprint.
        assert_eq!(fingerprint(KEY).unwrap(), "syLGZ6IqLJbisZ5TMydg2hTh8OZeWcfd7hXHUgGg0MM");
    }

    #[test]
    fn only_ed25519_keys_join() {
        assert_eq!(parse_phone_key(&format!("{KEY} cowpoke@iphone")).unwrap(), KEY);
        assert!(parse_phone_key("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ").is_err());
        assert!(parse_phone_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5").is_err());
        assert!(parse_phone_key("ssh-ed25519 not-base64!").is_err());
        assert!(parse_phone_key("").is_err());
    }

    #[test]
    fn the_key_line_forces_the_gate() {
        let line = authorized_line(Path::new("/Users/alex/.local/bin/yeehaw"), KEY, "Alex's iPhone", "2026-12-14");
        assert_eq!(line, format!("command=\"'/Users/alex/.local/bin/yeehaw' gate\",restrict {KEY} yeehaw-phone:Alexs-iPhone:2026-12-14"));
        let odd = authorized_line(Path::new("/Apps/my \"yee\" haw/yeehaw"), KEY, "\n", "d");
        assert!(odd.starts_with(r#"command="'/Apps/my \"yee\" haw/yeehaw' gate",restrict "#), "{odd}");
        assert!(odd.ends_with("yeehaw-phone:phone:d"));
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yeehaw-invite-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn rejoining_replaces_the_old_line_and_keeps_the_rest() {
        let d = scratch("rejoin");
        let f = d.join(".ssh/authorized_keys");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, "ssh-ed25519 AAAAother laptop\n").unwrap();
        add_authorized(&f, KEY, &format!("old {KEY} x")).unwrap();
        add_authorized(&f, KEY, &format!("new {KEY} y")).unwrap();
        let got = std::fs::read_to_string(&f).unwrap();
        assert_eq!(got, format!("ssh-ed25519 AAAAother laptop\nnew {KEY} y\n"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(d);
    }

    /// The whole exchange over a real socket, as the phone does it.
    fn join(port: u16, body: serde_json::Value) -> serde_json::Value {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all((body.to_string() + "\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn a_phone_joins_once_with_the_right_code() {
        let d = scratch("join");
        let keys = d.join("authorized_keys");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut inv = sample();
        inv.join_port = l.local_addr().unwrap().port();
        let port = inv.join_port;
        let (inv2, keys2) = (inv.clone(), keys.clone());
        let t = std::thread::spawn(move || {
            serve(&l, &inv2, &keys2, Path::new("/x/yeehaw"), Instant::now() + Duration::from_secs(20)).unwrap()
        });
        let wrong = join(port, serde_json::json!({"v":1,"code":"nope","key":KEY,"name":"Phone"}));
        assert_eq!(wrong["ok"], false);
        let bad_key = join(port, serde_json::json!({"v":1,"code":inv.code,"key":"ssh-rsa AAAA","name":"Phone"}));
        assert_eq!(bad_key["ok"], false);
        let ok = join(port, serde_json::json!({"v":1,"code":inv.code,"key":KEY,"name":"Alex's iPhone"}));
        assert_eq!(ok, serde_json::json!({"ok":true,"barn":"studio air","user":"alex"}));
        match t.join().unwrap() {
            Outcome::Joined { name } => assert_eq!(name, "Alex's iPhone"),
            _ => panic!("expected a join"),
        }
        let line = std::fs::read_to_string(&keys).unwrap();
        assert!(line.starts_with("command=\"'/x/yeehaw' gate\",restrict ssh-ed25519 "), "{line}");
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the invite should be closed");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn five_wrong_codes_close_the_invite() {
        let d = scratch("tries");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (inv, keys) = (sample(), d.join("authorized_keys"));
        let t = std::thread::spawn(move || serve(&l, &inv, &keys, Path::new("/x/yeehaw"), Instant::now() + Duration::from_secs(20)).unwrap());
        for _ in 0..MAX_BAD_CODES {
            assert_eq!(join(port, serde_json::json!({"code":"guess","key":KEY}))["ok"], false);
        }
        assert!(matches!(t.join().unwrap(), Outcome::TooManyTries));
        assert!(!d.join("authorized_keys").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_terminal_code_is_two_rows_per_line() {
        let code = qr(&sample().link()).unwrap();
        let m = modules(&code);
        let out = terminal_qr(&m, false);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), (m.len() + 4).div_ceil(2));
        assert_eq!(lines[0].chars().count(), 2 + m.len() + 4);
    }
}
