---
name: proofly-specs
description: Draft Requirements for code no Feature covers using observed/expected origins and sources. Use when a change touches files no Feature covers or when asked to write down what the app does as Proofly Features and Requirements.
---

# Proofly — Specs

## Draft Requirements for code no Feature covers

In a project that existed before Proofly, the Requirements are in the code, the tests, the commits
and old documents. You write them down as drafts; the user corrects and approves them. Do it when
a change touches files no Feature covers, or when the user asks you to write down what a part of
the app does. Each tool below is one of the `proofly` MCP server; without MCP, run the command
in brackets in the Project directory.

Work in small steps: one Feature for the area the change touches.
Never draft Requirements for the whole project at once: nobody can review that, and a Requirement
nobody read is worth nothing.

1. **Find the files no Feature covers.** Call `affected_features` (the Agent Report of
   `proofly run` lists the same under "Affected Features"). It matches the changed files
   against the Features' path Anchors. A changed file that no listed Feature names is not
   covered. Look first for a Feature it belongs to (the `features` tool, or
   `proofly features <id>`): when there is one, add to it in step 3 instead of creating
   another. Leave out tests, configuration and generated files: they are not behaviour of the app.

2. **Read that area, and only that area.** The code the change touches and what it calls, its
   tests, the commits that last changed it (`git log` on those paths), and a document that
   describes it, if the project has one. Write down what a user of the app can observe, one
   Requirement per behaviour, as Given/When/Then. A handful of Requirements is the right size; a
   function or a class is not a Requirement.

3. **Write the drafts and say where each came from.** A Requirement has an `origin`:
   - `observed`: you read it out of the code, tests or commits. It says what the app does
     today, bugs included, not what anybody asked for. When the user approves it, they say
     "yes, this is intended".
   - `expected`: the user, a document or an import stated it. It says what the app should do,
     whether or not the code does it.

   Do not mark as `expected` what you only inferred from the code. Add a `source`, one line
   naming what the origin points at: a file, a commit, a document's name.

   A new Feature: `create_feature` with
   `{ "name": "Checkout", "description": "…", "requirements": [{ "title": "…", "body": "Given …", "origin": "observed", "source": "src/checkout/cart.ts" }] }`
   (`proofly feature create <name>`, then one
   `proofly feature add <feature id> --title <t> --body <text> --origin observed --source <s>`
   per Requirement). A Feature that exists: `add_requirements` with `featureId` and the same
   `requirements`. A document the user gives you: `import_feature` with
   `"origin": "expected"` and the document as `source`
   (`proofly feature import <file.md> --origin expected --source <file.md>`).

4. **Hand the drafts to the user.** Everything you wrote is a draft, and there is no way to
   approve from here. Tell the user:
   - the Feature and the Requirements you drafted, and the files they came from;
   - which observed behaviour looks like a bug or an accident rather than an intent, and why:
     the user decides whether to approve it as it is, correct the text or have the code fixed;
   - the paths the Feature should be anchored to, so later changes to them are matched to it:
     only the user sets a Feature's Anchors, in Studio or in its file;
   - that the drafts wait in Studio, on the Feature's page, where the user corrects and approves
     them. Studio shows an observed draft as such, with its source.

Do not write Scenarios for a draft in this procedure, and do not change the code to fit a
Requirement you wrote: until the user approves it, a draft is your reading of the code.
