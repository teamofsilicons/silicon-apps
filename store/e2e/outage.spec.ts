/**
 * The store while the Apps API can't be reached, as in the first minutes after it opened on 26 December 2026. Runs
 * against the second store of playwright.config.ts, whose backend address answers nothing.
 */
import { expect, test } from "@playwright/test";
import { SESSION_COOKIE, SESSIONS } from "./helpers";

const store = `http://127.0.0.1:${Number(process.env.E2E_STORE_PORT || 8710) + 1}`;

test.skip(Boolean(process.env.E2E_DEV), "next dev runs only one store");

test("a signed-in visitor still gets the home page, with a notice, and keeps the cookie", async ({ browser }) => {
  const context = await browser.newContext();
  await context.addCookies([{ name: SESSION_COOKIE, value: SESSIONS.mira, url: store, httpOnly: true, sameSite: "Lax" }]);
  const page = await context.newPage();
  const response = await page.goto(`${store}/`);
  expect(response?.status()).toBe(200);
  await expect(page.getByText("We couldn’t check your sign-in")).toBeVisible();
  expect((await context.cookies()).find(cookie => cookie.name === SESSION_COOKIE)?.value).toBe(SESSIONS.mira);
  await context.close();
});

for (const path of ["/apps", "/categories/communication", "/apps/briefcase"]) {
  test(`${path} is a server error with Try Again, never "not found"`, async ({ page }) => {
    const response = await page.goto(`${store}${path}`);
    expect(response?.status()).toBe(500);
    await expect(page.getByText("Something went wrong on our side, not yours.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Try Again" })).toBeVisible();
  });
}

test("a category that doesn't exist is not found, with or without the API", async ({ page }) => {
  expect((await page.goto(`${store}/categories/nothing-here`))?.status()).toBe(404);
});
