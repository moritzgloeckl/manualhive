import AxeBuilder from '@axe-core/playwright';
import { expect, type Page } from '@playwright/test';

/**
 * Waits until the SPA has rendered a screen: the app shell's <main>, a page
 * heading inside it and the route's <title> (set by svelte:head after
 * hydration). Running axe before that reports violations of the empty
 * shell (e.g. `document-title`), not of the screen under test.
 */
export async function waitForScreen(page: Page): Promise<void> {
	await expect(page.locator('main#main h1').first()).toBeVisible();
	await expect(page).toHaveTitle(/Manual Hive/);
	// Let pending style/layout work settle before measuring contrast.
	await page.evaluate(
		() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
	);
}

/**
 * WCAG A/AA violations with impact serious or critical, as `id: target` strings.
 *
 * Scans with the page scrolled to the top and restores the scroll afterwards.
 * Scrolled down, a control can sit a few pixels below the sticky top bar, which
 * axe reports as a too-small target; whether that happens depends only on font
 * metrics (it did with CI's fonts on the phone layout, not locally), not on the
 * screen under test.
 */
export async function seriousViolations(page: Page): Promise<string[]> {
	await waitForScreen(page);
	const y = await page.evaluate(() => window.scrollY);
	await page.evaluate(() => window.scrollTo(0, 0));
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'])
		.analyze();
	await page.evaluate((top) => window.scrollTo(0, top), y);
	return result.violations
		.filter((v) => v.impact === 'serious' || v.impact === 'critical')
		.flatMap((v) =>
			v.nodes.map((n) => `${v.id}: ${n.target.join(' ')} — ${n.failureSummary ?? ''}`)
		);
}
