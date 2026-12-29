/**
 * The store and its backend at two addresses: the store serves the installers itself, its pages use the backend at the
 * backend's own address, and the way back from Silicon Accounts is only a redirect there. No call to the API is passed
 * on.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import { API, SESSION_COOKIE, signIn } from "./helpers";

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
  const response = await request.get(`${API}/v1/auth/login?return_to=%2Fapps%2Fbriefcase`, { maxRedirects: 0 });
  expect(response.status()).toBe(303);
  const target = new URL(response.headers().location);
  expect(target.origin + target.pathname).toBe("https://accounts.example.test/authorize");
  expect(target.searchParams.get("redirect_uri")).toBe(`${baseURL}/v1/auth/callback`);
  expect(response.headers()["set-cookie"]).toMatch(/^(__Host-)?apps_login_[0-9a-f]{16}=[^;]{32,}; Path=\/; HttpOnly; SameSite=Lax/);
});

test("the API's addresses get a 404 here that names the backend and says how to update, whoever asks", async ({ request, baseURL }) => {
  const calls = [["GET", "/api/v1/apps"], ["GET", "/api/v1/me"], ["POST", "/api/v1/auth/login"], ["GET", "/api/v1/events/stream"], ["GET", "/v1"], ["GET", "/v1/apps?q=briefcase"], ["GET", "/v1/apps/briefcase/resolve?channel=production&target=macos-aarch64"], ["POST", "/v1/auth/refresh"], ["POST", "/v1/platforms"], ["GET", "/openapi.json"], ["GET", "/.well-known/agent.json"], ["GET", "/.well-known/silicon-apps-keys.json"]];
  for (const [method, path] of calls) {
    for (const headers of [{}, { Authorization: "Bearer dev:mira:c:mira" }, { Cookie: `${SESSION_COOKIE}=e2e-mira-session` }]) {
      const response = await request.fetch(path, { method, headers: headers as Record<string, string>, maxRedirects: 0 });
      expect(response.status(), `${method} ${path}`).toBe(404);
      // Command lines up to 0.4.1 call this address, and print the code, the message and the hint.
      const { error } = await response.json();
      expect(error.code, path).toBe("not_found");
      expect(error.message, path).toBe(`The Silicon Apps API is at ${API}.`);
      expect(error.hint, path).toContain(`${baseURL}/install.sh`);
    }
  }
  expect(await (await request.get("/.well-known/security.txt")).text()).toContain("Canonical:");
});

test("an app's pictures load from the API's own address", async ({ request, page: tab }) => {
  const page = await (await request.get("/apps/briefcase")).text();
  const pictures = [...new Set([...page.matchAll(/<img [^>]*src="([^"]*\/media\/[^"]*)"/g)].map(match => match[1]))];
  // Its three screenshots. Briefcase's icon is one of the store's own files (public/icons).
  expect(pictures).toHaveLength(3);
  for (const picture of pictures) {
    expect(picture.slice(0, API.length)).toBe(API);
    expect(picture.slice(API.length)).toMatch(/^\/v1\/apps\/briefcase\/media\/[a-f0-9]{64}$/);
    const response = await request.get(picture);
    expect(response.status(), picture).toBe(200);
    expect(response.headers()["content-type"]).toBe("image/png");
  }
  expect(page).not.toMatch(/["\s(]\/v1\/apps\//);
  // In a browser too: the page's policy allows them, and the API's answer may be shown on another site's page.
  await tab.goto("/apps/briefcase");
  for (const image of await tab.locator('img[src*="/media/"]').all()) {
    await image.scrollIntoViewIfNeeded();
    await expect.poll(() => image.evaluate((element: HTMLImageElement) => element.complete && element.naturalWidth)).toBeGreaterThan(0);
  }
});

test("a signed-in page asks only the store and, with the visitor's cookie, the backend; nothing is blocked", async ({ context, page, baseURL }) => {
  await signIn(context, baseURL!, "mira");
  const blocked: string[] = [];
  page.on("console", message => {
    if (/Content Security Policy|CORS|blocked/i.test(message.text())) blocked.push(message.text());
  });
  const asked: string[] = [];
  page.on("request", request => asked.push(request.url()));
  const stream = page.waitForRequest(request => request.url().startsWith(`${API}/v1/events/stream?`));
  await page.goto("/apps/briefcase");
  expect((await (await stream).allHeaders()).cookie).toContain(`${SESSION_COOKIE}=`);
  await page.waitForTimeout(1000);
  expect(blocked).toEqual([]);
  expect(asked.filter(url => new URL(url).origin === baseURL && /^\/(api|v1)\//.test(new URL(url).pathname))).toEqual([]);
});

test("coming back from Silicon Accounts is sent on to the API, with everything Accounts said", async ({ request }) => {
  const said = "?state=unknown&code=a%2Bb%2Fc%3D&iss=https%3A%2F%2Faccounts.example.test&empty=";
  const back = await request.get(`/v1/auth/callback${said}`, { maxRedirects: 0 });
  expect(back.status()).toBe(307);
  expect(back.headers().location).toBe(`${API}/v1/auth/callback${said}`);
  expect(back.headers()["cache-control"]).toBe("no-store");
  expect(back.headers()["set-cookie"]).toBeUndefined();
  // The API's own answer to a sign-in that this browser did not start.
  const response = await request.get(back.headers().location, { maxRedirects: 0 });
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
