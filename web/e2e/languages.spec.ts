import { readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin, viewerContents } from './support/seed';
import { startServer, type Server } from './support/server';

// Household synonyms and "My language only" — real server, real
// extraction and language detection of a kettle manual with English pages
// 1–2 and German pages 3–4 (no request stubbing). The built-in synonym group
// descale ↔ entkalken makes "descale" find the German pages too.

let server: Server;
let kettle: number;

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(180_000);
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const langs = await request.put(`${server.url}/api/settings/languages`, {
		headers: CSRF,
		data: { languages: ['en', 'de'] }
	});
	expect(langs.status(), await langs.text()).toBe(200);
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'kettle-manual.pdf',
				mimeType: 'application/pdf',
				buffer: readFileSync(fixturePdf('kettle-manual.pdf'))
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	kettle = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Kettle', brand: 'Severin', model: 'WK200' }
	});
	expect(dev.status()).toBe(201);
	const device = ((await dev.json()) as { id: number }).id;
	await request.put(`${server.url}/api/devices/${device}/documents/${kettle}`, { headers: CSRF });
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${kettle}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	// Languages detected per page; every page indexed.
	const doc = (await (await request.get(`${server.url}/api/documents/${kettle}`)).json()) as {
		language_map: { lang: string; from: number; to: number }[];
	};
	expect(doc.language_map).toEqual([
		{ lang: 'en', from: 1, to: 2 },
		{ lang: 'de', from: 3, to: 4 }
	]);
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/search?q=descale`)).json()) as {
						total: number;
					}
				).total,
			{ timeout: 30_000 }
		)
		.toBe(2);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test.beforeEach(async ({ page }) => {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
	// Every test starts with all languages.
	const prefs = await page.request.put(`${server.url}/api/me/preferences`, {
		headers: CSRF,
		data: { language_only: null }
	});
	expect(prefs.ok()).toBe(true);
});

test('"descale" finds the German pages through the built-in synonyms, English first', async ({
	page
}) => {
	await page.goto(`${server.url}/search?q=descale`);
	const hits = page.locator('a.hit');
	await expect(hits).toHaveCount(2);
	await expect(hits.first()).toContainText('p.2');
	await expect(hits.first().locator('mark').first()).toHaveText(/^descal/i);
	await expect(hits.nth(1)).toContainText('p.4');
	await expect(hits.nth(1).locator('mark').first()).toHaveText(/^Entkalk/);
});

test('My language only = English: search shows English pages and a toggle for the others; the viewer hides German pages', async ({
	page
}) => {
	// Account → My language only → English.
	await page.goto(`${server.url}/account`);
	const select = page.getByLabel('My language only');
	await expect(select).toBeEnabled();
	await select.selectOption({ label: 'English' });
	await expect(page.getByText('Saved.')).toBeVisible();
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// Search: English pages only, plus "N hidden — show them".
	await page.goto(`${server.url}/search?q=descale`);
	const hits = page.locator('a.hit');
	await expect(hits).toHaveCount(1);
	await expect(hits.first()).toContainText('p.2');
	const hidden = page.getByTestId('search-hidden-languages');
	await expect(hidden).toContainText('1 more page in another language is hidden.');
	await noHorizontalScroll(page);
	await hidden.getByRole('button', { name: 'Show them' }).click();
	await expect(hits).toHaveCount(2);
	await expect(page.getByTestId('search-all-languages')).toBeVisible();
	await page.getByRole('button', { name: 'Only English' }).click();
	await expect(hits).toHaveCount(1);

	// Viewer: the page list holds pages 1–2 only; the map names both.
	await page.goto(`${server.url}/view/${kettle}#page=1`);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-page', '1');
	await viewerContents(page);
	await expect(page.getByTestId('language-map')).toHaveText('Languages: EN p. 1–2 · DE p. 3–4');
	const list = page.getByTestId('page-list');
	await expect(list.getByRole('button')).toHaveCount(2);
	await expect(list.getByRole('button', { name: 'Page 3' })).toHaveCount(0);
	const other = page.getByTestId('other-pages');
	await expect(other).toContainText('2 pages in other languages hidden.');
	await other.getByRole('button', { name: 'Show' }).click();
	await expect(list.getByRole('button')).toHaveCount(4);
	await expect(other.getByRole('button', { name: 'Hide pages in other languages' })).toBeVisible();
});

test('Manage › Synonyms: the built-in groups are listed and a new group can be added', async ({
	page
}) => {
	await page.goto(`${server.url}/manage/synonyms`);
	const groups = page.getByTestId('synonyms');
	await expect(groups.locator('li').first()).toContainText('entkalken');
	await expect(groups.locator('li').first()).toContainText('Built-in');
	await page.getByLabel('Words').fill('kettle, Wasserkocher');
	await page.getByRole('button', { name: 'Add group' }).click();
	await expect(groups.locator('li').last()).toContainText('Wasserkocher');
	// Codes cannot have synonyms: the server says why.
	await page.getByLabel('Words').fill('error, E24');
	await page.getByRole('button', { name: 'Add group' }).click();
	await expect(page.getByRole('alert')).toContainText('error code');
	await noHorizontalScroll(page);
	// Phones: rows scrolled under the fixed bars count as obscured.
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
	// The new group finds the German pages for "kettle".
	const res = await page.request.get(`${server.url}/api/search?q=kettle`);
	const body = (await res.json()) as { hits: { page: number }[] };
	expect(body.hits.map((h) => h.page).sort()).toEqual([1, 2, 3, 4]);
});
