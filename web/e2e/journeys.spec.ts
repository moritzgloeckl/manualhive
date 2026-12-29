import { readFileSync } from 'node:fs';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { FIXTURES, fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin, viewerFind } from './support/seed';
import { startServer, type Server } from './support/server';
import { Stopwatch } from './support/timing';

// journeys driven through the real UI against the real built
// server, with the fixture PDFs going through extraction and OCR as in
// production (no request stubbing). Each journey's time is measured and
// recorded (results/journeys.md), not asserted: it depends on the machine.

/** The page is drawn by pdf.js and is page `n` of `count`. */
async function expectViewerAt(page: Page, n: number, count: number) {
	const pdfPage = page.getByTestId('pdf-page');
	await expect(pdfPage).toHaveAttribute('data-page', String(n));
	await expect(pdfPage).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('page-indicator')).toHaveText(`Page ${n} of ${count}`);
}

/** Highlighted words on the current page: at least one, and all match `word`. */
async function expectOnlyHighlighted(page: Page, word: RegExp) {
	const marks = page.getByTestId('highlight');
	await expect(marks.first()).toBeVisible();
	const words = await marks.evaluateAll((els) => els.map((e) => e.getAttribute('data-word') ?? ''));
	expect(words.length).toBeGreaterThan(0);
	for (const w of words) expect(w, `highlighted words: ${words.join(', ')}`).toMatch(word);
	return words;
}

test.describe('journey 1: first run', () => {
	let server: Server;

	test.beforeAll(async () => {
		server = await startServer();
	});

	test.afterAll(async () => {
		await server?.stop();
	});

	test('first run → import 3 PDFs → accept suggestions → search "descale" → right page', async ({
		page
	}, info) => {
		test.setTimeout(240_000);
		const clock = new Stopwatch('1 first run', info);

		// Create the admin in the setup wizard.
		await page.goto(server.url + '/');
		await expect(page).toHaveURL(/\/setup$/);
		await page.getByLabel('Username').fill(ADMIN.username);
		await page.getByLabel('Password', { exact: true }).fill(ADMIN.password);
		await page.getByLabel('Repeat password').fill(ADMIN.password);
		await page.getByRole('button', { name: 'Next' }).click();
		await page.getByRole('button', { name: 'Finish setup' }).click();
		await expect(page.getByRole('heading', { name: 'No manuals yet' })).toBeVisible();
		clock.lap('setup');

		// Import the three manuals (file picker: works on phones too).
		await page.getByRole('link', { name: 'Import manuals' }).click();
		await expect(page.getByRole('heading', { name: 'Import manuals', level: 1 })).toBeVisible();
		await page.getByTestId('file-input').setInputFiles(FIXTURES.map((f) => fixturePdf(f)));
		const uploads = page.getByTestId('upload');
		await expect(uploads).toHaveCount(3);
		const pages = {
			'dishwasher-manual.pdf': 4,
			'washing-machine-manual.pdf': 3,
			'coffee-machine-manual.pdf': 2
		};
		for (const name of FIXTURES) {
			const item = uploads.filter({ hasText: name });
			await expect(item).toHaveAttribute('data-state', 'done', { timeout: 120_000 });
			await expect(item.getByTestId('upload-status')).toHaveText(`Ready: ${pages[name]} pages`);
		}
		await expect(page.getByText('3 documents are waiting in the Inbox.')).toBeVisible();
		clock.lap('import and processing');

		// The Inbox suggests brand and model for each; accept them all.
		await page.getByRole('link', { name: 'Sort them in the Inbox' }).click();
		await expect(page.getByTestId('inbox-total')).toHaveText('3 documents');
		const expected: Record<string, string[]> = {
			'dishwasher-manual.pdf': ['Bosch', 'SMV4HCX48E'],
			'washing-machine-manual.pdf': ['Miele', 'WWD320'],
			'coffee-machine-manual.pdf': ["De'Longhi", 'ECAM22110']
		};
		for (const [name, values] of Object.entries(expected)) {
			const item = page.getByTestId('inbox-item').filter({ hasText: name });
			for (const v of values) {
				await expect(item.getByTestId('suggestion').filter({ hasText: v })).toHaveCount(1);
			}
		}
		await noHorizontalScroll(page);
		for (let left = 3; left > 0; left--) {
			const item = page.getByTestId('inbox-item').first();
			await item.getByRole('button', { name: 'Create device and add' }).click();
			await expect(page.getByTestId('inbox-done')).toContainText('Added “');
			await expect(page.getByTestId('inbox-item')).toHaveCount(left - 1);
		}
		clock.lap('accept suggestions');

		// Search "descale" from the home screen; the hit names the device and page.
		await page.goto(server.url + '/');
		const box = page.getByRole('searchbox', { name: 'Search all manuals' });
		await box.pressSequentially('descale', { delay: 30 });
		const hits = page.locator('a.hit');
		await expect(hits).toHaveCount(1);
		const hit = hits.first();
		await expect(hit).toContainText('Bosch');
		await expect(hit).toContainText('p.2');
		await expect(hit.locator('mark')).toHaveText(/^descale$/i);
		await noHorizontalScroll(page);
		await hit.click();

		// The right page: page 2 of the dishwasher manual, the word highlighted.
		await expect(page).toHaveURL(/\/view\/\d+#page=2&search=descale$/);
		await expect(
			page.getByTestId('viewer').getByRole('heading', { name: /Bosch SMV4HCX48E|Dishwasher/ })
		).toBeVisible();
		await expectViewerAt(page, 2, 4);
		await expectOnlyHighlighted(page, /^descale$/i);
		clock.lap('search and open page');
		clock.done();
	});
});

test.describe('journey 2: the blinking appliance', () => {
	let server: Server;
	let dishwasherDoc: number;
	let code: string;

	/** Uploads a fixture, waits until processed, accepts the Inbox suggestion. */
	async function importAndAccept(request: APIRequestContext, name: (typeof FIXTURES)[number]) {
		const up = await request.post(`${server.url}/api/documents`, {
			headers: CSRF,
			multipart: {
				file: { name, mimeType: 'application/pdf', buffer: readFileSync(fixturePdf(name)) }
			}
		});
		expect(up.status(), await up.text()).toBe(201);
		const doc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
		await expect
			.poll(
				async () =>
					(
						(await (await request.get(`${server.url}/api/documents/${doc}/status`)).json()) as {
							status: string;
						}
					).status,
				{ timeout: 120_000 }
			)
			.toBe('ready');
		const acc = await request.post(`${server.url}/api/inbox/${doc}/accept`, {
			headers: CSRF,
			data: {}
		});
		expect(acc.ok(), await acc.text()).toBe(true);
		const device = ((await acc.json()) as { device: { id: number } }).device.id;
		return { doc, device };
	}

	test.beforeAll(async ({ playwright }) => {
		test.setTimeout(240_000);
		server = await startServer();
		const request = await playwright.request.newContext();
		await setupAdmin(request, server.url);
		const dish = await importAndAccept(request, 'dishwasher-manual.pdf');
		await importAndAccept(request, 'washing-machine-manual.pdf');
		await importAndAccept(request, 'coffee-machine-manual.pdf');
		dishwasherDoc = dish.doc;
		// The error-code page is pinned on the dishwasher, and a sticker on
		// its door opens that pin.
		const pin = await request.post(`${server.url}/api/devices/${dish.device}/pins`, {
			headers: CSRF,
			data: { document_id: dish.doc, page_no: 3, title: 'Error codes' }
		});
		expect(pin.status(), await pin.text()).toBe(201);
		const pinId = ((await pin.json()) as { id: number }).id;
		const label = await request.post(`${server.url}/api/labels`, {
			headers: CSRF,
			data: { pin_id: pinId, caption: 'Dishwasher' }
		});
		expect(label.status(), await label.text()).toBe(201);
		code = ((await label.json()) as { id: string }).id;
		// Indexing (incl. the OCR'd pages) has caught up.
		await expect
			.poll(
				async () => {
					const r = (await (await request.get(`${server.url}/api/search?q=E2`)).json()) as {
						hits: { document: { id: number }; page: number }[];
						indexing: boolean;
					};
					return !r.indexing && r.hits.some((h) => h.document.id === dish.doc && h.page === 3);
				},
				{ timeout: 60_000 }
			)
			.toBe(true);
		await request.dispose();
	});

	test.afterAll(async () => {
		await server?.stop();
	});

	test.beforeEach(async ({ page }) => {
		// The household phone is already signed in.
		const res = await page.request.post(`${server.url}/api/auth/login`, {
			headers: CSRF,
			data: ADMIN
		});
		expect(res.ok(), await res.text()).toBe(true);
	});

	test('scan the sticker → pinned error-code page → E2 highlighted', async ({ page }, info) => {
		const clock = new Stopwatch('2a sticker to E2', info);
		await page.goto(`${server.url}/go/${code}`);
		await expect(page).toHaveURL(`${server.url}/view/${dishwasherDoc}#page=3`);
		await expectViewerAt(page, 3, 4);
		await expect(page.getByTestId('page-pin')).toContainText('Error codes');
		clock.lap('scan to pinned page');

		// "pinned page opens with E2 highlighted": the sticker names
		// the device, not the code the appliance blinks, so the user types the
		// code into Find on the pinned page; that highlight is what we check.
		const find = await viewerFind(page);
		await find.fill('E2');
		// Only the error table has E2 (not E24 on page 2).
		const results = page.locator('.hits button.hit');
		await expect(results).toHaveCount(1);
		await expect(results.first()).toContainText('p. 3');
		await results.first().click();
		await expect(page).toHaveURL(`${server.url}/view/${dishwasherDoc}#page=3&search=E2`);
		await expectViewerAt(page, 3, 4);
		// E2 is highlighted; E24, E20 and E15 on the same page are not.
		const words = await expectOnlyHighlighted(page, /^E2$/);
		expect(words).toHaveLength(1);
		await noHorizontalScroll(page);
		clock.lap('find E2');
		clock.done();
	});

	test('home → type E2 → the dishwasher’s page', async ({ page }, info) => {
		const clock = new Stopwatch('2b home search E2', info);
		await page.goto(server.url + '/');
		const box = page.getByRole('searchbox', { name: 'Search all manuals' });
		await box.pressSequentially('E2', { delay: 30 });
		const hits = page.locator('a.hit');
		// Both appliances with an E2: the dishwasher's error table and the
		// washing machine's fault list; E24/E20 alone do not match.
		await expect(hits).toHaveCount(2);
		await expect(hits.filter({ hasText: 'Miele' })).toContainText('p.3');
		const dish = hits.filter({ hasText: 'Bosch' });
		await expect(dish).toContainText('p.3');
		await expect(dish.locator('mark')).toHaveText(['E2']);
		await noHorizontalScroll(page);
		await dish.click();
		await expect(page).toHaveURL(`${server.url}/view/${dishwasherDoc}#page=3&search=E2`);
		await expectViewerAt(page, 3, 4);
		const words = await expectOnlyHighlighted(page, /^E2$/);
		expect(words).toHaveLength(1);
		clock.lap('search to highlighted page');
		clock.done();
	});
});
