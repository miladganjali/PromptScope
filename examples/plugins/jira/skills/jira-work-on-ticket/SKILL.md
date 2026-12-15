---
name: jira-work-on-ticket
description: Work on a Jira ticket from start to finish when the user gives a ticket key (like ABC-123) or asks to pick up, work on, update or close a ticket. Reads it, moves it through the workflow, comments progress and the result.
---

# Work on a Jira ticket

Use the `jira` MCP server's tools (their names start with `jira_`, for example
`jira_get_issue`, `jira_get_transitions`, `jira_transition_issue` and `jira_add_comment`).
They run on the user's computer, which holds the Jira sign-in.

## Start

1. **Read the ticket:** summary, description, acceptance criteria, comments, linked
   tickets. If something needed is unclear, ask the user before writing code.
2. **Move it to In Progress.** Get the ticket's possible transitions first: names differ
   between teams. Ask the user before you move it, once per ticket.
3. **Say what you will do** in one short comment, for example "Starting: fix the date
   parsing in `src/date.ts`".

## While working

- Make the change in /workspace and run the project's tests.
- For long work, add a short comment when a real step is done. Don't comment on every small
  edit.

## Finish

1. **Check** each acceptance criterion and say how it is met.
2. **Comment the result:**
   - what changed, with file names
   - the branch or pull request, if there is one
   - the tests you ran and their result
   - anything left for a person to check
3. **Move it on** to the status the team uses when work is done or ready for review (for
   example "In Review" or "Done"). Ask the user first, and never close a ticket whose
   criteria are not met.

Keep secrets, tokens and personal data out of comments.
