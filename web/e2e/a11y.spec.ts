import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import {
	ADMIN,
	addFixtureLibrary,
	CSRF,
	noHorizontalScroll,
	setupAdmin,
	viewerCloseSheet,
	viewerContents,
	viewerFind,
	viewerPageTools
} from './support/seed';
import { startServer, type Server } from './support/server';

// No serious/critical axe violations on home and search
// results (plus login, browse and device pages).
let server: Server;
let docId: number;
let deviceId: number;

/** Screenshots for manual review when MANUALHIVE_E2E_SCREENSHOTS names a directory. */
async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	// (Not full-page on phones: the viewer scrolls inside its own box there.)
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`), fullPage: width >= 900 });
}

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ docId, deviceId } = await addFixtureLibrary(request, server.url));
	// Give the home screen content: a favorite and a house essential.
	const fav = await request.post(`${server.url}/api/favorites`, {
		headers: CSRF,
		data: { device_id: deviceId }
	});
	expect(fav.ok()).toBe(true);
	const ess = await request.post(`${server.url}/api/house-essentials`, {
		headers: CSRF,
		data: { title: 'Water shut-off', body: 'Blue valve under the **kitchen** sink.' }
	});
	expect(ess.ok()).toBe(true);
	// A pinned page and a page note, for the viewer and device page.
	const pin = await request.post(`${server.url}/api/devices/${deviceId}/pins`, {
		headers: CSRF,
		data: { document_id: docId, page_no: 2, title: 'Error codes' }
	});
	expect(pin.status(), await pin.text()).toBe(201);
	const note = await request.post(`${server.url}/api/documents/${docId}/notes`, {
		headers: CSRF,
		data: { page_no: 2, body: 'Use two tablets.' }
	});
	expect(note.status(), await note.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test('home, search results, browse and device page are accessible', async ({ page }) => {
	await page.goto(server.url + '/');
	await expect(page).toHaveURL(/\/login$/);
	await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible();
	await expect(page).toHaveTitle(/Manual Hive/);
	expect(await seriousViolations(page)).toEqual([]);

	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();

	// Home with essentials and favorites.
	await expect(page.getByRole('heading', { name: 'House essentials' })).toBeVisible();
	await expect(page.getByRole('link', { name: /^Dishwasher/ })).toBeVisible();
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// Search results.
	await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('descale');
	await expect(page.locator('a.hit').first()).toContainText('p.2');
	expect(await seriousViolations(page)).toEqual([]);

	// No results state.
	await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('zzqxv');
	await expect(page.getByText('No pages match "zzqxv".').first()).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);

	// Browse → device page.
	await page.getByRole('link', { name: 'Browse', exact: true }).click();
	await expect(page.getByRole('heading', { name: 'Browse', level: 1 })).toBeVisible();
	await expect(page.getByRole('link', { name: /Dishwasher/ })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await page.getByRole('link', { name: /Dishwasher/ }).click();
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
	await expect(page).toHaveTitle('Dishwasher · Manual Hive');
	await expect(page.getByRole('button', { name: 'Favorite', pressed: true })).toBeVisible();
	await expect(page.getByRole('link', { name: /^Dishwasher – Document/ })).toBeVisible();
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
});

// Dark mode (prefers-color-scheme: dark) has its own colours: check the
// main screens there too, with honey highlights (current TOC entry, current
// find result, pin chip, notes) on screen.
test.describe('dark mode', () => {
	test.use({ colorScheme: 'dark' });

	test('home, search results, device page and viewer are accessible', async ({ page }) => {
		await page.goto(server.url + '/login');
		// Wait for the SPA to render the login screen (and set <title>).
		await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible();
		await expect(page).toHaveTitle(/Manual Hive/);
		expect(await seriousViolations(page)).toEqual([]);
		await page.getByLabel('Username').fill(ADMIN.username);
		await page.getByLabel('Password').fill(ADMIN.password);
		await page.getByRole('button', { name: 'Sign in' }).click();

		await expect(page.getByRole('heading', { name: 'House essentials' })).toBeVisible();
		expect(await seriousViolations(page)).toEqual([]);
		await shot(page, 'dark-home');

		await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('descale');
		await expect(page.locator('a.hit').first()).toContainText('p.2');
		await expect(page.locator('a.hit mark').first()).toBeVisible();
		expect(await seriousViolations(page)).toEqual([]);
		await shot(page, 'dark-search');

		await page.goto(`${server.url}/device/${deviceId}`);
		await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
		await expect(
			page.getByTestId('device-pins').getByRole('link', { name: /Error codes/ })
		).toBeVisible();
		expect(await seriousViolations(page)).toEqual([]);
		await shot(page, 'dark-device');

		await page.goto(`${server.url}/view/${docId}#page=2&search=descale`);
		await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
		await expect(page.getByTestId('highlight').first()).toBeVisible();
		// Find: the current page's result is marked.
		await viewerFind(page);
		await expect(page.locator('.hits [aria-current="page"]')).toBeVisible();
		expect(await seriousViolations(page)).toEqual([]);
		await shot(page, 'dark-viewer');
		// This page: the pin and the note.
		await viewerPageTools(page);
		await expect(page.getByTestId('page-pin')).toContainText('Error codes');
		await expect(page.getByTestId('note')).toContainText('two tablets');
		expect(await seriousViolations(page)).toEqual([]);
		await viewerCloseSheet(page);
		// Contents and pages: the current entry and thumbnail are marked.
		await viewerContents(page);
		await expect(page.locator('.toc [aria-current="page"]').first()).toBeVisible();
		await expect(page.locator('.thumbs [aria-current="page"]')).toBeVisible();
		expect(await seriousViolations(page)).toEqual([]);
		await shot(page, 'dark-viewer-contents');
	});
});

test('tap targets are at least 44px on touch screens', async ({ page, isMobile }) => {
	// Desktop (mouse) controls are 38px high by design; touch screens get 44px.
	test.skip(!isMobile, 'touch screens only');
	await page.goto(server.url + '/login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('heading', { name: 'Favorites' })).toBeVisible();
	await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('descale');
	await expect(page.locator('a.hit').first()).toBeVisible();
	const small = await page.evaluate(() =>
		Array.from(
			document.querySelectorAll<HTMLElement>(
				'main a, main button, main input, header a, header button'
			)
		)
			.filter((el) => el.offsetParent !== null && !el.classList.contains('skip'))
			.map((el) => ({ el: el.outerHTML.slice(0, 80), r: el.getBoundingClientRect() }))
			.filter(({ r }) => r.height < 44 || r.width < 44)
			.map(({ el, r }) => `${Math.round(r.width)}x${Math.round(r.height)} ${el}`)
	);
	expect(small).toEqual([]);
});
