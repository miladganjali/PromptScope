//! Command-line interface: `promptscope run`, `promptscope agents`, `promptscope render`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use dialoguer::{Confirm, Input, Select};

use crate::agents::{AGENTS, find_agent, setup_commands};
use crate::capture::{load_capture, meta_for_file};
use crate::launch::launch_agent;
use crate::net::{CompanyProxy, load_dotenv, process_env};
use crate::projects::SandboxProject;
use crate::proxy::{BURST_THRESHOLD, ProxyEvent};
use crate::render::render_markdown;
use crate::session::plan;
use crate::settings::Settings;

#[derive(Parser)]
#[command(
    name = "promptscope",
    version,
    about = "See exactly what your AI coding agent sends to the model.\n\nRun with no arguments to open the window."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Cmd>,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Open the window (same as running with no arguments).
    Gui,
    /// Run the logger in this terminal.
    Run(RunArgs),
    /// List the supported agents and their sign-in options.
    Agents,
    /// Print the Markdown for a capture again (give any of its files).
    Render { file: PathBuf },
    /// Tokens and API-equivalent cost per project (and per session with --sessions).
    Usage(UsageArgs),
    /// Remove PromptScope's settings, sandbox certificate and Docker sandbox from this
    /// computer, and the captures if you say so.
    Cleanup(CleanupArgs),
    /// Run agents in a Docker sandbox whose traffic all goes through PromptScope.
    Sandbox {
        #[command(subcommand)]
        action: SandboxCmd,
    },
    /// Named Claude Code / Codex sign-ins, each kept in its own folders.
    Accounts {
        #[command(subcommand)]
        action: AccountsCmd,
    },
    /// Plugins: MCP servers and skills for every agent in the sandbox (e.g. Jira). Their
    /// servers run on this computer; their secrets stay in the OS credential store.
    Plugins {
        #[command(subcommand)]
        action: PluginsCmd,
    },
}

#[derive(Subcommand)]
pub enum PluginsCmd {
    /// List the plugins and whether each is ready.
    List,
    /// Install a plugin from a git URL or a folder, after you approve what it runs.
    Add {
        source: String,
        /// Approve without asking (for scripts).
        #[arg(long)]
        yes: bool,
    },
    /// Get the plugin again from where it was installed from.
    Update { name: String },
    /// Remove a plugin, its settings and its secrets.
    Remove { name: String },
    /// Turn a plugin on.
    Enable { name: String },
    /// Turn a plugin off.
    Disable { name: String },
    /// Set one of the plugin's settings (asked hidden for a secret; empty clears it).
    Set {
        name: String,
        setting: String,
        /// The value (not for secrets: they are always asked, so they stay out of history).
        value: Option<String>,
    },
    /// Approve the commands an installed plugin runs now.
    Approve { name: String },
    /// Let the plugin connect straight from this computer, not through the company proxy
    /// (for a service on your VPN the proxy can't reach). --off: through the proxy again.
    Direct {
        name: String,
        #[arg(long)]
        off: bool,
    },
}

#[derive(Subcommand)]
pub enum AccountsCmd {
    /// List the accounts and where their sign-ins are kept.
    List,
    /// Add an account. Its first launch asks you to sign in (`/login`, `codex login`).
    Add {
        name: String,
        /// Also copy your usual Claude Code and Codex settings (never the sign-in).
        #[arg(long)]
        copy_settings: bool,
    },
    /// Take an account off the list. Its folders, and so its sign-in, stay on disk.
    Remove { name: String },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum KindArg {
    Terminal,
    Desktop,
}

#[derive(Subcommand)]
pub enum SandboxCmd {
    /// Show whether Docker, the image and the sandbox are ready.
    Status,
    /// Choose the sandbox: `terminal` (bash and the CLI agents) or `desktop` (a Linux
    /// desktop with Firefox and VS Code). Both images are kept; nothing is deleted.
    Kind {
        #[arg(value_enum)]
        kind: KindArg,
    },
    /// Set up the sandbox image: download the base from GitHub, then install Claude Code
    /// and Copilot (and VS Code for the desktop) from their vendors, then your build script.
    Build {
        /// Build the base here too instead of downloading it.
        #[arg(long)]
        local: bool,
    },
    /// Start the sandbox and log its traffic in this terminal.
    Start {
        /// Project folder to share. Repeat it to work on several projects at once: the
        /// sandbox then has exactly these. Default: the projects open in PromptScope, else
        /// this folder.
        #[arg(long)]
        project: Vec<PathBuf>,
        /// Also open the desktop in the browser.
        #[arg(long)]
        open: bool,
        /// Let agents in the sandbox use this computer's microphone (their voice input),
        /// for this run. It opens only while an agent listens.
        #[arg(long)]
        mic: bool,
    },
    /// Update the CLI agents in the running sandbox (Claude Code, Codex, Gemini, Copilot,
    /// OpenCode). The new versions are kept when it stops.
    Update,
    /// Stop the sandbox.
    Stop,
    /// Open a shell in the running sandbox, in this terminal.
    Shell {
        /// The project to open it in: its name or folder. Default: the one you are in, else
        /// the only one.
        #[arg(long)]
        project: Option<String>,
        /// Claude Code / Codex account for this shell (see `promptscope accounts`), `usual`
        /// for the usual sign-in. Default: the project's account.
        #[arg(long)]
        account: Option<String>,
    },
    /// Open the sandbox desktop in the browser.
    Desktop,
    /// Send this computer's clipboard (text or a screenshot) to the sandbox, for Ctrl+V there.
    Paste {
        /// Keep running and send every new copy (Ctrl+C to stop).
        #[arg(long)]
        watch: bool,
    },
    /// Copy the sandbox's clipboard (text or a picture) to this computer.
    Copy,
    /// Remove the sandbox and its home volume (sign-ins, VS Code state).
    Reset,
    /// Run only the intercept proxy, for a container or VM of your own. Prints the proxy
    /// URL with this run's token and the certificate to trust.
    Proxy,
    /// Let sandbox agents manage the project's Docker Compose containers.
    Containers {
        /// The project: its name or folder. Default: the one you are in, else the only one.
        #[arg(long, global = true)]
        project: Option<String>,
        #[command(subcommand)]
        action: ContainersCmd,
    },
}

#[derive(Subcommand)]
pub enum ContainersCmd {
    /// Check the project's compose configuration and show whether it is approved.
    Check,
    /// Approve the current compose configuration, so the agent can start and rebuild it.
    Approve,
    /// Turn project containers on for the saved project folder.
    On,
    /// Turn project containers off.
    Off,
    /// Refuse settings that give containers power over this computer, even when approved
    /// (`--off`: allow them after approval, the default).
    Strict {
        #[arg(long)]
        off: bool,
    },
    /// Choose the compose profiles to turn on, e.g. `profiles dev test`. No names: none.
    Profiles { names: Vec<String> },
    /// Let the agent run commands in a service (`--deny` takes that away again).
    Allow {
        service: String,
        #[arg(long)]
        deny: bool,
    },
}

#[derive(Args, Default)]
pub struct RunArgs {
    /// Agent id, e.g. claude-code (see `promptscope agents`).
    #[arg(long)]
    pub agent: Option<String>,
    /// Sign-in / provider id, e.g. anthropic.
    #[arg(long)]
    pub provider: Option<String>,
    /// Vertex region (Claude Code on Vertex).
    #[arg(long)]
    pub region: Option<String>,
    /// Upstream base URL (custom agent).
    #[arg(long)]
    pub custom_url: Option<String>,
    /// Port to listen on (127.0.0.1).
    #[arg(long)]
    pub port: Option<u16>,
    /// Folder for the captures.
    #[arg(long)]
    pub log_dir: Option<PathBuf>,
    /// Project folder to start the agent in (with --launch).
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Company proxy: auto (HTTPS_PROXY etc.), off, or a URL like http://user:pass@proxy:8080.
    #[arg(long)]
    pub company_proxy: Option<String>,
    /// Also open a terminal in the project folder with the agent ready to go.
    #[arg(long)]
    pub launch: bool,
    /// Terminal to open on Windows: powershell, pwsh, cmd, git-bash or wt (Windows Terminal).
    /// Remembered for next time.
    #[arg(long, value_parser = ["powershell", "pwsh", "cmd", "git-bash", "wt"])]
    pub terminal: Option<String>,
    /// Ask the setup questions again.
    #[arg(long)]
    pub force: bool,
    /// Claude Code / Codex account to launch with (see `promptscope accounts`); `usual` for
    /// the usual sign-in.
    #[arg(long)]
    pub account: Option<String>,
}

pub fn list_agents() {
    for a in AGENTS.iter() {
        match a.unsupported {
            Some(reason) => println!("{:<14} {}  (not supported: it {reason})", a.id, a.label),
            None => {
                println!("{:<14} {}", a.id, a.label);
                for p in &a.providers {
                    let inputs: Vec<String> = p
                        .inputs
                        .iter()
                        .map(|i| {
                            format!(
                                "--{}",
                                if i.key == "customUrl" {
                                    "custom-url"
                                } else {
                                    i.key
                                }
                            )
                        })
                        .collect();
                    let inputs = if inputs.is_empty() {
                        String::new()
                    } else {
                        format!("  needs {}", inputs.join(" "))
                    };
                    println!("    --provider {:<14} {}{inputs}", p.id, p.label);
                }
            }
        }
    }
}

#[derive(Args)]
pub struct UsageArgs {
    /// Only the last N days (default: every capture).
    #[arg(long)]
    pub days: Option<i64>,
    /// Only projects whose folder contains this text.
    #[arg(long)]
    pub project: Option<String>,
    /// List each session too.
    #[arg(long)]
    pub sessions: bool,
    /// Read captures from this folder instead of the configured log folder.
    #[arg(long)]
    pub logs: Option<PathBuf>,
}

#[derive(Args)]
pub struct CleanupArgs {
    /// Also delete the captures (only PromptScope's files in the log folders).
    #[arg(long)]
    pub captures: bool,
    /// Don't ask first.
    #[arg(long, short)]
    pub yes: bool,
    /// Ask in dialogs instead of the terminal (the Windows installer uses this).
    #[arg(long, hide = true)]
    pub uninstall: bool,
}

pub fn cleanup(args: CleanupArgs) -> Result<()> {
    use crate::cleanup::Leftovers;
    let l = Leftovers::find();
    if args.uninstall {
        return cleanup_dialogs(&l, &args);
    }
    let found = l.describe();
    let captures = l.describe_captures();
    if found.is_empty() && captures.is_empty() {
        println!("Nothing to remove.");
        if l.docker == crate::sandbox::DockerLeftovers::NotRunning {
            println!(
                "Docker is not running, so the sandbox was not checked. Start it and run this again."
            );
        }
        return Ok(());
    }
    if !found.is_empty() {
        println!("PromptScope left these on this computer:");
        for f in &found {
            println!("  {f}");
        }
    }
    if !captures.is_empty() {
        println!("Captures:");
        for c in &captures {
            println!("  {c}");
        }
    }
    let with_captures = !captures.is_empty()
        && (args.captures
            || (!args.yes
                && Confirm::new()
                    .with_prompt("Delete the captures too?")
                    .default(false)
                    .interact()?));
    if found.is_empty() && !with_captures {
        return Ok(());
    }
    if !args.yes
        && !Confirm::new()
            .with_prompt(if with_captures {
                "Remove all of this?"
            } else {
                "Remove these and keep the captures?"
            })
            .default(false)
            .interact()?
    {
        println!("Nothing removed.");
        return Ok(());
    }
    let problems = l.remove(with_captures);
    for p in &problems {
        eprintln!("Not removed: {p}");
    }
    if problems.is_empty() {
        println!("Done.");
    }
    Ok(())
}

/// For the uninstaller: ask in dialogs, since there is no terminal.
fn cleanup_dialogs(l: &crate::cleanup::Leftovers, args: &CleanupArgs) -> Result<()> {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let ask = |text: String| {
        MessageDialog::new()
            .set_title("Uninstall PromptScope")
            .set_description(text)
            .set_level(MessageLevel::Info)
            .set_buttons(MessageButtons::YesNo)
            .show()
            == MessageDialogResult::Yes
    };
    let found = l.describe_short();
    let mut remove = !found.is_empty() && args.yes;
    if !found.is_empty() && !args.yes {
        let list: Vec<String> = found.iter().map(|f| format!("•  {f}")).collect();
        remove = ask(format!(
            "Also remove PromptScope's settings and sandbox from this computer?\n\n{}",
            list.join("\n")
        ));
    }
    let mut with_captures = args.captures;
    if !l.captures.is_empty() && !args.yes {
        with_captures = ask(format!(
            "Delete your captures too?\n\n{}\n\nOnly PromptScope's files are deleted. Choose No to keep them.",
            l.describe_captures().join("\n")
        ));
    }
    if !remove && !with_captures {
        return Ok(());
    }
    let problems = if remove {
        l.remove(with_captures)
    } else {
        l.remove_captures()
    };
    if !problems.is_empty() && !args.yes {
        MessageDialog::new()
            .set_title("Uninstall PromptScope")
            .set_description(format!(
                "Some things could not be removed:\n\n{}",
                problems.join("\n\n")
            ))
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::Ok)
            .show();
    }
    Ok(())
}

pub fn usage(args: UsageArgs) -> Result<()> {
    use crate::usage::{count, money, summarize};
    let settings = Settings::load();
    let dir = args.logs.unwrap_or_else(|| settings.log_dir());
    let since = args
        .days
        .map(|d| chrono::Utc::now() - chrono::Duration::days(d));
    let prices = crate::prices::Prices::new(&settings.prices);
    let calls = crate::usage_index::calls(&dir, since)?;
    let mut projects = summarize(&calls, None, &prices);
    if let Some(f) = &args.project {
        let f = f.to_lowercase();
        projects.retain(|p| {
            p.project
                .as_deref()
                .is_some_and(|n| n.to_lowercase().contains(&f))
        });
    }
    if projects.is_empty() {
        println!("No model calls in {}.", dir.display());
        return Ok(());
    }
    let row = |name: &str, calls: String, t: &crate::usage::Tokens, cost: String| {
        println!(
            "{name:<44} {calls:>6} {:>9} {:>9} {:>9} {:>9} {cost:>10}",
            count(t.input),
            count(t.cache_write),
            count(t.cache_read),
            count(t.output),
        );
    };
    println!(
        "{:<44} {:>6} {:>9} {:>9} {:>9} {:>9} {:>10}",
        "PROJECT / SESSION", "CALLS", "INPUT", "C.WRITE", "C.READ", "OUTPUT", "COST"
    );
    let mut total = crate::usage::Tokens::default();
    let mut total_cost = 0.0;
    for p in &projects {
        let name = p
            .project
            .clone()
            .unwrap_or_else(|| "(project not recorded)".into());
        row(&name, p.calls.to_string(), &p.tokens, money(p.cost));
        if args.sessions {
            for s in &p.sessions {
                let start = s
                    .start
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_default();
                let id: String = if s.agent_id {
                    s.key.chars().take(8).collect()
                } else {
                    "no id".into()
                };
                row(
                    &format!("  {start}  {id}  {}", s.agent),
                    s.calls.to_string(),
                    &s.tokens,
                    money(s.cost),
                );
            }
        }
        total.add(p.tokens);
        total_cost += p.cost;
        if !p.unpriced.is_empty() {
            println!(
                "  no price for {} (tokens counted, cost not)",
                p.unpriced.join(", ")
            );
        }
    }
    row(
        "TOTAL",
        projects.iter().map(|p| p.calls).sum::<usize>().to_string(),
        &total,
        money(total_cost),
    );
    println!(
        "
Cost is what these tokens would cost at the provider's API list price ({}).
A subscription such as Claude Pro is billed differently. Change prices in the settings file (prices).",
        crate::prices::AS_OF
    );
    Ok(())
}

pub fn render_file(file: PathBuf) -> Result<()> {
    let (dir, meta) = meta_for_file(&file)?;
    let capture = load_capture(&dir, &meta)?;
    print!("{}", render_markdown(&capture, meta.format));
    Ok(())
}

fn wizard(settings: &mut Settings) -> Result<()> {
    let labels: Vec<String> = AGENTS
        .iter()
        .map(|a| {
            if a.unsupported.is_some() {
                format!("{} (not supported)", a.label)
            } else {
                a.label.to_string()
            }
        })
        .collect();
    let current = settings
        .agent_id
        .as_deref()
        .and_then(|id| AGENTS.iter().position(|a| a.id == id))
        .unwrap_or(0);
    let i = Select::new()
        .with_prompt("Which AI coding agent do you use?")
        .items(&labels)
        .default(current)
        .interact()?;
    let agent = &AGENTS[i];
    if let Some(reason) = agent.unsupported {
        bail!("{} can't be logged: it {reason}", agent.label);
    }
    let provider = if agent.providers.len() > 1 {
        let labels: Vec<String> = agent
            .providers
            .iter()
            .map(|p| {
                if p.hint.is_empty() {
                    p.label.to_string()
                } else {
                    format!("{}  ({})", p.label, p.hint)
                }
            })
            .collect();
        let i = Select::new()
            .with_prompt(format!("How do you sign in to {}?", agent.label))
            .items(&labels)
            .default(0)
            .interact()?;
        &agent.providers[i]
    } else {
        &agent.providers[0]
    };
    for input in provider.inputs {
        let initial = settings
            .values
            .get(input.key)
            .cloned()
            .unwrap_or_else(|| input.initial.to_string());
        let mut prompt = Input::<String>::new().with_prompt(input.message);
        if !initial.is_empty() {
            prompt = prompt.default(initial);
        }
        let v: String = prompt.interact_text()?;
        settings
            .values
            .insert(input.key.into(), v.trim().to_string());
    }
    settings.agent_id = Some(agent.id.into());
    settings.provider_id = Some(provider.id.into());
    Ok(())
}

fn apply_args(settings: &mut Settings, a: &RunArgs) {
    // First: the other choices are this project's.
    if let Some(v) = &a.project {
        settings.show_project(&std::path::absolute(v).unwrap_or_else(|_| v.clone()));
    }
    if let Some(v) = &a.agent {
        settings.agent_id = Some(v.clone());
        if a.provider.is_none() {
            // Default to the agent's first provider when only --agent is given.
            settings.provider_id = find_agent(v)
                .and_then(|ag| ag.providers.first())
                .map(|p| p.id.to_string());
        }
    }
    if let Some(v) = &a.provider {
        settings.provider_id = Some(v.clone());
    }
    if let Some(v) = &a.terminal {
        settings.terminal = Some(v.clone());
    }
    if let Some(v) = &a.region {
        settings.values.insert("region".into(), v.clone());
    }
    if let Some(v) = &a.custom_url {
        settings.values.insert("customUrl".into(), v.clone());
    }
    if let Some(v) = a.port {
        settings.port = v;
    }
    if let Some(v) = &a.log_dir {
        settings.log_dir = Some(std::path::absolute(v).unwrap_or_else(|_| v.clone()));
    }
    if let Some(v) = &a.company_proxy {
        settings.company_proxy = CompanyProxy::parse(v);
    }
}

fn print_event(ev: ProxyEvent, log_dir: &std::path::Path) {
    match ev {
        ProxyEvent::Captured(m) => {
            let tokens = match (m.input_tokens, m.output_tokens) {
                (Some(i), Some(o)) => format!("  {i} in / {o} out"),
                _ => String::new(),
            };
            println!(
                "● {} {} → {} ({} ms){tokens}  {}",
                m.method,
                m.url.split('?').next().unwrap_or(""),
                m.status,
                m.duration_ms,
                m.md_path(log_dir).display()
            );
        }
        ProxyEvent::Housekeeping {
            method,
            path,
            status,
            ..
        } => println!("  {method} {path} → {status} (housekeeping, not logged)"),
        ProxyEvent::UpstreamError {
            method,
            path,
            message,
            ..
        } => println!("✗ {method} {path} → upstream error: {message}"),
        ProxyEvent::BurstSuppressed { key, .. } => println!(
            "! {key} repeated more than {BURST_THRESHOLD} times in 2s; not writing captures until it calms down."
        ),
        ProxyEvent::WriteError { message, .. } => println!("✗ could not write capture: {message}"),
        ProxyEvent::ToolCall(c) => println!("{} {}", if c.ok { "⚙" } else { "✗" }, c.text()),
        ProxyEvent::AgentNotice(n) => println!("🔔 {}", n.text()),
        ProxyEvent::Microphone(e) => println!("🎤 {}", e.text()),
    }
}

pub fn run(args: RunArgs) -> Result<()> {
    let dotenv = load_dotenv();
    let env = process_env();
    let mut settings = Settings::load();
    apply_args(&mut settings, &args);
    if let Some(name) = &args.account {
        settings.account = choose_account(&settings, name)?;
    }
    let given = args.agent.is_some() || args.account.is_some();
    if (args.force && !given) || plan(&settings, &env).is_err() && !given {
        wizard(&mut settings)?;
        if Confirm::new()
            .with_prompt("Remember these settings? (use --force to change them)")
            .default(true)
            .interact()?
        {
            settings.save()?;
        }
    } else if given || args.terminal.is_some() {
        settings.save()?;
    }
    let p = plan(&settings, &env)?;
    let (ps, sh) = setup_commands(&p.setup);

    let rt = tokio::runtime::Runtime::new()?;
    let log_dir = p.log_dir.clone();
    let handle = rt.block_on(crate::proxy::start(
        p.proxy_config(),
        Arc::new(move |ev| print_event(ev, &log_dir)),
    ))?;

    let mut lines = vec![
        String::new(),
        format!("PromptScope listening on http://{}", handle.addr),
        format!("  agent:    {} ({})", p.agent.label, p.provider.label),
        format!("  upstream: {}", p.upstream.base_url()),
        format!("  via:      {}", p.route()),
        format!("  logs:     {}", p.log_dir.display()),
    ];
    for f in &dotenv {
        lines.push(format!("  .env:     {}", f.display()));
    }
    lines.push(String::new());
    for f in &p.setup.files {
        lines.push(format!("First add this to {}:\n\n{}\n", f.path, f.content));
        if let Some(n) = &f.note {
            lines.push(format!("  ({n})\n"));
        }
    }
    lines.push(format!(
        "Then start your agent in another terminal:\n\n  PowerShell:  {ps}\n  bash/zsh:    {sh}\n"
    ));
    for n in &p.setup.notes {
        lines.push(format!("Note: {n}"));
    }
    lines.push(
        "Agents read their base URL at startup, so restart the agent if it was already running."
            .into(),
    );
    if let Some(a) = &p.account {
        lines.push(format!(
            "Account: {} (sign-in kept in {})",
            a.name,
            crate::accounts::host_dirs(&a.slug).claude
        ));
        p.prepare_account()?;
    }
    if args.launch {
        let dir = settings
            .project_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        match launch_agent(
            &dir,
            &p.setup.env,
            p.setup.command.as_deref(),
            settings.terminal.as_deref(),
        ) {
            Ok(term) => lines.push(format!("Opened {term} in {}.", dir.display())),
            Err(e) => lines.push(format!("Could not open a terminal: {e:#}")),
        }
    }
    lines.push("Press Ctrl+C to stop.\n".into());
    println!("{}", lines.join("\n"));

    rt.block_on(async {
        let _ = tokio::signal::ctrl_c().await;
        println!("\nStopped.");
        handle.stop().await;
    });
    Ok(())
}

pub fn sandbox(action: SandboxCmd) -> Result<()> {
    use crate::sandbox as sb;
    let mut settings = Settings::load();
    if settings.resolve_sandbox_kind() {
        settings.save()?;
    }
    let spec = settings.image_spec();
    match action {
        SandboxCmd::Status => {
            let st = sb::status(&spec);
            println!("{}", st.label());
            if let sb::Status::EngineDown(why) = st {
                println!("  {why}");
            }
            println!("  kind:  {}", spec.kind.label());
            println!("  image: {}", sb::image_tag(&spec));
            println!("  base:  {}", sb::base_image(spec.kind));
            if !spec.build_script.trim().is_empty() {
                println!("  with your build script (build_script in the settings)");
            }
            for p in sb::running_projects() {
                println!("  project: {} → {}", p.dir.display(), p.path);
            }
        }
        SandboxCmd::Kind { kind } => {
            let kind = match kind {
                KindArg::Terminal => sb::SandboxKind::Terminal,
                KindArg::Desktop => sb::SandboxKind::Desktop,
            };
            if sb::status(&spec) == sb::Status::Running && kind != spec.kind {
                bail!("stop the sandbox first (`promptscope sandbox stop`); nothing is deleted");
            }
            settings.sandbox_kind = Some(kind);
            settings.save()?;
            let spec = settings.image_spec();
            println!(
                "The sandbox is now: {}. Your files, sign-ins and the other image are kept.",
                kind.label()
            );
            if sb::status(&spec) == sb::Status::NoImage {
                println!("Set up its image once with `promptscope sandbox build`.");
            }
        }
        SandboxCmd::Build { local } => {
            load_dotenv();
            let proxy = sb::company_proxy(&settings, &process_env());
            sb::build(&spec, proxy.as_deref(), local, |line| println!("{line}"))?;
            println!("\nBuilt {}.", sb::image_tag(&spec));
        }
        SandboxCmd::Update => {
            sb::update_agents(|line| println!("{line}"))?;
            println!("\nAgents updated. Close and reopen agent terminals to use the new versions.");
        }
        SandboxCmd::Stop => {
            sb::stop()?;
            println!("Stopped.");
        }
        SandboxCmd::Reset => {
            if Confirm::new()
                .with_prompt("Remove the sandbox and its home volume? Sign-ins inside it are lost.")
                .default(false)
                .interact()?
            {
                sb::reset()?;
                println!("Removed.");
            }
        }
        SandboxCmd::Shell { project, account } => {
            let running = running_projects(&settings);
            let project = pick_project(&running, project.as_deref())?;
            let account = match account {
                Some(name) => choose_account(&settings, &name)?,
                None => settings
                    .projects
                    .iter()
                    .find(|e| crate::projects::same_dir(&e.dir, &project.dir))
                    .and_then(|e| e.account.clone())
                    .filter(|slug| settings.accounts.iter().any(|a| &a.slug == slug)),
            };
            let mut args: Vec<String> = ["exec", "-it", "-u", "agent", "-e", "DISPLAY=:1"]
                .map(String::from)
                .into();
            if let Some(slug) = &account {
                // The account's folders and the PromptScope tools in them.
                let _ = sb::configure_agents(
                    &settings.with_containers(&running),
                    &settings.plugins,
                    &settings.accounts,
                );
                args.extend(["-e".into(), format!("PROMPTSCOPE_ACCOUNT={slug}")]);
            }
            args.extend(["-e".into(), format!("PROMPTSCOPE_PROJECT={}", project.slug)]);
            args.extend(["-w", &project.path, sb::CONTAINER].map(String::from));
            if account.is_some() {
                args.push("promptscope-shell".into());
            } else {
                args.extend(["bash", "-l"].map(String::from));
            }
            let status = std::process::Command::new("docker").args(&args).status()?;
            if !status.success() {
                bail!("could not open a shell: is the sandbox running?");
            }
        }
        SandboxCmd::Paste { watch } => {
            if watch {
                // Ctrl+C ends the process, and with it the loop.
                let stop = std::sync::atomic::AtomicBool::new(false);
                println!("Sending every new copy to the sandbox. Press Ctrl+C to stop.");
                sb::sync_clipboard(&stop, &std::sync::Mutex::new(0), |r| match r {
                    Ok(msg) => println!("{msg}"),
                    Err(e) => eprintln!("{e:#}"),
                });
            } else {
                let clip = crate::clipboard::read_host()?
                    .context("the clipboard holds no text or picture")?;
                let saved = sb::push_clip(&clip)?;
                println!("{}", sb::sent_message(&clip, saved.as_deref()));
            }
        }
        SandboxCmd::Copy => {
            let clip = sb::pull_clip()?.context("the sandbox's clipboard is empty")?;
            let serving = crate::clipboard::write_host(&clip)?;
            println!("Copied {} from the sandbox.", clip.describe());
            // Linux: the copy lasts only while this program serves it.
            if let Some(serving) = serving {
                println!(
                    "Keeping it on the clipboard until you copy something else (Ctrl+C to stop)."
                );
                let _ = serving.join();
            }
        }
        SandboxCmd::Desktop => {
            if spec.kind == sb::SandboxKind::Terminal {
                bail!(
                    "the sandbox is the terminal-only kind, which has no desktop: use `promptscope sandbox shell`, or switch with `promptscope sandbox kind desktop`"
                );
            }
            crate::launch::open_url(&sb::desktop_link(settings.sandbox_desktop_port)?)?;
        }
        SandboxCmd::Proxy => {
            load_dotenv();
            let token = crate::mitm::new_token();
            let project = settings.project_dir.clone().map(SandboxProject::only);
            let cfg = sb::intercept_config(&settings, project.as_slice(), &process_env(), &token);
            let ca_cert = crate::mitm::Ca::cert_path(&cfg.ca_dir);
            let rt = tokio::runtime::Runtime::new()?;
            let log_dir = cfg.log_dir.clone();
            let handle = rt.block_on(crate::mitm::start(
                cfg,
                Arc::new(move |ev| print_event(ev, &log_dir)),
            ))?;
            println!(
                "
Intercept proxy listening on http://{}
  proxy URL:   http://{}:{token}@host.docker.internal:{}
  trust:       {}
  logs:        {}

Press Ctrl+C to stop.
",
                handle.addr,
                crate::mitm::PROXY_USER,
                handle.addr.port(),
                ca_cert.display(),
                settings.log_dir().display()
            );
            rt.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            rt.block_on(handle.stop());
        }
        SandboxCmd::Containers { project, action } => {
            containers(action, project.as_deref(), &mut settings)?
        }
        SandboxCmd::Start { project, open, mic } => {
            load_dotenv();
            let env = process_env();
            let mut projects = vec![];
            for p in &project {
                let dir = std::path::absolute(p).unwrap_or_else(|_| p.clone());
                if !dir.is_dir() {
                    bail!("project folder does not exist: {}", dir.display());
                }
                settings.show_project(&dir);
                settings.run_in_sandbox = true;
                settings.sync_project();
                projects.extend(
                    settings
                        .project_at(&dir)
                        .filter(|new| !projects.contains(new)),
                );
            }
            if project.is_empty() {
                projects = settings.sandbox_projects();
            } else {
                settings.save()?;
            }
            if projects.is_empty() {
                let dir = settings
                    .project_dir
                    .clone()
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_default();
                settings.show_project(&dir);
                projects.extend(settings.project_at(&dir));
            }
            let token = crate::mitm::new_token();
            let cfg = sb::intercept_config(&settings, &projects, &env, &token);
            if mic && let Some(m) = &cfg.mic {
                m.set_allowed(true);
            }
            let mic_on = cfg.mic.as_ref().is_some_and(|m| m.allowed());
            let ca_cert = crate::mitm::Ca::cert_path(&cfg.ca_dir);
            let rt = tokio::runtime::Runtime::new()?;
            let log_dir = cfg.log_dir.clone();
            let handle = rt.block_on(crate::mitm::start(
                cfg,
                Arc::new(move |ev| print_event(ev, &log_dir)),
            ))?;
            if let Err(e) = sb::start(&sb::StartOptions {
                spec: &spec,
                projects: &projects,
                ca_cert: &ca_cert,
                proxy_port: handle.addr.port(),
                desktop_port: settings.sandbox_desktop_port,
                token: &token,
            }) {
                rt.block_on(handle.stop());
                return Err(e);
            }
            for note in sb::prepare_containers(
                &settings.with_containers(&projects),
                &settings.plugins,
                &settings.accounts,
            ) {
                println!("{note}");
            }
            let desktop = spec.kind == sb::SandboxKind::Desktop;
            let url = sb::desktop_url(settings.sandbox_desktop_port);
            println!(
                "\nSandbox running ({}).\n{}{}  proxy:     http://{} (only the sandbox has the token)\n  logs:      {}\n  microphone: {}\n\nOpen a shell with `promptscope sandbox shell`. Press Ctrl+C to stop.\n",
                spec.kind.label(),
                if desktop {
                    format!(
                        "  desktop:   {url}\n             (it has a password: open it with `promptscope sandbox desktop`)\n"
                    )
                } else {
                    String::new()
                },
                projects
                    .iter()
                    .map(|p| format!("  project:   {} → {}\n", p.dir.display(), p.path))
                    .collect::<String>(),
                handle.addr,
                settings.log_dir().display(),
                if mic_on {
                    "agents may use it while they listen"
                } else {
                    "off (start with --mic to allow voice input)"
                }
            );
            if open && desktop {
                // The desktop needs a moment to come up.
                std::thread::sleep(std::time::Duration::from_secs(3));
                match sb::desktop_link(settings.sandbox_desktop_port) {
                    Ok(link) => {
                        let _ = crate::launch::open_url(&link);
                    }
                    Err(e) => eprintln!("Could not open the desktop: {e:#}"),
                }
            }
            rt.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
            println!("\nStopping the sandbox…");
            let _ = sb::stop();
            rt.block_on(handle.stop());
        }
    }
    Ok(())
}

/// The projects in the running sandbox. One started by an older PromptScope does not say:
/// it has the saved project, at /workspace.
fn running_projects(settings: &Settings) -> Vec<SandboxProject> {
    let mut list = crate::sandbox::running_projects();
    if list.is_empty() {
        list.extend(settings.project_dir.clone().map(SandboxProject::only));
    }
    list
}

/// The project named `key` (its name or folder); without a key the one this terminal is in,
/// else the only one.
fn pick_project<'a>(
    projects: &'a [SandboxProject],
    key: Option<&str>,
) -> Result<&'a SandboxProject> {
    let names = || crate::projects::list(projects);
    if let Some(key) = key {
        let dir = std::path::absolute(key).unwrap_or_else(|_| key.into());
        return crate::projects::find(projects, key)
            .or_else(|| {
                projects
                    .iter()
                    .find(|p| crate::projects::same_dir(&p.dir, &dir))
            })
            .with_context(|| format!("there is no project `{key}`; projects: {}", names()));
    }
    let here = std::env::current_dir().unwrap_or_default();
    // The innermost, when one project is inside another.
    let around = projects
        .iter()
        .filter(|p| {
            here.ancestors()
                .any(|a| crate::projects::same_dir(a, &p.dir))
        })
        .max_by_key(|p| p.dir.components().count());
    match (around, projects) {
        (Some(p), _) => Ok(p),
        (None, [one]) => Ok(one),
        (None, []) => {
            bail!("choose a project folder first (`promptscope sandbox start --project <folder>`)")
        }
        (None, _) => bail!(
            "several projects are open: say which with --project <name>; projects: {}",
            names()
        ),
    }
}

fn containers(action: ContainersCmd, project: Option<&str>, settings: &mut Settings) -> Result<()> {
    let open: Vec<SandboxProject> = settings
        .open_projects()
        .iter()
        .map(crate::projects::Entry::in_sandbox)
        .collect();
    let dir = pick_project(&open, project)?.dir.clone();
    let mut pc = settings.containers_of(&dir);
    let running = crate::sandbox::status(&settings.image_spec()) == crate::sandbox::Status::Running;
    match action {
        ContainersCmd::On | ContainersCmd::Off => {
            pc.enabled = matches!(action, ContainersCmd::On);
            settings.set_containers_of(&dir, pc.clone());
            settings.save()?;
            println!(
                "Project containers are {} for {}.",
                if pc.enabled { "on" } else { "off" },
                dir.display()
            );
            if running {
                crate::sandbox::configure_agents(
                    &settings.with_containers(&running_projects(settings)),
                    &settings.plugins,
                    &settings.accounts,
                )?;
                println!("Updated the agents in the running sandbox (start a new agent session).");
            }
        }
        ContainersCmd::Strict { off } => {
            pc.strict = !off;
            settings.set_containers_of(&dir, pc.clone());
            settings.save()?;
            println!(
                "{}",
                if pc.strict {
                    "Risky settings (the Docker socket, privileged mode, files outside the project…) are now refused, even when approved."
                } else {
                    "Risky settings are allowed once you approve the configuration."
                }
            );
        }
        ContainersCmd::Profiles { names } => {
            pc.profiles = names;
            settings.set_containers_of(&dir, pc.clone());
            settings.save()?;
            let r = crate::compose::report(&dir, &pc)?;
            println!(
                "Profiles: {}. Services: {}.",
                if pc.profiles.is_empty() {
                    "none".into()
                } else {
                    pc.profiles.join(", ")
                },
                r.services.join(", ")
            );
            if !r.profiles.is_empty() {
                println!("Profiles in the compose files: {}", r.profiles.join(", "));
            }
            if !r.approved {
                println!(
                    "Approve it so the agent can start it: promptscope sandbox containers approve"
                );
            }
        }
        ContainersCmd::Allow { service, deny } => {
            pc.exec_services.retain(|s| s != &service);
            if !deny {
                pc.exec_services.push(service.clone());
            }
            settings.set_containers_of(&dir, pc);
            settings.save()?;
            println!(
                "The agent {} run commands in `{service}`.",
                if deny { "may no longer" } else { "may now" }
            );
        }
        ContainersCmd::Check | ContainersCmd::Approve => {
            let r = crate::compose::report(&dir, &pc)?;
            println!("Project `{}`: {}", r.name, r.services.join(", "));
            if !r.profiles.is_empty() {
                println!(
                    "Profiles: {} (on: {}). Choose with `promptscope sandbox containers profiles <names>`.",
                    r.profiles.join(", "),
                    if pc.profiles.is_empty() {
                        "none".into()
                    } else {
                        pc.profiles.join(", ")
                    }
                );
            }
            for x in &r.checked.risky {
                if pc.strict {
                    println!("  ✗ refused: {x}");
                } else {
                    println!("  ! risky: {x}");
                }
            }
            for w in &r.checked.warnings {
                println!("  ! {w}");
            }
            if !r.changes.is_empty() {
                println!("Changes since you approved it:");
                for c in &r.summary {
                    println!("  {c}");
                }
                println!("Every changed line:");
                for c in &r.changes {
                    println!("    {c}");
                }
            }
            if matches!(action, ContainersCmd::Approve) {
                if pc.strict && !r.checked.risky.is_empty() {
                    bail!(
                        "remove the settings marked ✗ from the compose file first, or turn off strict mode (`promptscope sandbox containers strict --off`)"
                    );
                }
                crate::compose::save_approved(&dir, &r.config)?;
                pc.approved = Some(r.hash.clone());
                settings.set_containers_of(&dir, pc.clone());
                settings.save()?;
                println!(
                    "Approved: the agent can start and rebuild the stack with this configuration."
                );
            } else if r.approved {
                println!("Approved.");
            } else {
                println!(
                    "Not approved: run `promptscope sandbox containers approve` after reviewing it."
                );
            }
            if !pc.enabled {
                println!("(Project containers are off: `promptscope sandbox containers on`.)");
            }
        }
    }
    Ok(())
}

/// The slug for `--account <name>`: `None` for the usual sign-in.
fn choose_account(settings: &Settings, name: &str) -> Result<Option<String>> {
    let n = name.trim();
    if n.eq_ignore_ascii_case("usual") || n.eq_ignore_ascii_case(crate::accounts::USUAL) {
        return Ok(None);
    }
    match crate::accounts::find(&settings.accounts, n) {
        Some(a) => Ok(Some(a.slug.clone())),
        None => bail!("no account called {n}: see `promptscope accounts list`"),
    }
}

pub fn plugins(action: PluginsCmd) -> Result<()> {
    use crate::plugins as pl;
    let mut settings = Settings::load();
    let root = crate::settings::plugins_dir();
    let find = |settings: &mut Settings, name: &str| -> Result<usize> {
        settings
            .plugins
            .iter()
            .position(|e| e.name == name)
            .with_context(|| format!("no plugin named {name} (see `promptscope plugins list`)"))
    };
    let confirm = |summary: &str, yes: bool| -> Result<bool> {
        println!("{summary}");
        Ok(yes
            || Confirm::new()
                .with_prompt("Install it and let it run these on this computer?")
                .default(false)
                .interact()?)
    };
    let changed = match action {
        PluginsCmd::List => {
            if settings.plugins.is_empty() {
                println!("No plugins. Add one with `promptscope plugins add <git url or folder>`.");
            }
            let secret = pl::os_secrets();
            for e in &settings.plugins {
                let state = match pl::problem(&root, e, &*secret) {
                    None => "ready".to_string(),
                    Some(p) => p,
                };
                println!("{}  ({})\n  {state}", e.name, e.source);
            }
            false
        }
        PluginsCmd::Add { source, yes } => {
            let staged = pl::fetch(&root, &source)?;
            let name = staged.manifest.name.clone();
            if settings.plugins.iter().any(|e| e.name == name) {
                bail!("{name} is already installed: use `promptscope plugins update {name}`");
            }
            if !confirm(&staged.manifest.summary(), yes)? {
                println!("Not installed.");
                return Ok(());
            }
            let needed: Vec<String> = staged
                .manifest
                .settings
                .iter()
                .filter(|s| !s.optional)
                .map(|s| s.name.clone())
                .collect();
            pl::install(&root, staged, &mut settings.plugins)?;
            println!("Installed {name}.");
            for n in needed {
                println!("Set {n} with `promptscope plugins set {name} {n}`.");
            }
            true
        }
        PluginsCmd::Update { name } => {
            let i = find(&mut settings, &name)?;
            let staged = pl::fetch(&root, &settings.plugins[i].source)?;
            if staged.manifest.name != name {
                bail!(
                    "{} now holds the plugin {}",
                    settings.plugins[i].source,
                    staged.manifest.name
                );
            }
            if staged.manifest.approval_hash() != settings.plugins[i].approved {
                println!("What it runs on this computer changed.");
                if !confirm(&staged.manifest.summary(), false)? {
                    println!("Not updated.");
                    return Ok(());
                }
            }
            pl::install(&root, staged, &mut settings.plugins)?;
            println!("Updated {name}.");
            true
        }
        PluginsCmd::Remove { name } => {
            pl::remove(&root, &name, &mut settings.plugins)?;
            println!("Removed {name}.");
            true
        }
        PluginsCmd::Enable { ref name } | PluginsCmd::Disable { ref name } => {
            let on = matches!(action, PluginsCmd::Enable { .. });
            let name = name.clone();
            let i = find(&mut settings, &name)?;
            settings.plugins[i].enabled = on;
            println!("{name} is {}.", if on { "on" } else { "off" });
            true
        }
        PluginsCmd::Set {
            name,
            setting,
            value,
        } => {
            let i = find(&mut settings, &name)?;
            let manifest = pl::read_manifest(&root.join(&name))?;
            let secret = manifest
                .settings
                .iter()
                .any(|s| s.name == setting && s.secret);
            let value = match value {
                Some(_) if secret => {
                    bail!("{setting} is a secret: leave the value out and type it when asked")
                }
                Some(v) => v,
                None if secret => dialoguer::Password::new()
                    .with_prompt(format!("{setting} (hidden)"))
                    .allow_empty_password(true)
                    .interact()?,
                None => Input::new()
                    .with_prompt(setting.as_str())
                    .allow_empty(true)
                    .interact_text()?,
            };
            pl::set_value(&root, &mut settings.plugins[i], &setting, value.trim())?;
            println!(
                "{setting} is {}.",
                if value.trim().is_empty() {
                    "cleared"
                } else if secret {
                    "saved in the OS credential store"
                } else {
                    "set"
                }
            );
            // A secret changes nothing in the sandbox; the next call uses it.
            !secret
        }
        PluginsCmd::Direct { name, off } => {
            let i = find(&mut settings, &name)?;
            settings.plugins[i].direct = !off;
            settings.save()?;
            println!(
                "{name} now connects {}. The change applies to its next call.",
                if off {
                    "through the company proxy (if one is set)"
                } else {
                    "directly from this computer, not through the company proxy"
                }
            );
            false
        }
        PluginsCmd::Approve { name } => {
            let i = find(&mut settings, &name)?;
            let manifest = pl::read_manifest(&root.join(&name))?;
            if !confirm(&manifest.summary(), false)? {
                return Ok(());
            }
            pl::approve(&root, &mut settings.plugins[i])?;
            println!("Approved.");
            true
        }
    };
    if changed {
        settings.save()?;
        if crate::sandbox::status(&settings.image_spec()) == crate::sandbox::Status::Running {
            crate::sandbox::configure_agents(
                &settings.with_containers(&running_projects(&settings)),
                &settings.plugins,
                &settings.accounts,
            )?;
            println!("Updated the agents in the running sandbox (start a new agent session).");
        }
    }
    Ok(())
}

pub fn accounts(action: AccountsCmd) -> Result<()> {
    let mut settings = Settings::load();
    match action {
        AccountsCmd::List => {
            let current = settings.account.as_deref();
            println!(
                "{} {}  (~/.claude and ~/.codex)",
                if current.is_none() { "*" } else { " " },
                crate::accounts::USUAL
            );
            for a in &settings.accounts {
                println!(
                    "{} {}  ({})",
                    if current == Some(a.slug.as_str()) {
                        "*"
                    } else {
                        " "
                    },
                    a.name,
                    crate::accounts::host_root().join(&a.slug).display()
                );
            }
        }
        AccountsCmd::Add {
            name,
            copy_settings,
        } => {
            let a = crate::accounts::add(&mut settings.accounts, &name)?;
            let dirs = crate::accounts::create_host(&a.slug, copy_settings)?;
            settings.save()?;
            println!(
                "Added {}. Launch with --account \"{}\" and sign in once (/login in Claude Code, `codex login`).\n  Claude Code: {}\n  Codex:       {}",
                a.name, a.name, dirs.claude, dirs.codex
            );
        }
        AccountsCmd::Remove { name } => {
            let Some(a) = crate::accounts::find(&settings.accounts, &name).cloned() else {
                bail!("no account called {name}");
            };
            settings.accounts.retain(|x| x.slug != a.slug);
            if settings.account.as_deref() == Some(a.slug.as_str()) {
                settings.account = None;
            }
            settings.save()?;
            println!(
                "Removed {} from the list. Its sign-in is still in {} (delete that folder yourself if you no longer need it).",
                a.name,
                crate::accounts::host_root().join(&a.slug).display()
            );
        }
    }
    Ok(())
}
