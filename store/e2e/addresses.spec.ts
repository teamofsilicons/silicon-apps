/**
 * The store and its backend at two addresses: the store serves the installers itself, keeps sign-in on its own
 * address, reads for the browser only what a page needs there, and passes installed programs on to the backend.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "@playwright/test";

test("the installers are the repository's own, as plain text that is always checked again", async ({ request }) => {
  for (const name of ["install.sh", "install.ps1"]) {
    const response = await request.get(`/${name}`);
    expect(response.status()).toBe(200);
    expect(response.headers()["content-type"]).toBe("text/plain; charset=utf-8");
    expect(response.headers()["cache-control"]).toBe("no-cache");
    expect(await response.text()).toBe(readFileSync(join(__dirname, "..", "..", "scripts", name), "utf8"));
  }
});

test("sign-in opens the page Accounts names and returns to the store's address", async ({ request, baseURL }) => {
  const response = await request.get("/api/v1/auth/login?return_to=%2Fapps%2Fbriefcase", { maxRedirects: 0 });
  expect(response.status()).toBe(303);
  const target = new URL(response.headers().location);
  expect(target.origin + target.pathname).toBe("https://accounts.example.test/authorize");
  expect(target.searchParams.get("redirect_uri")).toBe(`${baseURL}/v1/auth/callback`);
  expect(response.headers()["set-cookie"]).toMatch(/^apps_oauth_state_[^;]+; Path=\/v1\/auth; HttpOnly; SameSite=Lax/);
});

test("installed programs reach the backend through this address, but never with the browser's sign-in", async ({ request }) => {
  const apps = await request.get("/v1/apps?q=briefcase");
  expect(apps.status()).toBe(200);
  expect((await apps.json()).items.length).toBeGreaterThan(0);
  for (const path of ["/openapi.json", "/.well-known/agent.json", "/.well-known/silicon-apps-keys.json"]) {
    expect((await request.get(path)).status(), path).toBe(200);
  }
  expect((await request.get("/v1/me", { headers: { Authorization: "Bearer dev:mira:c:mira" } })).status()).toBe(200);
  expect((await request.get("/v1/me", { headers: { Cookie: "apps_session=e2e-mira-session" } })).status()).toBe(401);
  expect(await (await request.get("/.well-known/security.txt")).text()).toContain("Canonical:");
});

test("other /api calls get a 404 that names the backend, whoever signs them", async ({ request }) => {
  const calls = [["GET", "/api/v1/apps"], ["GET", "/api/v1/me"], ["POST", "/api/v1/auth/login"]];
  for (const [method, path] of calls) {
    for (const headers of [{}, { Authorization: "Bearer dev:mira:c:mira" }, { Cookie: "apps_session=e2e-mira-session" }]) {
      const response = await request.fetch(path, { method, headers: headers as Record<string, string> });
      expect(response.status(), `${method} ${path}`).toBe(404);
      expect((await response.json()).error.message, path).toMatch(/^The Silicon Apps API is at http:\/\/127\.0\.0\.1:\d+\.$/);
    }
  }
});

test("an app's pictures load through the store, from their address at the API", async ({ request }) => {
  const page = await (await request.get("/apps/briefcase")).text();
  const pictures = [...new Set([...page.matchAll(/<img [^>]*src="([^"]*\/media\/[^"]*)"/g)].map(match => match[1]))];
  // Its three screenshots. Briefcase's icon is one of the store's own files (public/icons).
  expect(pictures).toHaveLength(3);
  for (const picture of pictures) {
    expect(picture).toMatch(/^\/api\/v1\/apps\/briefcase\/media\/[a-f0-9]{64}$/);
    const response = await request.get(picture);
    expect(response.status(), picture).toBe(200);
    expect(response.headers()["content-type"]).toBe("image/png");
  }
  expect(page).not.toMatch(/["\s(]\/v1\/apps\//);
});

test("coming back from Silicon Accounts still reaches the API at the address Accounts knows", async ({ request }) => {
  const response = await request.get("/v1/auth/callback?state=unknown&code=x", { maxRedirects: 0 });
  // The API's own answer to a sign-in that this browser did not start.
  expect(response.status()).toBe(403);
  expect((await response.json()).error.code).toBe("oauth_state_mismatch");
});

test("the developer site's earlier host redirects", async ({ request }) => {
  for (const [path, target] of [
    ["/", "/"],
    ["/developer", "/"],
    ["/developer/apps/ring?tab=releases", "/apps/ring/releases"],
    ["/developer/invitations", "/invitations"],
    ["/docs/apps/start/install?a=1", "/docs/apps/start/install?a=1"],
  ]) {
    const response = await request.get(path, { headers: { Host: "developer.teamofsilicons.com" }, maxRedirects: 0 });
    expect(response.status(), path).toBe(308);
    expect(response.headers().location).toBe(`https://developers.teamofsilicons.com${target}`);
  }
});
