#!/usr/bin/env node
// Render a dashboard .sql file as a readable table.
//
// Why this exists: `wrangler d1 execute --file=...` uses D1's *import* path,
// which reports only "Rows read / Rows written / Database size" and throws the
// actual result set away. Every dashboard here was wired through `--file`, so
// `npm run health` printed counters and no data. `--command` returns real rows,
// so this runner reads the .sql file and sends it as a command instead, then
// formats the output.
//
// Usage:
//   node scripts/run-dashboard.mjs token-value.sql
//   node scripts/run-dashboard.mjs model-usage.sql --current-prices
//   node scripts/run-dashboard.mjs health.sql --json
//
// Only single-statement dashboard queries are supported, which is what
// `--command` accepts and what all the dashboard files are.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { basename } from "node:path";
import { parseArgs } from "node:util";

const { values, positionals } = parseArgs({
  options: { json: { type: "boolean" }, "current-prices": { type: "boolean" } },
  allowPositionals: true,
});

if (positionals.length !== 1) {
  console.error("usage: node scripts/run-dashboard.mjs <file.sql> [--json] [--current-prices]");
  process.exit(1);
}
const [file] = positionals;

function queryRows(sql) {
  // `-- db: bulk` runs the query on every bulk database and labels each row
  // with its store. D1 cannot join databases: event counts can be added up,
  // distinct installations and averages cannot.
  const db = sql.match(/^--\s*db:\s*(\S+)/m)?.[1] ?? "jcode-telemetry";
  if (db !== "bulk") {
    warnIfSpilled(sql);
    return queryDatabase(db, sql);
  }
  return bulkStores().flatMap((store) => queryDatabase(store, sql).map((row) => ({ store, ...row })));
}

function bulkStores() {
  const config = readFileSync(new URL("../wrangler.toml", import.meta.url), "utf8");
  return [...config.matchAll(/^database_name = "(jcode-telemetry-bulk[^"]*)"/gm)].map(([, name]) => name);
}

// Past 8 GB the main database hands new turn_end, session_start and
// onboarding_step rows to the bulk databases, which this query cannot see.
function warnIfSpilled(sql) {
  if (!/turn_end|session_start|onboarding_step/.test(sql.replace(/--.*$/gm, ""))) return;
  const count = "SELECT COUNT(*) AS n FROM events WHERE event IN ('turn_end', 'session_start', 'onboarding_step')";
  let spilled = 0;
  for (const store of bulkStores().filter((name) => name !== "jcode-telemetry-bulk")) {
    try {
      spilled += queryDatabase(store, count)[0].n;
    } catch {
      console.error(`Could not check ${store} for spilled rows.`);
    }
  }
  if (spilled > 0) {
    console.error(`${spilled.toLocaleString("en-US")} turn_end, session_start and onboarding_step rows are in the bulk databases, not in the event counts below. User counts in prompt-users and the 24h tiers of dau include them through daily_active_users.`);
  }
}

function queryDatabase(db, sql) {
  const raw = execFileSync(
    "npx",
    // `--command=<sql>` rather than `--command <sql>`: dashboard files open with
    // a `--` SQL comment, which yargs would otherwise parse as CLI flags.
    ["wrangler", "d1", "execute", db, "--remote", "--json", `--command=${sql}`],
    { encoding: "utf8", maxBuffer: 256 * 1024 * 1024 },
  );

  const start = raw.indexOf("[");
  const result = start < 0 ? null : JSON.parse(raw.slice(start))[0];
  if (result?.success === false || !Array.isArray(result?.results)) {
    throw new Error("Expected a successful D1 dashboard result");
  }
  return result.results;
}

let results;
if (values["current-prices"]) {
  if (basename(file) !== "model-usage.sql") {
    console.error("--current-prices supports model-usage.sql (v2) only");
    process.exit(1);
  }
  const { currentModelUsage } = await import("./current-model-usage.mjs");
  console.error("Current v2 list prices, previous UTC month and month to date. D1 read only.");
  results = await currentModelUsage(queryRows);
} else {
  if (["model-usage.sql", "token-value.sql", "token-value-daily.sql"].includes(basename(file))) {
    console.error("Stored D1 model_prices may be stale after a failed sync. For current v2 rates: npm run model-usage -- --current-prices");
  }
  results = queryRows(readFileSync(file, "utf8"));
}

if (values.json) {
  console.log(JSON.stringify(results, null, 2));
  process.exit(0);
}

if (!results.length) {
  console.log("(no rows)");
  process.exit(0);
}

function format(value) {
  if (value === null || value === undefined) return "";
  if (typeof value === "number") {
    return Number.isInteger(value) ? value.toLocaleString("en-US") : value.toFixed(2);
  }
  return String(value);
}

const columns = [...new Set(results.flatMap((row) => Object.keys(row)))];
const widths = columns.map((column) =>
  Math.max(column.length, ...results.map((row) => format(row[column]).length)),
);

// Right-align numbers, left-align labels, matching the column's dominant type.
const numeric = columns.map((column) =>
  results.every((row) => row[column] === null || typeof row[column] === "number"),
);

const pad = (text, width, right) => (right ? text.padStart(width) : text.padEnd(width));

console.log(columns.map((c, i) => pad(c, widths[i], numeric[i])).join("  "));
console.log(widths.map((w) => "-".repeat(w)).join("  "));
for (const row of results) {
  console.log(columns.map((c, i) => pad(format(row[c]), widths[i], numeric[i])).join("  "));
}
