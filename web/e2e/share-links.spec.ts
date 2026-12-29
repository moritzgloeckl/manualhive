import { readFileSync } from 'node:fs';
import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page } from '@playwright/test';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin switches share links on, creates a link on a device page,
// and a guest (a fresh browser context: no session, no cookies) opens it,
// reads the household's note and the official link, looks at a manual page
// rendered as an image, and gets the same 404 page once the link is revoked.
// Real server, real PDF rendering.

let server: Server;
let device: number;

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(240_000);
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'dishwasher-manual.pdf',
				mimeType: 'application/pdf',
				buffer: readFileSync(fixturePdf('dishwasher-manual.pdf'))
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const doc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E', serial: 'SN-SECRET-42' }
	});
	expect(dev.status()).toBe(201);
	device = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${device}/documents/${doc}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	const note = await request.post(`${server.url}/api/devices/${device}/notes`, {
		headers: CSRF,
		data: { body: 'Use two tablets, not one.' }
	});
	expect(note.status(), await note.text()).toBe(201);
	const web = await request.post(`${server.url}/api/links`, {
		headers: CSRF,
		data: {
			url: 'https://manuals.example/smv4hcx48e',
			title: 'Bosch online help',
			notes: '',
			timestamps: [],
			doc_type: 'web_manual',
			device_id: device
		}
	});
	expect(web.status(), await web.text()).toBe(201);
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
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

async function guestViolations(page: Page): Promise<string[]> {
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'])
		.analyze();
	return result.violations
		.filter((v) => v.impact === 'serious' || v.impact === 'critical')
		.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(' ')}`));
}

test('a share link from a device page works for a guest until it is revoked', async ({
	page,
	browser
}) => {
	test.setTimeout(120_000);
	await signIn(page);

	// Off by default: the device page explains, an admin switches it on.
	await page.goto(`${server.url}/device/${device}`);
	const box = page.getByTestId('share-links');
	await expect(box.getByTestId('share-links-off')).toBeVisible();
	await page.goto(`${server.url}/manage/settings`);
	const settings = page.getByTestId('share-link-settings');
	await settings.getByRole('checkbox', { name: 'Allow share links' }).check();
	await settings.getByRole('button', { name: 'Save' }).click();
	await expect
		.poll(async () => {
			const r = await page.request.get(`${server.url}/api/settings/share-links`);
			return ((await r.json()) as { enabled: boolean }).enabled;
		})
		.toBe(true);

	// Create a link with the manual files, on the device page.
	await page.goto(`${server.url}/device/${device}`);
	await expect(box.getByRole('heading', { name: 'Share links' })).toBeVisible();
	await box.getByLabel('Who is it for?').fill('Anna (house sitter)');
	await box.getByLabel('Works for').selectOption({ label: '3 days' });
	await box.getByRole('checkbox', { name: /Include the manual files/ }).check();
	await box.getByRole('button', { name: 'Create link' }).click();
	const shown = box.getByTestId('share-link-url');
	await expect(shown).toBeVisible();
	const text = (await shown.textContent()) ?? '';
	const path = /\/s\/[A-Za-z0-9_-]{43}/.exec(text)?.[0];
	expect(path, text).toBeTruthy();
	await expect(box.getByTestId('share-link-list')).toContainText('Anna (house sitter)');
	await noHorizontalScroll(page);

	// The guest: a fresh context, nothing shared with the admin's session.
	const guestContext = await browser.newContext({ viewport: page.viewportSize() ?? undefined });
	const guest = await guestContext.newPage();
	try {
		const res = await guest.goto(`${server.url}${path}`);
		expect(res?.status()).toBe(200);
		const headers = res!.headers();
		expect(headers['x-robots-tag']).toContain('noindex');
		expect(headers['referrer-policy']).toBe('no-referrer');
		expect(headers['cache-control']).toContain('no-store');
		expect(headers['set-cookie']).toBeUndefined();
		await expect(guest.getByRole('heading', { level: 1 })).toContainText('Dishwasher');
		await expect(guest.getByText('Use two tablets, not one.')).toBeVisible();
		await expect(guest.getByRole('link', { name: /Bosch online help/ })).toHaveAttribute(
			'href',
			'https://manuals.example/smv4hcx48e'
		);
		await expect(guest.locator('body')).not.toContainText('SN-SECRET-42');
		await noHorizontalScroll(guest);
		expect(await guestViolations(guest)).toEqual([]);
		expect(await guestContext.cookies()).toEqual([]);

		// A manual page, rendered as an image for this link.
		await guest.locator('a[href*="/manual/"]').first().click();
		const first = guest.getByRole('img', { name: /^Page 1 of/ });
		await expect(first).toBeVisible();
		await expect
			.poll(() => first.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth))
			.toBeGreaterThan(100);
		await noHorizontalScroll(guest);
		expect(await guestViolations(guest)).toEqual([]);
		const manualUrl = guest.url();

		// The editor sees the views, then revokes.
		await page.reload();
		const item = box.getByTestId('share-link-list').locator('li').first();
		await expect(item).toContainText('2 views');
		await item.getByRole('button', { name: 'View log' }).click();
		await expect(box.getByTestId('share-link-log')).toContainText('Manual pages');
		await item.getByRole('button', { name: 'Revoke: Anna (house sitter)' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Revoke' }).click();
		await expect(item).toContainText('Revoked');

		// The guest now gets the same 404 page as for any made-up link.
		const gone = await guest.goto(`${server.url}${path}`);
		expect(gone?.status()).toBe(404);
		const goneBody = await gone!.text();
		await expect(guest.getByRole('heading', { level: 1 })).toHaveText('This link is not available');
		const goneManual = await guest.goto(manualUrl);
		expect(goneManual?.status()).toBe(404);
		const madeUp = await guestContext.request.get(`${server.url}/s/${'A'.repeat(43)}`);
		expect(madeUp.status()).toBe(404);
		expect(await madeUp.text()).toBe(goneBody);
		expect(await guestViolations(guest)).toEqual([]);
	} finally {
		await guestContext.close();
	}
});

// A technician pass from the device page. The editor picks
// "Technician pass", writes a note and includes the manual pages; the
// technician (a fresh context) sees the nameplate photo, brand, model,
// serial number, the fault history without its cost or who did it, and
// the note; the pass is listed with its type and revoked.
test('a technician pass shows the device for one repair visit until it is revoked', async ({
	page,
	browser
}) => {
	test.setTimeout(120_000);
	await signIn(page);
	// Share links were switched on by the test above; make sure.
	const on = await page.request.put(`${server.url}/api/settings/share-links`, {
		headers: CSRF,
		data: { enabled: true }
	});
	expect(on.ok()).toBe(true);
	const photo = await page.request.put(`${server.url}/api/devices/${device}/photo`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'bosch-nameplate.jpg',
				mimeType: 'image/jpeg',
				buffer: readFileSync(fixturePdf('bosch-nameplate.jpg'))
			}
		}
	});
	expect(photo.ok(), await photo.text()).toBe(true);
	const log = await page.request.post(`${server.url}/api/devices/${device}/log`, {
		headers: CSRF,
		data: {
			kind: 'fault',
			date: '2026-12-01',
			description: 'E24: water does not drain',
			cost_cents: 8900,
			currency: 'EUR',
			who: 'Uncle Bob'
		}
	});
	expect(log.status(), await log.text()).toBe(201);

	await page.goto(`${server.url}/device/${device}`);
	const box = page.getByTestId('share-links');
	await expect(box.getByRole('heading', { name: 'Share links' })).toBeVisible();
	await box.getByRole('radio', { name: /Technician pass/ }).check();
	// At most two weeks.
	const options = await box.getByLabel('Works for').locator('option').allTextContents();
	expect(options).toEqual(['1 day', '3 days', '1 week', '2 weeks']);
	await expect(box.getByLabel('Works for')).toHaveValue('7');
	await box.getByLabel('Who is it for?').fill('Bosch service');
	await box
		.getByLabel('Note for the technician (optional)')
		.fill('The fault started after the power cut.');
	await box.getByRole('checkbox', { name: /Include the manual files/ }).check();
	await noHorizontalScroll(page);
	expect(await guestViolations(page)).toEqual([]);
	await box.getByRole('button', { name: 'Create technician pass' }).click();
	await expect(box.getByTestId('share-link-created')).toContainText(
		'Technician pass created for Bosch service'
	);
	await expect(box.getByTestId('share-link-no-public-url')).toBeVisible();
	const text = (await box.getByTestId('share-link-url').textContent()) ?? '';
	const path = /\/s\/[A-Za-z0-9_-]{43}/.exec(text)?.[0];
	expect(path, text).toBeTruthy();
	const item = box
		.getByTestId('share-link-list')
		.locator('li')
		.filter({ hasText: 'Bosch service' });
	await expect(item.getByTestId('share-link-kind')).toHaveText('Technician pass');
	expect(await guestViolations(page)).toEqual([]);

	const guestContext = await browser.newContext({ viewport: page.viewportSize() ?? undefined });
	const guest = await guestContext.newPage();
	try {
		const res = await guest.goto(`${server.url}${path}`);
		expect(res?.status()).toBe(200);
		expect(res!.headers()['x-robots-tag']).toContain('noindex');
		await expect(guest.getByRole('heading', { level: 1 })).toHaveText('Dishwasher');
		await expect(guest.getByText('Technician pass for Bosch service')).toBeVisible();
		await expect(guest.getByText('The fault started after the power cut.')).toBeVisible();
		await expect(guest.locator('dl')).toContainText('SN-SECRET-42');
		await expect(guest.locator('dl')).toContainText('SMV4HCX48E');
		await expect(guest.locator('dl')).toContainText('Bosch');
		await expect(guest.getByText('E24: water does not drain')).toBeVisible();
		const body = guest.locator('body');
		await expect(body).not.toContainText('Uncle Bob');
		await expect(body).not.toContainText('EUR');
		await expect(body).not.toContainText('Use two tablets, not one.');
		// A device photo (no nameplate photo was taken) is captioned as such.
		await expect(guest.getByText('Device photo', { exact: true })).toBeVisible();
		const plate = guest.getByRole('img', { name: 'Device photo of Dishwasher' });
		await expect(plate).toBeVisible();
		await expect
			.poll(() => plate.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth))
			.toBeGreaterThan(10);
		await expect(guest.getByRole('link', { name: /Bosch online help/ })).toBeVisible();
		await expect(guest.locator('a[href*="/manual/"]').first()).toBeVisible();
		await noHorizontalScroll(guest);
		expect(await guestViolations(guest)).toEqual([]);
		expect(await guestContext.cookies()).toEqual([]);

		// Revoked: the page and the photo are gone at once.
		await page.reload();
		await item.getByRole('button', { name: 'Revoke: Bosch service' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Revoke' }).click();
		await expect(item).toContainText('Revoked');
		const gone = await guest.goto(`${server.url}${path}`);
		expect(gone?.status()).toBe(404);
		const goneBody = await gone!.text();
		const gonePhoto = await guestContext.request.get(`${server.url}${path}/nameplate`);
		expect(gonePhoto.status()).toBe(404);
		expect(await gonePhoto.text()).toBe(goneBody);
		expect(await guestViolations(guest)).toEqual([]);
	} finally {
		await guestContext.close();
	}
});
