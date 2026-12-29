import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, addFixtureLibrary, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// QR stickers: printing a sticker from the device page, /go/<code>
// redirects (signed in and out), the landing page for unlinked codes,
// re-pointing in the sticker list, and axe in light and dark mode.
let server: Server;
let deviceId: number;
let docId: number;

async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`), fullPage: true });
}

async function check(page: Page, name: string) {
	expect(await seriousViolations(page), name).toEqual([]);
	await noHorizontalScroll(page);
	await shot(page, name);
}

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ deviceId, docId } = await addFixtureLibrary(request, server.url));
	const pin = await request.post(`${server.url}/api/devices/${deviceId}/pins`, {
		headers: CSRF,
		data: { document_id: docId, page_no: 2, title: 'Error codes' }
	});
	expect(pin.status(), await pin.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

async function signIn(page: Page) {
	await page.goto(server.url + '/login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
}

test('print a sticker for a quick page; /go opens it', async ({ page, browser }) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${deviceId}`);
	await page.getByRole('link', { name: 'Print sticker' }).click();
	await expect(page.getByRole('heading', { name: 'Print a sticker', level: 1 })).toBeVisible();

	// No household address yet: prefilled with the address in use, to confirm.
	const address = page.getByLabel('Address on the sticker', { exact: true });
	await expect(address).toHaveValue(server.url);
	await expect(page.getByLabel('Save as the household’s address for all stickers')).toBeChecked();
	await address.fill('not an address');
	await page.getByRole('button', { name: 'Create sticker PDF' }).click();
	await expect(page.locator('#sticker-address-error')).toContainText('full address');
	await address.fill(server.url + '/');

	await page.getByRole('radio', { name: /Quick page: Error codes/ }).check();
	await page.getByRole('radio', { name: /Avery L7160/ }).check();
	await page.getByRole('radio', { name: 'Position 5: row 2, column 2' }).check();
	await expect(page.getByTestId('preview')).toContainText(`${server.url}/go/`);
	await page.getByRole('button', { name: 'Create sticker PDF' }).click();

	const ready = page.getByTestId('sticker-ready');
	await expect(ready).toBeVisible();
	const heading = await ready.getByRole('heading', { level: 2 }).textContent();
	const code = /Sticker (\w+) is ready/.exec(heading ?? '')?.[1] ?? '';
	expect(code).toMatch(/^[0-9A-HJKMNP-TV-Z]{4,6}$/);
	await check(page, 'sticker-ready');

	// The PDF link (relative to the app, like every API call).
	const href = await ready.getByRole('link', { name: 'Open the sticker PDF' }).getAttribute('href');
	expect(href).toContain(`ids=${code}`);
	expect(href).toContain('start=5');
	const pdf = await page.request.get(new URL(href ?? '', page.url()).toString());
	expect(pdf.status()).toBe(200);
	expect(pdf.headers()['content-type']).toBe('application/pdf');
	expect((await pdf.body()).subarray(0, 5).toString()).toBe('%PDF-');

	// Printing again reuses the code; the address is now the saved one.
	await page.reload();
	await expect(page.getByTestId('saved-address')).toHaveText(server.url);
	await page.getByRole('radio', { name: /Quick page: Error codes/ }).check();
	await expect(page.getByTestId('reuse')).toContainText(code);
	await page.getByRole('radio', { name: /Brother QL/ }).check();
	await expect(page.getByTestId('sheet')).toHaveCount(0);
	await check(page, 'sticker-form');

	// Scanning it signed in: straight to the page.
	await page.goto(`${server.url}/go/${code.toLowerCase()}`);
	await expect(page).toHaveURL(`${server.url}/view/${docId}#page=2`);
	await expect(page.getByTestId('viewer')).toContainText('Page 2');

	// Scanning it signed out: sign in, then the page.
	const fresh = await browser.newContext({ viewport: page.viewportSize() ?? undefined });
	const phone = await fresh.newPage();
	await phone.goto(`${server.url}/go/${code}`);
	await expect(phone).toHaveURL(/\/login\?next=/);
	await phone.getByLabel('Username').fill(ADMIN.username);
	await phone.getByLabel('Password').fill(ADMIN.password);
	await phone.getByRole('button', { name: 'Sign in' }).click();
	await expect(phone).toHaveURL(`${server.url}/view/${docId}#page=2`);
	await fresh.close();
});

test('unlinked codes land on a page that links them; stickers can be re-pointed', async ({
	page
}) => {
	await signIn(page);
	const created = await page.request.post(`${server.url}/api/labels`, {
		headers: CSRF,
		data: { caption: 'Spare sticker' }
	});
	expect(created.status()).toBe(201);
	const spare = ((await created.json()) as { id: string }).id;

	await page.goto(`${server.url}/go/${spare}`);
	await expect(page).toHaveURL(`${server.url}/label/${spare}`);
	await expect(page.getByTestId('landing-status')).toHaveText(
		'This sticker is not linked to anything yet.'
	);
	await page.getByRole('button', { name: 'Link sticker' }).click();
	await expect(page.getByText('Please choose a device.')).toBeVisible();
	await check(page, 'landing');
	await page.getByLabel('Device').selectOption({ label: 'Dishwasher' });
	await page.getByRole('button', { name: 'Link sticker' }).click();
	await expect(page).toHaveURL(`${server.url}/device/${deviceId}`);
	const linked = (await (await page.request.get(`${server.url}/api/labels/${spare}`)).json()) as {
		caption: string;
		target: string;
	};
	expect(linked).toMatchObject({ caption: 'Spare sticker', target: 'device' });

	// A code nobody created yet (e.g. a sticker whose label was deleted).
	await page.goto(`${server.url}/go/QQ-77`);
	await expect(page).toHaveURL(`${server.url}/label/QQ77`);
	await expect(page.getByTestId('landing-status')).toContainText('no sticker with this code');
	await page.getByLabel('Device').selectOption({ label: 'Dishwasher' });
	await page.getByLabel('Opens').selectOption({ label: 'Quick page: Error codes (p. 2)' });
	await page.getByRole('button', { name: 'Link sticker' }).click();
	await expect(page).toHaveURL(`${server.url}/view/${docId}#page=2`);

	// Not a code at all.
	await page.goto(`${server.url}/go/%21%21`);
	await expect(page.getByRole('heading', { name: 'Not a sticker code', level: 1 })).toBeVisible();

	// Re-point QQ77 at the device page from the sticker list, then unlink it.
	await page.goto(`${server.url}/manage/labels`);
	await expect(page.getByRole('heading', { name: 'Stickers', level: 1 })).toBeVisible();
	const row = page.locator('[data-code="QQ77"]');
	await expect(row).toContainText('Dishwasher · Error codes (p. 2)');
	await check(page, 'labels');
	await row.getByRole('button', { name: 'Re-point QQ77' }).click();
	await expect(row.getByLabel('Opens')).toHaveValue(/^pin:/);
	await check(page, 'labels-repoint');
	await row.getByLabel('Opens').selectOption({ label: 'The device page' });
	await row.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByRole('status')).toHaveText('Sticker QQ77 now opens Dishwasher.');
	await page.goto(`${server.url}/go/QQ77`);
	await expect(page).toHaveURL(`${server.url}/device/${deviceId}`);
	await page.goto(`${server.url}/manage/labels`);
	await page.getByRole('button', { name: 'Unlink QQ77' }).click();
	await expect(page.getByRole('status')).toHaveText('Sticker QQ77 is no longer linked.');
	await expect(page.locator('[data-code="QQ77"]')).toContainText('Not linked to anything');
	await page.getByRole('button', { name: 'Delete QQ77' }).click();
	await page.getByRole('dialog').getByRole('button', { name: 'Delete sticker' }).click();
	await expect(page.locator('[data-code="QQ77"]')).toHaveCount(0);
});

test('warns about unprintable text; a sticker on a removed quick page opens the device', async ({
	page
}) => {
	await signIn(page);
	const dev = await page.request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Плита' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	const stove = ((await dev.json()) as { id: number }).id;
	const link = await page.request.put(`${server.url}/api/devices/${stove}/documents/${docId}`, {
		headers: CSRF
	});
	expect(link.ok(), await link.text()).toBe(true);
	const pinned = await page.request.post(`${server.url}/api/devices/${stove}/pins`, {
		headers: CSRF,
		data: { document_id: docId, page_no: 3, title: 'Cleaning' }
	});
	expect(pinned.status()).toBe(201);
	const pin = ((await pinned.json()) as { id: number }).id;

	// The device name cannot be printed in the sticker font: warned up front.
	await page.goto(`${server.url}/device/${stove}/sticker`);
	const warning = page.getByTestId('unprintable-warning');
	await expect(warning).toContainText('“Плита”');
	await expect(warning).toContainText('П л и т а');
	await page.getByRole('radio', { name: /Quick page: Cleaning/ }).check();
	await expect(warning).toContainText('“Плита · Cleaning”');
	await check(page, 'sticker-unprintable');
	await page.getByRole('button', { name: 'Create sticker PDF' }).click();
	const ready = page.getByTestId('sticker-ready');
	await expect(ready).toBeVisible();
	const code =
		/Sticker (\w+) is ready/.exec(
			(await ready.getByRole('heading', { level: 2 }).textContent()) ?? ''
		)?.[1] ?? '';

	// A Latin caption clears the warning in the sticker list.
	await page.goto(`${server.url}/manage/labels`);
	const row = page.locator(`[data-code="${code}"]`);
	await row.getByRole('button', { name: `Re-point ${code}` }).click();
	await row.getByLabel('Text on the sticker').fill('Плита (stove)');
	await expect(row.getByTestId('caption-unprintable')).toContainText('П л и т а');
	await check(page, 'labels-unprintable');
	await row.getByLabel('Text on the sticker').fill('Plita (stove)');
	await expect(row.getByTestId('caption-unprintable')).toHaveCount(0);
	await row.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByRole('status')).toContainText(`Sticker ${code} now opens`);

	// Removing the quick page keeps the sticker useful: it opens the device.
	const del = await page.request.delete(`${server.url}/api/pins/${pin}`, { headers: CSRF });
	expect(del.status()).toBe(204);
	await page.goto(`${server.url}/go/${code}`);
	await expect(page).toHaveURL(`${server.url}/device/${stove}`);
});

for (const scheme of ['light', 'dark'] as const) {
	test.describe(`${scheme} mode`, () => {
		test.use({ colorScheme: scheme });

		test('sticker screens are accessible', async ({ page }) => {
			await signIn(page);
			await page.goto(`${server.url}/device/${deviceId}/sticker`);
			await expect(page.getByRole('button', { name: 'Create sticker PDF' })).toBeVisible();
			await check(page, `${scheme}-sticker`);
			await page.goto(`${server.url}/manage/labels`);
			await expect(page.getByRole('heading', { name: 'Stickers', level: 1 })).toBeVisible();
			await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
			await check(page, `${scheme}-labels`);
			await page.goto(`${server.url}/label/ZZZZ`);
			await expect(page.getByTestId('landing-status')).toBeVisible();
			await check(page, `${scheme}-landing`);
			await page.goto(`${server.url}/manage/settings`);
			await expect(page.getByLabel('Public address')).toBeVisible();
			await check(page, `${scheme}-settings-address`);
		});
	});
}
