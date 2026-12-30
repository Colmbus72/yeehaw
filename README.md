<div align="center">

```
             ██╗   ██╗███████╗███████╗██╗  ██╗ █████╗ ██╗    ██╗
 ░ ░▒░ ░▒░   ╚██╗ ██╔╝██╔════╝██╔════╝██║  ██║██╔══██╗██║    ██║
░▒ · ‿ · ▒░   ╚████╔╝ █████╗  █████╗  ███████║███████║██║ █╗ ██║
▒░ ▒░▒░ ░▒     ╚██╔╝  ██╔══╝  ██╔══╝  ██╔══██║██╔══██║██║███╗██║
 ░▒░ ░▒░ ░      ██║   ███████╗███████╗██║  ██║██║  ██║╚███╔███╔╝
                ╚═╝   ╚══════╝╚══════╝╚═╝  ╚═╝╚═╝  ╚═╝ ╚══╝╚══╝
```

A terminal dashboard for managing projects, servers, and Claude sessions.

</div>

## Quick Start

```bash
curl -LsSf https://yeehaw.cool/install.sh | sh    # or: brew install Colmbus72/yeehaw/yeehaw
yeehaw
```

**Requirements:** tmux. On Linux, build from source: `cargo install --git https://github.com/Colmbus72/yeehaw`

Config lives in `~/.yeehaw/`. Press `n` from the dashboard to create your first project or barn, then `c` to start Claude in it. Claude sessions started from Yeehaw get its MCP server automatically. To add it elsewhere: `claude mcp add yeehaw -- yeehaw mcp-server`.

Prefer Codex? Press `a` (agents) on the dashboard and switch it on: `o` (or any free letter you pick) then starts a Codex session the same way, with the same MCP server and status. Each agent's key appears only while its CLI is on PATH. Sign in with `codex login` first; Yeehaw leaves accounts to the CLI.

Grok Build works the same way: switch it on there and `x` starts a Grok session. Sign in with `grok login` first. Grok has no per-session flag for MCP servers or hooks, so the first Grok session Yeehaw starts adds a `yeehaw` server to `~/.grok/config.toml` (through `grok mcp add`) and writes `~/.grok/hooks/yeehaw.json`. Every Grok session on the machine then has the yeehaw tools; the hooks do nothing outside sessions Yeehaw started. Yeehaw starts Grok with `--trust`, because Grok runs no hooks in a folder it has not been told to trust, and that marks the project's folder as trusted in Grok.

## Features

```
       /;    ;\
   __  \\____//
  /{_\_/   `'\___
  \___   (o)  (o }
    /          :-'  Livestock - Deployed instances of your repository (local, staging, prod)
      \_    `__\\
        \___(o'o)
        (  `===='
```

```
              __
     /\    .-" /
    /  ; .'  .'
   :   :/  .'
    \  ;-.'
  --..__/ `.        Critters - System services (MySQL, Redis, NGINX). View logs via journalctl.
  .'     o  \
             ;
    \       :
     `.__.--'
```

```
      _.-^-._
   .-'   _   '-.
  /     |_|     \
 /               \
/|     _____     |\ Barns - Servers (local or remote via SSH).
 |    |==|==|    |
 |    |--|--|    |
 |    |==|==|    |
```

```
       ,_.,
    __/ `_(__
   '-..,__..-`
     @ *Y*|
     |  - |         Ranch Hands - Observe what runs in Kubernetes or Terraform.
  ___'_..'.._
 /   \_\'/_| \
```

```
        _    _
      ('')  ('')
   ~~~(  )~~(  )~~  Worms - Scheduled jobs. Shell commands or Claude prompts on a cron.
```

```
    ______________
   |  TRAIL  ---> |
   |______________| Trails - Multi-step automations in GitHub Actions-style YAML.
         ||
   ^^^^^^^^^^^^^^^
```

**Projects**       Organize codebases with per-project wikis and deployment tracking

**Herds**          Environments: what you put in one, and what its ranch hands see running

Yeehaw reads your infrastructure; it does not apply it. What you write by hand is your intent, what a ranch hand observes is the current state, and trails are how you change things.

## Keybindings

| Key | Action | Key | Action |
| --- | --- | --- | --- |
| `j` `k` | move | `n` | new |
| `Tab` | switch panel | `d` | delete |
| `Enter` | open | `c` | Claude / connect to barn |
| `Esc` | back | `s` | shell / SSH |
| `?` | help | `v` | session grid |
| `q` | detach | `Q` | quit |
| `a` | agents: which key opens Claude / Codex / Grok | | |

From any window: `Ctrl+Y` dashboard · `Ctrl+H`/`Ctrl+L` prev/next window · `Ctrl+P` vault · `Ctrl+Q` home (local dashboard, from any session or barn)

## License

MIT
