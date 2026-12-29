import type { Page } from "@playwright/test";

export async function mockApi(page: Page, responses: Record<string, unknown>) {
  const table: Record<string, unknown> = {
    "/api/session-token": { token: "e2e-token" },
    "/api/meetings/active": null,
    "/api/meetings/detected": null,
    ...responses,
  };
  await page.routeWebSocket(/\/ws(\/|\?|$)/, () => {});
  await page.route((url) => url.pathname.startsWith("/api/"), (route) => {
    const path = new URL(route.request().url()).pathname;
    return route.fulfill({ json: path in table ? table[path] : [] });
  });
}
