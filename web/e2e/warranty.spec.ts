import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Warranty facts and papers on the device page, the claim pack
// download, the fault & repair log, consumables and the shopping list.
let server: Server;
let washer: number;
const READER = { username: 'robin', password: 'reader password 1' };

async function signIn(page: Page, who = ADMIN) {
	const res = await page.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: who });
	expect(res.ok(), await res.text()).toBe(true);
}

async function send<T>(request: APIRequestContext, url: string, data: unknown): Promise<T> {
	const res = await request.post(server.url + url, { headers: CSRF, data });
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

/** `YYYY-MM-DD`, `days` from today (local time, as the UI counts). */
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
	washer = (
		await send<{ id: number }>(request, '/api/devices', {
			name: 'Washing machine',
			brand: 'Miele',
			model: 'WWD 120',
			serial: 'WM-5531-77',
			purchase_date: day(-700),
			seller: 'Kitchen World'
		})
	).id;
	await send(request, '/api/users', { ...READER, role: 'reader' });
});

test.afterAll(async () => {
	await server?.stop();
});

test('warranty end and receipt → "ends in N days" → claim pack download', async ({ page }) => {
	await signIn(page);
	// The warranty end, entered in the device form.
	await page.goto(`${server.url}/manage/devices/${washer}`);
	await page.getByLabel('Warranty until').fill(day(30));
	await page.getByLabel('Extended warranty').fill('Extended by the shop, policy EW-17');
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();

	await page.goto(`${server.url}/device/${washer}`);
	await expect(page.getByRole('heading', { name: 'Washing machine', level: 1 })).toBeVisible();
	const w = page.getByTestId('warranty');
	await expect(w).toHaveAttribute('data-state', 'expiring');
	await expect(w).toContainText(/Ends in (29|30|31) days/);
	await expect(w).toContainText('policy EW-17');

	// The receipt, uploaded on the device page.
	const papers = page.getByTestId('warranty-papers');
	await expect(papers).toContainText('Add a photo or PDF of the receipt');
	const uploaded = page.waitForResponse(
		(r) => r.url().endsWith(`/api/devices/${washer}/attachments`) && r.request().method() === 'POST'
	);
	await papers.getByTestId('upload-receipt').setInputFiles({
		name: 'receipt.pdf',
		mimeType: 'application/pdf',
		buffer: textPdf(['Kitchen World', 'Receipt 4711'])
	});
	expect((await uploaded).status()).toBe(201);
	await expect(papers.getByTestId('attachments-receipt')).toContainText('receipt.pdf');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The claim pack: a ZIP download.
	const link = papers.getByTestId('claim-pack');
	const href = await link.getAttribute('href');
	expect(href).toMatch(new RegExp(`/api/devices/${washer}/claim-pack$`));
	const res = await page.request.get(new URL(href!, page.url()).toString());
	expect(res.status()).toBe(200);
	expect(res.headers()['content-type']).toBe('application/zip');
	const zip = await res.body();
	expect(zip.subarray(0, 2).toString('latin1')).toBe('PK');
	const download = page.waitForEvent('download');
	await link.click();
	expect((await download).suggestedFilename()).toBe('Warranty claim - Washing machine.zip');
	// Leaving prices out changes the link.
	await papers.getByLabel('Leave prices out').check();
	await expect(link).toHaveAttribute('href', /claim-pack\?redact_prices=true$/);
});

test('a fault in the log', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${washer}`);
	const log = page.getByTestId('device-log');
	await expect(log).toContainText('Nothing recorded yet.');
	await log.getByRole('button', { name: 'Add entry' }).click();
	await log.getByLabel('What happened').fill('E18: drain pump blocked');
	await log.getByLabel('Cost').fill('12,90');
	await log.getByRole('button', { name: 'Save entry' }).click();
	await expect(log.getByTestId('log-entry')).toHaveCount(1);
	await expect(log.getByTestId('log-entry')).toContainText('E18: drain pump blocked');
	await expect(log.getByTestId('log-entry')).toContainText('12.90');
});

test('consumable marked needed → on the shopping list → checked off', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${washer}`);
	const parts = page.getByTestId('consumables');
	await parts.getByRole('button', { name: 'Add part' }).click();
	await parts.getByLabel('Name').fill('Lint filter');
	await parts.getByLabel('Part number').fill('LF-120');
	await parts.getByLabel('Shop link').fill('https://shop.example/lf-120');
	await parts.getByRole('button', { name: 'Save part' }).click();
	const item = parts.getByTestId('consumable');
	await expect(item).toContainText('Lint filter');
	await expect(item).toContainText('LF-120');
	const need = item.getByRole('button', { name: /Need it Lint filter/ });
	await expect(need).toHaveAttribute('aria-pressed', 'false');
	await need.click();
	await expect(need).toHaveAttribute('aria-pressed', 'true');
	await expect(item).toHaveAttribute('data-shopping', 'needed');
	// Axe at the top of the page, as the other screens (scrolled, fixed bars
	// cover targets on phones).
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);

	await parts.getByRole('link', { name: 'Shopping list' }).click();
	await expect(page).toHaveURL(/\/shopping$/);
	await expect(page.getByRole('heading', { name: 'Shopping list', level: 1 })).toBeVisible();
	const group = page.getByTestId('shopping-group');
	await expect(group).toHaveCount(1);
	await expect(group.getByRole('heading', { name: 'Washing machine' })).toBeVisible();
	const row = group.getByTestId('shopping-item');
	await expect(row).toContainText('Lint filter');
	await expect(row).toContainText('Part no. LF-120');
	await expect(row).toHaveAttribute('data-state', 'needed');
	await expect(page.getByRole('button', { name: 'Print' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Checked off: stays struck through until cleared.
	await row.getByRole('checkbox', { name: 'Bought Lint filter' }).check();
	await expect(row).toHaveAttribute('data-state', 'bought');
	await page.reload();
	await expect(page.getByTestId('shopping-item')).toHaveAttribute('data-state', 'bought');
	await page.getByRole('button', { name: 'Clear checked items' }).click();
	await expect(page.getByText('Nothing to buy.')).toBeVisible();
});

test('readers see the papers and the list but change nothing', async ({ page }) => {
	await signIn(page, READER);
	await page.goto(`${server.url}/device/${washer}`);
	const papers = page.getByTestId('warranty-papers');
	await expect(papers.getByTestId('attachments-receipt')).toContainText('receipt.pdf');
	await expect(papers.getByTestId('upload-receipt')).toHaveCount(0);
	await expect(papers.getByTestId('claim-pack')).toBeVisible();
	await expect(
		page.getByTestId('device-log').getByRole('button', { name: 'Add entry' })
	).toHaveCount(0);
	await expect(
		page.getByTestId('consumables').getByRole('button', { name: 'Add part' })
	).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
});
