mod app;
mod authorized_keys;
mod barn_color;
mod config;
mod connect;
mod cowpoke;
mod cowpoke_tail;
mod cowpoke_ask;
mod cowpoke_mail;
mod window_app;
mod invite;
mod invite_poster;
mod gate;
mod context;
mod critters;
mod crontab;
mod editor;
mod git;
mod harness;
mod hooks;
mod issues;
mod jobs;
mod mcp_server;
mod migrate;
mod ranch_watch;
mod ranchhand;
mod ranchhand_k8s;
mod ranchhand_terraform;
mod remote_grid;
mod sessions;
mod signals;
mod ssh;
mod store;
mod sync;
#[cfg(test)]
mod testing;
mod trails;
mod tmux;
mod types;
mod update_check;
mod vault;
mod watcher;
mod components;
mod views;

use anyhow::Result;

fn main() -> Result<()> {
    // Before anything runs tmux, and while there is one thread. A desktop app,
    // cron and a bare ssh command all start yeehaw without a locale.
    gate::ensure_utf8_locale();

    // Ensure config directories exist.
    //
    // Must stay before `ratatui::init()` and the panic hook installed in
    // `run_tui()`: this is the first call to resolve `YEEHAW_HOME`, and a
    // non-absolute value panics here. Running it on a clean terminal means that
    // message prints legibly instead of being scrambled across a raw-mode
    // alternate screen.
    config::ensure_config_dirs();

    let args: Vec<String> = std::env::args().collect();

    // Subcommand routing
    if handle_subcommands(&args) {
        return Ok(());
    }

    // Default: run the TUI
    if !tmux::has_tmux() {
        eprintln!("Error: tmux is required but not installed");
        eprintln!("Install tmux and try again");
        std::process::exit(1);
    }

    // Check for updates (non-blocking, uses cache)
    if let Some(info) = update_check::check_for_updates() {
        if info.update_available {
            eprintln!("\x1b[33m{}\x1b[0m\n", update_check::format_update_message(&info));
        }
    }

    if tmux::is_inside_yeehaw_session() {
        // Re-source ~/.yeehaw/tmux.conf on every TUI start. tmux keybindings and
        // key tables live in the running server's memory, and the config is
        // otherwise only sourced when the yeehaw session is first *created* — so
        // upgrading yeehaw in place leaves a server bound to whatever the previous
        // version installed, missing anything new (the `yeehaw-remote` table among
        // them). Idempotent: everything in the config is a `set -g` or a
        // `bind-key`, both last-write-wins, and session-local options are
        // untouched. Best-effort here; `connect_to_barn` re-sources and checks.
        tmux::refresh_tmux_config();
        return run_tui();
    }

    if !tmux::yeehaw_session_exists() {
        tmux::create_yeehaw_session()?;
    }

    tmux::attach_to_yeehaw();
    Ok(())
}

fn print_delivery(d: cowpoke::Delivery) {
    println!("{}", d.line());
}

fn handle_cowpoke_subcommand(args: &[String]) {
    let fail = |e: anyhow::Error| -> ! {
        eprintln!("\x1b[31mError:\x1b[0m {}", e);
        std::process::exit(1);
    };
    match args.get(2).map(|s| s.as_str()) {
        Some("hire") => {
            let usage = || anyhow::anyhow!("usage: yeehaw cowpoke hire <name> [--harness claude|codex|grok]");
            let harness = match args.iter().position(|a| a == "--harness") {
                Some(i) => match args.get(i + 1).and_then(|h| harness::Harness::parse(h)) {
                    Some(h) => h,
                    None => fail(usage()),
                },
                None => harness::Harness::Claude,
            };
            match args.get(3).filter(|a| !a.starts_with("--")) {
                Some(name) => match cowpoke::hire(name, harness) {
                    Ok(idx) => println!("\x1b[32m✓\x1b[0m {} is on the job in window {}", name.trim(), idx),
                    Err(e) => fail(e),
                },
                None => fail(usage()),
            }
        }
        Some("start") => match cowpoke::ensure_running() {
            Some(Ok(idx)) => println!("\x1b[32m✓\x1b[0m cowpoke running in window {}", idx),
            Some(Err(e)) => fail(e),
            None => fail(anyhow::anyhow!("no cowpoke hired on this barn: yeehaw cowpoke hire <name>")),
        },
        Some("say") => {
            let mut from: Option<String> = None;
            let mut to: Option<String> = None;
            let mut words: Vec<String> = Vec::new();
            let mut rest = args[3..].iter();
            while let Some(a) = rest.next() {
                if words.is_empty() && (a == "--help" || a == "-h") {
                    println!("yeehaw cowpoke say [--from WHO] [TEXT]\n\
                              yeehaw cowpoke say --to NAME [TEXT]\n\n\
                              Queues TEXT for this barn's cowpoke. TEXT is read from stdin when none is given.\n\
                              WHO defaults to {}. With --to, TEXT goes to the neighbor NAME's cowpoke instead\n\
                              (see `yeehaw cowpoke pair`), and arrives there as from cowpoke@<this barn>.", cowpoke::OWNER);
                    return;
                }
                if a == "--from" {
                    from = Some(rest.next().cloned().unwrap_or_default());
                } else if let Some(v) = a.strip_prefix("--from=") {
                    from = Some(v.to_string());
                } else if a == "--to" {
                    to = Some(rest.next().cloned().unwrap_or_default());
                } else if let Some(v) = a.strip_prefix("--to=") {
                    to = Some(v.to_string());
                } else {
                    words.push(a.clone());
                }
            }
            if to.is_some() && from.is_some() {
                fail(anyhow::anyhow!("--to can't take --from: the other side decides who mail from this cowpoke is from"));
            }
            let text = if words.is_empty() {
                use std::io::{IsTerminal, Read};
                let mut buf = String::new();
                if !std::io::stdin().is_terminal() {
                    let _ = std::io::stdin().read_to_string(&mut buf);
                }
                buf
            } else {
                words.join(" ")
            };
            match to {
                Some(to) => match cowpoke_mail::send(&to, &text) {
                    Ok(answer) => println!("{to}: {answer}"),
                    Err(e) => fail(e),
                },
                None => match cowpoke::say(from.as_deref().unwrap_or(cowpoke::OWNER), &text) {
                    Ok(d) => print_delivery(d),
                    Err(e) => fail(e),
                },
            }
        }
        // Hands over one waiting message mid-turn. ID is from the tail's
        // `inbox` event.
        Some("now") => match args.get(3) {
            Some(id) => match cowpoke::send_now(id) {
                Ok(d) => print_delivery(d),
                Err(e) => fail(e),
            },
            None => fail(anyhow::anyhow!("usage: yeehaw cowpoke now <id>")),
        },
        // The forced command of a trusted cowpoke's key (see cowpoke_mail.rs).
        // Its sender is the --from written into authorized_keys; it never
        // looks at the command the client asked for.
        Some("receive") => {
            cowpoke_mail::prepare_forced_env();
            match cowpoke_mail::receive(&args[3..], &mut std::io::stdin().lock()) {
                Ok(line) => println!("{line}"),
                Err(e) => fail(e),
            }
        }
        Some("key") => match cowpoke_mail::ensure_key() {
            Ok(k) => println!("{k}"),
            Err(e) => fail(e),
        },
        Some("trust") => {
            let usage = || anyhow::anyhow!("usage: yeehaw cowpoke trust <public key | key file> --as <name>");
            let name = match args.iter().position(|a| a == "--as") {
                Some(i) => args.get(i + 1).cloned().unwrap_or_else(|| fail(usage())),
                None => fail(usage()),
            };
            let at = args.iter().position(|a| a == "--as").unwrap_or(args.len());
            let key = args[3..at].join(" ");
            if key.trim().is_empty() {
                fail(usage());
            }
            match cowpoke_mail::read_key_arg(&key).and_then(|k| cowpoke_mail::trust(&k, &name)) {
                Ok(cowpoke_mail::Trust::Unchanged) => println!("{name} is already trusted"),
                Ok(_) => println!(
                    "\x1b[32m✓\x1b[0m {name}'s cowpoke can send mail here; it arrives as from {}",
                    cowpoke_mail::sender(&name)
                ),
                Err(e) => fail(e),
            }
        }
        Some("untrust") => match args.get(3) {
            Some(name) => match cowpoke_mail::untrust_in(&cowpoke_mail::authorized_keys(), name) {
                Ok(true) => println!("\x1b[32m✓\x1b[0m {name}'s cowpoke can no longer send mail here"),
                Ok(false) => fail(anyhow::anyhow!("{name} isn't trusted here")),
                Err(e) => fail(e),
            },
            None => fail(anyhow::anyhow!("usage: yeehaw cowpoke untrust <name>")),
        },
        Some("trusted") => {
            for c in cowpoke_mail::trusted_in(&cowpoke_mail::authorized_keys()).unwrap_or_else(|e| fail(e)) {
                println!("{}  {}", c.name, c.fingerprint);
                for w in c.warnings() {
                    println!("  \x1b[33mwarning:\x1b[0m {w}");
                }
            }
        }
        Some("neighbor") | Some("neighbors") => {
            let usage = || anyhow::anyhow!("usage: yeehaw cowpoke neighbor add <name> <user@host[:port]> | remove <name> | list");
            match (args.get(3).map(String::as_str), args.get(4), args.get(5)) {
                (Some("add"), Some(name), Some(addr)) => {
                    match cowpoke_mail::Address::parse(addr).and_then(|a| cowpoke_mail::add_neighbor(name, &a).map(|_| a)) {
                        Ok(a) => println!("\x1b[32m✓\x1b[0m {name} is reached at {a}"),
                        Err(e) => fail(e),
                    }
                }
                (Some("remove"), Some(name), None) => match cowpoke_mail::remove_neighbor(name) {
                    Ok(true) => println!("\x1b[32m✓\x1b[0m removed {name}"),
                    Ok(false) => fail(anyhow::anyhow!("no neighbor called {name}")),
                    Err(e) => fail(e),
                },
                (Some("list") | None, None, None) => {
                    for (name, addr) in cowpoke_mail::neighbors() {
                        println!("{name}  {addr}");
                    }
                }
                _ => fail(usage()),
            }
        }
        Some("pair") => {
            const PAIR_HELP: &str = "usage: yeehaw cowpoke pair <name> <user@host[:port] | barn> [--back <user@host[:port]>]\n  \
                 Pairs this cowpoke with another machine's, so each can mail the other.\n  \
                 --back is how that machine reaches this one, when it can't work it out.\n\n  \
                 Host keys: when your own ssh reaches the other machine, its host key is taken from your\n  \
                 known_hosts, as your ssh verified it, and this cowpoke connects only with that key\n  \
                 (StrictHostKeyChecking=yes); a key your ssh doesn't accept stops the pairing. Only where\n  \
                 nothing verified exists (the other machine reaching back here, or pairing by hand) does a\n  \
                 cowpoke take the key it sees on first contact (accept-new), and only that key after.";
            if args.iter().any(|a| a == "--help" || a == "-h") {
                println!("{PAIR_HELP}");
                return;
            }
            let usage = || anyhow::anyhow!("{PAIR_HELP}");
            let flag = |f: &str| args.iter().position(|a| a == f).map(|i| args.get(i + 1).cloned().unwrap_or_else(|| fail(usage())));
            let positional: Vec<&String> = {
                let mut v = Vec::new();
                let mut i = 3;
                while i < args.len() {
                    if args[i].starts_with("--") {
                        i += 2;
                    } else {
                        v.push(&args[i]);
                        i += 1;
                    }
                }
                v
            };
            let [name, target] = positional.as_slice() else { fail(usage()) };
            let p = cowpoke_mail::Pair {
                name: name.to_string(),
                target: target.to_string(),
                back: flag("--back"),
                key: flag("--key"),
                called: flag("--called"),
            };
            match cowpoke_mail::pair(&p) {
                Ok(done) => {
                    print!("{}", done.report);
                    if !done.ok {
                        std::process::exit(1);
                    }
                }
                Err(e) => fail(e),
            }
        }
        Some("ping") => match args.get(3) {
            Some(name) => match cowpoke_mail::ping(name) {
                Ok(answer) => println!("{name}: {answer}"),
                Err(e) => fail(e),
            },
            None => fail(anyhow::anyhow!("usage: yeehaw cowpoke ping <name>")),
        },
        Some("tail") => {
            let follow = args.iter().any(|a| a == "--follow" || a == "-f");
            let lines = args
                .iter()
                .position(|a| a == "--lines" || a == "-n")
                .and_then(|i| args.get(i + 1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(50);
            if let Err(e) = cowpoke_tail::tail(lines, follow) {
                fail(e)
            }
        }
        Some("answer") => match args.get(3).map(|s| s.as_str()) {
            Some(a @ ("allow" | "deny")) => match cowpoke_tail::answer(a == "allow") {
                Ok(()) => println!("\x1b[32m✓\x1b[0m answered {}", a),
                Err(e) => fail(e),
            },
            _ => fail(anyhow::anyhow!("usage: yeehaw cowpoke answer allow|deny")),
        },
        // Picks answers to the cowpoke's open multiple-choice question.
        // Typed ("other") answers come on stdin, one line per `o`.
        Some("choose") => match (args.get(3), args.get(4)) {
            (Some(call), Some(spec)) => {
                use std::io::{IsTerminal, Read};
                let mut others = String::new();
                if spec.contains('o') && !std::io::stdin().is_terminal() {
                    let _ = std::io::stdin().take(64 * 1024).read_to_string(&mut others);
                }
                match cowpoke_ask::choose(call, spec, &others) {
                    Ok(()) => println!("\x1b[32m✓\x1b[0m answered"),
                    Err(e) => fail(e),
                }
            }
            _ => fail(anyhow::anyhow!("usage: yeehaw cowpoke choose <call> <picks>  (e.g. 2/1,3,o; typed answers on stdin, one line per o)")),
        },
        Some("agent") => match args.get(3) {
            Some(id) => {
                if let Err(e) = cowpoke_tail::print_agent(id) {
                    fail(e)
                }
            }
            None => fail(anyhow::anyhow!("usage: yeehaw cowpoke agent <id>")),
        },
        Some("upload") => {
            let (Some(name), Some(size)) = (args.get(3), args.get(4).and_then(|s| s.parse::<usize>().ok())) else {
                fail(anyhow::anyhow!("usage: yeehaw cowpoke upload <name> <bytes>  (the bytes on stdin)"))
            };
            match cowpoke::save_upload(&cowpoke::uploads_dir(), name, size, &mut std::io::stdin().lock()) {
                Ok(path) => println!("{}", path.display()),
                Err(e) => fail(e),
            }
        }
        Some("compact") => match cowpoke::compact() {
            Ok(d) => print_delivery(d),
            Err(e) => fail(e),
        },
        // Run by the cowpoke's own hooks when a turn ends; quiet unless it fails.
        // `--later` hands off to a detached `--after N` and returns at once.
        Some("deliver") => {
            let flag = args.get(3).map(|s| s.as_str());
            let result = match flag {
                Some("--later") => cowpoke::deliver_later(),
                Some("--after") => {
                    let secs = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
                    std::thread::sleep(std::time::Duration::from_secs(secs));
                    cowpoke::deliver().map(|_| ())
                }
                _ => cowpoke::deliver().map(print_delivery),
            };
            if let Err(e) = result {
                fail(e)
            }
        }
        Some("status") | None => match cowpoke::hired() {
            Some(c) => println!("{}", cowpoke::status_line(&c.name, cowpoke::find_window(&tmux::list_yeehaw_windows()))),
            None => println!("no cowpoke"),
        },
        _ => {
            eprintln!("Usage: yeehaw cowpoke <hire NAME [--harness claude|codex|grok]|start|status|say [--from WHO|--to NAME] [TEXT]|now ID|tail --json [--lines N] [--follow]|answer allow|deny|choose CALL PICKS|agent ID|upload NAME BYTES|compact|deliver>");
            eprintln!("  say reads TEXT from stdin when none is given. WHO defaults to {}.", cowpoke::OWNER);
            eprintln!("Mail between cowpokes: yeehaw cowpoke <pair NAME USER@HOST[:PORT]|key|trust KEY --as NAME|untrust NAME|trusted|neighbor add|remove|list|ping NAME>");
            std::process::exit(1);
        }
    }
}

/// What `yeehaw --help` shows: only the commands a person types. The rest
/// (`cowpoke`, `ranch`, `gate`, `mcp-server`, `trail`, `worm`, `sync`, …) are
/// plumbing for the phone, the desktop app, Claude's hooks and schedules; they
/// still work, they just aren't advertised here.
const HELP: &str = "\
Yeehaw: your ranch from the terminal.

Usage:
  yeehaw                  Open the dashboard
  yeehaw invite           Connect your iPhone (Cowpoke) to this machine
  yeehaw window           Open Cowpoke for desktop (install | update | path)
  yeehaw connect <barn>   Open a barn's dashboard over SSH
  yeehaw hooks install    Track Claude sessions you start outside Yeehaw
  yeehaw cowpoke pair <name> <user@host|barn>
                          Let this machine's cowpoke message another's
  yeehaw --version        Print the version

Inside the dashboard, press ? for keys.";

fn help_text() -> String {
    HELP.to_string()
}

fn handle_subcommands(args: &[String]) -> bool {
    match args.get(1).map(|s| s.as_str()) {
        Some("--help") | Some("-h") | Some("help") => {
            println!("{}", help_text());
            true
        }
        Some("--version") | Some("-V") | Some("version") => {
            println!("yeehaw {}", env!("CARGO_PKG_VERSION"));
            true
        }
        Some("mcp-server") => {
            if let Err(e) = run_mcp_server() {
                eprintln!("MCP server error: {}", e);
                std::process::exit(1);
            }
            true
        }
        Some("hooks") => {
            handle_hooks_subcommand(args);
            true
        }
        Some("worm") => {
            handle_worm_subcommand(args);
            true
        }
        Some("trail") => {
            handle_trail_subcommand(args);
            true
        }
        Some("skills") => {
            handle_skills_subcommand(args);
            true
        }
        Some("brand") => {
            handle_brand_subcommand(args);
            true
        }
        Some("ranchhands") => {
            handle_ranchhands_subcommand(args);
            true
        }
        Some("sync") => {
            if let Err(e) = sync::engine::run_cli(&args[2..]) {
                eprintln!("\x1b[31mError:\x1b[0m {}", e);
                std::process::exit(1);
            }
            true
        }
        Some("cowpoke") => {
            handle_cowpoke_subcommand(args);
            true
        }
        // Plumbing for the hooks of sessions a cowpoke opened; not in --help.
        Some("session") => {
            sessions::handle_subcommand(args);
            true
        }
        Some("ranch") => {
            ranch_watch::handle_subcommand(args);
            true
        }
        Some("window") => {
            window_app::handle_subcommand(args);
            true
        }
        Some("invite") => {
            invite::handle_subcommand(args);
            true
        }
        Some("gate") => gate::run(),
        Some("connect") => {
            match args.get(2) {
                Some(name) => {
                    if let Err(e) = connect::run(name) {
                        eprintln!("\x1b[31mError:\x1b[0m {}", e);
                        std::process::exit(1);
                    }
                }
                None => {
                    eprintln!("Usage: yeehaw connect <barn>");
                    std::process::exit(1);
                }
            }
            true
        }
        _ => false,
    }
}

fn handle_hooks_subcommand(args: &[String]) {
    if args.get(2).map(|s| s.as_str()) == Some("install") {
        match hooks::install_hook_script() {
            Ok(path) => {
                println!("\x1b[32m✓\x1b[0m Hook script installed: {}", path.display());
                println!();
                println!("\x1b[33mNote:\x1b[0m Sessions Yeehaw launches pass this config to");
                println!("`claude --settings` themselves, so they need nothing else — and nothing");
                println!("in ~/.claude/settings.json. This command is for Claude sessions you start");
                println!("yourself in a terminal, which Yeehaw has no hand in launching.");

                if hooks::check_claude_hooks_installed() {
                    println!("\n\x1b[32m✓\x1b[0m Claude hooks already configured in ~/.claude/settings.json");
                } else {
                    println!("\nTo enable status tracking for external Claude sessions,");
                    println!("add this to ~/.claude/settings.json:");
                    let config = hooks::get_claude_hooks_config();
                    println!("{}", serde_json::to_string_pretty(&config).unwrap_or_default());
                }
            }
            Err(e) => {
                eprintln!("\x1b[31mError:\x1b[0m Failed to install hooks: {}", e);
                std::process::exit(1);
            }
        }
    } else {
        println!("Usage: yeehaw hooks install");
        println!();
        println!("Install Claude hooks for session status tracking.");
        println!("Note: Sessions Yeehaw launches already pass these hooks to `claude --settings`");
        println!("on the command line. This is only for Claude sessions you start yourself.");
    }
}

fn handle_skills_subcommand(args: &[String]) {
    match args.get(2).map(|s| s.as_str()) {
        Some("install") => {
            match hooks::install_skill() {
                Ok(path) => {
                    println!("\x1b[32m✓\x1b[0m Skill installed: {}", path.display());
                    println!();
                    println!("To use this skill, add it to Claude Code:");
                    println!("  claude /install-skill {}", path.display());
                }
                Err(e) => {
                    eprintln!("\x1b[31mError:\x1b[0m Failed to install skill: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("path") => {
            let path = config::skills_dir().join("yeehaw-project-setup.skill");
            println!("{}", path.display());
        }
        _ => {
            println!("Usage: yeehaw skills <command>");
            println!();
            println!("Commands:");
            println!("  install   Install bundled skills to ~/.yeehaw/skills/");
            println!("  path      Print the path to the installed skill file");
        }
    }
}

/// `yeehaw brand <name>`: brand this machine as barn `<name>`, so livestock
/// recorded here names a real barn rather than the synthetic `local`.
fn handle_brand_subcommand(args: &[String]) {
    let Some(name) = args.get(2) else {
        println!("Usage: yeehaw brand <name>");
        println!();
        println!("Brand this machine as barn <name>: records it in barns/<name>.yaml and");
        println!("pins every livestock that lives here to that barn.");
        return;
    };
    // `{:#}`, not `{}`: `adopt_this_machine`'s refusals are the whole of the
    // user's guidance — an unparseable project's path, or the barn that turns
    // out to be some other machine. Plain `{}` renders only the outermost
    // context and throws every one of them away.
    match migrate::adopt_this_machine(name) {
        Ok(report) => {
            println!("This machine is now barn '{}'.", name);
            if report.barn_created {
                println!("  created barns/{}.yaml", name);
            }
            if report.livestock_reassigned > 0 {
                println!(
                    "  pinned {} livestock to '{}' across {} project(s)",
                    report.livestock_reassigned,
                    name,
                    report.projects_touched.len()
                );
            }
        }
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {:#}", e);
            std::process::exit(1);
        }
    }
}

fn handle_ranchhands_subcommand(args: &[String]) {
    if args.get(2).map(|s| s.as_str()) != Some("cleanup") {
        println!("Usage: yeehaw ranchhands cleanup");
        println!();
        println!("Removes what ranch hands used to copy into projects and barns: one livestock");
        println!("per pod, one barn per cluster node, and Terraform critters. Ranch hands now");
        println!("keep what they see in their own snapshot. Anything you wrote is left alone,");
        println!("and projects, barns and ranch hands are copied under backups/ first.");
        return;
    }
    match migrate::drop_ranchhand_imports() {
        Ok(report) => {
            match &report.backup {
                Some(backup) => println!("Backed up to {}", backup.display()),
                None => println!("Nothing imported was found."),
            }
            if report.livestock_removed > 0 {
                println!("  removed {} imported livestock", report.livestock_removed);
            }
            if report.herd_refs_removed > 0 {
                println!("  removed {} herd entries that named them", report.herd_refs_removed);
            }
            for barn in &report.barns_removed {
                println!("  removed barn '{}'", barn);
            }
            for barn in &report.barns_kept {
                println!("  kept barn '{}': it holds a critter that was added by hand", barn);
            }
            for barn in &report.cluster_barns_created {
                println!("  created barn '{}' for its cluster", barn);
            }
            for failure in &report.cluster_barns_failed {
                println!("  could not create a cluster barn for {}", failure);
            }
            println!("Press s on a ranch hand, or ask Claude to sync it, to observe again.");
        }
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {:#}", e);
            std::process::exit(1);
        }
    }
}

fn handle_worm_subcommand(args: &[String]) {
    match args.get(2).map(|s| s.as_str()) {
        Some("exec") => {
            if let Some(worm_name) = args.get(3) {
                if let Err(e) = run_worm_exec(worm_name) {
                    eprintln!("\x1b[31mError:\x1b[0m {}", e);
                    std::process::exit(1);
                }
            } else {
                eprintln!("Usage: yeehaw worm exec <name>");
                std::process::exit(1);
            }
        }
        Some("run") => {
            let Some(name) = args.get(3) else {
                eprintln!("Usage: yeehaw worm run <name> [--trigger <kind>]");
                std::process::exit(1);
            };
            let trigger = flag(args, "--trigger").unwrap_or("manual");
            match jobs::run_worm(name, trigger, true) {
                Ok(code) => std::process::exit(code.clamp(0, 255)),
                Err(e) => {
                    jobs::fail_and_close(&format!("worm {}", name), &e);
                    std::process::exit(1);
                }
            }
        }
        Some("sync") => {
            match crontab::sync_crontab() {
                Ok(()) => println!("\x1b[32m✓\x1b[0m Crontab synced"),
                Err(e) => {
                    eprintln!("\x1b[31mError:\x1b[0m Failed to sync crontab: {}", e);
                    std::process::exit(1);
                }
            }
        }
        Some("list") => {
            let worms = config::load_worms();
            if worms.is_empty() {
                println!("No worms configured");
            } else {
                for worm in &worms {
                    let status = if worm.enabled { "\x1b[32m✓\x1b[0m" } else { "\x1b[31m✗\x1b[0m" };
                    let cmd_preview: String = worm.command.chars().take(40).collect();
                    println!("{} {:<20} {:<15} {:<8} {}",
                        status, worm.name, worm.schedule, worm.worm_type, cmd_preview);
                }
            }
        }
        _ => {
            println!("Usage:");
            println!("  yeehaw worm exec <name>   Trigger a worm (called by cron)");
            println!("  yeehaw worm run <name>    Run a worm here, in this terminal");
            println!("  yeehaw worm sync          Sync crontab with worm configs");
            println!("  yeehaw worm list          List all worms");
        }
    }
}

fn handle_trail_subcommand(args: &[String]) {
    match args.get(2).map(|s| s.as_str()) {
        Some("poll") => {
            let livestock_name = match args.get(3) {
                Some(name) => name,
                None => {
                    eprintln!("Usage: yeehaw trail poll <livestock> <trail>");
                    std::process::exit(1);
                }
            };
            let trail_name = match args.get(4) {
                Some(name) => name,
                None => {
                    eprintln!("Usage: yeehaw trail poll <livestock> <trail>");
                    std::process::exit(1);
                }
            };
            handle_trail_poll(livestock_name, trail_name);
        }
        Some("run") => {
            let (Some(livestock), Some(trail)) = (args.get(3), args.get(4)) else {
                eprintln!("Usage: yeehaw trail run <livestock> <trail> [--project <p>] [--barn <b>]");
                std::process::exit(1);
            };
            match jobs::run_trail(livestock, trail, flag(args, "--project"), flag(args, "--barn"), true) {
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    jobs::fail_and_close(&format!("trail {}", trail), &e);
                    std::process::exit(1);
                }
            }
        }
        _ => {
            println!("Usage:");
            println!("  yeehaw trail poll <livestock> <trail>   Poll for new commits and trigger trail");
            println!("  yeehaw trail run <livestock> <trail>    Run a trail here, in this terminal");
        }
    }
}

/// The livestock named `livestock_name`, the barn to poll it on, and its
/// project.
///
/// The poller drives a trail on the machine the checkout lives on, over ssh, so
/// a livestock that lives *here* has no barn to poll it from and never had one:
/// before adoption it said `barn: None` and this search skipped it. Resolving
/// keeps that true afterwards, rather than letting adoption quietly point the
/// poller at this machine's own self-barn — a record with no host, which would
/// turn a clean "has no barn" into an ssh failure inside the run.
fn find_pollable_livestock(
    livestock_name: &str,
) -> Option<(types::Livestock, types::Barn, String)> {
    let barns = config::load_barns();
    for project in config::load_projects() {
        let Some(ls) = project.livestock.iter().find(|l| l.name == livestock_name) else {
            continue;
        };
        let Some(barn_name) = config::resolve_livestock_barn(ls) else {
            continue;
        };
        if let Some(barn) = barns.iter().find(|b| b.name == barn_name) {
            return Some((ls.clone(), barn.clone(), project.name.clone()));
        }
    }
    None
}

fn handle_trail_poll(livestock_name: &str, trail_name: &str) {
    // 1. Find livestock across all projects
    let (livestock, barn, project) = match find_pollable_livestock(livestock_name) {
        Some(f) => f,
        None => {
            eprintln!("Livestock '{}' not found or has no barn", livestock_name);
            std::process::exit(1);
        }
    };

    // 2. Load the trail
    let trail = match config::load_trail(trail_name) {
        Some(t) => t,
        None => {
            eprintln!("Trail '{}' not found", trail_name);
            std::process::exit(1);
        }
    };

    // 3. Get repo URL from livestock
    let repo_url = match livestock.repo.as_deref() {
        Some(url) => url,
        None => {
            eprintln!("Livestock '{}' has no repo URL configured", livestock_name);
            std::process::exit(1);
        }
    };

    // 4. Get branch - from trail trigger config, or livestock, or default "main"
    let branch = trail.push_branches()
        .and_then(|b| b.first())
        .map(|s| s.as_str())
        .or(livestock.branch.as_deref())
        .unwrap_or("main");

    // 5. Call check_and_trigger
    match trails::polling::check_and_trigger(
        livestock_name,
        trail_name,
        repo_url,
        branch,
        &barn,
        &project,
    ) {
        Ok(true) => println!("New commits detected, trail triggered"),
        Ok(false) => println!("No new commits"),
        Err(e) => {
            eprintln!("Poll error: {}", e);
            std::process::exit(1);
        }
    }
}

fn run_tui() -> Result<()> {
    let mut terminal = ratatui::init();

    // Only a panic on the TUI's own thread ends the TUI. A background thread
    // (file watcher, ssh stream readers) dying used to restore the terminal
    // here while the app loop kept running — the dashboard dropped out of raw
    // mode and the alternate screen with the panic text printed over it. Those
    // go to a log instead, and the dashboard carries on.
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        if std::thread::current().name() == Some("main") {
            ratatui::restore();
            original_hook(panic_info);
        } else {
            log_background_panic(panic_info);
        }
    }));

    views::splash::run_splash(&mut terminal);
    let result = app::run(&mut terminal);
    ratatui::restore();
    result
}

/// Append a background thread's panic to `~/.yeehaw/panic.log`. Never to
/// stderr: that is the TUI's screen.
fn log_background_panic(info: &std::panic::PanicHookInfo<'_>) {
    use std::io::Write;
    let thread = std::thread::current();
    let line = format!(
        "{} thread '{}' panicked: {}\n",
        chrono::Local::now().to_rfc3339(),
        thread.name().unwrap_or("<unnamed>"),
        info
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config::yeehaw_dir().join("panic.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn run_mcp_server() -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(mcp_server::run())
}

/// What cron calls. Opens the worm's window in the `yeehaw` session and
/// returns; with no session running it does nothing at all.
///
/// Poll worms are the exception to "opens a window": they fire every minute or
/// so and are plumbing, not work anyone watches, so they run right here and
/// only the trail they set off gets a window.
fn run_worm_exec(worm_name: &str) -> Result<()> {
    jobs::ensure_path();
    if !tmux::yeehaw_session_exists() {
        return Ok(());
    }
    if worm_name.starts_with("poll--") {
        jobs::run_worm(worm_name, "cron", false)?;
        return Ok(());
    }
    jobs::launch_worm(worm_name, "cron")?;
    Ok(())
}

/// The value after `name` in `args`, e.g. `--barn pi`.
fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(|s| s.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn livestock(name: &str, barn: Option<&str>) -> types::Livestock {
        types::Livestock {
            name: name.into(),
            path: format!("/tmp/{name}"),
            barn: barn.map(str::to_string),
            repo: Some("https://github.com/acme/api".into()),
            branch: None,
            log_path: None,
            env_path: None,
            source: None,
            k8s_metadata: None,
            trails: vec![],
        }
    }

    fn barn(name: &str) -> types::Barn {
        types::Barn {
            name: name.into(),
            host: Some("10.0.0.2".into()),
            user: Some("forge".into()),
            port: None,
            identity_file: None,
            critters: vec![],
            ..Default::default()
        }
    }

    /// `yeehaw brand <name>` is the one way in to adoption: it has to leave this
    /// machine named, with its own barn record.
    #[test]
    fn brand_names_this_machine_as_the_barn_given() {
        let _ranch = testing::temp_ranch();
        let args: Vec<String> = ["yeehaw", "brand", "imac"].iter().map(|s| s.to_string()).collect();

        assert!(handle_subcommands(&args), "`brand` is not a subcommand");

        assert_eq!(config::this_barn_name().as_deref(), Some("imac"));
        assert!(
            config::load_barns().iter().any(|b| b.name == "imac"),
            "branding did not persist this machine's barn"
        );
    }

    /// `yeehaw trail poll` drives a trail on the machine the checkout lives on,
    /// over ssh. A livestock that lives *here* has never been pollable — it
    /// said `barn: None` and this search skipped it — and adoption must not
    /// change that by quietly pointing the poller at this machine's own
    /// hostless self-barn.
    #[test]
    fn the_trail_poller_answers_the_same_before_and_after_adoption() {
        let _ranch = testing::temp_ranch();

        let mut pi = barn("pi");
        config::save_barn(&mut pi).unwrap();

        let mut project = types::Project {
            name: "api".into(),
            path: "/tmp/api".into(),
            summary: None,
            color: None,
            gradient_spread: None,
            gradient_inverted: None,
            livestock: vec![livestock("web", None), livestock("worker", Some("pi"))],
            herds: vec![],
            wiki: vec![],
            issue_provider: None,
            wiki_provider: None,
            id: None,
            created_at: None,
            updated_at: None,
        };
        config::save_project(&mut project).unwrap();

        assert!(
            find_pollable_livestock("web").is_none(),
            "a livestock on this machine has no barn to poll it on"
        );
        assert_eq!(
            find_pollable_livestock("worker").map(|(_, b, _)| b.name),
            Some("pi".to_string())
        );

        // Rewrites `web` on disk to `barn: imac` and persists the self-barn.
        migrate::adopt_this_machine("imac").unwrap();

        assert!(
            find_pollable_livestock("web").is_none(),
            "adoption renamed the livestock; it did not give it somewhere to be polled from"
        );
        assert_eq!(
            find_pollable_livestock("worker").map(|(_, b, _)| b.name),
            Some("pi".to_string()),
            "a real remote barn is untouched by adoption"
        );
    }
}

#[cfg(test)]
mod help_tests {
    use super::help_text;

    #[test]
    fn help_lists_only_what_a_person_types() {
        let h = help_text();
        for shown in ["yeehaw invite", "yeehaw window", "yeehaw connect", "yeehaw hooks install", "yeehaw cowpoke pair <name> <user@host|barn>", "--version"] {
            assert!(h.contains(shown), "help should show {shown}");
        }
        for hidden in ["ranch", "gate", "mcp-server", "trail", "worm", "sync", "skills", "brand", "deliver"] {
            assert!(!h.contains(&format!("yeehaw {hidden}")), "help should not advertise {hidden}");
        }
        // `cowpoke pair` is typed by a person; the rest of `cowpoke` is plumbing.
        for (at, _) in h.match_indices("yeehaw cowpoke") {
            assert!(h[at..].starts_with("yeehaw cowpoke pair "), "help should only show cowpoke pair: {}", &h[at..]);
        }
    }
}
