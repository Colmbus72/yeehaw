//! `yeehaw invite`: let one phone join this barn by scanning a code.
//!
//! Checks Remote Login, opens a one-time join listener, and shows a QR code
//! for `https://yeehaw.cool/join#…`. The address is the Tailscale one when
//! Tailscale is running, otherwise this machine's address on the local
//! network, or whatever `--host` says (a hostname, a mapped address).
//!
//! The phone sends its public key with an HMAC of it keyed by the one-time
//! code, so the code itself never crosses the network and a key can't be
//! swapped in transit. The key goes into `~/.ssh/authorized_keys` behind
//! `yeehaw gate`, so it can only talk to the cowpoke. One invite, one phone,
//! one barn. See docs/plans/2026-12-14-invite-design.md.

use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::Rng;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MAX_BAD_CODES: u32 = 5;
const DEFAULT_MINUTES: u64 = 10;

/// Everything the phone needs, as it goes into the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub barn: String,
    /// Where the phone reaches this barn: an IP or a hostname.
    pub host: String,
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
            pct(&self.host),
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
pub fn authorized_line(exe: &Path, key: &str, name: &str, date: &str) -> Result<String> {
    let command = crate::authorized_keys::forced_command(exe, "gate")?;
    Ok(format!("{command},restrict {key} yeehaw-phone:{}:{date}", comment_name(name)))
}

/// Adds `line` to the file, replacing any line that has the same key. A file
/// that can't be read is left alone rather than rewritten with this line only.
pub fn add_authorized(path: &Path, key: &str, line: &str) -> Result<()> {
    let _lock = crate::authorized_keys::Lock::take(path)?;
    let blob = key.split_whitespace().nth(1).unwrap_or(key);
    let existing = crate::authorized_keys::read(path)?;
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

/// The phone's proof that it scanned the code: hex HMAC-SHA256, keyed by the
/// code, of `cowpoke-join-v1`, the key line and the phone's name.
pub fn proof(code: &str, key: &str, name: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(code.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("cowpoke-join-v1\n{key}\n{name}").as_bytes());
    mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Deserialize)]
struct JoinRequest {
    #[serde(default)]
    proof: String,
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
    if !same(&req.proof, &proof(&invite.code, &req.key, &req.name)) {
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
    if let Err(e) = authorized_line(exe, &key, &name, &date).and_then(|line| add_authorized(keys, &key, &line)) {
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

pub(crate) fn user_name() -> String {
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

pub(crate) fn authorized_keys_path() -> PathBuf {
    std::env::var_os("YEEHAW_AUTHORIZED_KEYS")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".ssh/authorized_keys"))
}

// MARK: showing the code

pub fn qr(link: &str) -> Result<qrcode::QrCode> {
    Ok(qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::H)?)
}

/// The terminal's code. Nothing covers it, so it can use the lowest error
/// correction: a smaller grid that fits an 11-inch screen.
pub fn qr_plain(link: &str) -> Result<qrcode::QrCode> {
    Ok(qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L)?)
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
        "yeehaw invite [--show] [--host ADDR] [--ssh-port N] [--join-port N] [--minutes N]\n\n\
         Shows a code that lets one phone join this barn in the Cowpoke app.\n\
         The phone can then talk to this barn's cowpoke, and nothing else.\n\n\
         --show         also open the code as a page on this screen\n\
         --host ADDR    the address the phone should use: an IP or hostname\n\
         \x20              (default: Tailscale if it's running, else this network's address)\n\
         --ssh-port N   the ssh port the phone should use (default 22)\n\
         --join-port N  listen for the phone on this port (default: any free port)\n\
         --minutes N    how long the invite stays open (default {DEFAULT_MINUTES})\n\n\
         Agents: run `yeehaw invite --show` in the background. It checks Remote Login,\n\
         opens the code on this screen and prints \"joined\" when the phone is in.\n\
         Use --host and --ssh-port only when the phone reaches this machine some other\n\
         way (a hostname, a mapped port). Tell the user to scan the code with the\n\
         iPhone's camera. Don't paste the code or its link into a chat."
    );
    std::process::exit(0)
}

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub show: bool,
    pub host: Option<String>,
    pub ssh_port: Option<u16>,
    pub join_port: Option<u16>,
    pub minutes: u64,
}

pub fn parse_options(rest: &[String]) -> Result<Options> {
    let mut o = Options { minutes: DEFAULT_MINUTES, ..Default::default() };
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String> {
            inline.clone().or_else(|| it.next().cloned()).filter(|v| !v.is_empty()).ok_or_else(|| anyhow!("{name} needs a value"))
        };
        match flag {
            "--show" => o.show = true,
            "--host" => o.host = Some(value("--host")?),
            "--ssh-port" => o.ssh_port = Some(value("--ssh-port")?.parse().context("--ssh-port takes a port number")?),
            "--join-port" => o.join_port = Some(value("--join-port")?.parse().context("--join-port takes a port number")?),
            "--minutes" => o.minutes = value("--minutes")?.parse::<u64>().context("--minutes takes a number")?.clamp(1, 60),
            other => bail!("unknown option {other} (see yeehaw invite --help)"),
        }
    }
    if let Some(h) = &o.host {
        let ok = h.len() <= 253 && h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c));
        if !ok {
            bail!("--host takes an IP address or hostname, like 192.168.1.20 or mac.example.com");
        }
    }
    Ok(o)
}

pub fn handle_subcommand(args: &[String]) {
    let rest = &args[2.min(args.len())..];
    if rest.iter().any(|a| a == "-h" || a == "--help" || a == "help") {
        usage();
    }
    let result = parse_options(rest).and_then(run);
    match result {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {e:#}");
            std::process::exit(1);
        }
    }
}

/// This machine's address on the network it routes through. Nothing is sent:
/// connecting a UDP socket only picks the outgoing interface.
fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// Where to listen: on the address itself when it's one of this machine's,
/// otherwise everywhere (a hostname, or an address mapped to this machine).
fn bind_addr(host: &str) -> IpAddr {
    match host.parse::<IpAddr>() {
        Ok(ip) if TcpListener::bind((ip, 0)).is_ok() => ip,
        _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    }
}

fn run(o: Options) -> Result<bool> {
    let ssh_port = o.ssh_port.unwrap_or(22);
    if o.ssh_port.is_none() && !remote_login_on(ssh_port) {
        bail!(
            "Remote Login is off, so a phone can't connect.\n  \
             Turn it on: System Settings → General → Sharing → Remote Login."
        );
    }
    // Tailscale when it's running; it's never required.
    let net = tailnet().ok();
    let (host, via) = match (&o.host, &net) {
        (Some(h), _) => (h.clone(), String::new()),
        (None, Some(n)) => (n.ip.to_string(), " over Tailscale".to_string()),
        (None, None) => {
            let ip = lan_ip().ok_or_else(|| anyhow!("couldn't find this machine's network address. Pass one with --host."))?;
            (ip.to_string(), " on this network".to_string())
        }
    };
    let barn = crate::config::this_machine_label().unwrap_or_else(|| "this-mac".into());
    let bind = bind_addr(&host);
    let listener = TcpListener::bind((bind, o.join_port.unwrap_or(0))).with_context(|| format!("couldn't listen on {bind}"))?;
    let invite = Invite {
        barn: barn.clone(),
        host: host.clone(),
        user: user_name(),
        ssh_port,
        host_key: host_key()?,
        join_port: listener.local_addr()?.port(),
        code: new_code(),
    };
    let link = invite.link();
    let code = qr(&link)?;
    let m = modules(&code);
    let until = Instant::now() + Duration::from_secs(o.minutes * 60);
    let closes = (chrono::Local::now() + chrono::Duration::minutes(o.minutes as i64)).format("%H:%M").to_string();

    let tty = std::io::stdout().is_terminal();
    println!("\nInvite a phone to {barn}\n");
    print!("{}", terminal_qr(&modules(&qr_plain(&link)?), tty));
    println!("\n  Scan it with the iPhone's Camera, or in Cowpoke: Add a barn → Scan.");
    println!("  Or send the phone this link:\n  {link}\n");
    println!("  The phone will reach {barn} at {host}{via}.");
    if o.host.is_none() && net.is_none() {
        println!("  Off this network? Use Tailscale, or pass --host with an address the phone can reach.");
    }
    if let Some(n) = &net {
        match n.phones.as_slice() {
            [] if o.host.is_none() => println!("  No iPhone on your tailnet yet: install Tailscale on the phone and sign in to the same account."),
            [] => {}
            phones => {
                let names: Vec<String> = phones.iter().map(|(n, on)| if *on { n.clone() } else { format!("{n} (offline)") }).collect();
                println!("  On your tailnet: {}", names.join(", "));
            }
        }
    }
    let _poster = if o.show {
        let p = write_poster(&invite, &m, &closes)?;
        open_file(&p.file);
        println!("  Opened the code on this screen.");
        Some(p)
    } else {
        None
    };
    println!("  Waiting for a phone… (open until {closes})");
    let _ = std::io::stdout().flush();

    let exe = crate::authorized_keys::stable_exe()?;
    match serve(&listener, &invite, &authorized_keys_path(), &exe, until)? {
        Outcome::Joined { name } => {
            println!("\x1b[32m✓\x1b[0m {name} joined {barn}. It can talk to {barn}'s cowpoke.");
            Ok(true)
        }
        Outcome::Expired => {
            println!("The invite closed after {} minutes. Run yeehaw invite again when the phone is ready.", o.minutes);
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
            host: "100.64.0.50".into(),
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
    fn the_proof_is_hmac_sha256_of_key_and_name() {
        // Python: hmac.new(code, b"cowpoke-join-v1\n" + key + b"\n" + name, sha256).hexdigest()
        assert_eq!(proof("abcdefghijklmnopqrst", "ssh-ed25519 AAAAk", "Alex's iPhone"), "55c573e961cbd55c4dda74ed8617680f856a6e48adf156c283c358d27e62f3b1");
    }

    #[test]
    fn a_seen_proof_cannot_carry_another_key() {
        let d = scratch("swap");
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let inv = sample();
        let (inv2, keys) = (inv.clone(), d.join("authorized_keys"));
        let t = std::thread::spawn(move || serve(&l, &inv2, &keys, Path::new("/x/yeehaw"), Instant::now() + Duration::from_secs(20)).unwrap());
        let other = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        // Someone watching the network replays the phone's proof with their own key.
        let replay = join(port, serde_json::json!({"proof":proof(&inv.code, KEY, "Phone"),"key":other,"name":"Phone"}));
        assert_eq!(replay["ok"], false);
        let ok = join(port, serde_json::json!({"proof":proof(&inv.code, KEY, "Phone"),"key":KEY,"name":"Phone"}));
        assert_eq!(ok["ok"], true);
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn options_parse_with_or_without_equals() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_options(&a(&["--show", "--host", "mac.example.com", "--ssh-port=2222", "--join-port", "7777", "--minutes", "90"])).unwrap();
        assert_eq!(o, Options { show: true, host: Some("mac.example.com".into()), ssh_port: Some(2222), join_port: Some(7777), minutes: 60 });
        assert_eq!(parse_options(&[]).unwrap().minutes, DEFAULT_MINUTES);
        assert!(parse_options(&a(&["--host"])).is_err());
        assert!(parse_options(&a(&["--host", "x; rm -rf ~"])).is_err());
        assert!(parse_options(&a(&["--ssh-port", "lots"])).is_err());
        assert!(parse_options(&a(&["--nope"])).is_err());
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
        let line = authorized_line(Path::new("/Users/alex/.local/bin/yeehaw"), KEY, "Alex's iPhone", "2026-12-14").unwrap();
        assert_eq!(line, format!("command=\"'/Users/alex/.local/bin/yeehaw' gate\",restrict {KEY} yeehaw-phone:Alexs-iPhone:2026-12-14"));
        let odd = authorized_line(Path::new("/Apps/my \"yee\" haw/yeehaw"), KEY, "\n", "d").unwrap();
        assert!(odd.starts_with(r#"command="'/Apps/my \"yee\" haw/yeehaw' gate",restrict "#), "{odd}");
        assert!(odd.ends_with("yeehaw-phone:phone:d"));
        // As sshd and sh read it, an apostrophe included (once broken).
        for exe in ["/Users/alex/.local/bin/yeehaw", "/opt/it's here/yeehaw", "/Apps/my \"yee\" haw/yeehaw", "/x/back\\slash/yeehaw"] {
            let line = authorized_line(Path::new(exe), KEY, "phone", "d").unwrap();
            assert_eq!(crate::authorized_keys::sshd_argv(&line), [exe, "gate"], "{line}");
        }
        assert!(authorized_line(Path::new("/x/a\nb/yeehaw"), KEY, "phone", "d").is_err());
    }

    #[test]
    fn a_phone_never_rewrites_a_file_it_cant_read() {
        let d = scratch("unreadable");
        let f = d.join("authorized_keys");
        let latin1 = b"ssh-ed25519 AAAAother caf\xe9\n".to_vec();
        std::fs::write(&f, &latin1).unwrap();
        assert!(add_authorized(&f, KEY, &format!("new {KEY} y")).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), latin1);
        let _ = std::fs::remove_dir_all(d);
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
        let wrong = join(port, serde_json::json!({"v":1,"proof":proof("nope", KEY, "Phone"),"key":KEY,"name":"Phone"}));
        assert_eq!(wrong["ok"], false);
        let bad_key = join(port, serde_json::json!({"v":1,"proof":proof(&inv.code, "ssh-rsa AAAA", "Phone"),"key":"ssh-rsa AAAA","name":"Phone"}));
        assert_eq!(bad_key["ok"], false);
        let p = proof(&inv.code, KEY, "Alex's iPhone");
        let ok = join(port, serde_json::json!({"v":1,"proof":p,"key":KEY,"name":"Alex's iPhone"}));
        assert_eq!(ok, serde_json::json!({"ok":true,"barn":"studio air","user":"alex"}));
        match t.join().unwrap() {
            Outcome::Joined { name } => assert_eq!(name, "Alex's iPhone"),
            _ => panic!("expected a join"),
        }
        let line = std::fs::read_to_string(&keys).unwrap();
        assert!(line.starts_with("command=\"'/x/yeehaw' gate\",restrict ssh-ed25519 "), "{line}");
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
            assert_eq!(join(port, serde_json::json!({"proof":proof("guess", KEY, ""),"key":KEY}))["ok"], false);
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

    #[test]
    fn the_terminal_code_is_much_smaller_than_the_posters() {
        let link = sample().link();
        let plain = modules(&qr_plain(&link).unwrap()).len();
        let poster = modules(&qr(&link).unwrap()).len();
        assert!(plain <= 45 && plain + 12 <= poster, "terminal {plain}, poster {poster}");
    }
}
