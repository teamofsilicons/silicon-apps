#!/usr/bin/env node
/**
 * Starts a LOCAL Apps API for the store's e2e suite and screenshots. The fixture catalog (scripts/seed-fixture.mjs) is
 * written as the old API's SQLite database, moved into an empty Postgres with apps-move-data, and signed with
 * `apps-server migrate`. Then the API starts. It stays in the foreground until it is stopped (Playwright's webServer
 * stops it; so does Ctrl-C or SIGTERM), and stops the API with it.
 *
 *   pnpm e2e:api      (starts an empty Postgres in Docker around this script, scripts/with-postgres.sh)
 *
 * Build the API first, from the repository root:
 *   CARGO_TARGET_DIR=target/integration cargo build -p silicon-apps-server -p silicon-apps-move-data
 *
 * Environment (all optional):
 *   E2E_API_PORT     the API's port                                   [4510]
 *   E2E_STORE_URL    the store's origin the API trusts for writes     [http://127.0.0.1:8710]
 *   E2E_API_BIN      the apps-server binary                           [../target/integration/debug/apps-server]
 *   E2E_MOVE_BIN     the apps-move-data binary                        [next to apps-server]
 *   E2E_DATABASE_URL an EMPTY Postgres database                       [TEST_DATABASE_URL, from scripts/with-postgres.sh]
 *   E2E_DATA_DIR     the fixture data directory (wiped on start)      [../.dev/store-e2e-fixture]
 *
 * The API runs with APPS_DEV_AUTH=1 (fixture accounts, loopback only) and a stand-in Accounts (on the port two above
 * its own) that answers only its configuration document, so /v1/auth/login redirects to Accounts without a real one. Never point this at a
 * real data directory: the directory is deleted and re-created.
 */
import { spawn, spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";

const store = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repo = resolve(store, "..");
const port = Number(process.env.E2E_API_PORT || 4510);
const storeUrl = (process.env.E2E_STORE_URL || "http://127.0.0.1:8710").replace(/\/+$/, "");
const bin = resolve(process.env.E2E_API_BIN || join(repo, "target", "integration", "debug", "apps-server"));
const move = resolve(process.env.E2E_MOVE_BIN || join(dirname(bin), "apps-move-data"));
const database = process.env.E2E_DATABASE_URL || process.env.TEST_DATABASE_URL;
const dataDir = resolve(process.env.E2E_DATA_DIR || join(repo, ".dev", "store-e2e-fixture"));

if (!/fixture|e2e/.test(dataDir)) {
  console.error(`e2e-api: refusing to wipe ${dataDir}; the path must contain "fixture" or "e2e".`);
  process.exit(2);
}
for (const program of [bin, move]) {
  if (existsSync(program)) continue;
  console.error(`e2e-api: ${program} is missing. Build it from the repository root with:\n  CARGO_TARGET_DIR=target/integration cargo build -p silicon-apps-server -p silicon-apps-move-data`);
  process.exit(2);
}
if (!database) {
  console.error("e2e-api: it needs an empty Postgres. Start it with `pnpm e2e:api`, which brings one in Docker, or set E2E_DATABASE_URL.");
  process.exit(2);
}

/** Accounts names its own sign-in page, on its website, in this document. */
const accounts = `http://127.0.0.1:${port + 2}`;
const pages = "https://accounts.example.test";
const standIn = createServer((request, response) => {
  const found = request.url === "/.well-known/openid-configuration";
  response.writeHead(found ? 200 : 404, { "Content-Type": "application/json" });
  response.end(JSON.stringify(found ? { issuer: pages, authorization_endpoint: `${pages}/authorize`, token_endpoint: `${pages}/v1/oauth/token`, jwks_uri: `${pages}/.well-known/jwks.json` } : {}));
});
standIn.listen(port + 2, "127.0.0.1");
standIn.unref();

// The release signing key of this run.
const key = generateKeyPairSync("ed25519").privateKey.export({ format: "jwk" });
const base64 = (value) => Buffer.from(value, "base64url").toString("base64");

const old = join(dataDir, "old");
const env = {
  ...process.env,
  APPS_DEV_AUTH: "1",
  APPS_BIND: `127.0.0.1:${port}`,
  SILICON_APPS_BACKEND_URL: `http://127.0.0.1:${port}`,
  SILICON_APPS_URL: storeUrl,
  APPS_IMPORT_ACCOUNTS: "0",
  DATABASE_URL: database,
  APPS_FILES_DIR: join(dataDir, "files"),
  APPS_SIGNING_KEYS: `fixture:${base64(key.d)}`,
  APPS_STOP_DELAY_SECONDS: "0",
  SILICON_ACCOUNTS_BACKEND_URL: accounts,
  APPS_ACCOUNTS_APP_SECRET: "e2e-stand-in-secret",
  APPS_RATE_LIMIT_READS_PER_MINUTE: "100000",
  APPS_RATE_LIMIT_WRITES_PER_MINUTE: "10000",
};

let child = null;
/** Runs a program to its end; anything but success ends this script. */
function run(what, program, args) {
  if (spawnSync(program, args, { env, cwd: store, stdio: ["ignore", "ignore", "inherit"] }).status === 0) return;
  console.error(`e2e-api: ${what} failed`);
  process.exit(1);
}

async function healthy(timeoutMs = 30_000) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    if (child?.exitCode !== null && child?.exitCode !== undefined) throw new Error(`apps-server exited with ${child.exitCode}`);
    try {
      const response = await fetch(`http://127.0.0.1:${port}/readyz`, { signal: AbortSignal.timeout(1_000) });
      if (response.ok) return;
    } catch {
      // Not listening yet.
    }
    await new Promise(done => setTimeout(done, 200));
  }
  throw new Error(`apps-server did not answer /readyz on port ${port} within ${timeoutMs / 1000} seconds`);
}

function stop() {
  const running = child;
  return new Promise(done => {
    if (!running || running.exitCode !== null || running.signalCode !== null) return done();
    const force = setTimeout(() => running.kill("SIGKILL"), 5_000);
    running.once("exit", () => {
      clearTimeout(force);
      done();
    });
    running.kill("SIGTERM");
  });
}

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    console.log(`e2e-api: ${signal}, stopping the Apps API`);
    stop().then(() => process.exit(0));
  });
}

rmSync(dataDir, { recursive: true, force: true });
mkdirSync(dataDir, { recursive: true });

// 1. The fixture catalog, media and browser sessions, as the old API kept them. It had recorded its signing key.
run("seeding", process.execPath, [join(store, "scripts", "seed-fixture.mjs"), "--data-dir", old]);
const db = new DatabaseSync(join(old, "apps.sqlite"));
db.prepare("INSERT INTO signing_keys(key_id, public_key, first_seen_at) VALUES ('fixture', ?, ?)").run(base64(key.x), new Date().toISOString());
db.close();
// 2. Tables, everything into Postgres and the files folder, then signatures for the seeded releases.
run("creating the tables", bin, ["migrate"]);
// The fixture names packages without having their files.
run("moving the fixture", move, ["--missing-files-are-known", "--from", old]);
run("signing the releases", bin, ["migrate"]);
// 3. The API, until it is stopped.
child = spawn(bin, ["serve"], { env, stdio: ["ignore", "inherit", "inherit"] });
await healthy();
console.log(`e2e-api: the fixture Apps API is ready at http://127.0.0.1:${port} (data in ${dataDir})`);
child.on("exit", (code, signal) => {
  console.log(`e2e-api: apps-server stopped (${signal ?? `exit ${code}`})`);
  process.exit(code ?? 0);
});
