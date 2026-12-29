import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { addFixtureLibrary, ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// UI-2: the device page — breadcrumb, header actions by role, scoped search
// ("Results in {device} · Search all devices"), quick pages, documents with their states
// (ready with chapters, reading, failed with Retry), details with the three
// warranty states, note, sticker, and the empty state.
let server: Server;
let coffee: number;
let coffeeDoc: number;
let fridge: number;
let toaster: number;
const READER = { username: 'robin', password: 'reader password 1' };

/** Screenshots for review when MANUALHIVE_E2E_SCREENSHOTS names a directory. */
async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`) });
}

async function signIn(page: Page, who = ADMIN) {
	const res = await page.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: who });
	expect(res.ok(), await res.text()).toBe(true);
}

async function send<T>(
	request: APIRequestContext,
	method: 'post' | 'put',
	url: string,
	data: unknown
): Promise<T> {
	const res = await request[method](server.url + url, { headers: CSRF, data });
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

/** `YYYY-MM-DD`, `days` from today. */
function day(days: number): string {
	const d = new Date();
	d.setDate(d.getDate() + days);
	const p = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
	const floor = await send<{ id: number }>(request, 'post', '/api/locations', {
		name: 'Ground floor'
	});
	const kitchen = await send<{ id: number }>(request, 'post', '/api/locations', {
		name: 'Kitchen',
		parent_id: floor.id
	});

	// A device with a ready manual (with a table of contents), all the details,
	// a quick page and a note; warranty for another 400 days.
	({ deviceId: coffee, docId: coffeeDoc } = await addFixtureLibrary(request, server.url));
	await send(request, 'put', `/api/devices/${coffee}`, {
		name: 'Dishwasher',
		brand: 'Bosch',
		model: 'SMV4HCX48E',
		serial: 'FD-9912-0042',
		location_id: kitchen.id,
		purchase_date: day(-330),
		seller: 'Kitchen World',
		price_cents: 89900,
		currency: 'EUR',
		warranty_end: day(400),
		custom_fields: { Filter: 'Claris Smart' }
	});
	await send(request, 'post', `/api/devices/${coffee}/notes`, { body: 'Salt every 2 months.' });
	await send(request, 'post', `/api/devices/${coffee}/pins`, {
		document_id: coffeeDoc,
		page_no: 2,
		title: 'Error codes'
	});

	// No documents; the warranty ended 10 days ago.
	fridge = (
		await send<{ id: number }>(request, 'post', '/api/devices', {
			name: 'Old fridge',
			location_id: kitchen.id,
			warranty_end: day(-10)
		})
	).id;
	await send(request, 'post', `/api/devices/${fridge}/notes`, {
		body: 'Ice maker water filter: WF-2, under the sink.'
	});

	// A document that cannot be read; the warranty ends in 30 days.
	toaster = (
		await send<{ id: number }>(request, 'post', '/api/devices', {
			name: 'Toaster',
			brand: 'Dualit',
			warranty_end: day(30)
		})
	).id;
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'toaster-manual.pdf',
				mimeType: 'application/pdf',
				buffer: Buffer.from('%PDF-1.4\nthis is not really a PDF\n%%EOF\n')
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const broken = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const link = await request.put(`${server.url}/api/devices/${toaster}/documents/${broken}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${broken}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 60_000 }
		)
		.toBe('failed');

	await send(request, 'post', '/api/users', { ...READER, role: 'reader' });
});

test.afterAll(async () => {
	await server?.stop();
});

test('device page: breadcrumb, actions, quick pages, chapters, details and note', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${coffee}`);
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();

	// Breadcrumb: Browse › Ground floor › Kitchen, each a link.
	const crumbs = page.getByRole('navigation', { name: 'Where it is' });
	await expect(crumbs.getByRole('link')).toHaveText(['Browse', 'Ground floor', 'Kitchen']);
	await expect(crumbs.getByRole('link', { name: 'Kitchen' })).toHaveAttribute(
		'href',
		/\/browse\?location=\d+$/
	);
	// Header: monogram badge, "Brand MODEL · rooms".
	await expect(page.locator('.head .hexbadge')).toHaveText('Di');
	await expect(page.locator('.head .sub')).toContainText('Bosch');
	await expect(page.locator('.head .sub .mono')).toHaveText('SMV4HCX48E');

	// Actions for editors; Open manual opens page 1 of the manual.
	await expect(page.getByRole('link', { name: 'Edit device' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'Print sticker' }).first()).toBeVisible();
	await expect(page.getByRole('link', { name: 'Open manual' })).toHaveAttribute(
		'href',
		new RegExp(`/view/${coffeeDoc}#page=1$`)
	);
	const fav = page.getByRole('button', { name: 'Favorite' });
	await expect(fav).toHaveAttribute('aria-pressed', 'false');
	await fav.click();
	await expect(fav).toHaveAttribute('aria-pressed', 'true');
	await fav.click();
	await expect(fav).toHaveAttribute('aria-pressed', 'false');

	// Quick pages as cards.
	const pin = page.getByTestId('device-pins').getByRole('link', { name: /Error codes/ });
	await expect(pin).toContainText('p.2');
	await expect(pin).toHaveAttribute('href', new RegExp(`/view/${coffeeDoc}#page=2$`));

	// The ready manual: no status badge, page count, chapter chips.
	const doc = page.getByTestId('device-doc');
	await expect(doc).toHaveAttribute('data-status', 'ready');
	await expect(doc).toContainText('PDF · 4 pages');
	await expect(doc).not.toContainText('Searchable');
	const chapters = doc.getByRole('list', { name: /Chapters of/ }).getByRole('link');
	await expect(chapters.first()).toBeVisible();
	await expect(chapters.first()).toHaveAttribute('href', /#page=\d+$/);

	// Details: model and serial in mono, price, shop, custom fields; the note.
	const details = page.getByRole('region', { name: 'Details' });
	await expect(details.locator('dd.mono')).toHaveText(['SMV4HCX48E', 'FD-9912-0042']);
	await expect(details).toContainText('€899.00');
	await expect(details).toContainText('Kitchen World');
	await expect(details).toContainText('Claris Smart');
	await expect(details).not.toContainText('Salt every');
	await expect(page.getByRole('region', { name: 'Note', exact: true })).toContainText(
		'Salt every 2 months.'
	);
	// Warranty: active, said in words (not only by the bar's colour).
	const w = page.getByTestId('warranty');
	await expect(w).toHaveAttribute('data-state', 'active');
	await expect(w).toContainText(/until \w{3} \d{1,2}, \d{4}/);
	await expect(w).toContainText(/1[23] months left/);
	await expect(w.locator('.wbar')).toBeVisible();
	// Sticker: none printed yet.
	await expect(page.getByTestId('sticker-card')).toContainText('No sticker yet');

	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'device');
});

test('scoped search: results for this device; "Search all devices" searches everything', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${coffee}`);
	const box = page.getByRole('searchbox', { name: 'Search in this device' });
	await box.fill('descale');
	await expect(page.locator('a.hit').first()).toBeVisible();
	// While searching, the quick pages and documents make room for results.
	await expect(page.getByTestId('device-pins')).toHaveCount(0);
	// A plain field (no chip); phones get the shorter placeholder.
	await expect(box).toHaveAttribute(
		'placeholder',
		page.viewportSize()!.width < 600 ? 'Search Dishwasher' : 'Search in Dishwasher'
	);
	await expect(page.getByTestId('search-scope')).toContainText('Results in Dishwasher');
	await page.getByTestId('search-scope').getByRole('link', { name: 'Search all devices' }).click();
	await expect(page).toHaveURL(/\/search\?q=descale$/);
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toHaveValue('descale');
});

test('a device without documents: empty state, expired warranty', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${fridge}`);
	await expect(page.getByRole('heading', { name: 'Old fridge', level: 1 })).toBeVisible();
	const empty = page.getByTestId('device-empty');
	await expect(empty).toContainText('No documents yet');
	await expect(empty.getByRole('link', { name: 'Add a document' })).toHaveAttribute(
		'href',
		/\/import$/
	);
	// Nothing to open.
	await expect(page.getByRole('link', { name: 'Open manual' })).toHaveCount(0);
	const w = page.getByTestId('warranty');
	await expect(w).toHaveAttribute('data-state', 'expired');
	await expect(w).toContainText(/Expired \w{3} \d{1,2}, \d{4}/);
	await expect(w.locator('.wbar')).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'device-empty');

	// A note for the device (kept with the device, editable by editors).
	const note = page.getByRole('region', { name: 'Note', exact: true });
	await expect(note.getByTestId('note')).toContainText('under the sink');
	await note.getByRole('button', { name: 'Add a note' }).click();
	await note.getByLabel('Note', { exact: true }).fill('Defrost every spring.');
	await note.getByRole('button', { name: 'Save note' }).click();
	await expect(note.getByTestId('note')).toHaveCount(2);
	await page.reload();
	await expect(
		page.getByRole('region', { name: 'Note', exact: true }).getByTestId('note').last()
	).toContainText('Defrost every spring.');
	expect(await seriousViolations(page)).toEqual([]);
	await page.getByRole('region', { name: 'Note', exact: true }).scrollIntoViewIfNeeded();
	await shot(page, 'device-note');
});

test('a document that could not be read: failed chip and Retry; warranty ending soon', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${toaster}`);
	const doc = page.getByTestId('device-doc');
	await expect(doc).toHaveAttribute('data-status', 'failed');
	await expect(doc).toContainText('Couldn’t read');
	await expect(page.getByRole('region', { name: 'Note', exact: true })).toContainText(
		'No note yet.'
	);
	const w = page.getByTestId('warranty');
	await expect(w).toHaveAttribute('data-state', 'expiring');
	await expect(w).toContainText(/Ends \w{3} \d{1,2}, \d{4}/);
	await expect(w).toContainText(/Ends in (29|30|31) days/);
	expect(await seriousViolations(page)).toEqual([]);

	const retried = page.waitForResponse(
		(r) => /\/api\/documents\/\d+\/reprocess$/.test(r.url()) && r.request().method() === 'POST'
	);
	await doc.getByRole('button', { name: /^Retry/ }).click();
	expect((await retried).status()).toBe(202);
	// Read again (and, being broken, failed again).
	await expect(doc).toHaveAttribute('data-status', 'failed', { timeout: 30_000 });
	await expect(doc.getByRole('button', { name: /^Retry/ })).toBeVisible();
});

test('a document being read shows its progress, not a badge', async ({ page }) => {
	await signIn(page);
	// Freeze the manual in the middle of reading (page 1 of 4 read).
	await page.route(`**/api/devices/${coffee}`, async (route) => {
		const res = await route.fetch();
		const body = (await res.json()) as { documents: { status: string }[] };
		body.documents = body.documents.map((d) => ({ ...d, status: 'processing' }));
		await route.fulfill({ response: res, json: body });
	});
	await page.route(`**/api/documents/${coffeeDoc}/status`, (route) =>
		route.fulfill({
			json: {
				document_id: coffeeDoc,
				status: 'processing',
				error: null,
				page_count: 4,
				pages: 4,
				jobs: { queued: 3, running: 1, done: 2, failed: 0 },
				stages: {
					prepare: { queued: 0, running: 0, done: 1, failed: 0 },
					page_text: { queued: 2, running: 1, done: 1, failed: 0 }
				},
				pdfium_available: true,
				ocr_available: true
			}
		})
	);
	await page.goto(`${server.url}/device/${coffee}`);
	const doc = page.getByTestId('device-doc');
	await expect(doc).toHaveAttribute('data-status', 'processing');
	await expect(doc.getByRole('status')).toHaveText('Reading pages… 1/4');
	await expect(doc.getByRole('button', { name: /^Retry/ })).toHaveCount(0);
});

test('readers: no editing actions, a reader-friendly empty state', async ({ page }) => {
	await signIn(page, READER);
	await page.goto(`${server.url}/device/${coffee}`);
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
	await expect(page.getByRole('link', { name: 'Open manual' })).toBeVisible();
	await expect(page.getByRole('link', { name: 'Edit device' })).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'Print sticker' })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Edit quick pages' })).toHaveCount(0);
	// Favorites are personal: readers have them too.
	await expect(page.getByRole('button', { name: 'Favorite' })).toBeEnabled();

	await page.goto(`${server.url}/device/${fridge}`);
	const empty = page.getByTestId('device-empty');
	await expect(empty).toContainText('Nothing has been added for this device yet.');
	await expect(empty.getByRole('link')).toHaveCount(0);
	// The note is shown, not editable.
	const note = page.getByRole('region', { name: 'Note', exact: true });
	await expect(note).toContainText('under the sink');
	await expect(note.getByRole('button')).toHaveCount(0);
	await page.goto(`${server.url}/device/${toaster}`);
	await expect(page.getByTestId('device-doc')).toContainText('Couldn’t read');
	await expect(page.getByRole('button', { name: /^Retry/ })).toHaveCount(0);
});
