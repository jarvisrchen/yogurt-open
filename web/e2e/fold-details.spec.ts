import { expect, test, type Page } from "@playwright/test";

const grey = (text: string, ts: number) =>
  `<span data-ai-grey data-ts="${ts}">${text} <span data-transcript-link data-ts="${ts}">↳ 00:${String(ts).padStart(2, "0")}</span></span>`;

const NOTES = [
  "# Weekly sync", "",
  `- hiring${grey(": headcount more than doubles next year, 60 to 124", 12)}`,
  `  - ${grey("Engineering grows from 26 to 49", 20)}`,
  `  - ${grey("Dana Okoro starts as VP of Sales on February 1", 31)}`,
  "- my own list",
  "  - typed by me", "",
  `## ${'<span data-ai-grey data-ts="0">Action items</span>'}`, "",
  `- ${grey("Rosa: sublet term sheet by January 13", 44)}`,
].join("\n");

async function openMeeting(page: Page, enriched_md = NOTES) {
  const id = "019f0000-0000-7000-8000-000000000061";
  const meeting = { id, title: "Hiring plan", started_at: 1_700_000_000_000, notes_md: "", transcript_json: "[]", labels: [], enriched_md };
  const replies: Record<string, unknown> = {
    "/api/session-token": { token: "fold-test" },
    "/api/settings": { general: { first_run_completed: true }, providers: [] },
    "/api/meetings/active": null,
    "/api/meetings/detected": null,
    "/api/meetings": { meetings: [meeting], total: 1 },
    [`/api/meetings/${id}`]: meeting,
  };
  await page.routeWebSocket(/\/ws(\/|\?|$)/, () => {});
  await page.route((url) => url.pathname.startsWith("/api/"), (route) => {
    const path = new URL(route.request().url()).pathname;
    return route.fulfill({ json: path in replies ? replies[path] : [] });
  });
  await page.goto(`/meeting/${id}/post`);
}

test("details start folded, open from the chevron, and the user's own sub-bullets stay in view", async ({ page }) => {
  await openMeeting(page);
  const detail = page.getByText("Engineering grows from 26 to 49");
  const toggle = page.getByRole("button", { name: /^2 details: hiring/ });
  await expect(page.getByText("headcount more than doubles")).toBeVisible();
  await expect(page.getByText("typed by me")).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  const folded = (await page.locator(".ProseMirror").boundingBox())!.height;

  await toggle.focus();
  await page.keyboard.press("Enter");
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await expect(toggle).toBeFocused();
  await expect(detail).toBeVisible();
  expect((await page.locator(".ProseMirror").boundingBox())!.height).toBeGreaterThan(folded + 30);

  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect((await page.locator(".ProseMirror").boundingBox())!.height).toBe(folded);
});

test("Expand all opens every headline and turns into Collapse all", async ({ page }) => {
  await openMeeting(page);
  await page.getByRole("button", { name: "Expand all" }).click();
  await expect(page.locator('.details-toggle[aria-expanded="true"]')).toHaveCount(2);
  await page.getByRole("button", { name: "Collapse all" }).click();
  await expect(page.locator('.details-toggle[aria-expanded="false"]')).toHaveCount(2);
});

test("a detail that holds the user's own words starts open", async ({ page }) => {
  await openMeeting(page, [
    `- ${grey("Budget approved in two parts", 5)}`,
    `  - ${grey("35 hires now", 9)}`,
    `  - burn limit${grey(": under $1.35M a month", 12)}`,
    `- ${grey("Office stays put", 15)}`,
    `  - ${grey("Sublet starts in March", 18)}`,
  ].join("\n"));
  await expect(page.getByText("burn limit")).toBeVisible();
  await expect(page.getByRole("button", { name: /Budget approved/ })).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByRole("button", { name: /Office stays put/ })).toHaveAttribute("aria-expanded", "false");
});

test("notes without nested bullets show no folding controls", async ({ page }) => {
  await openMeeting(page, `- ${grey("One flat fact", 5)}`);
  await expect(page.getByText("One flat fact")).toBeVisible();
  await expect(page.getByRole("button", { name: /Expand all|details?:/ })).toHaveCount(0);
});

test("two headlines with the same words fold on their own", async ({ page }) => {
  await openMeeting(page, [
    `- ${grey("Pricing", 5)}`, `  - ${grey("Pro moves to $18", 5)}`,
    `- ${grey("Pricing", 5)}`, `  - ${grey("Team stays at $15", 5)}`,
  ].join("\n"));
  const toggles = page.getByRole("button", { name: /^1 detail: Pricing/ });
  await toggles.first().focus();
  await page.keyboard.press("Enter");
  await expect(toggles.first()).toHaveAttribute("aria-expanded", "true");
  await expect(toggles.first()).toBeFocused();
  await expect(toggles.last()).toHaveAttribute("aria-expanded", "false");
});

test("notes with no AI text keep every sub-bullet in view", async ({ page }) => {
  await openMeeting(page, "- my own list\n  - typed by me");
  await expect(page.getByText("typed by me")).toBeVisible();
});
