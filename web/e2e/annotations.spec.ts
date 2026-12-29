import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin, viewerCloseSheet } from './support/seed';
import { textPdf } from './support/pdf';
import { startServer, type Server } from './support/server';

// Highlights and sticky notes in the viewer, at 390 px and 1440 px
// against a real server. An editor highlights words (through the page text
// field, the keyboard path, and through a selection on the page itself),
// reloads and still sees them; adds, edits and deletes a sticky note; a
// reader sees the household's marks but cannot change them; the device page
// lists them with a link back to the page.
test.describe.configure({ mode: 'serial' });

let server: Server;
let docId: number;
let deviceId: number;
const READER = { username: 'annreader', password: 'reader password 9' };

async function signIn(page: Page, who: { username: string; password: string }) {
	await page.context().clearCookies();
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: who
	});
	expect(res.ok(), await res.text()).toBe(true);
}

/** The viewer at page 1, drawn by pdf.js. */
async function openViewer(page: Page) {
	await page.goto(`${server.url}/view/${docId}#page=1`);
	const pdfPage = page.getByTestId('pdf-page');
	await expect(pdfPage).toHaveAttribute('data-rendered', 'true');
}

/** The list of the page's marks (in a sheet on phones). */
async function marksList(page: Page) {
	const toggle = page.getByRole('button', { name: 'This page', exact: true });
	if (await toggle.isVisible()) await toggle.click();
	const list = page.getByTestId('annotations');
	await expect(list).toBeVisible();
	return list;
}

/** Deletes every mark through the API so each test starts empty. */
async function clearMarks(page: Page) {
	const res = await page.request.get(`${server.url}/api/documents/${docId}/annotations?page=1`);
	expect(res.ok(), await res.text()).toBe(true);
	const list = (await res.json()) as { annotations: { id: number }[] };
	for (const a of list.annotations) {
		const del = await page.request.delete(`${server.url}/api/annotations/${a.id}`, {
			headers: CSRF
		});
		expect(del.status()).toBe(204);
	}
}

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const pdf = textPdf(
		[
			'Kettle care',
			'Descale the kettle every month with citric acid.',
			'Never fill above the maximum mark.'
		],
		'Kettle care'
	);
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name: 'kettle-care.pdf', mimeType: 'application/pdf', buffer: pdf } }
	});
	expect(up.status(), await up.text()).toBe(201);
	docId = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Kettle' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	deviceId = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${deviceId}/documents/${docId}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${docId}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 60_000 }
		)
		.toBe('ready');
	const reader = await request.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...READER, role: 'reader' }
	});
	expect(reader.status(), await reader.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test('a highlight made from the page text is still there after a reload', async ({ page }) => {
	await signIn(page, ADMIN);
	await clearMarks(page);
	await openViewer(page);
	await (await marksList(page)).getByTestId('start-highlight').click();
	const bar = page.getByTestId('annotate-bar');
	await expect(bar).toBeVisible();
	await expect(bar.getByRole('heading', { name: 'Highlight text' })).toBeFocused();

	// The keyboard path: select words in the page text field (whole words,
	// with their punctuation, are highlighted).
	const field = bar.getByTestId('select-text');
	await expect(field).toBeVisible();
	const text = await field.inputValue();
	const start = text.indexOf('citric acid');
	expect(start).toBeGreaterThan(0);
	await field.evaluate(
		(el: HTMLTextAreaElement, [a, b]) => {
			el.focus();
			el.setSelectionRange(a, b);
			el.dispatchEvent(new Event('select'));
		},
		[start, start + 'citric acid'.length]
	);
	await expect(bar.getByTestId('selected-quote')).toHaveText('Selected: “citric acid.”');
	await expect(page.getByTestId('selection-preview').first()).toBeVisible();
	await bar.getByTestId('annotation-body').fill('Lemon juice works too.');
	expect(await seriousViolations(page)).toEqual([]);
	await bar.getByTestId('save-annotation').click();
	await expect(bar).toBeHidden();

	const marks = page.getByTestId('annotation-highlight');
	await expect(marks.first()).toBeVisible();
	await noHorizontalScroll(page);

	// Every highlight box lies on the page.
	const check = async () => {
		const pageBox = await page.getByTestId('pdf-page').boundingBox();
		for (const m of await page.getByTestId('annotation-highlight').all()) {
			const b = await m.boundingBox();
			expect(b && pageBox).toBeTruthy();
			expect(b!.x).toBeGreaterThanOrEqual(pageBox!.x - 1);
			expect(b!.x + b!.width).toBeLessThanOrEqual(pageBox!.x + pageBox!.width + 1);
			expect(b!.width).toBeGreaterThan(4);
		}
	};
	await check();

	await page.reload();
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('annotation-highlight').first()).toBeVisible();
	await check();
	const list = await marksList(page);
	const item = list.getByTestId('annotation');
	await expect(item).toHaveCount(1);
	await expect(item).toContainText('“citric acid.”');
	await expect(item).toContainText('Lemon juice works too.');
	expect(await seriousViolations(page)).toEqual([]);
	await viewerCloseSheet(page);
});

test('a selection on the page itself chooses the words', async ({ page }) => {
	await signIn(page, ADMIN);
	await clearMarks(page);
	await openViewer(page);
	await (await marksList(page)).getByTestId('start-highlight').click();
	const layer = page.getByTestId('word-layer');
	await expect(layer).toBeVisible();
	// What a mouse drag or a long press does: a document selection over
	// the transparent words of the page.
	await layer.evaluate((el) => {
		const spans = [...el.querySelectorAll<HTMLElement>('[data-i]')];
		const first = spans.find((s) => s.textContent === 'Never');
		const last = spans.find((s) => s.textContent === 'fill');
		if (!first || !last) throw new Error('words not found');
		const range = document.createRange();
		range.setStart(first.firstChild!, 0);
		range.setEnd(last.firstChild!, last.textContent.length);
		const sel = document.getSelection()!;
		sel.removeAllRanges();
		sel.addRange(range);
	});
	const bar = page.getByTestId('annotate-bar');
	await expect(bar.getByTestId('selected-quote')).toHaveText('Selected: “Never fill”');
	await bar.getByTestId('save-annotation').click();
	await expect(bar).toBeHidden();
	await expect(page.getByTestId('annotation-highlight').first()).toBeVisible();
	const list = await marksList(page);
	await expect(list.getByTestId('annotation')).toContainText('“Never fill”');
	await viewerCloseSheet(page);
});

test('a sticky note is placed, edited and deleted', async ({ page }) => {
	await signIn(page, ADMIN);
	await clearMarks(page);
	await openViewer(page);
	await (await marksList(page)).getByTestId('start-note').click();
	const bar = page.getByTestId('annotate-bar');
	await expect(bar).toBeVisible();
	await expect(page.getByTestId('pending-note')).toBeVisible();

	// Tap the page a third in and a quarter down.
	const placer = page.getByTestId('note-placer');
	const box = (await placer.boundingBox())!;
	await placer.click({ position: { x: box.width / 3, y: box.height / 4 } });
	const pending = (await page.getByTestId('pending-note').boundingBox())!;
	expect(Math.abs(pending.x + pending.width / 2 - (box.x + box.width / 3))).toBeLessThan(30);

	// A note needs text; invisible direction characters are refused.
	await bar.getByTestId('save-annotation').click();
	await expect(bar.getByRole('alert')).toHaveText('Please write the note first.');
	await bar.getByTestId('annotation-body').fill('Filter is‮ behind the lid');
	await bar.getByTestId('save-annotation').click();
	await expect(bar.getByRole('alert')).toContainText('invisible direction characters');
	await bar.getByTestId('annotation-body').fill('Spare filter is in the drawer <b>left</b>');
	expect(await seriousViolations(page)).toEqual([]);
	await bar.getByTestId('save-annotation').click();
	await expect(bar).toBeHidden();

	const sticky = page.getByTestId('sticky-note');
	await expect(sticky).toHaveCount(1);
	await expect(sticky).toHaveAccessibleName(
		'Sticky note by admin: Spare filter is in the drawer <b>left</b>'
	);
	const placed = (await sticky.boundingBox())!;
	expect(Math.abs(placed.x + placed.width / 2 - (box.x + box.width / 3))).toBeLessThan(30);
	await sticky.click();
	// Text, not markup.
	await expect(page.getByTestId('sticky-bubble')).toContainText(
		'Spare filter is in the drawer <b>left</b>'
	);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Still there after a reload; edit it.
	await page.reload();
	await expect(page.getByTestId('sticky-note')).toHaveCount(1);
	let list = await marksList(page);
	const item = list.getByTestId('annotation');
	await item.getByRole('button', { name: 'Edit' }).click();
	await item.getByLabel('Note').fill('Spare filter: kitchen drawer');
	await item.getByRole('button', { name: 'Save' }).click();
	await expect(item).toContainText('Spare filter: kitchen drawer');
	await viewerCloseSheet(page);
	await expect(page.getByTestId('sticky-note')).toHaveAccessibleName(
		'Sticky note by admin: Spare filter: kitchen drawer'
	);

	// The device page lists it with a link to the page.
	await page.goto(`${server.url}/device/${deviceId}`);
	const card = page.getByTestId('device-annotations');
	await expect(card.getByTestId('device-annotation')).toHaveCount(1);
	await expect(card).toContainText('Spare filter: kitchen drawer');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await card.getByRole('link').first().click();
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=1$`));
	await expect(page.getByTestId('sticky-note')).toHaveCount(1);

	// Delete it (after confirming).
	list = await marksList(page);
	await list.getByTestId('annotation').getByRole('button', { name: 'Delete' }).click();
	await page
		.getByRole('dialog')
		.filter({ hasText: 'Delete this highlight or note?' })
		.getByRole('button', { name: 'Delete' })
		.click();
	await expect(list.getByTestId('annotation')).toHaveCount(0);
	await viewerCloseSheet(page);
	await expect(page.getByTestId('sticky-note')).toHaveCount(0);
});

test('a reader sees the household marks but cannot change them', async ({ page }) => {
	await signIn(page, ADMIN);
	await clearMarks(page);
	const shared = await page.request.post(`${server.url}/api/documents/${docId}/annotations`, {
		headers: CSRF,
		data: { kind: 'note', page_no: 1, x: 0.5, y: 0.5, body: 'For everyone' }
	});
	expect(shared.status(), await shared.text()).toBe(201);
	const own = await page.request.post(`${server.url}/api/documents/${docId}/annotations`, {
		headers: CSRF,
		data: { kind: 'note', page_no: 1, x: 0.3, y: 0.3, body: 'Admin only', private: true }
	});
	expect(own.status(), await own.text()).toBe(201);

	await signIn(page, READER);
	await openViewer(page);
	const sticky = page.getByTestId('sticky-note');
	await expect(sticky).toHaveCount(1);
	await expect(sticky).toHaveAccessibleName('Sticky note by admin: For everyone');
	const list = await marksList(page);
	await expect(list.getByTestId('annotation')).toHaveCount(1);
	await expect(list).toContainText('You can read the household’s highlights and notes');
	await expect(list.getByTestId('start-highlight')).toHaveCount(0);
	await expect(list.getByTestId('start-note')).toHaveCount(0);
	await expect(list.getByRole('button', { name: 'Edit' })).toHaveCount(0);
	await expect(list.getByRole('button', { name: 'Delete' })).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	await viewerCloseSheet(page);

	// The API refuses too.
	const id = ((await shared.json()) as { id: number }).id;
	const del = await page.request.delete(`${server.url}/api/annotations/${id}`, { headers: CSRF });
	expect(del.status()).toBe(403);
});
