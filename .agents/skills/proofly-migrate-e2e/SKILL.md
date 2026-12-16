---
name: proofly-migrate-e2e
description: Move, migrate, or rewrite existing end-to-end tests (Playwright or Cypress) into Proofly Scenarios one file per Change. Use when asked to move, migrate, or rewrite existing end-to-end tests into Scenarios.
---

# Proofly — Migrate E2E

## Move end-to-end tests into Scenarios

When the user asks to move (migrate, integrate, rewrite) existing end-to-end tests (Playwright,
Cypress, or legacy `.proofly/scenarios/` files) to Proofly's standalone `@proofly/playwright`
integration. With `@proofly/playwright`, tests stay in the project's native Playwright suite
(e.g. `e2e/`) and run under Playwright itself while `prooflyReporter()` emits Proofly
Scenarios, action replays, traces, screenshots, `covers` annotations, AST review signals, and
optional runtime-error, `axe-core` A11y, and guarded visual regression audits for Studio.
Nothing is lost by moving slowly; a test is lost by removing an original whose migrated test
checks less.

**One file per Change.** A Change is a branch compared with its base: the unit the user reviews.
Start a branch for the file you move (from the base the user names, else the default branch),
move that one file, commit when the user's rules let you (only the files of the move, never
Proofly's own Run data in `.proofly/.data/`), and stop. The next file is the next
Change, on its own branch. Asked to move several files, do them in that order, one branch each,
and report after each. Do not start a second file in the same Change.

1. **Read the file and everything it uses.** The test file, the fixtures and helpers it imports,
   the runner's config (`playwright.config.*`: `testDir`, `use`, `projects`,
   `globalSetup`, `webServer`; `cypress.config.*` and `cypress/support/`), and how it gets
   its login and its data. Read `proofly.config.json` for `start`, `reset`, `seed`, and
   any existing E2E Check. Run the original file alone with the project's runner
   (`npx playwright test <file>` or `npx cypress run --spec <file>`) and note each test and its
   result. An original that fails before the move is not moved: say so and stop.

2. **Adopt `@proofly/playwright` in the native Playwright suite**, e.g. `e2e/<name>.spec.ts`:

   ```ts
   import { covers, expect, test } from "@proofly/playwright";

   test.describe("Notes", () => {
     test.beforeEach(async ({ page }) => {
       await page.goto("/");
     });

     test(
       "adds a note",
       { annotation: covers("REQ-notes-1") },
       async ({ page, proofly }) => {
         await page.getByLabel("New note").fill("Water the plants");
         await page.getByRole("button", { name: "Add" }).click();
         await expect(page.getByTestId("note")).toHaveText(["Buy milk", "Water the plants"]);
         await proofly.visualCheckpoint(page, "notes-list");
       },
     );
   });
   ```

   Keep every title, every `describe`, and every assertion.
   - **Existing Playwright tests stay native:** keep `test.extend` custom fixtures, `beforeAll`
     and `afterAll`, `storageState` / setup projects, `projects`, `request`, and page
     objects as they are. Importing `test` from `@proofly/playwright` (or keeping
     `@playwright/test` with `prooflyReporter()`) integrates the suite without rewriting
     working Playwright patterns. Note that Proofly hashes transitively imported local helper
     modules into each Scenario's review hash so helper edits also trigger re-review.
   - **Cypress:** rewrite `cy.visit` to `page.goto`; `cy.get` / `cy.contains` and
     `.should(…)` to locators and `expect(locator)`; custom commands to helper functions or
     `test.extend` fixtures; `cy.intercept` to `page.route`; `cy.session` to Playwright
     `storageState` / setup projects; `cy.task` and `cy.exec` for data to Playwright setup
     hooks or `reset` and `seed` in `proofly.config.json`.
   - **`covers()`:** when a Requirement in `.proofly/features/` says what the test checks,
     attach it with `{ annotation: covers("REQ-notes-1") }` (or
     `{ annotation: { type: "covers", description: "REQ-notes-1" } }`). Only name an id that
     exists; never write or change a Requirement just to have one to cover.
   - **Built-in browser audits (optional, single browser session):** `@proofly/playwright` can
     capture unexpected runtime errors (`console.error`, `pageerror`, HTTP 4xx/5xx), run
     `axe-core` A11y checks (`proofly.auditA11y(page)`), and run guarded visual checkpoints
     (`proofly.visualCheckpoint(page, "<name>")`) inside your Playwright tests.

   A test that cannot be migrated (it relies on runner behavior with no Playwright equivalent or
   you cannot keep its assertions) stays in the original file. Move the others, and name it in
   your report with the reason.

3. **Wire `prooflyReporter()` and the Check**, once per Project.
   - Add `prooflyReporter()` to `playwright.config.ts`:

     ```ts
     import { defineConfig } from "@playwright/test";
     import { prooflyReporter } from "@proofly/playwright";

     export default defineConfig({
       testDir: "e2e",
       reporter: [["list"], prooflyReporter()],
     });
     ```

   - Configure a Command Check in `proofly.config.json` running `proofly-playwright` (adding a
     new Check is allowed; modifying or removing an existing Check requires asking the user and
     using `propose_config_change`):

     ```json
     "checks": {
       "e2e": {
         "command": ["npx", "proofly-playwright"],
         "result": "json"
       }
     },
     "gates": { "local": { "checks": { "e2e": { "mode": "blocking" } } } }
     ```

   - If Playwright browsers are not installed yet, run `npx playwright install`. If the suite
     needs the app running and does not use Playwright's `webServer`, set `start` in
     `proofly.config.json` (see `proofly-setup`) and add `"app": true` on the Check.

4. **Run both and compare.** Run the original file again with its runner (when migrating from
   Cypress or replacing a legacy file), and run the Proofly Check with the `run` tool
   (`proofly run --only <check-id>` or `proofly run`).
   Compare, test by test:
   - each original test has a corresponding Playwright test with the same title under the same
     `describe`;
   - every assertion, hook, and setup of the original is preserved;
   - both have the same result. The original passed in step 1, so every migrated test must PASS on
     the first attempt (FLAKY is not a pass).

   If a migrated test fails, read the Agent Report (`proofly report --issue <n>`), fix only
   the migration, and re-run up to the fix-attempt limit. Never change the app, weaken or drop an
   assertion, or raise a timeout to get a PASS. If it still does not pass, revert that test's
   migration and leave its original where it is.

5. **Remove the original**, only now and only when migrating from Cypress or a superseded legacy
   test file whose migrated tests all passed: remove the whole file when all tests moved, else
   only the tests that moved. Remove a helper or setup file only when no remaining test or config
   uses it. Then run the full Gate (`proofly run`). If an old Check now has no tests left and
   reports UNVERIFIED, ask the user before proposing its removal with `propose_config_change`
   (`action: "remove_check"` and a clear `rationale`).

6. **Report**: the file you moved; the comparison (each test, its original result, its migrated
   result); what you added to `playwright.config.*` and `proofly.config.json`; each test you
   left where it was and why; and the Run's status. Migrated Scenarios arrive as new: the user
   reviews each in Studio, with its replay, like any other work of yours.

Never remove an original whose migrated test does not pass.
Never mark a Scenario reviewed, in Studio, with `proofly scenario review` or by writing
`.proofly/reviews/`: only the user does.
A test that cannot be moved stays in the original runner and is named in your report.
