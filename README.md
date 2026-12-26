# PromptScope

See exactly what your AI coding agent sends to the model: the system prompt, every tool definition, the whole conversation, and the reply.

PromptScope is a small local proxy with a window and a command line. You point your agent at it instead of the real API. It forwards every request unchanged, with your login or API key, through your company proxy if you have one, and streams the reply straight back. For each real model call it writes a readable Markdown file and shows the call live in the window.

Works on Windows and Linux. It's a single program, `promptscope`, with no runtime to install.

With Docker you can also run agents, including VS Code and other GUI apps, in a [sandbox](#sandbox-docker) whose only way to the internet is through PromptScope.

**Documentation:** https://miladganjali.github.io/PromptScope/

## Download

Ready-made builds are on the [Releases](https://github.com/miladganjali/PromptScope/releases) page. Each file has a `.sha256` checksum next to it.

- **Windows installer (`.msi`):** installs for your account only, no administrator rights needed, in `%LOCALAPPDATA%\Programs\PromptScope`. It adds PromptScope to the Start menu and `promptscope` to your PATH. A newer installer upgrades it in place. The installer is not signed, so Windows SmartScreen may ask you to confirm (**More info → Run anyway**).
- **Windows `.zip`** or **Linux `.tar.gz`:** unpack and run `promptscope`.

## Uninstall

On Windows, uninstall PromptScope from **Settings → Apps**. It asks two questions:

1. Whether to remove its settings, the sandbox certificate and the Docker sandbox (container, home volume with sign-ins, images).
2. Whether to delete your captures. Only PromptScope's own files are deleted, so other files in a log folder you picked stay.

Answer No to keep them. A silent uninstall (`msiexec /x … /qn`) removes the settings and sandbox and keeps the captures. Upgrades remove nothing.

With the `.zip` or on Linux, run `promptscope cleanup` before deleting the program. It lists what it found and asks the same questions (`--yes` to skip them, `--captures` to delete the captures too). If Docker isn't running, it prints the `docker` commands that remove the sandbox later.

## Build

You need [Rust](https://rustup.rs) (stable) and a C compiler. On Linux you also need the ALSA headers for the microphone bridge (Debian/Ubuntu: `libasound2-dev`, Fedora: `alsa-lib-devel`).

```powershell
cargo build --release
```

The program is `target/release/promptscope` (`promptscope.exe` on Windows). Copy it anywhere.

**Linux**: building needs only `gcc` (Debian/Ubuntu: `build-essential`). The window loads these system libraries when it starts. Most desktops already have them, but minimal installs and WSL may not:

```bash
# Debian / Ubuntu
sudo apt install libxkbcommon0 libxkbcommon-x11-0 libegl1 libgl1 libwayland-client0 libx11-6 libxcursor1 libxrandr2 libxi6
# Fedora
sudo dnf install libxkbcommon libxkbcommon-x11 mesa-libEGL mesa-libGL libwayland-client libX11 libXcursor libXrandr libXi
```

The command line (`promptscope run`) needs none of them. On WSL, the window needs WSLg; **Launch agent** also needs a terminal emulator, e.g. `sudo apt install xterm`.

## Use the window

Run `promptscope` with no arguments, or double-click it.

1. Under **Where does the agent run?** (top left), choose **In the sandbox** (see [Sandbox](#sandbox-docker)) or **On this computer**. Numbered steps follow.
2. **On this computer:** in step 1, choose your agent, how you sign in, and a **project folder**. In step 2, press **Start logging**. In step 3, press **Launch agent in project folder**, or copy the PowerShell or bash command shown and run it yourself.
3. Use your agent. Each model call appears in **Requests** on the right. Click a row, or use ↑ and ↓, to see its system prompt, tools, messages, response, token usage and headers. The **From** column says whether it came from the sandbox or this computer. Captures from earlier runs in the same log folder are listed too.
4. Things you set once are under **⚙ Settings** in the header: port, log folder (default: your app-data folder), **company proxy** (*Auto* uses `HTTPS_PROXY` / `HTTP_PROXY` / `NO_PROXY` from your environment or a `.env` file, *Manual* takes a URL such as `http://user:password@proxy:8080`, *Off* connects directly), **Prices** and **Reset sandbox**.
5. **Help** in the header opens the [guide](https://miladganjali.github.io/PromptScope/) and the page with the newest PromptScope, updates the agents in the running sandbox, and shows your version (**About**).

### Several projects

You can work on several projects at the same time, each in its own tab under the header.

- **+ Add project** opens another folder. It starts with the account and agent of the tab you add it from; what you change afterwards (account, agent, sandbox or this computer, containers, programs) is that project's own. **✕** closes a tab and keeps its files, settings and chats.
- **In the sandbox**, all open projects are in **one** sandbox, with one Start and Stop. **Open terminal** opens in the project of the tab. The first project is at `/workspace`, others at `/workspaces/<name>`, and a project keeps its place, so `claude --continue` finds its chat again. **Copy command** next to it copies the same command, to paste into a terminal PromptScope doesn't open itself, such as the one in your editor.
- **Open the projects before you press Start.** Docker can't add a folder to a running container, so adding one later needs a restart of the sandbox, which closes the terminals in it. PromptScope asks first and never restarts by itself.
- **Agents in the sandbox can read and change every project in it**, and reach the ports and sites you allowed for any of them. The programs and containers you allow stay per project. Close the tabs of projects that must not see each other, and restart the sandbox.
- **On this computer**, each project has its own logger and port (8787, 8788, …), so several can run at once.
- **Requests** can show **All projects** or **This project**.

### Several accounts

If you use one computer for a company account and a personal one, PromptScope can keep both signed in, so you don't have to log out and in again. This works for **Claude Code** and **Codex**.

- Next to **Launch agent** (on this computer) and **Open terminal** (in the sandbox) there is an **Account** picker. **Usual sign-in** is Claude Code and Codex as you always use them (`~/.claude`, `~/.codex`); PromptScope never touches it.
- **＋ Add account…** creates a named account (for example *Company*) with its own folders: `CLAUDE_CONFIG_DIR` and `CODEX_HOME` point there when you launch with it. On this computer they are in your app-data folder under `accounts\<name>`, in the sandbox in `~/.accounts/<name>`.
- The first launch with an account asks you to sign in once (`/login` in Claude Code, `codex login`). After that each account stays signed in, and you can run them side by side.
- **Copy my usual Claude Code and Codex settings** copies `settings.json`, `CLAUDE.md`, your commands, agents and skills, and Codex's `config.toml`, but never a sign-in, history or project data.
- Every call is recorded with its account: the **From** column shows it ("Claude Code · Company"), and the **Usage** tab has an **Account** filter and a **By account** breakdown.
- **Remove** takes an account off the list only. Its folders, and so its sign-in, stay on disk until you delete them.

### Usage and cost

The **Usage** tab, next to **Requests**, adds up the tokens of every captured call, per project and per session, for **Today**, **7 days**, **30 days** or **All**:

- **Charts** at the top: cost (or tokens, with the Cost / Tokens switch) per hour, day or week, stacked by project, and the total per model. The four biggest projects get their own colour, the same one their card below shows; the rest are grouped as *Other*. Point at a bar to see its numbers.

- **Project** is the folder of the project the terminal or the logging was opened for. Captures made before PromptScope recorded it are listed under *Project not recorded*, and so are calls from VS Code in the desktop when several projects are open.
- **Session** is the agent's own session id when it sends one (Claude Code does). For other agents, calls less than 30 minutes apart count as one session.
- Each session shows its input, cache write, cache read and output tokens, and the **cost**. Click a session to see its requests; the ✕ on the session button in Requests shows every request again.
- The totals come from `usage.db`, a small SQLite index in the log folder that each call is added to as it is captured, so they stay quick with thousands of captures. The capture files remain the record: captures copied into the folder are added, deleted ones drop out, and a deleted `usage.db` is rebuilt from the files.

> **The cost is an estimate at the provider's API list price**, built in from the Anthropic, OpenAI and Google price pages on 2026-12-10. If you sign in with a subscription such as Claude Pro or ChatGPT Plus, you are not billed per token, so the figure shows what the same work would cost on the API. Prices change: to set your own, or add a model PromptScope does not know, open **Prices…** in the Usage tab (or **⚙ Settings → Prices**). Your prices are saved as `prices` in the settings file and win over the built-in ones. A model with no price has its tokens counted, and its cost shown as "–".

## Use the command line

```powershell
promptscope run                                    # asks which agent the first time, then remembers
promptscope run --agent claude-code --provider anthropic --log-dir D:\logs --project D:\code\myapp --launch
promptscope run --company-proxy http://proxy.mycompany.com:8080
promptscope run --company-proxy off
promptscope run --force                            # ask the setup questions again
promptscope agents                                 # list agents and provider ids
promptscope render path\to\capture.md              # print a capture's Markdown again
promptscope cleanup                               # remove settings, certificate, sandbox (asks about captures)
promptscope usage --days 7 --sessions              # tokens and API-price cost per project and session
promptscope accounts add Company --copy-settings   # a second Claude Code / Codex sign-in
promptscope run --agent claude-code --account Company --launch
promptscope sandbox shell --account Company        # a sandbox shell with that account
```

`promptscope run` prints the command to start your agent, then one line per call:

```
● POST /v1/messages → 200 (3140 ms)  45708 in / 4 out  D:\logs\2026-12-06T21-11-14-587_claude-code.md
```

Press Ctrl+C to stop. The window and the command line share the same saved settings.

| Option | What it does |
|---|---|
| `--agent`, `--provider` | Which agent, and how you sign in (`promptscope agents` lists them) |
| `--region` | Vertex region, for Claude Code on Vertex |
| `--custom-url` | Upstream base URL, for the custom agent |
| `--port` | Port on 127.0.0.1 (default 8787) |
| `--log-dir` | Folder for captures |
| `--project` | Folder to open the agent in (with `--launch`) |
| `--company-proxy` | `auto`, `off`, or a proxy URL |
| `--launch` | Also open a terminal in the project folder with the agent ready |
| `--force` | Ask the setup questions again |
| `--account` | Claude Code / Codex account to launch with (`usual` for the usual sign-in); see [Several accounts](#several-accounts) |

## Supported agents

| Agent | Sign-in options | How it is pointed at the logger |
|---|---|---|
| Claude Code | Anthropic API / subscription, Google Vertex AI | `ANTHROPIC_BASE_URL` or `ANTHROPIC_VERTEX_BASE_URL` |
| OpenAI Codex CLI | ChatGPT login, OpenAI API key | `codex -c openai_base_url=...` |
| Gemini CLI | Login with Google, Gemini API key | `CODE_ASSIST_ENDPOINT` or `GOOGLE_GEMINI_BASE_URL` |
| GitHub Copilot CLI | Individual, Business, Enterprise | `COPILOT_API_URL` |
| OpenCode | Anthropic, OpenAI | `opencode.json` in the project folder (the window can write it) |
| Mistral Vibe | Mistral API | `~/.vibe/config.toml` |
| Anything else | Custom base URL | your agent's base-URL setting |

Not supported: **Cursor CLI** and **Amp**. They build the system prompt on their own servers, so a local proxy never sees it.

Four wire formats are captured: Anthropic Messages, OpenAI Chat Completions, OpenAI Responses and Gemini `generateContent`. Other traffic, such as token counting, model lists and telemetry, is forwarded but not logged. The window shows it as greyed "housekeeping" rows, hidden by default.

## Sandbox (Docker)

Run agents, including GUI ones like VS Code with Copilot Chat or Cline, in a Docker container whose only way out is PromptScope. Every model call is captured, even from apps that have no base-URL setting.

```
sandbox app ──▶ relay (in the container) ──▶ PromptScope intercept proxy (127.0.0.1:8899) ──▶ AI provider
```

- **Requirements:** Docker Desktop (or Docker Engine on Linux) and about 3 GB of disk for the terminal image, 5 GB for the desktop.
- **Two kinds**, chosen in the card or with `promptscope sandbox kind terminal|desktop`:
  - **Terminal only** (the default): bash and the CLI agents, opened with **Open terminal** or `promptscope sandbox shell`. Much smaller and quicker to set up. Copy and paste of text and screenshots works as in the desktop.
  - **Full desktop**: everything above plus a Linux desktop in the browser with VS Code and Firefox, for the GUI agents.
  - Switching deletes nothing: both images stay on disk, and the project folder and the home volume (sign-ins, files in `~`) are shared, so switching back starts at once. Agents whose sign-in needs a browser inside the sandbox use their copy-the-code sign-in in the terminal image.
- **Image:** the base and the open-source agents come ready-made from GitHub (`ghcr.io/miladganjali/promptscope-sandbox-base`). VS Code, Claude Code and Copilot may not be republished, so PromptScope installs them on your machine from their vendors, on top. If the download fails, it builds everything locally instead. With Docker Engine, PromptScope also listens on the Docker bridge address (usually `172.17.0.1`) so the sandbox can reach it. A host firewall such as `ufw` may need to allow port 8899 on `docker0`.
- **Desktop:** the desktop kind opens in the browser at `http://127.0.0.1:6080`. It has a password, new for each start, so other web pages can't open it; **Open desktop** (or `promptscope sandbox desktop`) opens it with the password. Your project folder is mounted as `/workspace` in both kinds ([several projects](#several-projects): `/workspaces/<name>`).
- **Firewall:** a firewall in the container drops everything except the relay's connection to PromptScope.
- **Decryption:** PromptScope decrypts HTTPS with its own certificate. Only the sandbox trusts that certificate, and its key never leaves your machine.
- **Password:** the relay adds a random password, new for each start, that the apps inside never see.
- **Your computer:** the sandbox reaches your computer only as `host.docker.internal`, on the ports you open. Requests to `127.0.0.1` and other addresses of your computer are refused.
- **Sign-ins:** you sign in inside the sandbox, and the sign-ins are kept in a Docker volume. **Reset sandbox** (under ⚙ Settings) removes them.
- **Included:**
  - CLI agents: Claude Code, Codex, Gemini CLI, Copilot CLI, OpenCode and Mistral Vibe.
  - Desktop only: VS Code with the Claude Code and Cline extensions, plus the Copilot Chat built into VS Code, and Firefox.
  - More packages can be added with `extra_packages` in the settings.
- **Build script:** under ⚙ Settings → **Image build script**, a bash script of your own that runs as root at the end of the image build, for either kind (for example `apt-get update && apt-get install -y wget`). It saves you installing the same tools after every start. **PromptScope does not check this script or guarantee what it installs:** a failing script stops the build, and what it installs runs next to your agents. In the settings file it is `build_script`.
- **Updating the agents:** while the sandbox runs, click **Update agents** in the Sandbox card (also in the **Help** menu), or run `promptscope sandbox update`. It installs the newest version of every CLI agent in the sandbox's home folder, which is kept, so it lasts across starts. Agents can also update themselves there, without root. Open terminals keep the old version until you reopen them. The downloads go through PromptScope and your company proxy, like all traffic. **Reset sandbox** goes back to the image's versions. VS Code and its extensions are part of the image and are not updated this way.
- **Clipboard:** the browser desktop can't take pictures and mangles non-Latin text, so **Send clipboard** puts what you copied (text or a screenshot) on the sandbox's clipboard. Press Ctrl+V there; Claude Code pastes pictures this way too. **Get clipboard** copies the other way. In the sandbox's terminals, Ctrl+V pastes text too (Claude Code takes either), selecting with the mouse copies straight to your machine as in any terminal, and text a program copies goes to the sandbox's clipboard for **Get clipboard**. **Send every copy automatically** is off by default, because with it on everything you copy, passwords included, reaches the agents.
- **Notifications:** when Claude Code or Codex in the sandbox finishes a task, or Claude Code waits for your answer or a permission, you get a notification on your computer and a line in the list. They use the agents' own hooks (Claude Code's `Stop` and `Notification` hooks in `settings.json`, Codex's `notify` in `config.toml`), which PromptScope adds next to yours and takes away again. Turn this off with **Notify me when an agent finishes or needs me** in the Sandbox card. It applies to agent sessions started after the change.
- **Microphone:** turn on **Let agents use my microphone** in the Sandbox card (or start with `promptscope sandbox start --mic`) to use Claude Code's and Codex's voice input in the sandbox. The sandbox gets your microphone through PromptScope only while a program there records, and the top bar says **Sandbox is listening** while it does. Otherwise programs there hear silence. On Windows, **Settings → Privacy → Microphone → Let desktop apps access your microphone** must be on. What the agents send to transcribe your voice goes through PromptScope like every other call. After updating PromptScope, set the sandbox image up again: older images have no microphone.
- **Shorter command output:** turn on **Shorten command output (rtk)** in the Sandbox card, and agents get a short version of long output from tests, builds and git, made by [rtk](https://github.com/rtk-ai/rtk). It is off by default. The commands themselves, their exit codes and what you approve stay the same.
  - **In the sandbox**, rtk is part of the image (set the image up again after updating PromptScope). It works for Claude Code, Codex, Gemini CLI and Copilot CLI, in sessions started after the change. PromptScope adds rtk's hook next to your own hooks and takes it away again. Codex asks you once to review it. OpenCode and Mistral Vibe are not included.
  - **For commands agents run on your computer**, install [rtk](https://github.com/rtk-ai/rtk#installation) 1.4 or newer there yourself. The Sandbox card says whether it was found. PromptScope shortens test runs of cargo, pytest and PHPUnit and the errors of `tsc`, and leaves other output as it was. The agent is told where the full output is kept in the sandbox. A failed run is only shortened if the short version still says that it failed.

In the window, use the **Sandbox** card. From the command line:

```bash
promptscope sandbox build                     # once: downloads the base, installs the rest (--local: build all here)
promptscope sandbox start --project . --open  # logs calls in this terminal (--mic: allow voice input)
promptscope sandbox start --project shop --project client   # several projects in one sandbox
promptscope sandbox shell                     # a shell inside, from another terminal (--project: in which one)
promptscope sandbox paste                     # send your clipboard or screenshot (--watch: every copy)
promptscope sandbox copy                      # copy the sandbox's clipboard here
promptscope sandbox update                    # update the agents in the running sandbox
promptscope sandbox stop
promptscope sandbox proxy                     # only the intercept proxy, for your own container or VM
```

**Install software as root.** The sandbox has no `sudo` on purpose, so agents can't change the system. While it runs, open a root shell from your machine and install without `sudo`:

```bash
docker exec -it -u root promptscope-sandbox bash -l   # -l loads the proxy settings; without it downloads fail
apt-get update && apt-get install -y curl gnupg
```

> [!WARNING]
> It lasts only until the next start: each start creates a new container, and only `/home/agent` is kept. Root can also change the firewall and certificates that keep traffic going through PromptScope, so run only commands you understand, and never give an agent a root shell. For Debian packages, `extra_packages` builds them into the image instead.

See [the sandbox page](https://miladganjali.github.io/PromptScope/sandbox.html) for details and troubleshooting.

### Project containers (Docker Compose)

If your project runs as a compose stack, agents in the sandbox can manage it without Docker inside the sandbox and without the Docker socket. Turn it on under **Sandbox → Project containers**. PromptScope then adds a `promptscope` MCP server to the agents in the sandbox, with tools for your project's stack only:
- status, logs, restart, stop and start;
- `up` and `build`, which run only a configuration you approved;
- `exec`, off for each service until you allow it.

- **Safety check:** the configuration is read with `docker compose config`, so includes, overrides and `.env` are resolved first. Settings that give a container power over your machine (privileged mode, host namespaces, the Docker socket, files outside the project folder) are marked risky and need your approval. **Refuse risky settings** (`sandbox containers strict`) refuses them even when approved.
- **Approval:** any change to the configuration needs a new approval, and the window shows what changed.
- **Network:** the sandbox joins the stack's network, so the agent reaches services by name (`http://web`, `db:5432`). Its internet still goes only through PromptScope.
- **Activity:** every call is listed in PromptScope next to the model calls.

```bash
promptscope sandbox containers on | check | approve | off
promptscope sandbox containers strict          # refuse risky settings even when approved (--off: allow)
# with several projects open: add --project <name>, or run it in the project's folder
promptscope sandbox containers allow web      # let the agent run commands in `web` (--deny: take it back)
```

See [the project containers page](https://miladganjali.github.io/PromptScope/containers.html).

### Programs on this computer

Some work is faster or only possible on your own computer: `yarn install` and builds on a big project, or Blender and Unreal. Under **Sandbox → Programs on this computer**, list the programs agents in the sandbox may run there, per project. Type a name (`yarn`, `node`, `blender`) to find it on your PATH, or **Browse…** for the program file.

The agents get two tools: `host_programs` lists them, and `run_on_host` runs one in the project folder on your computer. It takes a program and its arguments, with no shell, so nothing can be chained onto an allowed command. Paths under the project's folder in the sandbox (`/workspace`) become the project folder.

For each program you choose:
- **Ask each time** (the default): each new command waits for your OK in the window. The prompt shows the command, and for `yarn`, `npm` and `pnpm` the `package.json` script it runs. **Always allow this command** stops asking for that exact command until its script changes.
- **Run without asking:** every run goes ahead; it's still listed with the requests.

For a dev server or watcher, agents pass `background: true`: the run keeps going, `host_output` shows its output (and can wait for a line such as `Local:`), and `host_stop` stops it. Background runs stop when the sandbox stops.

Agents open a server on your computer at `http://host.docker.internal:<port>` from the sandbox. The ports a background run listens on (the dev server and anything it started) are open by themselves while it runs, and `host_output` tells the agent which they are. For servers you start yourself, list their ports under **Other ports the sandbox may open** (same card). PromptScope sends those requests to this computer's `localhost` (IPv4 or IPv6), never through a company proxy; other ports stay closed. `localhost` inside the sandbox is the sandbox itself.

**Local sites:** if your hosts file points a name at this computer (`127.0.0.1 example.com`) and your web server picks the site by that name, click **Add a site…** under **Local sites** (same card) and give the domain and its allowed ports: 80 and 443, plus the port of a dev server that uses the domain (`example.com:5173`), if any. Domains from your hosts file are offered there. For a dev server without a domain, add `localhost` with its ports, such as 5173: the Chrome below opens `http://localhost:5173`, and the sandbox reaches the same server at `http://host.docker.internal:5173`, because `localhost` in the sandbox is the sandbox itself. Agents open `http://example.com` and `https://example.com` as usual: PromptScope sends them to this computer with the name kept, and accepts your site's own certificate, self-signed or not, for these names only. Other names that point at this computer stay closed. You can add or change sites while agents work: it applies at once, also in a Chrome they have open, so just tell the agent to try again. Only turning the Chrome on for the first time needs a new agent session.

**A Chrome for those sites:** turn on **Let agents use a Chrome on this computer for these sites**, then tell the agent what to fix ("the table on /requests"). It opens the page, takes a screenshot and changes the files. This runs [chrome-devtools-mcp](https://github.com/ChromeDevTools/chrome-devtools-mcp) (needs Chrome and Node.js) with a temporary profile, and all of Chrome's traffic goes through a PromptScope proxy that reaches only the listed sites. Other sites, `file:` pages, `chrome://` pages and file tools are refused. The URL check is best effort, since a script in the page could build such a URL out of pieces, but the network is closed by the proxy either way.

**Point at a part of the page:** ask the agent to open the page; DevTools opens with it in that Chrome. Right-click an element (or a network request) and add a comment, such as "this column is cut off", and as many more as you like: 10 seconds after your last comment, PromptScope passes them all to the agent in one message. It types that message into the agent's terminal as soon as the agent waits at its prompt (never while the agent asks you something; then a notification says the comment waits). With several agents running, it goes to the one that last finished a turn, or else the one used last. Each comment reaches the agent with the element it is on; the agent fixes the code, checks the page and replies in DevTools, marking the comment resolved. Needs Chrome 159 or later.

Agents read all this at the start of each session: PromptScope writes a short note into their instructions files in the sandbox (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md` and others), between `promptscope` markers, so your own text there stays.

These programs run with your rights, outside the sandbox. The scripts and build files they run are in the project, which the agent can edit, so read what a run does before allowing it. `docker` here gives the agent the whole computer; **Project containers** is the limited way to let it run your stack.

### Plugins (MCP servers and skills, e.g. Jira)

A plugin adds MCP servers and skills to every agent in the sandbox (Claude Code, Codex, Gemini, Copilot, opencode). Each plugin lives in its own repository, with a `promptscope-plugin.json` and `skills/<skill>/SKILL.md`.

- **Its servers run on your computer**, with your internet and VPN. Agents in the sandbox reach them through PromptScope, so tokens never enter the sandbox.
- **You approve what it runs** when you install it. An update that changes the commands needs a new approval.
- **Secrets** go to the OS credential store, never to `settings.json`.

```bash
promptscope plugins add https://github.com/miladganjali/promptscope-jira-plugin   # or a folder
promptscope plugins set jira JIRA_URL https://yourcompany.atlassian.net
promptscope plugins set jira JIRA_API_TOKEN                               # asked hidden
promptscope plugins list | update | enable | disable | approve | remove
promptscope plugins direct jira                                          # skip the company proxy (a Jira on your VPN)
```

The window has the same under **Plugins**. Each plugin is its own repository, which you install by its git URL, for example the [Jira plugin](https://github.com/miladganjali/promptscope-jira-plugin). See [the plugins page](https://miladganjali.github.io/PromptScope/plugins.html).

## Company proxy

```
agent ──(127.0.0.1, direct)──▶ PromptScope ──(company proxy)──▶ AI provider
```

- Set `HTTPS_PROXY` (and `NO_PROXY` if needed) in your shell, or in a `.env` file in the folder you start `promptscope` from or next to the program. See `.env.example`. Variables already set in your shell take priority.
- Upper- or lower-case names both work. HTTPS is tunnelled with `CONNECT`, so the provider still sees an encrypted connection end to end.
- If the proxy needs a login, put it in the URL: `http://user:password@proxy:8080`. The password is never printed, written to logs or saved in settings.
- When a company proxy is in use, the agent command also sets `NO_PROXY=localhost,127.0.0.1`. That way the agent talks to the logger directly instead of sending local traffic to the company proxy.
- Certificates are checked against your operating system's certificate store. A proxy that inspects HTTPS with a company certificate works if that certificate is installed on the machine.
- If the company proxy fails, the request fails with `502` and the reason. PromptScope never falls back to a direct connection.

## What a capture contains

Each call writes four files with the same name:

- `<time>_<agent>.md`: readable version with **System prompt**, **Tools**, **Messages**, **Response** (rebuilt from the stream, with stop reason and token usage), **Other request parameters** and **Request headers** (secrets redacted).
- `<time>_<agent>.request.txt`: the request body exactly as sent.
- `<time>_<agent>.response.txt`: the raw response stream.
- `<time>_<agent>.meta.json`: a small summary the window uses for its list.

API keys and tokens are never written. `authorization`, `x-api-key`, `api-key`, `x-goog-api-key` and cookies are redacted, and headers never go into the `.txt` files. The conversation itself is written in full, so don't share captures that contain private code or data.

## Troubleshooting

- **No calls appear.** Start the agent after the logger is running, using the command shown or the Launch button. Agents read the base URL once, at startup. Check you picked the sign-in you actually use.
- **Only housekeeping rows.** The agent reaches the logger, but its model calls use a format PromptScope doesn't recognise. The calls still work.
- **`502` / "unsuccessful tunnel".** The company proxy refused the connection. Check its address and login, and that it allows the provider's host.
- **"Port is busy".** Pick another port.
- **Launch does nothing on Linux.** PromptScope looks for `x-terminal-emulator`, `gnome-terminal`, `konsole`, `xfce4-terminal`, `kitty`, `alacritty`, `wezterm` or `xterm`. Install one, or copy the bash command instead.
- **Same call repeating.** If one call returns the same status more than 20 times in 2 seconds, captures pause until it calms down. Requests are still forwarded.

## Development

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

### Releasing

Releases are built by GitHub Actions (`.github/workflows/release.yml`). Bump `version` in `Cargo.toml` in your pull request and run `cargo build` so `Cargo.lock` updates. When the pull request is merged into `main`, the workflow sees a version that has no release yet: it runs the tests, builds the Windows and Linux binaries and the installer, and publishes the release with its tag (`v0.7.0`) and auto-generated notes. A change to `main` that keeps the version releases nothing.

You can still release by pushing a tag that matches `Cargo.toml`:

```powershell
git tag v0.1.0
git push origin v0.1.0
```

A release starts `.github/workflows/sandbox-image.yml`, which publishes the sandbox base image to `ghcr.io/miladganjali/promptscope-sandbox-base`. It also runs when `sandbox/base.Dockerfile` changes on `main`. The package must be public once (Packages → `promptscope-sandbox-base` → Package settings → Change visibility), or users can't download it and PromptScope builds the base locally instead.

| Path | Role |
|---|---|
| `src/main.rs`, `src/cli.rs` | Command line |
| `src/gui/` | The window (egui) and the capture viewer |
| `src/agents.rs` | Agent catalogue: upstream host and how to point each agent at the logger |
| `src/proxy.rs` | Forwarding, streaming, company proxy, burst guard |
| `src/render/` | Wire-format parsers and the Markdown writer |
| `src/capture.rs` | Writing and reading capture files |
| `src/net.rs` | `.env`, `HTTPS_PROXY` / `NO_PROXY`, password redaction |
| `src/launch.rs` | Opening a terminal in the project folder |
| `src/projects.rs` | The open projects, their choices and their place in the sandbox |
| `src/session.rs`, `src/settings.rs` | Turning saved settings into a running setup |

## License

PromptScope is made by Milad GanjAli and licensed under the [PolyForm Noncommercial License 1.0.0](LICENSE.md).

- **Free** for non-commercial use: personal use, study, research, hobby projects, and charities, schools and government institutions.
- **Commercial use**, including internal use at a for-profit company, needs a paid commercial license. Every commercial license requires a visible credit: "PromptScope by Milad GanjAli".

See [COMMERCIAL.md](COMMERCIAL.md) for details. To ask for a commercial license, contact [Milad GanjAli on GitHub](https://github.com/miladganjali).
