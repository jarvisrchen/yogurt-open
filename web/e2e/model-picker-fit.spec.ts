import { test, expect } from "@playwright/test";
import { mockApi } from "./fixtures/mock-api";

const model = (name: string, size_mb: number, extra: Record<string, unknown> = {}) => ({
  name, size_mb, downloaded: true, downloading: false, intel_supported: true, runs_here: true,
  managed_by_homebrew: false, ...extra,
});
const MODELS = [
  model("parakeet-ultra", 670),
  model("parakeet-v3", 670),
  model("small.en", 487),
  model("tiny.en", 75, { managed_by_homebrew: true }),
  model("large-v3", 3100, { retired: true, runs_here: false }),
  model("medium.en", 1530, { downloaded: false, downloading: true }),
];

for (const colorScheme of ["light", "dark"] as const) {
  test(`local model rows stay inside the Local card (${colorScheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme, reducedMotion: "reduce" });
    await page.setViewportSize({ width: 1000, height: 1000 });
    await mockApi(page, {
      "/api/settings": { general: { first_run_completed: true },
        providers: [], presets: [] },
      "/api/stt/models": MODELS,
      "/api/meetings": { meetings: [], total: 0 },
    });
    await page.goto("/settings/transcription");
    const trash = page.getByLabel("Delete parakeet-ultra");
    await expect(trash).toBeVisible();

    const picker = page.locator("div.flex.flex-wrap", { has: trash }).last();
    for (const confirming of [false, true]) {
      if (confirming) await trash.click();
      const overflow = await picker.evaluate((el) => {
        const card = el.parentElement!;
        const edge = card.getBoundingClientRect().right - parseFloat(getComputedStyle(card).paddingRight);
        return [...el.querySelectorAll("*")]
          .filter((c) => c.getBoundingClientRect().right > edge + 0.5)
          .map((c) => c.getAttribute("aria-label") ?? c.textContent);
      });
      expect(overflow).toEqual([]);
    }
    const badge = picker.getByText("Recommended", { exact: true });
    const confirm = page.getByLabel("Confirm delete parakeet-ultra");
    const [b, c] = [await badge.boundingBox(), await confirm.boundingBox()];
    expect(Math.abs(b!.y + b!.height / 2 - (c!.y + c!.height / 2))).toBeLessThan(2);
  });
}
