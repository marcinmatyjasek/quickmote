---
name: proofly-setup
description: Finish Proofly integration after proofly init, configure Checks and start/services in proofly.config.json, or suggest Checks and plugins for this project. Use when asked to finish the integration, set up Proofly, add Checks, make Proofly start the app, or suggest Checks.
---

# Proofly — Setup

## Finish the integration

When the user asks to finish the integration (or to set Proofly up) after `proofly init`.
`init` wired Proofly into the project and added Checks for the tools it detected.
You do the rest, in this order. Setup, suggestion, plugin, and reordering actions are available
on the default `proofly` MCP server through the `configure` tool (alongside `baseline` for
visual baseline requests and `propose_config_change` for human-reviewed weakening/removal);
without MCP, run the CLI commands in brackets in the Project directory.

1. **Work out the stack.** Read the manifests (`package.json`, `pyproject.toml`, `Cargo.toml`,
   `go.mod`, `Gemfile`, `pom.xml`, …), the tools' config files (linters, formatters, type
   checkers, test runners), the scripts (`package.json` scripts, `Makefile`, `justfile`) and
   the CI workflows (`.github/workflows/`, …). Note every tool the project runs and the exact
   command it runs it with. Read `proofly.config.json` for the Checks it already has. If the
   file is missing, create it, because a proposal adds to a config that exists:

   ```json
   { "checks": {}, "gates": { "local": { "checks": {} } } }
   ```

2. **Try, then propose, a Check for each tool the project runs** and has no Check for yet. List
   the Presets with the `configure` tool (`presets` action, or `proofly presets`).

   Try each Check before you propose it: the `trial` tool with the same `id` and the same
   `preset` or `command` (`proofly trial <id> --preset <preset>`, or
   `proofly trial <id> -- <executable> [<arg>...]`). A Trial runs it once on the working tree
   and changes nothing in the config. When it does not give a verdict (UNVERIFIED: the tool is not
   installed, the command does not start or times out), correct the command and try again, or
   leave the Check out and say so.

   - A Preset fits the tool: `configure` with `propose_check` and `{ "id": "lint", "preset": "eslint" }`;
     `args` replace the Preset's default arguments
     (`proofly propose <id> --preset <preset> [-- <arg>...]`).
   - No Preset fits: a plain command, the one the project runs, with no wrapper script:
     `{ "id": "test", "command": ["cargo", "test"] }`
     (`proofly propose <id> -- <executable> [<arg>...]`). It is judged by its exit code; do
     not pass `result`. The executable must be on `PATH`: run a tool installed in the project
     through its package manager (`pnpm exec vite build`, `uv run pytest`). For a formatter,
     propose the form that only checks (`ruff format --check`), not the one that rewrites files.

   A proposal does not run the Check. Proofly checks the definition and that the tool is
   installed, and adds the Check to the `local` Gate as Blocking; the next Run runs it. A Check
   whose trial passed is proposed as it is. For one whose trial found problems, add
   `"mode": "warning"` and a `reason` that names them (`--mode warning --reason <text>`), so
   it does not block the user's Runs until they are fixed. A tool that is not installed is refused
   with the reason, and so is an id the config already has: that Check is the user's, leave it as
   it is. A proposal cannot mark a Check as needing the running app, so leave out tests that need
   it and name them in your report.

3. **Suggest tools the project lacks** (no linter, no formatting check, no type checker, no
   tests) with the `configure` tool (`suggest_check`, or `proofly suggest`) instead of only naming them in the chat: the `id`, a `preset` or a `command` (an argv list), and a `reason`
   that says what the tool would catch. Studio lists each under Suggested on the Checks page,
   marked as yours. For a tool the project lacks it offers the user a request to copy for you
   ("install it and add its Check") and installs nothing; the user can also dismiss a suggestion,
   and it stays away until you suggest it again. A suggestion changes nothing in the config.
   A plugin that fits the project is listed there too: turn it on with `configure`
   (`turn_plugin_on`, or `proofly plugin`; it adds the plugin's Check), or suggest it with
   `suggest_plugin` (`proofly suggest`) and the reason when it is the user's to decide. For
   browser E2E, runtime errors, `axe-core` A11y, and guarded visual checks, recommend installing
   `@proofly/playwright`.
   Install a tool only when the user agrees: it adds a dependency and a config file to their
   project. Then try and propose its Check as in step 2. When the user is not there to answer,
   install nothing: suggest, and name the suggestions in your report.

   When the user asks you for suggestions (Studio's "Ask the agent for suggestions" copies that
   request), read the project as in step 1 and suggest each Check worth adding the same way,
   tools the project lacks included; add and install nothing.

4. **Set `start`**, when the project is an app that serves pages or an API (for a library or a
   command-line tool skip this step and say so). Find the command that starts the app in
   development, the port it serves on and an address that answers once it is up. A proposal
   cannot set `start`: add it to `proofly.config.json` yourself, next to `checks`:

   ```json
   "start": {
     "command": ["npm", "run", "dev", "--", "--port", "{port}"],
     "port": 5173,
     "ready": { "url": "http://localhost:{port}/" }
   }
   ```

   Proofly replaces `{port}` with `port` (and with a free port for a Run in another checkout);
   the app also gets it as `PROOFLY_APP_PORT`. For an app that reads its port from a variable
   of its own, start the command with `"env", "PORT={port}"`. A command with a fixed port takes
   no `{port}`: write the port into `ready.url`. The app is ready once `ready.url` answers
   with a status below 400, within 60 seconds unless `ready.timeoutMs` says otherwise. Whatever
   already listens on `port` is reused as the app, so first make sure the port is free or held
   by this app, and pick another one when a different program has it. Make the app fail rather
   than move to another port when its port is taken (Vite: `--strictPort`). When the app needs a
   database or another service from a compose file, add
   `"services": { "compose": "<the compose file>" }` as well. Services that already run are
   reused, and `reset` and `seed` then run on their data. When that is the user's own data (a
   development database), add `"reuse": false` to `services`: each Run then starts its own.

   Then confirm the app becomes ready. The Daemon reads `start` when it starts, so restart it:
   `proofly stop`, `proofly start`, then `proofly status`. The `App` line must say
   `running` (or `reused`) with the app's address. `starting` or `restarting` with a reason
   means it is not ready: correct `start` and restart the Daemon again. Go on only when it is
   `running`. If `proofly start` reports a problem of its own (the Daemon's port is in use,
   say), do what the message says first. While the Daemon restarts, the MCP tools may stop
   answering; use the commands in brackets until they are back.

5. **Run the Gate and report.** If the project runs browser tests via `@proofly/playwright`,
   ensure Playwright browsers are installed with `npx playwright install`, then run the Gate with
   the `run` tool (`proofly run`). Tell the user:
   - what you added: each Check with its command, and `start` with the address the app was ready at;
   - what is a Warning and why: the problems its trial found (the `report` tool with
     `issue: <n>`, or `proofly report --issue <n>`, shows them after the Run). Leave fixing
     them to the user, because it changes code they did not ask you to change. Only the user
     makes a Warning Blocking
     (`gates.local.checks.<id>.mode` in `proofly.config.json`);
   - what was refused or left out and why, and the tools you suggest;
   - the Run's status and any unverified journeys from `proofly health`. Offer the handoff
     from `proofly health --agent-prompt` for follow-up work.

Through the default `configure` MCP tool (and CLI equivalents `proofly propose`,
`proofly suggest`, `proofly plugin`, `proofly reorder`), you add and reorder Checks
and turn plugins on on your own (`propose_check`, `reorder_checks`, and `turn_plugin_on`).
For visual baseline updates, use the `baseline` MCP tool (`proofly baseline`) so a human
approves the baseline change in Studio. Before you remove a Check, lower one to a Warning, change
its threshold (its arguments, its command, its `config`) or turn a plugin off, ask the user
first, then propose the change for human review with `propose_config_change` (with `action`,
`target`, and a clear `rationale`).
`propose_config_change` never modifies `proofly.config.json` directly: Studio shows the
proposal and diff preview for a human to apply or dismiss. Never make such a change by editing
`proofly.config.json`, and never to get a PASS; where the tool is not available, leave the
change to the user.
