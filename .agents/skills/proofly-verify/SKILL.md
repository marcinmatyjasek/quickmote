---
name: proofly-verify
description: Run Proofly Checks after changing code, inspect the Agent Report, iterate on fixes with targeted Checks (trial or run --only), and confirm with the full Gate before reporting back. Use after changing code in this project or when asked to verify, test, or fix failing Checks.
---

# Proofly — Verify

## Verify a change

Before feature or fix work, capture the user's request as a Change Goal with `proofly goal set "<request>" --criterion "<observable outcome>"`. Repeat --criterion for each outcome. Check `proofly goal show` first to preserve existing criteria.
For a recorded bug, inspect the human's handoff with `proofly record show <id>`. Use `proofly record show <id> --test-stub` to turn the reproduction into a regression test.
After the final Run, use `proofly goal verify` for the Change Goal. Report verification gaps, missing Evidence and the next Check needed, even when the Gate passes.

When you finish a change in this project, before you report back:

1. Run the Gate with the `run` tool of the `proofly` MCP server (no arguments runs the
   `local` Gate). Without MCP, run `proofly run` in the Project directory.
2. Read the Agent Report: the status, then the issues, most severe first, each with
   `file:line`.
3. For one issue in detail, call the `report` tool with `issue: <n>`
   (`proofly report --issue <n>`). When the user pastes a `proofly:ref …` line copied in
   Studio, call the `report` tool with `reference: "<line>"`
   (`proofly report --ref "<line>"`) for the Scenario, Finding or Evidence it names.
4. Fix the code and iterate with targeted Checks instead of running the full Gate after every edit:
   run `trial` (`trial({ id: "<id>" })` or `proofly trial <id>`) for one Check, or `run`
   with `only` (`run({ only: ["<id>"] })` or `proofly run --only <id>`) for the failing
   Checks. A partial Run never passes the Gate.
5. Once the targeted Checks pass, run the full Gate once (`run({})` or `proofly run`) at the
   end to confirm and catch regressions across other Checks.
6. Stop at the fix-attempt limit (`agent.maxFixAttempts` in `proofly.config.json`, default 3; the
   Agent Report says when you reach it): hand the change over with what you could not fix. Report
   the final status to the user; if it stays UNVERIFIED, quote the reason.

Extend first: before you add a Scenario, look for one that already walks that journey (the
`scenarios` tool lists them) and add your steps and assertions to it. Each new Scenario is a
first review for the user, and a Scenario that repeats another's journey is rewritten later. The
Agent Report says how many Scenarios and Requirements the Change adds since its base, and warns
above `agent.maxNewScenarios` in `proofly.config.json` (default 3). The warning changes no
result; take it as the sign to merge new Scenarios into existing ones.

Add an `auto` Check only with a rationale: `{ "checks": [{ "checkId": "<id>", "rationale": "<why>" }] }`.
Never edit Checks or `proofly.config.json` to get a PASS.
Waive a Run (the `waive` tool, or `proofly waive <run-id> --reason "<why>"`) only when the user
decides to and gives the reason; never on your own. Every such Waiver is marked agent-invoked.
