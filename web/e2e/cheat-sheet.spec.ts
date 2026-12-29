import { readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Device page → cheat sheet (editor view, AI off) → print preview,
// with the PDF one page long — real server, real extraction, no stubbing.

let server: Server;
let device = 0;
let doc = 0;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const name = 'dishwasher-manual.pdf';
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: { name, mimeType: 'application/pdf', buffer: readFileSync(fixturePdf(name)) }
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	doc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	device = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${device}/documents/${doc}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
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
	// A card on no page of the manual: never on the sheet.
	const own = await request.post(`${server.url}/api/devices/${device}/codes`, {
		headers: CSRF,
		data: { code: 'Z99', meaning: 'Not in the manual' }
	});
	expect(own.status(), await own.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test.beforeEach(async ({ page }) => {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
});

test('device page → cheat sheet → print preview', async ({ page }) => {
	await page.goto(`${server.url}/device/${device}`);
	await page.getByTestId('cheat-card').getByRole('link', { name: 'Open the cheat sheet' }).click();
	await expect(page).toHaveURL(`${server.url}/device/${device}/cheat-sheet`);
	await expect(page.getByRole('heading', { name: 'Cheat sheet', level: 1 })).toBeVisible();

	const sheet = page.getByTestId('cheat-sheet');
	const codes = sheet.getByRole('region', { name: 'Error codes' });
	await expect(codes).toContainText('E2');
	await expect(codes).toContainText('E24');
	await expect(sheet).not.toContainText('Z99');
	// Editors see where each line stands; the AI is off.
	await expect(codes).toContainText('Suggested card, not yet confirmed');
	await expect(page.getByText(/Key functions are written by the AI when/)).toBeVisible();
	expect(await seriousViolations(page), 'editor').toEqual([]);
	await noHorizontalScroll(page);

	// Every line links to its manual page.
	const pageLinks = sheet.locator('a.page');
	const count = await pageLinks.count();
	expect(count).toBeGreaterThan(0);
	for (let i = 0; i < count; i++) {
		await expect(pageLinks.nth(i)).toHaveAttribute('href', new RegExp(`/view/${doc}#page=\\d+`));
	}

	// Hide E20: gone from the print preview, still listed for the editor.
	const e20 = codes.locator('li', { hasText: 'E20' });
	await e20.getByRole('button', { name: /Hide/ }).click();
	await expect(e20).toContainText('Hidden');

	await page.getByRole('button', { name: 'Print preview' }).click();
	await expect(page.getByRole('button', { name: 'Print preview' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await expect(sheet).not.toContainText('Suggested card');
	await expect(codes).toContainText('E24');
	await expect(codes).not.toContainText('E20');
	expect(await seriousViolations(page), 'preview').toEqual([]);
	await noHorizontalScroll(page);

	// Printed: the app chrome and the controls are left out.
	await page.emulateMedia({ media: 'print' });
	await expect(page.getByRole('button', { name: 'Print', exact: true })).toBeHidden();
	await expect(sheet).toBeVisible();
	await noHorizontalScroll(page);
	await page.emulateMedia({ media: 'screen' });

	// The PDF: one page in both paper sizes, without the hidden line.
	for (const [label, size] of [
		['PDF (A4)', '595 842'],
		['PDF (Letter)', '612 792']
	]) {
		const href = await page.getByRole('link', { name: label }).getAttribute('href');
		const res = await page.request.get(new URL(href ?? '', server.url).toString());
		expect(res.status()).toBe(200);
		expect(res.headers()['content-type']).toBe('application/pdf');
		const body = (await res.body()).toString('latin1');
		expect(body.match(/\/Type \/Page /g)?.length, label).toBe(1);
		expect(body).toContain(`/MediaBox [0 0 ${size}]`);
	}
});
