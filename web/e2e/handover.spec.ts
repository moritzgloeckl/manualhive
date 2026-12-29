import { readFileSync } from 'node:fs';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, addFixtureLibrary, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Manage → Print & handover → make the house binder → the PDF
// downloads. No public address is saved, so the page offers the address it
// was opened at for the QR codes.
let server: Server;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const { docId, deviceId } = await addFixtureLibrary(request, server.url);
	const kitchen = await request.post(`${server.url}/api/locations`, {
		headers: CSRF,
		data: { name: 'Kitchen' }
	});
	expect(kitchen.status(), await kitchen.text()).toBe(201);
	const kitchenId = ((await kitchen.json()) as { id: number }).id;
	const moved = await request.put(`${server.url}/api/devices/${deviceId}`, {
		headers: CSRF,
		data: { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E', location_id: kitchenId }
	});
	expect(moved.ok(), await moved.text()).toBe(true);
	const pin = await request.post(`${server.url}/api/devices/${deviceId}/pins`, {
		headers: CSRF,
		data: { document_id: docId, page_no: 1, title: 'Descaling' }
	});
	expect(pin.status(), await pin.text()).toBe(201);
	await request.post(`${server.url}/api/house-essentials`, {
		headers: CSRF,
		data: { title: 'Water shut-off', body: 'Blue valve under the kitchen sink.' }
	});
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

test('print & handover: make the house binder and download it', async ({ page }) => {
	test.setTimeout(120_000);
	await signIn(page);
	await page.goto(server.url + '/manage');
	await page.getByRole('link', { name: /Print & handover/ }).click();
	await expect(page.getByRole('heading', { level: 1, name: 'Print & handover' })).toBeVisible();

	// No public address yet: the address the page was opened at is offered.
	const address = page.getByLabel('Address', { exact: true });
	await expect(address).toHaveValue(server.url);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await page.getByLabel('Household name').fill('The Testers home');
	await page.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(page.getByText('Saved.')).toBeVisible();

	await page.getByRole('button', { name: 'Make the binder' }).click();
	const link = page.getByTestId('binder-download');
	await expect(link).toBeVisible({ timeout: 60_000 });
	await expect(link).toHaveText(/House binder - The Testers home - \d{4}-\d{2}-\d{2}\.pdf/);
	// Phones: fields scrolled under the fixed top bar count as obscured.
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// (An ASCII household name: this headless Chromium ignores a non-ASCII
	// filename* and suggests "download"; real browsers do not.)
	const [download] = await Promise.all([page.waitForEvent('download'), link.click()]);
	expect(download.suggestedFilename()).toMatch(/^House binder - .*\.pdf$/);
	const path = await download.path();
	const pdf = readFileSync(path);
	expect(pdf.subarray(0, 5).toString('latin1')).toBe('%PDF-');
	// Cover, essentials and one page for the dishwasher.
	const pages = pdf.toString('latin1').match(/\/Type\s*\/Page(?![s\w])/g) ?? [];
	expect(pages.length).toBe(3);
});
