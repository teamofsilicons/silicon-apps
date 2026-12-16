import { test, expect } from "@playwright/test";

test("search and category filters rank reviewed apps and keep the current view", async ({ page }) => {
  await page.goto("/?q=productivity");
  const results = page.getByRole("list", { name: "Apps matching productivity" }).getByRole("link");
  await expect(results).toHaveCount(3);
  await expect(results.first()).toContainText("Silicon Friendly L3");
  await expect(results.nth(1)).toContainText("Silicon Friendly L2");
  await expect(results.last()).toContainText("Briefcase");
  await expect(results.last()).not.toContainText("Silicon Friendly");
  const filter = page.getByRole("button", { name: /Silicon Friendly/ });
  const menu = page.getByRole("navigation", { name: "Silicon Friendly" });
  await filter.click();
  await expect(menu.getByRole("link")).toHaveCount(4);
  await menu.getByRole("link", { name: "L1+ · Discoverable" }).click();
  await expect(page).toHaveURL(/q=productivity&min_level=1/);
  await expect(results).toHaveCount(2);
  await expect(results.filter({ hasText: "Briefcase" })).toHaveCount(0);
  await filter.click();
  await menu.getByRole("link", { name: "All apps" }).click();
  await expect(page).toHaveURL(/\?q=productivity$/);
  await expect(results).toHaveCount(3);
  await expect(results.last()).toContainText("Briefcase");
  await page.goto("/categories/productivity?view=list");
  const category = page.getByRole("list", { name: "Productivity", exact: true }).getByRole("link");
  await expect(category).toHaveCount(2);
  await expect(category.first()).toContainText("Field Notes");
  await expect(category.last()).toContainText("Briefcase");
  await filter.click();
  await menu.getByRole("link", { name: "L3 · Silicon sign-in" }).click();
  await expect(page).toHaveURL(/min_level=3&view=list/);
  await expect(category).toHaveCount(1);
  await expect(category.first()).toContainText("Field Notes");
  await page.goto("/apps");
  await expect(page.locator('main a[href="/apps/briefcase"]')).toHaveCount(1);
  await page.goto("/apps?min_level=3");
  await expect(page.locator('main a[href="/apps/notes"]')).toHaveCount(1);
  await expect(page.locator('main a[href="/apps/remind"]')).toHaveCount(0);
});

test("MCP-only and dual listings explain exactly how to install and authenticate", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 850 });
  await page.goto("/apps/notes");
  const main = page.locator("main");
  await expect(main).toContainText("silicon-apps install notes");
  await expect(main).toContainText("https://notes.example.com/mcp");
  await expect(main).not.toContainText("no release to install");
  await page.goto("/apps/remind");
  await expect(main).toContainText("silicon-apps install remind --mcp");
  await expect(main).toContainText("silicon-apps mcp-auth remind login");
  await expect(main).toContainText("L2 · Scriptable");
  for (const path of ["/apps/remind", "/categories/productivity", "/?q=productivity"]) {
    await page.goto(path);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), path).toBe(true);
  }
});
