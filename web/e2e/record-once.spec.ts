import { test, expect, type Page, type Route } from "@playwright/test";
import { mockApi } from "./fixtures/mock-api";

/** The browser keeps a history entry's state, so a request to record must be used up by the first page that acts on it. */

const ID = "019f0000-0000-7000-8000-000000000043";
const MEETING = {
  id: ID, title: "Fresh meeting", started_at: 1_700_000_000_000, ended_at: null, notes_md: "", enriched_md: null,
  transcript_json: "[]", starred: false, labels: [], created_at: "2026-08-30T00:00:00.000Z", updated_at: "2026-08-30T00:00:00.000Z",
};
const SETTINGS = { general: { first_run_completed: true, stt_provider: "local", stt_model: "large-v3" }, providers: [{ id: "p1", name: "Mock", base_url: "http://mock/v1", model: "m", is_active: true, created_at: 1 }], presets: [] };

async function mockServer(page: Page) {
  await mockApi(page, {
    "/api/settings": SETTINGS,
    "/api/audio/permission": { screen_recording: "granted", microphone: "granted" },
    "/api/license": { license: null },
    [`/api/meetings/${ID}`]: MEETING,
  });
  const posts: string[] = [];
  let recording = false;
  await page.route(/^[^?]*\/api\/meetings(\?.*)?$/, (r) => {
    if (r.request().method() === "GET") return r.fulfill({ json: { meetings: [MEETING], total: 1 } });
    posts.push("create");
    return r.fulfill({ json: MEETING });
  });
  await page.route(/\/api\/meetings\/active$/, (r) =>
    r.fulfill({ json: recording ? { id: ID, title: MEETING.title, started_at: MEETING.started_at, stt: "local" } : null }));
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/(start|stop)$/, (r) => {
    const action = r.request().url().split("/").pop()!;
    posts.push(action);
    recording = action === "start";
    return r.fulfill({ json: {} });
  });
  return posts;
}

for (const from of ["/meeting/new", "the New meeting button"]) {
  test(`${from} records once, through a reload and Back`, async ({ page }) => {
    const posts = await mockServer(page);
    await page.goto(from.startsWith("/") ? from : "/");
    if (!from.startsWith("/")) await page.getByRole("button", { name: /New meeting/ }).first().click();
    const pause = page.getByRole("button", { name: "Pause", exact: true });
    await expect(page).toHaveURL(new RegExp(`/meeting/${ID}$`));
    await expect(pause).toBeVisible();
    expect(posts).toEqual(["create", "start"]);

    await page.reload();
    await expect(pause).toBeVisible();
    await page.waitForTimeout(300);
    expect(posts).toEqual(["create", "start"]);
    await expect(page.getByRole("alert")).toHaveCount(0);

    await page.getByTestId("end-meeting").click();
    await expect(page).toHaveURL(/\/post$/);
    await page.goBack();
    await expect(page.getByRole("button", { name: "Start recording" })).toBeVisible();
    await page.waitForTimeout(300);
    expect(posts).toEqual(["create", "start", "stop"]);
  });
}

const ENHANCED = { enriched_md: "## Summary\n- Ship it", notes_file: "", too_short: false, kept_snapshots: false, llm_model: "m", template: "general" };

/** Answers an enhance. The row holds the result from then on, since the page can load it again right after. */
async function answerEnhance(page: Page, r: Route) {
  await page.route(new RegExp(`/api/meetings/${ID}$`), (get) =>
    get.request().method() === "GET" ? get.fulfill({ json: { ...MEETING, enriched_md: ENHANCED.enriched_md } }) : get.fallback());
  return r.fulfill({ json: ENHANCED });
}

test("End enhances once, through a reload", async ({ page }) => {
  const posts = await mockServer(page);
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/enhance$/, (r) => {
    posts.push("enhance");
    return answerEnhance(page, r);
  });
  await page.goto(`/meeting/${ID}`);
  await page.getByTestId("end-meeting").click();
  await expect(page).toHaveURL(/\/post$/);
  await expect(page.getByText("Ship it")).toBeVisible();
  expect(posts).toEqual(["enhance"]);

  await page.reload();
  await expect(page.getByTestId("meeting-post-route")).toBeVisible();
  await page.waitForTimeout(300);
  expect(posts).toEqual(["enhance"]);
});

// The server drops an enhance whose page went away.
test("a reload before End's enhance answers sends it again", async ({ page }) => {
  const posts = await mockServer(page);
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/enhance$/, (r) => {
    posts.push("enhance");
    return posts.length === 1 ? undefined : answerEnhance(page, r);
  });
  await page.goto(`/meeting/${ID}`);
  await page.getByTestId("end-meeting").click();
  await expect(page).toHaveURL(/\/post$/);
  await expect.poll(() => posts).toEqual(["enhance"]);

  await page.reload();
  await expect(page.getByText("Ship it")).toBeVisible();
  expect(posts).toEqual(["enhance", "enhance"]);
});

test("End stops the recording and stays on the meeting when the notes do not save", async ({ page }) => {
  const posts = await mockServer(page);
  await page.route(new RegExp(`/api/meetings/${ID}$`), (r) =>
    r.request().method() === "PATCH" ? r.fulfill({ status: 500, json: { error: "disk full" } }) : r.fallback());
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/enhance$/, (r) => {
    posts.push("enhance");
    return answerEnhance(page, r);
  });
  await page.goto(`/meeting/${ID}`);
  await page.getByRole("button", { name: "Start recording" }).click();
  await expect(page.getByRole("button", { name: "Pause", exact: true })).toBeVisible();
  await page.locator("[data-testid='yogurt-editor'] .ProseMirror").first().click();
  await page.keyboard.type("last line");
  await page.getByTestId("end-meeting").click();
  await expect(page.getByText("Your notes did not save. Try End meeting again.")).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`/meeting/${ID}$`));
  expect(posts).toEqual(["start", "stop"]);
});

test("a Re-enhance uses up End's request when End's own enhance failed", async ({ page }) => {
  const posts = await mockServer(page);
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/enhance$/, (r) => {
    posts.push("enhance");
    return posts.length === 1 ? r.fulfill({ status: 502, json: { error: "no model" } }) : answerEnhance(page, r);
  });
  await page.goto(`/meeting/${ID}`);
  await page.getByTestId("end-meeting").click();
  await expect(page).toHaveURL(/\/post$/);
  await expect(page.getByRole("alert")).toBeVisible();
  await page.getByTestId("re-enhance-button").click();
  await expect(page.getByText("Ship it")).toBeVisible();

  await page.reload();
  await expect(page.getByTestId("meeting-post-route")).toBeVisible();
  await page.waitForTimeout(300);
  expect(posts).toEqual(["enhance", "enhance"]);
});

test("Re-enhance stops when the notes do not save", async ({ page }) => {
  const posts = await mockServer(page);
  await page.route(new RegExp(`/api/meetings/${ID}$`), (r) =>
    r.request().method() === "PATCH" ? r.fulfill({ status: 500, json: { error: "disk full" } }) : r.fallback());
  await page.route(/\/api\/meetings\/[0-9a-f-]+\/enhance$/, (r) => {
    posts.push("enhance");
    return answerEnhance(page, r);
  });
  await page.goto(`/meeting/${ID}/post`);
  await page.locator("[data-testid='yogurt-editor'] .ProseMirror").first().click();
  await page.keyboard.type("last line");
  await page.getByTestId("re-enhance-button").click();
  await expect(page.getByText("Your notes did not save. Try Re-enhance again.")).toBeVisible();
  expect(posts).toEqual([]);
});
