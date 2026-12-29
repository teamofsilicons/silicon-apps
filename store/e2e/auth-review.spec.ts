/**
 * Signing in and out through Silicon Accounts (the API's browser routes), and reviews: 1 to 5 stars and up to 600
 * characters, as a plain form that works with no script, folded to one row ("Write a review") until it's opened.
 */
import { expect, test } from "@playwright/test";
import { API, SESSION_COOKIE, SESSIONS, signIn } from "./helpers";

test("Sign in goes through the Apps API to Silicon Accounts and comes back to the same page", async ({ page, request }) => {
  await page.goto("/apps/briefcase");
  // The shell's sidebar (components/shell/shell.tsx) holds Sign In, where the top bar used to.
  const sidebar = page.getByRole("complementary", { name: "Sidebar" });
  await expect(sidebar.getByRole("link", { name: "Sign in" })).toHaveAttribute("href", `/sign-in?return_to=${encodeURIComponent("/apps/briefcase")}`);

  const start = await request.get(`/sign-in?return_to=${encodeURIComponent("/apps/briefcase#reviews")}`, { maxRedirects: 0 });
  expect(start.status()).toBe(303);
  expect(start.headers().location).toBe(`${API}/v1/auth/login?return_to=${encodeURIComponent("/apps/briefcase#reviews")}`);

  // The API owns PKCE, state and the session cookie, and signs in as the app silicon-apps.
  const login = await request.get(start.headers().location, { maxRedirects: 0 });
  expect([302, 303, 307]).toContain(login.status());
  const authorize = new URL(login.headers().location);
  expect(authorize.pathname).toBe("/authorize");
  expect(authorize.searchParams.get("app_id")).toBe("silicon-apps");
  expect(authorize.searchParams.get("code_challenge_method")).toBe("S256");
  expect(authorize.searchParams.get("redirect_uri")).toMatch(/\/v1\/auth\/callback$/);
  expect(login.headers()["set-cookie"]).toMatch(/(__Host-)?apps_login_[0-9a-f]{16}=[A-Za-z0-9_-]{32,};/);

  // Only local paths come back: anything else returns to the home page.
  const outside = await request.get(`/sign-in?return_to=${encodeURIComponent("https://example.com/")}`, { maxRedirects: 0 });
  expect(outside.headers().location).toBe(`${API}/v1/auth/login?return_to=${encodeURIComponent("/")}`);
});

test("signed in, the sidebar's account menu shows the account; Sign Out ends the session", async ({ browser, baseURL }) => {
  const context = await browser.newContext({ baseURL });
  await signIn(context, baseURL!, "ada");
  const page = await context.newPage();
  await page.goto("/apps/briefcase");
  const sidebar = page.getByRole("complementary", { name: "Sidebar" });
  await sidebar.getByRole("button", { name: "Account, c:ada" }).click();
  const menu = page.getByRole("dialog", { name: "Account" });
  await expect(menu).toContainText("c:ada");
  await expect(menu.getByRole("link", { name: "Your accounts" })).toBeVisible();
  await page.screenshot({ path: "test-results/account-menu.png" });
  await menu.getByRole("button", { name: "Sign Out" }).click();
  await expect(page).toHaveURL(/\/apps\/briefcase$/);
  await expect(page.getByRole("complementary", { name: "Sidebar" }).getByRole("link", { name: "Sign in" })).toBeVisible();
  expect((await context.cookies()).find(cookie => cookie.name === SESSION_COOKIE)).toBeUndefined();
  await context.close();
});

test("a session that can't be checked right now leaves every page open and the cookie in place", async ({ browser, baseURL }) => {
  const context = await browser.newContext({ baseURL });
  await signIn(context, baseURL!, "stuck");
  const page = await context.newPage();
  for (const path of ["/", "/apps", "/apps/briefcase"]) {
    const response = await page.goto(path);
    expect(response?.status(), path).toBe(200);
    await expect(page.getByText("We couldn’t check your sign-in")).toBeVisible();
    await expect(page.getByRole("complementary", { name: "Sidebar" }).getByRole("link", { name: "Sign in" })).toBeVisible();
  }
  // What everybody may see is there, not only the frame.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/Briefcase/);
  expect((await context.cookies()).find(cookie => cookie.name === SESSION_COOKIE)?.value).toBe(SESSIONS.stuck);
  await context.close();
});

test("a session the API doesn't know is signed out, without a notice", async ({ browser, baseURL }) => {
  const context = await browser.newContext({ baseURL });
  await context.addCookies([{ name: SESSION_COOKIE, value: "e2e-unknown-session", url: baseURL!, httpOnly: true, sameSite: "Lax" }]);
  const page = await context.newPage();
  const response = await page.goto("/");
  expect(response?.status()).toBe(200);
  await expect(page.getByText("We couldn’t check your sign-in")).toHaveCount(0);
  await context.close();
});

test("a sign-out posted from another site is refused", async ({ request }) => {
  const response = await request.post(`${API}/v1/auth/logout`, { headers: { Origin: "https://example.com", Cookie: `${SESSION_COOKIE}=${SESSIONS.mira}` }, form: { return_to: "/" } });
  expect(response.status()).toBe(403);
  expect((await response.json()).error.code).toBe("origin_mismatch");
});

test("signed out, the app page asks you to sign in to review", async ({ page }) => {
  await page.goto("/apps/ledgerly");
  const link = page.getByRole("link", { name: "Sign in to write a review" });
  await expect(link).toHaveAttribute("href", `/sign-in?return_to=${encodeURIComponent("/apps/ledgerly#reviews")}`);
  await expect(page.locator("form textarea[name=text]")).toHaveCount(0);
});

test.describe("with JavaScript off", () => {
  test.use({ javaScriptEnabled: false });

  test("write, edit and remove a review with plain forms", async ({ browser, baseURL }) => {
    const context = await browser.newContext({ baseURL, javaScriptEnabled: false });
    await signIn(context, baseURL!, "nova");
    const page = await context.newPage();
    await page.goto("/apps/ledgerly");
    const form = page.locator("form").filter({ has: page.locator("textarea[name=text]") });
    await page.getByRole("heading", { name: "Write a review" }).click();
    await expect(form.getByRole("radio")).toHaveCount(5);
    await expect(form.locator("textarea")).toHaveAttribute("maxlength", "600");
    await form.getByRole("radio", { name: "4 stars" }).check();
    await form.locator("textarea").fill("Scripted bookkeeping that balances every time.");
    await form.getByRole("button", { name: /Post Review|Save Changes/ }).click();
    await expect(page).toHaveURL(/\/apps\/ledgerly\?review=saved#reviews$/);
    await expect(page.getByText("Your review is saved.")).toBeVisible();
    const mine = page.getByRole("article", { name: "Your review" });
    await expect(mine).toContainText("Scripted bookkeeping that balances every time.");
    await expect(mine.getByRole("img", { name: "4.0 out of 5 stars" })).toBeVisible();

    // Edit: the row says so, and opened, the form holds the review.
    await page.getByRole("heading", { name: "Edit your review" }).click();
    await expect(form.locator("input[name=rating][value='4']")).toBeChecked();
    await form.getByRole("radio", { name: "5 stars" }).check();
    await form.getByRole("button", { name: "Save changes" }).click();
    await expect(page.getByRole("article", { name: "Your review" }).getByRole("img", { name: "5.0 out of 5 stars" })).toBeVisible();

    // Remove it.
    await page.getByRole("heading", { name: "Edit your review" }).click();
    await page.getByText("Remove your review").click();
    await page.getByRole("button", { name: "Remove my review" }).click();
    await expect(page).toHaveURL(/review=removed/);
    await expect(page.getByText("Your review is removed.")).toBeVisible();
    await expect(page.getByRole("article", { name: "Your review" })).toHaveCount(0);
    await context.close();
  });
});

test("a review longer than 600 characters is refused and nothing is saved", async ({ browser, baseURL }) => {
  const context = await browser.newContext({ baseURL });
  await signIn(context, baseURL!, "mira");
  const page = await context.newPage();
  await page.goto("/apps/silicon-accounts");
  const form = page.locator("form").filter({ has: page.locator("textarea[name=text]") });
  await expect(form).toBeHidden();
  await page.getByRole("heading", { name: "Write a review" }).click();
  await expect(form.getByText("600 characters left")).toBeVisible();
  // Around the browser's own limit, as a script or an old browser could send it.
  await form.locator("textarea").evaluate(field => field.removeAttribute("maxlength"));
  await form.locator("textarea").fill("x".repeat(601));
  await form.getByRole("radio", { name: "3 stars" }).check();
  await form.getByRole("button", { name: /Post Review|Save Changes/ }).click();
  await expect(page).toHaveURL(/review=error&code=too_long/);
  await expect(page.getByText("Keep your review to 600 characters or fewer.")).toBeVisible();
  await expect(form.locator("textarea")).toBeVisible(); // the form opens by itself after an error
  await expect(page.getByRole("article", { name: "Your review" })).toHaveCount(0);
  await context.close();
});
