import { cpSync, existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { expect, test } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { addFixtureLibrary, CSRF, DEVICE, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer } from './support/server';

// Open-anywhere export: export through the API,
// stop the server, copy the export elsewhere (as to a USB stick), open
// index.html from file:// and find the E24 page and the device's PDF.
let exportDir: string;

test.beforeAll(async ({ playwright }) => {
	const server = await startServer();
	try {
		const request = await playwright.request.newContext();
		await setupAdmin(request, server.url);
		await addFixtureLibrary(request, server.url);
		const start = await request.post(`${server.url}/api/export`, { headers: CSRF });
		expect(start.status(), await start.text()).toBe(202);
		await expect
			.poll(
				async () => {
					const s = (await (await request.get(`${server.url}/api/export`)).json()) as {
						running: boolean;
						last_success_at: number | null;
						last_error: string | null;
					};
					if (s.last_error) throw new Error(`export failed: ${s.last_error}`);
					return !s.running && s.last_success_at !== null;
				},
				{ timeout: 30_000 }
			)
			.toBe(true);
		await request.dispose();
		exportDir = mkdtempSync(path.join(tmpdir(), 'manualhive-export-'));
		cpSync(path.join(server.dataDir, 'export'), exportDir, { recursive: true });
	} finally {
		// The rest runs with the server gone (and its data directory deleted).
		await server.stop();
	}
	await expect(fetch(server.url + '/api/health')).rejects.toThrow();
});

test.afterAll(() => {
	if (exportDir) rmSync(exportDir, { recursive: true, force: true });
});

test('file:// export: search E24 and reach the device PDF without a server', async ({ page }) => {
	await page.goto(pathToFileURL(path.join(exportDir, 'index.html')).href);
	await expect(page.getByRole('heading', { name: 'Manual Hive', level: 1 })).toBeVisible();
	await expect(page.getByRole('link', { name: DEVICE.name, exact: true })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('E24');
	const results = page.locator('#results li.result');
	await expect(results.first()).toBeVisible();
	await expect(page.getByRole('status')).toContainText(/\d+ pages?/);
	const hit = results.filter({ hasText: 'p. 2' }).first();
	await expect(hit.locator('mark').first()).toHaveText('E24');
	const pageLink = hit.getByRole('link', { name: /p\. 2$/ });
	await expect(pageLink).toHaveAttribute('href', /^files\/[^/]+\.pdf#page=2$/);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The result names the device; its page lists the PDF.
	await hit.getByRole('link', { name: DEVICE.name, exact: true }).click();
	await expect(page).toHaveURL(/\/devices\/device-\d+\.html$/);
	await expect(page.getByRole('heading', { name: DEVICE.name, level: 1 })).toBeVisible();
	await expect(page.getByText(`${DEVICE.brand} ${DEVICE.model}`).first()).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	const pdfLink = page.locator('ul.docs a[href$=".pdf"]').first();
	await expect(pdfLink).toBeVisible();
	const href = await pdfLink.evaluate((a) => (a as HTMLAnchorElement).href);
	expect(href.startsWith('file://')).toBe(true);
	const file = fileURLToPath(href);
	expect(file.startsWith(exportDir)).toBe(true);
	expect(existsSync(file), `${file} exists`).toBe(true);

	// Back to the index from the device page.
	await page.getByRole('link', { name: /All devices and search/ }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
});
