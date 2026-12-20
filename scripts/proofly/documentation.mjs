import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

// CLI examples are parsed by quickmote-m2/tests/cli_tests.rs. Check that the
// relevant examples and measurements are still discoverable and sanitized.
export function checkDocumentation(cwd, findSensitiveData, commands, measurements) {
  function read(file) {
    const path = join(cwd, file);
    return existsSync(path) ? readFileSync(path, "utf8") : "";
  }

  const readme = read("README.md");
  const benchmarks = read("docs/benchmarks.md");
  const agents = read("AGENTS.md");
  const readmeLines = readme.trimEnd().split(/\r?\n/).length;
  const missing = (text, terms) => terms
    .filter((term) => term instanceof RegExp ? !term.test(text) : !text.includes(term))
    .map(String);
  const missingCommands = missing(readme, ["(docs/benchmarks.md)", ...commands]);
  const missingResults = missing(benchmarks, ["UNVERIFIED", ...measurements]);
  const missingInstructions = missing(agents, ["proofly trial", "proofly run", "proofly goal verify"]);
  const leaks = [readme, benchmarks, agents].flatMap((text) => findSensitiveData(text)).length;
  return {
    readmeValid: readmeLines > 20 && readmeLines <= 120 && !missingCommands.length && !leaks,
    resultsValid: !missingResults.length && !missingInstructions.length && !leaks,
    details: JSON.stringify({ readmeLines, missingCommands, missingResults, missingInstructions, leaks }),
  };
}
