---
name: jira-create-ticket
description: Create a clear Jira ticket (bug, story or task) when the user asks to file, open or log a ticket or issue. Searches for duplicates first and asks before creating.
---

# Create a Jira ticket

Use the `jira` MCP server's tools (their names start with `jira_`, for example
`jira_search` and `jira_create_issue`). They run on the user's computer, which holds the
Jira sign-in. Never ask the user for a Jira token.

1. **Find the project.** Use the project key the user gave. If they gave none, ask which
   project. Don't guess.
2. **Look for duplicates.** Search open tickets in that project for the main words of the
   problem (JQL such as `project = KEY AND statusCategory != Done AND text ~ "words"`). If
   one looks the same, show it and ask whether to comment on it instead.
3. **Write the draft:**
   - **Summary:** one line, under 80 characters, saying what is wrong or what is wanted.
   - **Type:** Bug for something broken, Story for something new users get, Task for other
     work.
   - **Description:**
     - What happens, and what should happen.
     - For a bug: steps to reproduce, the version or branch, and the error text, shortened.
     - Links to files as `path/to/file:line` from /workspace, if they help.
   - **Acceptance criteria:** a short checklist anyone can verify.
   - **Labels and component:** only those the project already uses.
4. **Show the draft and ask** before creating it. Change it if the user asks.
5. **Create it**, then give the user the ticket key and link.

Keep secrets, tokens and personal data out of tickets.
