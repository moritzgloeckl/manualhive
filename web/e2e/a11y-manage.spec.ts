import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, addFixtureLibrary, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The import and management screens have no serious/critical axe
// violations, in light and dark mode, with content on them: an Inbox item
// with suggestions, a location, a house essential, a reader account and
// upload items with progress.
let server: Server;
let deviceId: number;

async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`), fullPage: true });
}

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ deviceId } = await addFixtureLibrary(request, server.url));
	const inboxDoc = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'Siemens_WM14N2G1_Gebrauchsanleitung.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(['Siemens WM14N2G1', 'Washing machine', 'Instructions for use'])
			}
		}
	});
	expect(inboxDoc.status(), await inboxDoc.text()).toBe(201);
	const kitchen = await request.post(`${server.url}/api/locations`, {
		headers: CSRF,
		data: { name: 'Kitchen' }
	});
	const kitchenId = ((await kitchen.json()) as { id: number }).id;
	await request.post(`${server.url}/api/locations`, {
		headers: CSRF,
		data: { name: 'Under the sink', parent_id: kitchenId }
	});
	await request.put(`${server.url}/api/devices/${deviceId}`, {
		headers: CSRF,
		data: { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E', location_id: kitchenId }
	});
	await request.post(`${server.url}/api/house-essentials`, {
		headers: CSRF,
		data: { title: 'Water shut-off', body: 'Blue valve under the kitchen sink.' }
	});
	const reader = await request.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { username: 'kid', password: 'reader-password', role: 'reader' }
	});
	expect(reader.status()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

async function signIn(page: Page, username = ADMIN.username, password = ADMIN.password) {
	await page.goto(server.url + '/login');
	await page.getByLabel('Username').fill(username);
	await page.getByLabel('Password').fill(password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
}

/**
 * Runs the axe scan with the page scrolled to the top, then restores the
 * scroll position for the screenshot. Scrolled down, a button of the card
 * above can sit right at the sticky top bar's edge with a few pixels showing,
 * which axe reports as a too-small target; whether that happens depends only
 * on font metrics (it did on CI's fonts, not on ours), not on the page.
 */
async function check(page: Page, name: string) {
	const y = await page.evaluate(() => window.scrollY);
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page), name).toEqual([]);
	await page.evaluate((top) => window.scrollTo(0, top), y);
	await noHorizontalScroll(page);
	await shot(page, name);
}

for (const scheme of ['light', 'dark'] as const) {
	test.describe(`${scheme} mode`, () => {
		test.use({ colorScheme: scheme });

		test('import and management screens are accessible', async ({ page }) => {
			await signIn(page);

			await page.goto(server.url + '/import');
			await expect(page.getByRole('heading', { name: 'Import manuals', level: 1 })).toBeVisible();
			await page.getByTestId('file-input').setInputFiles([
				{ name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('not a manual') },
				{
					name: 'Bosch_KGN39_manual.pdf',
					mimeType: 'application/pdf',
					buffer: textPdf(['Bosch KGN39VLEB', `Fridge ${scheme}`])
				}
			]);
			await expect(page.getByTestId('upload').first()).toHaveAttribute('data-state', 'rejected');
			await expect(page.getByTestId('upload').nth(1)).toHaveAttribute(
				'data-state',
				/processing|done/
			);
			await page.getByLabel('Link to the PDF').fill('nope');
			await page.getByRole('button', { name: 'Import', exact: true }).click();
			await expect(page.locator('#url-error')).toBeVisible();
			await check(page, `${scheme}-import`);

			await page.goto(server.url + '/inbox');
			const item = page.getByTestId('inbox-item').filter({ hasText: 'Siemens_WM14N2G1' });
			await expect(item.getByTestId('suggestion').first()).toHaveText('Siemens');
			await check(page, `${scheme}-inbox`);
			await item.getByRole('button', { name: 'Edit before adding' }).click();
			await expect(item.getByLabel('Model')).toHaveValue('WM14N2G1');
			await check(page, `${scheme}-inbox-edit`);
			await item.getByRole('button', { name: 'Cancel' }).click();
			await item.getByRole('button', { name: 'Add to another device' }).click();
			await item.getByRole('button', { name: 'Add to device' }).click();
			await expect(item.getByText('Please choose a device.')).toBeVisible();
			await check(page, `${scheme}-inbox-assign`);
			await item.getByRole('button', { name: 'Cancel' }).click();

			// The confirmation dialog (cancelled).
			await item.getByRole('button', { name: 'Delete document' }).click();
			const dialog = page.getByRole('dialog', { name: 'Are you sure?' });
			await expect(dialog).toBeVisible();
			await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
			expect(await seriousViolations(page), 'confirm').toEqual([]);
			await shot(page, `${scheme}-confirm`);
			await page.keyboard.press('Escape');
			await expect(dialog).toBeHidden();
			await expect(item).toBeVisible();

			for (const [route, heading, name] of [
				['/manage', 'Manage', 'manage'],
				['/manage/devices', 'Devices', 'devices'],
				['/manage/devices/new', 'New device', 'device-new'],
				[`/manage/devices/${deviceId}`, 'Edit Dishwasher', 'device-edit'],
				['/manage/locations', 'Locations', 'locations'],
				['/manage/essentials', 'House essentials', 'essentials'],
				['/manage/users', 'People and roles', 'users'],
				['/manage/settings', 'Settings', 'settings'],
				['/manage/pdf-folder', 'PDF folder', 'pdf-folder'],
				['/manage/ledger', 'Internet activity', 'ledger'],
				['/manage/recalls', 'Recalls', 'recalls'],
				['/manage/ai', 'AI', 'ai'],
				['/account', 'Your account', 'account']
			] as const) {
				await page.goto(server.url + route);
				await expect(page.getByRole('heading', { name: heading, level: 1 })).toBeVisible();
				await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
				await check(page, `${scheme}-${name}`);
			}

			// Inline validation states.
			await page.goto(server.url + '/manage/devices/new');
			await page.getByLabel('Purchased on').fill('2024-02-30');
			await page.getByRole('button', { name: 'Add device' }).click();
			await expect(page.locator('#dev-name-error')).toHaveText('Please enter a name.');
			await check(page, `${scheme}-device-new-errors`);
			await page.goto(server.url + '/manage/locations');
			await page.getByRole('button', { name: 'Edit Kitchen' }).click();
			await expect(page.getByLabel('Name').first()).toHaveValue('Kitchen');
			await check(page, `${scheme}-locations-edit`);
		});

		test('the 403 page for readers is accessible', async ({ page }) => {
			await signIn(page, 'kid', 'reader-password');
			await page.goto(server.url + '/manage/settings');
			await expect(
				page.getByRole('heading', { name: 'Not available for your account' })
			).toBeVisible();
			await check(page, `${scheme}-403`);
		});
	});
}

test('management pages: device create, edit and delete', async ({ page }) => {
	await signIn(page);
	await page.goto(server.url + '/manage/devices/new');
	await page.getByLabel('Name', { exact: true }).fill('Fridge');
	await page.getByLabel('Brand').fill('Liebherr');
	await page.getByLabel('Location').selectOption({ label: 'Kitchen' });
	await page.getByRole('button', { name: 'Add device' }).click();
	await expect(page.getByRole('heading', { name: 'Fridge', level: 1 })).toBeVisible();
	await page.getByRole('link', { name: 'Edit device' }).click();
	await page.getByLabel('Model').fill('CNef 4835');
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(page.getByRole('status')).toHaveText('Saved.');
	await page.getByRole('button', { name: 'Delete device' }).click();
	const dialog = page.getByRole('dialog');
	await dialog.getByRole('button', { name: 'Delete device' }).click();
	await expect(page.getByRole('heading', { name: 'Devices', level: 1 })).toBeVisible();
	await expect(page.getByRole('link', { name: /Fridge/ })).toHaveCount(0);
	await expect(page.getByRole('link', { name: /Dishwasher/ })).toBeVisible();
});
