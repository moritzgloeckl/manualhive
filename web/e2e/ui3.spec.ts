import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { deflateSync } from 'node:zlib';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { outlinePdf, textPdf } from './support/pdf';
import { addFixtureLibrary, ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// UI-3: phone forms (16px fields, the tab bar out of the keyboard's way, no
// sideways scrolling), the Add sheet, device icons (emoji or photo),
// document titles (rename, Inbox prefill) and the chapter chips.
let server: Server;
let dishwasher: number;
let manualDoc: number;
let washer: number;
let washerDoc: number;

const LONG = [
	'Safety instructions and warnings for installation, connection and first use',
	'Bestimmungsgemäßer Gebrauch und Hinweise zur Entsorgung der Verpackung und des Altgeräts',
	'Programmübersicht mit Temperaturen, Schleuderdrehzahlen und maximaler Beladungsmenge',
	'Cleaning and maintaining the detergent drawer, the drum, the drain pump and the inlet filter',
	'Was tun, wenn ... Störungen selbst beheben, Fehlercodes im Display und ihre Bedeutung',
	'Technical data, consumption values, noise emissions and the EU energy label explained',
	'Installation: transport bolts, levelling the appliance, water supply and drainage hose',
	'Customer service, spare parts, warranty conditions and the Aqua-Stop guarantee',
	'Disposal of the appliance and environmental notes for the packaging and old appliances'
];

/** Screenshots for review when MANUALHIVE_E2E_SCREENSHOTS names a directory. */
async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`) });
}

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

async function upload(request: APIRequestContext, name: string, buffer: Buffer) {
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name, mimeType: 'application/pdf', buffer } }
	});
	expect(up.status(), await up.text()).toBe(201);
	return ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
}

async function ready(request: APIRequestContext, doc: number) {
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${doc}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 60_000 }
		)
		.toBe('ready');
}

/** A tiny solid-colour PNG (no binary fixtures in the repository). */
function png(width: number, height: number, rgb: [number, number, number]): Buffer {
	const crcTable = Array.from({ length: 256 }, (_, n) => {
		let c = n;
		for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
		return c >>> 0;
	});
	const crc = (buf: Buffer) => {
		let c = 0xffffffff;
		for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
		return (c ^ 0xffffffff) >>> 0;
	};
	const chunk = (type: string, data: Buffer) => {
		const len = Buffer.alloc(4);
		len.writeUInt32BE(data.length);
		const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
		const sum = Buffer.alloc(4);
		sum.writeUInt32BE(crc(body));
		return Buffer.concat([len, body, sum]);
	};
	const ihdr = Buffer.alloc(13);
	ihdr.writeUInt32BE(width, 0);
	ihdr.writeUInt32BE(height, 4);
	ihdr[8] = 8; // bit depth
	ihdr[9] = 2; // truecolour
	const row = Buffer.concat([Buffer.from([0]), Buffer.from(Array(width).fill(rgb).flat())]);
	const raw = Buffer.concat(Array(height).fill(row));
	return Buffer.concat([
		Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
		chunk('IHDR', ihdr),
		chunk('IDAT', deflateSync(raw)),
		chunk('IEND', Buffer.alloc(0))
	]);
}

/**
 * Elements that stick out past the right edge of the viewport (unless a
 * scrolling or clipping ancestor inside the viewport holds them), and the
 * page's own sideways scroll.
 */
async function overflowing(page: Page): Promise<string[]> {
	return page.evaluate(() => {
		const vw = document.documentElement.clientWidth;
		const out: string[] = [];
		if (document.documentElement.scrollWidth > vw)
			out.push(`page scrolls sideways: ${document.documentElement.scrollWidth} > ${vw}`);
		const held = (el: Element) => {
			for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) {
				const ox = getComputedStyle(a).overflowX;
				if (ox !== 'visible' && a.getBoundingClientRect().right <= vw + 1) return true;
			}
			return false;
		};
		for (const el of Array.from(document.body.querySelectorAll('*'))) {
			if (el.closest('.visually-hidden, dialog:not([open]), [hidden]')) continue;
			const r = el.getBoundingClientRect();
			if (!r.width || !r.height) continue;
			if (r.right > vw + 1 && !held(el)) {
				const tag = el.outerHTML.slice(0, 90).replace(/\s+/g, ' ');
				out.push(`${Math.round(r.right)}px > ${vw}px: ${tag}`);
			}
		}
		return out.slice(0, 12);
	});
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
	({ deviceId: dishwasher, docId: manualDoc } = await addFixtureLibrary(request, server.url));

	// A device whose manual has many long outline entries (as real ones do).
	const pages: string[][] = [
		['Washing machine WAX32M40', 'Instruction manual and installation instructions'],
		['Contents']
	];
	LONG.forEach((title, i) => pages.push([`${i + 1}  ${title.slice(0, 50)}`, 'Body text.']));
	washerDoc = await upload(
		request,
		'wax32m40.pdf',
		outlinePdf(
			pages,
			LONG.map((title, i) => ({ title, page: i + 3 }))
		)
	);
	await ready(request, washerDoc);
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: {
			name: 'Washing machine with a rather long name for a small screen',
			brand: 'Siemens',
			model: 'WM14N0A1-EXTRA-LONG-MODEL-CODE-1234567890'
		}
	});
	expect(dev.status(), await dev.text()).toBe(201);
	washer = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${washer}/documents/${washerDoc}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
});

test.afterAll(async () => {
	await server?.stop();
});

test('phone: fields are 16px or more, so iOS does not zoom in', async ({ page, isMobile }) => {
	test.skip(!isMobile, 'phones');
	await signIn(page);
	for (const url of [
		'/search',
		'/manage/devices/new',
		`/manage/devices/${dishwasher}`,
		'/import',
		'/manage/settings',
		`/device/${dishwasher}`
	]) {
		await page.goto(server.url + url);
		await expect(page.locator('main h1').first()).toBeVisible();
		const small = await page.evaluate(() =>
			Array.from(document.querySelectorAll<HTMLElement>('input, select, textarea'))
				.filter((el) => el.getClientRects().length > 0)
				.filter((el) => !['checkbox', 'radio', 'file'].includes((el as HTMLInputElement).type))
				.map((el) => ({
					id: el.id || el.outerHTML.slice(0, 60),
					px: getComputedStyle(el).fontSize
				}))
				.filter(({ px }) => parseFloat(px) < 16)
		);
		expect(small, url).toEqual([]);
	}
	// Zooming stays allowed.
	const viewport = await page.locator('meta[name=viewport]').getAttribute('content');
	expect(viewport).not.toMatch(/maximum-scale|user-scalable/);
});

test('phone: the tab bar steps aside while typing', async ({ page, isMobile }) => {
	test.skip(!isMobile, 'phones');
	await signIn(page);
	await page.goto(`${server.url}/manage/devices/new`);
	const tabs = page.getByRole('navigation', { name: 'Shortcuts' });
	await expect(tabs).toBeVisible();
	const pad = await tabs.evaluate((el) => getComputedStyle(el).paddingBottom);
	expect(parseFloat(pad)).toBeGreaterThanOrEqual(6);

	await page.getByLabel('Name', { exact: true }).tap();
	await expect(tabs).toBeHidden();
	await page.getByLabel('Name', { exact: true }).fill('Kettle');
	// Tapping elsewhere (no field, no keyboard): the bar comes back.
	await page.locator('main h1').tap();
	await expect(tabs).toBeVisible();
	await page.getByLabel('Serial number').tap();
	await expect(tabs).toBeHidden();
	// Tab to the next field: still typing.
	await page.keyboard.press('Tab');
	await expect(page.getByLabel('Purchased on')).toBeFocused();
	await page.waitForTimeout(400);
	await expect(tabs).toBeHidden();
	await page.locator('main h1').tap();
	await expect(tabs).toBeVisible();

	// A field the page focuses by itself (no keyboard on phones) keeps the bar.
	await page.goto(`${server.url}/search`);
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeFocused();
	await page.waitForTimeout(400);
	await expect(tabs).toBeVisible();
	await page.getByRole('searchbox', { name: 'Search all manuals' }).tap();
	await expect(tabs).toBeHidden();
});

test('phone: the Add tab opens a sheet with files, scan, a link or the Import page', async ({
	page,
	isMobile
}) => {
	test.skip(!isMobile, 'phones');
	await signIn(page);
	await page.goto(`${server.url}/`);
	const addTab = page.getByRole('navigation', { name: 'Shortcuts' }).getByRole('button', {
		name: 'Add'
	});
	await addTab.click();
	const sheet = page.getByRole('dialog', { name: 'Add to the library' });
	await expect(sheet).toBeVisible();
	const choose = sheet.getByRole('button', { name: /Choose files or photos/ });
	const scan = sheet.getByRole('link', { name: /Scan pages/ });
	const nameplates = sheet.getByRole('link', { name: /Nameplate photos/ });
	const find = sheet.getByRole('link', { name: /Find a manual/ });
	const link = sheet.getByRole('link', { name: /Import from a link/ });
	const importPage = sheet.getByRole('link', { name: /Open Import page/ });
	const cancel = sheet.getByRole('button', { name: 'Cancel' });
	await expect(choose).toBeFocused();
	await shot(page, 'add-sheet');

	// Focus stays in the sheet.
	await page.keyboard.press('Shift+Tab');
	await expect(cancel).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(choose).toBeFocused();
	for (const next of [scan, nameplates, find, link, importPage, cancel, choose]) {
		await page.keyboard.press('Tab');
		await expect(next).toBeFocused();
	}
	// Esc closes it and focus returns to the tab.
	await page.keyboard.press('Escape');
	await expect(sheet).toBeHidden();
	await expect(addTab).toBeFocused();

	// The picker takes photos or PDFs (no forced camera); a file lands in the Inbox.
	await addTab.click();
	const input = page.getByTestId('add-file');
	await expect(input).not.toHaveAttribute('capture');
	await expect(input).toHaveAttribute('accept', 'image/*,application/pdf');
	const chooser = page.waitForEvent('filechooser');
	await choose.click();
	await (
		await chooser
	).setFiles({
		name: 'kettle.pdf',
		mimeType: 'application/pdf',
		buffer: textPdf(['Kettle KX-9', 'Operating instructions'])
	});
	await expect(sheet).toBeHidden();
	await expect(page.getByTestId('add-toast')).toContainText('kettle.pdf is in the Inbox.');

	// "Import from a link" opens Import with the link field focused.
	await addTab.click();
	await link.click();
	await expect(page).toHaveURL(/\/import#url$/);
	await expect(page.getByLabel('Link to the PDF')).toBeFocused();

	await page.goto(`${server.url}/`);
	await addTab.click();
	await importPage.click();
	await expect(page).toHaveURL(/\/import$/);
	await expect(page.getByRole('heading', { name: 'Import', level: 1 })).toBeVisible();
});

test('device icon: an emoji, then a photo, then neither', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage/devices/${dishwasher}`);
	const icon = page.getByTestId('icon-field');
	await expect(icon.getByTestId('icon-none')).toHaveAttribute('aria-pressed', 'true');
	await expect(icon.getByRole('button', { name: /Use .* as the icon/ })).toHaveCount(42);
	// Typed text is refused; a picked emoji is used.
	await icon.getByLabel('Or type any emoji').fill('DW');
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(icon.getByText('Please enter a single emoji.')).toBeVisible();
	await icon.getByRole('button', { name: 'Use 🧺 as the icon' }).click();
	await expect(icon.getByLabel('Or type any emoji')).toHaveValue('🧺');
	await expect(icon.getByRole('button', { name: 'Use 🧺 as the icon' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
	await shot(page, 'device-icon-form');

	await page.goto(`${server.url}/`);
	const homeBadge = page.locator('a.dev', { hasText: 'Dishwasher' }).locator('.hexbadge');
	await expect(homeBadge).toHaveAttribute('data-kind', 'emoji');
	await expect(homeBadge).toHaveText('🧺');
	await page.goto(`${server.url}/device/${dishwasher}`);
	await expect(page.locator('.head .hexbadge')).toHaveAttribute('data-kind', 'emoji');
	await expect(page.locator('.head .hexbadge')).toHaveText('🧺');

	// A photo beats the emoji (any image; no forced camera).
	await page.goto(`${server.url}/manage/devices/${dishwasher}`);
	const photo = page.getByTestId('device-photo');
	const input = photo.getByTestId('photo-input');
	await expect(input).toHaveAttribute('accept', 'image/*');
	await expect(input).not.toHaveAttribute('capture');
	await input.setInputFiles({
		name: 'dishwasher.png',
		mimeType: 'image/png',
		buffer: png(64, 48, [200, 120, 30])
	});
	await expect(photo.getByRole('status')).toHaveText('Photo saved.');
	await expect(photo.locator('.hexbadge')).toHaveAttribute('data-kind', 'photo');
	await page.goto(`${server.url}/device/${dishwasher}`);
	const head = page.locator('.head .hexbadge');
	await expect(head).toHaveAttribute('data-kind', 'photo');
	await expect
		.poll(() => head.locator('img').evaluate((img: HTMLImageElement) => img.naturalWidth))
		.toBeGreaterThan(0);
	await page.goto(`${server.url}/`);
	await expect(homeBadge).toHaveAttribute('data-kind', 'photo');
	await shot(page, 'home-device-photo');

	// Clear both: back to the monogram.
	await page.goto(`${server.url}/manage/devices/${dishwasher}`);
	await photo.getByRole('button', { name: 'Remove photo' }).click();
	await expect(photo.getByRole('status')).toHaveText('Photo removed.');
	await expect(photo.locator('.hexbadge')).toHaveAttribute('data-kind', 'emoji');
	await icon.getByTestId('icon-none').click();
	await expect(icon.getByLabel('Or type any emoji')).toHaveValue('');
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
	await page.goto(`${server.url}/device/${dishwasher}`);
	await expect(head).toHaveAttribute('data-kind', 'monogram');
	await expect(head).toHaveText('Di');
});

test('chapters: a few chips, "All sections" shows the rest; long titles stay inside', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${washer}`);
	const doc = page.getByTestId('device-doc');
	const chips = doc.getByRole('list', { name: /Chapters of/ });
	await expect(chips.getByRole('link')).toHaveCount(6);
	const more = chips.getByRole('button', { name: `All sections (${LONG.length})` });
	await expect(more).toHaveAttribute('aria-expanded', 'false');
	await more.click();
	await expect(chips.getByRole('link')).toHaveCount(LONG.length);
	await expect(chips.getByRole('button', { name: 'Fewer sections' })).toHaveAttribute(
		'aria-expanded',
		'true'
	);
	await expect(chips.getByRole('link').first()).toHaveAttribute('href', /#page=3$/);
	await expect(chips.getByRole('link').first()).toHaveAttribute('title', LONG[0]);
	expect(await overflowing(page)).toEqual([]);
	await shot(page, 'device-long-chapters');
});

test('titles: rename on the device page; the download is named after the title', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${dishwasher}`);
	const doc = page.getByTestId('device-doc');
	await doc.getByRole('button', { name: /^Edit/ }).click();
	const dialog = page.getByTestId('doc-edit');
	await expect(dialog).toBeVisible();
	await expect(dialog).toContainText('Official file from the manufacturer');
	await expect(dialog).toContainText(
		'Tick this when the file comes from the manufacturer (their website or the CD in the box).'
	);
	await dialog.getByLabel('Title').fill('Dishwasher user manual');
	await dialog.getByLabel('Official file from the manufacturer').check();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	await expect(doc.getByRole('link', { name: 'Dishwasher user manual' })).toBeVisible();
	await expect(doc.getByText('Official', { exact: true })).toBeVisible();

	const res = await page.request.get(`${server.url}/api/documents/${manualDoc}/file`);
	expect(res.headers()['content-disposition']).toContain('Dishwasher user manual.pdf');
});

test('Inbox: the title is suggested when filing a document', async ({ page }) => {
	await signIn(page);
	await upload(
		page.request,
		'scan_0042.pdf',
		textPdf(['Kettle KX-9', 'Operating instructions'], 'Kettle KX-9 operating instructions')
	);
	await page.goto(`${server.url}/inbox`);
	const card = page.getByTestId('inbox-item').filter({ hasText: /Kettle KX-9|scan_0042/ });
	await expect(card).toHaveCount(1);
	await card.getByRole('button', { name: 'Add to another device' }).click();
	const title = card.getByLabel('Title');
	await expect(title).toHaveValue(/Kettle KX-9/);
	await title.fill('Kettle quick guide');
	await card.getByLabel('Device', { exact: true }).selectOption({ label: 'Dishwasher' });
	await expect(page.locator('main')).toBeVisible();
	expect(await overflowing(page)).toEqual([]);
	await card.getByRole('button', { name: 'Add to device' }).click();
	// Filed: the card leaves the Inbox (leaving the page earlier could cut the request off).
	await expect(card).toHaveCount(0);
	await page.goto(`${server.url}/device/${dishwasher}`);
	await expect(page.getByRole('link', { name: 'Kettle quick guide' })).toBeVisible();
});

test('phone: no page scrolls sideways at 375 or 390px', async ({ page, isMobile }) => {
	test.skip(!isMobile, 'phones');
	await signIn(page);
	const pages = [
		'/',
		'/search?q=descale',
		'/browse',
		`/device/${washer}`,
		`/device/${dishwasher}`,
		`/manage/devices/${washer}`,
		'/manage/devices/new',
		'/manage/devices',
		'/inbox',
		'/import',
		'/manage',
		'/manage/settings',
		'/manage/locations',
		'/manage/essentials',
		'/manage/users',
		'/manage/labels',
		'/manage/ledger',
		'/manage/ai',
		'/account',
		`/view/${washerDoc}`
	];
	for (const width of [375, 390]) {
		await page.setViewportSize({ width, height: 844 });
		for (const url of pages) {
			await page.goto(server.url + url);
			await expect(page.locator('main')).toBeVisible();
			await page.waitForLoadState('networkidle');
			expect(await overflowing(page), `${url} at ${width}px`).toEqual([]);
			await noHorizontalScroll(page);
		}
		// The Inbox forms, opened.
		await page.goto(`${server.url}/inbox`);
		const card = page.getByTestId('inbox-item').first();
		if (await card.isVisible()) {
			await card.getByRole('button', { name: 'Edit before adding' }).click();
			expect(await overflowing(page), `inbox edit form at ${width}px`).toEqual([]);
		}
		await page.goto(`${server.url}/device/${washer}`);
		await page.getByRole('button', { name: /All sections/ }).click();
		expect(await overflowing(page), `all chapters at ${width}px`).toEqual([]);
		await shot(page, 'device-long');
	}
});
