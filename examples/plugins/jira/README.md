# Jira plugin for PromptScope

This plugin lets every agent in the PromptScope sandbox (Claude Code, Codex, Gemini, Copilot,
opencode) work with Jira. Agents can:

- find tickets
- create clear tickets
- comment on them
- move them through your workflow (for example To Do → In Progress → Done)

It works with **Jira Cloud** and with **Jira Server / Data Center**, also behind your VPN.

It has two parts:

- **An MCP server:** [mcp-atlassian](https://github.com/sooperset/mcp-atlassian). PromptScope
  runs it on **your computer**, not in the sandbox, so it uses your internet and VPN. Agents
  in the sandbox reach its tools through PromptScope.
- **Two skills** that tell agents how to do the work well:
  - `jira-create-ticket`: looks for duplicates, writes a clear ticket, and asks you before
    creating it.
  - `jira-work-on-ticket`: reads the ticket, moves it to In Progress, comments its progress,
    and moves it on when the work is done. It asks you before each status change.

## What you need

- [uv](https://docs.astral.sh/uv/getting-started/installation/) installed on your computer.
  The plugin runs `uvx mcp-atlassian`, which downloads the server the first time.
- A Jira sign-in token:
  - **Jira Cloud** (`*.atlassian.net`): your email and an API token from
    <https://id.atlassian.com/manage-profile/security/api-tokens>.
  - **Jira Server / Data Center:** a personal access token. In Jira, click your profile
    picture, then **Personal Access Tokens**. Needs Jira 8.14 or later.

## Install

Copy this folder into its own git repository, then:

```
promptscope plugins add https://github.com/you/promptscope-jira-plugin
```

You can also install it straight from a folder:

```
promptscope plugins add path/to/jira
```

PromptScope shows what the plugin runs on your computer (`uvx mcp-atlassian`) and asks you to
approve it. In the window, use **Plugins → Add a plugin**.

## Settings

For Jira Cloud:

```
promptscope plugins set jira JIRA_URL https://yourcompany.atlassian.net
promptscope plugins set jira JIRA_USERNAME you@yourcompany.com
promptscope plugins set jira JIRA_API_TOKEN
```

For Jira Server / Data Center:

```
promptscope plugins set jira JIRA_URL https://jira.yourcompany.com
promptscope plugins set jira JIRA_PERSONAL_TOKEN
```

You type a token when asked, and it doesn't show on screen. It's kept in your computer's
credential store (Windows Credential Manager, macOS Keychain, or the Linux Secret Service). It
is never written to PromptScope's settings file and never enters the sandbox.

Then start a new agent session in the sandbox and ask, for example:

- "Create a Jira ticket in project ABC for the login bug we just found."
- "Work on ABC-123."

## Check it

```
promptscope plugins list
```

It shows `ready`, or what is missing. Each Jira call an agent makes shows in PromptScope's
list as `jira:<tool>`.
