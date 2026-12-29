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
import { textPdf } from './support/pdf';
import { startServer, type Server } from './support/server';

// The pdf.js viewer at /view/<doc>#page=N&search=Q shows
// the page with highlights from stored word boxes (born-digital and OCR'd
// pages), pinned pages become big buttons on the device page, and page
// notes show in the viewer. The fixture's page 4 is a scan (image only).
let server: Server;
let docId: number;
let deviceId: number;
const READER = { username: 'kim', password: 'reader password 1' };

/** Screenshots for manual review when MANUALHIVE_E2E_SCREENSHOTS names a directory. */
async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`) });
}

async function signIn(page: Page, who = ADMIN) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: who
	});
	expect(res.ok(), await res.text()).toBe(true);
}

/** The page is drawn by pdf.js (not just the server thumbnail). */
async function expectRendered(page: Page, n: number) {
	const pdfPage = page.getByTestId('pdf-page');
	await expect(pdfPage).toHaveAttribute('data-page', String(n));
	await expect(pdfPage).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('page-indicator')).toHaveText(`Page ${n} of 4`);
}

/** Every highlight lies inside the page, and they exist. */
async function expectHighlights(page: Page, word: RegExp) {
	const marks = page.getByTestId('highlight');
	await expect(marks.first()).toBeVisible();
	const pageBox = await page.getByTestId('pdf-page').boundingBox();
	const words: string[] = [];
	for (const m of await marks.all()) {
		const b = await m.boundingBox();
		expect(b && pageBox).toBeTruthy();
		expect(b!.x).toBeGreaterThanOrEqual(pageBox!.x - 1);
		expect(b!.y).toBeGreaterThanOrEqual(pageBox!.y - 1);
		expect(b!.x + b!.width).toBeLessThanOrEqual(pageBox!.x + pageBox!.width + 1);
		expect(b!.width).toBeGreaterThan(4);
		words.push((await m.getAttribute('data-word')) ?? '');
	}
	expect(
		words.some((w) => word.test(w)),
		`highlighted words: ${words.join(', ')}`
	).toBe(true);
}

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ docId, deviceId } = await addFixtureLibrary(request, server.url));
	// Page 4 is OCR'd: wait until its code is searchable.
	await expect
		.poll(
			async () => {
				const r = (await (
					await request.get(`${server.url}/api/search?q=F05&document=${docId}`)
				).json()) as { hits: { page: number }[] };
				return r.hits.map((h) => h.page);
			},
			{ timeout: 60_000 }
		)
		.toContain(4);
	const user = await request.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...READER, role: 'reader' }
	});
	expect(user.status(), await user.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test('search link opens page 2 with E24 highlighted; pin and note it', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=2&search=E24`);
	await expectRendered(page, 2);
	await expectHighlights(page, /^E24/);
	await expect(page.getByTestId('search-info')).toContainText('Search: E24');
	await expect(page.getByTestId('search-info')).toContainText('1 match on this page');
	await expect(page.getByTestId('highlight').first()).toBeInViewport({ ratio: 1 });
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'viewer-page2-E24');

	// Pin page 2 as "Error codes" (a toggle: pressed once pinned).
	await viewerPageTools(page);
	const pinToggle = page.getByRole('button', { name: 'Pin this page' });
	await expect(pinToggle).toHaveAttribute('aria-pressed', 'false');
	await pinToggle.click();
	await page.getByLabel('Button title').fill('Error codes');
	await page.getByRole('button', { name: 'Pin page' }).click();
	await expect(page.getByTestId('page-pin')).toHaveText(/Pinned as “Error codes”\s*·\s*Unpin/);
	await expect(page.getByTestId('page-pin')).toHaveAttribute('aria-pressed', 'true');

	// A note on page 2, shown as text (markup is not interpreted).
	await page.getByRole('button', { name: 'Add a note' }).click();
	await page.getByLabel('Note', { exact: true }).fill('Use <b>two</b> tablets.\nThen rinse.');
	await page.getByRole('button', { name: 'Save note' }).click();
	const note = page.getByTestId('note');
	await expect(note).toContainText('Use <b>two</b> tablets.');
	await expect(note.locator('b')).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	await viewerCloseSheet(page);

	// The pin is a big button on the device page that opens page 2.
	await page.goto(`${server.url}/device/${deviceId}`);
	const pin = page.getByTestId('device-pins').getByRole('link', { name: /Error codes/ });
	await expect(pin).toBeVisible();
	const box = await pin.boundingBox();
	expect(box!.height).toBeGreaterThanOrEqual(80);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'device-pins');
	await pin.click();
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=2$`));
	await expectRendered(page, 2);
	// The note appears inline on that page (after a full load too).
	await page.reload();
	await expectRendered(page, 2);
	await viewerPageTools(page);
	await expect(page.getByTestId('note')).toContainText('Then rinse.');
	await expect(page.getByTestId('highlight')).toHaveCount(0);
});

test('OCR’d scan page: highlight from OCR word boxes, a note, navigation', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=4&search=F05`);
	await expectRendered(page, 4);
	// tesseract may read F05 as FOS/F0S; the server matches it as the code.
	await expectHighlights(page, /^F[O0][S5]/i);
	await shot(page, 'viewer-ocr-F05');

	await viewerPageTools(page);
	await page.getByRole('button', { name: 'Add a note' }).click();
	await page.getByLabel('Note', { exact: true }).fill('Scanned service note: call the plumber.');
	await page.getByRole('button', { name: 'Save note' }).click();
	await expect(page.getByTestId('note')).toContainText('call the plumber');
	await viewerCloseSheet(page);

	// Keyboard: previous page, then zoom in.
	await page.getByTestId('pdf-page').click();
	await page.keyboard.press('ArrowLeft');
	await expectRendered(page, 3);
	await expect(page).toHaveURL(new RegExp(`#page=3&search=F05$`));
	await expect(page.getByTestId('search-info')).toContainText('no match on this page');
	await expect(page.getByTestId('note')).toHaveCount(0);
	// (Phones zoomed in on the F05 match: start from fit-width.)
	await page.getByRole('button', { name: /Fit to width/ }).click();
	await expect
		.poll(async () => (await page.getByTestId('pdf-page').boundingBox())!.width)
		.toBeLessThanOrEqual(page.viewportSize()!.width);
	const before = (await page.getByTestId('pdf-page').boundingBox())!.width;
	await page.getByRole('button', { name: 'Zoom in' }).click();
	await expect
		.poll(async () => (await page.getByTestId('pdf-page').boundingBox())!.width)
		.toBeGreaterThan(before * 1.2);
	await noHorizontalScroll(page);
	await page.getByRole('button', { name: /Fit to width/ }).click();

	// In-document search lists pages; a result opens its page with highlights.
	const find = await viewerFind(page);
	await expect(find).toHaveValue('F05');
	await find.fill('descale');
	const hit = page.locator('.hits button.hit').filter({ hasText: 'p. 2' });
	await expect(hit).toBeVisible();
	// Typing highlights the term on the page shown (page 3 has none).
	await expect(page).toHaveURL(new RegExp(`#page=3&search=descale$`));
	await expect(page.getByTestId('find-count')).toHaveText(/^\d+ pages?$/);
	await hit.click();
	await expectRendered(page, 2);
	await expectHighlights(page, /^Descale$/i);
	await expect(page).toHaveURL(new RegExp(`#page=2&search=descale$`));
	// "x of y" and the match buttons (at least 32px; 44px on touch screens).
	await viewerFind(page);
	await expect(page.getByTestId('find-count')).toHaveText(/^\d+ of \d+$/);
	const minSize = page.viewportSize()!.width < 900 ? 44 : 32;
	for (const name of ['Previous match', 'Next match']) {
		const box = (await page.getByRole('button', { name, exact: true }).boundingBox())!;
		expect(Math.min(box.width, box.height), name).toBeGreaterThanOrEqual(minSize);
	}
	// Clearing the field clears the highlights.
	await find.fill('');
	await expect(page).toHaveURL(new RegExp(`#page=2$`));
	await expect(page.getByTestId('highlight')).toHaveCount(0);
	// Enter jumps to the next page with a match.
	await page.getByRole('button', { name: 'Next page', exact: true }).click();
	await expectRendered(page, 3);
	await find.fill('descale');
	await find.press('Enter');
	await expect(page).toHaveURL(new RegExp(`#page=\\d+&search=descale$`));
	await expect(page.getByTestId('find-count')).toHaveText(/^\d+ of \d+$/);
	await expectHighlights(page, /^Descale$/i);

	// Table of contents.
	await viewerContents(page);
	await page.getByRole('button', { name: /Service note \(scanned\)/ }).click();
	await expectRendered(page, 4);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'viewer-sidebar');
});

test('a page past the end shows the last page and says so', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=99`);
	await expectRendered(page, 4);
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=4$`));
	await expect(page.getByTestId('page-clamped')).toHaveText(
		'There is no page 99: showing page 4, the last one.'
	);
	// Moving on clears the notice.
	await page.getByRole('button', { name: 'Previous page' }).click();
	await expectRendered(page, 3);
	await expect(page.getByTestId('page-clamped')).toHaveCount(0);
});

test('changing the address to a page past the end in the viewer says so', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=2`);
	await expectRendered(page, 2);
	await expect(page.getByTestId('page-clamped')).toHaveCount(0);
	// Edit the address while the viewer is open (a hashchange, no reload).
	await page.evaluate(() => (location.hash = '#page=99'));
	await expectRendered(page, 4);
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=4$`));
	await expect(page.getByTestId('page-clamped')).toHaveText(
		'There is no page 99: showing page 4, the last one.'
	);
	// A later in-range hash change clears it.
	await page.evaluate(() => (location.hash = '#page=1'));
	await expectRendered(page, 1);
	await expect(page.getByTestId('page-clamped')).toHaveCount(0);
});

test('phones open a match at fit-width with the whole line in view', async ({ page }) => {
	test.skip(page.viewportSize()!.width >= 900, 'the phone layout');
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=2&search=E24`);
	await expectRendered(page, 2);
	await expectHighlights(page, /^E24/);
	// No zooming in: the page fits the screen, nothing scrolls sideways.
	await expect(page.getByRole('button', { name: /^Zoom 100%/ })).toBeVisible();
	const scroller = page.getByRole('region', { name: 'Page view' });
	const fits = await scroller.evaluate(
		(el) => el.scrollWidth <= el.clientWidth && el.scrollLeft === 0
	);
	expect(fits).toBe(true);
	// The match is in view, inside the page box horizontally.
	const box = (await scroller.boundingBox())!;
	const hl = (await page.getByTestId('highlight').first().boundingBox())!;
	expect(hl.x).toBeGreaterThanOrEqual(box.x);
	expect(hl.x + hl.width).toBeLessThanOrEqual(box.x + box.width);
	await expect(page.getByTestId('highlight').first()).toBeInViewport({ ratio: 1 });
	// The app's own bars give the screen to the page; the back arrow leads out.
	await expect(page.getByRole('navigation', { name: 'Shortcuts' })).toBeHidden();
	await expect(page.getByRole('button', { name: 'Menu' })).toBeHidden();
	await expect(page.getByRole('link', { name: 'Back to Dishwasher' })).toBeVisible();
	const bar = (await page.locator('header.vbar').boundingBox())!;
	expect(bar.height).toBeLessThanOrEqual(60);
	await noHorizontalScroll(page);
	await shot(page, 'viewer-phone');

	// The page tools sheet: Escape closes it and focus goes back to its button.
	const opener = page.getByRole('button', { name: 'This page', exact: true });
	await expect(opener).toHaveAttribute('aria-expanded', 'false');
	await opener.click();
	await expect(page.getByRole('dialog')).toBeVisible();
	await expect(opener).toHaveAttribute('aria-expanded', 'true');
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'viewer-phone-sheet');
	await page.keyboard.press('Escape');
	await expect(page.getByRole('dialog')).toBeHidden();
	await expect(opener).toBeFocused();
	await expect(opener).toHaveAttribute('aria-expanded', 'false');
	// The same for the contents sheet.
	const contents = page.getByRole('button', { name: 'Contents', exact: true });
	await contents.click();
	await expect(page.getByRole('dialog')).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(page.getByRole('dialog')).toBeHidden();
	await expect(contents).toBeFocused();
	await expect(contents).toHaveAttribute('aria-expanded', 'false');
});

test('phones: a way back from a document without a device', async ({ page }) => {
	test.skip(page.viewportSize()!.width >= 900, 'the phone layout hides the app bars');
	await signIn(page);
	const up = await page.request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'loose-leaflet.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(['A loose leaflet nobody filed yet.'])
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const loose = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;

	// Opened directly (no app history): Back leads to the Inbox (editors).
	await page.goto(`${server.url}/view/${loose}#page=1`);
	await expect(page.getByRole('heading', { name: 'loose-leaflet', exact: true })).toBeVisible();
	const back = page.getByRole('link', { name: 'Back', exact: true });
	await expect(back).toBeVisible();
	await back.click();
	await expect(page).toHaveURL(`${server.url}/inbox`);
	// Reached from another page of the app: Back goes back in the history.
	await expect
		.poll(
			async () =>
				(
					(await (await page.request.get(`${server.url}/api/search?q=leaflet`)).json()) as {
						total: number;
					}
				).total,
			{ timeout: 60_000 }
		)
		.toBeGreaterThan(0);
	await page.goto(`${server.url}/search?q=leaflet`);
	await page.locator('a.hit').first().click();
	await expect(page.getByRole('heading', { name: 'loose-leaflet', exact: true })).toBeVisible();
	await page.getByRole('link', { name: 'Back', exact: true }).click();
	await expect(page).toHaveURL(`${server.url}/search?q=leaflet`);

	// A missing document still has the way back.
	await page.goto(`${server.url}/view/999999`);
	await expect(page.getByText('This document does not exist (any more).')).toBeVisible();
	await expect(page.getByRole('link', { name: 'Back', exact: true })).toBeVisible();
});

test('readers see pins and notes but cannot change them', async ({ page }) => {
	await signIn(page, READER);
	await page.goto(`${server.url}/view/${docId}#page=2`);
	await expectRendered(page, 2);
	await viewerPageTools(page);
	await expect(page.getByTestId('note').first()).toBeVisible();
	await expect(page.getByTestId('page-pin')).toContainText('Error codes');
	await expect(page.getByRole('button', { name: 'Pin this page' })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Add a note' })).toHaveCount(0);
	// Favorites are personal: a reader may favorite the document (in the
	// page tools sheet on phones).
	await page.getByRole('button', { name: 'Add to favorites' }).click();
	await expect(page.getByRole('button', { name: 'Add to favorites' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await viewerCloseSheet(page);
	await page.goto(`${server.url}/device/${deviceId}`);
	await expect(
		page.getByTestId('device-pins').getByRole('link', { name: /Error codes/ })
	).toBeVisible();
	await expect(page.getByRole('button', { name: 'Edit quick pages' })).toHaveCount(0);
});
