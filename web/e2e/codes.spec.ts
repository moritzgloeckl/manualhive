import { readFileSync } from 'node:fs';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf, type FixtureName } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Error-code cards from the fixture manuals' code tables, the
// "It's blinking" keypad on the device page and the cross-device code panel
// on Home — real server, real extraction (no request stubbing).

let server: Server;
let dishwasher: { doc: number; device: number };

/** Uploads a fixture, links it to a new device and waits until it is processed. */
async function addDevice(
	request: APIRequestContext,
	name: FixtureName,
	device: { name: string; brand: string; model: string }
) {
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: name.split('/').pop() ?? name,
				mimeType: 'application/pdf',
				buffer: readFileSync(fixturePdf(name))
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const doc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, { headers: CSRF, data: device });
	expect(dev.status(), await dev.text()).toBe(201);
	const id = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${id}/documents/${doc}`, {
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
			{ timeout: 120_000 }
		)
		.toBe('ready');
	return { doc, device: id };
}

/** Highlighted words on the viewer page: at least one, and all match `word`. */
async function expectOnlyHighlighted(page: Page, word: RegExp) {
	const marks = page.getByTestId('highlight');
	await expect(marks.first()).toBeVisible();
	const words = await marks.evaluateAll((els) => els.map((e) => e.getAttribute('data-word') ?? ''));
	for (const w of words) expect(w, `highlighted words: ${words.join(', ')}`).toMatch(word);
}

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(240_000);
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	dishwasher = await addDevice(request, 'dishwasher-manual.pdf', {
		name: 'Dishwasher',
		brand: 'Bosch',
		model: 'SMV4HCX48E'
	});
	await addDevice(request, 'washing-machine-manual.pdf', {
		name: 'Washing machine',
		brand: 'Miele',
		model: 'WWD320'
	});
	// The dishwasher's error table (page 3) became suggested cards.
	const cards = (await (
		await request.get(`${server.url}/api/devices/${dishwasher.device}/codes`)
	).json()) as { code: string; page_no: number }[];
	expect(cards.map((c) => c.code).sort()).toEqual(['E15', 'E2', 'E20', 'E24']);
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

test('device page → It’s blinking → E2 → only the E2 card → its page with E2 highlighted', async ({
	page
}) => {
	await page.goto(`${server.url}/device/${dishwasher.device}`);
	await page.getByTestId('blinking-button').click();
	await expect(page).toHaveURL(`${server.url}/device/${dishwasher.device}/blinking`);
	await expect(page.getByRole('heading', { name: 'What does the display show?' })).toBeVisible();
	const cards = page.getByTestId('code-card');
	await expect(cards).toHaveCount(4);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// Type E2 on the keypad: the list narrows live (E shows every E code).
	await page.getByRole('button', { name: 'Type E', exact: true }).click();
	await expect(page.getByTestId('code-display')).toContainText('E');
	await expect(cards).toHaveCount(4);
	await page.getByRole('button', { name: 'Type 2', exact: true }).click();
	await expect(page.getByTestId('code-display')).toContainText('E2');
	// Only E2 — not E24 or E20.
	await expect(cards).toHaveCount(1);
	const card = cards.first();
	await expect(card).toHaveAttribute('data-code', 'E2');
	await expect(card).toContainText('Water supply interrupted');
	await expect(card).toContainText('Open the tap fully.');
	await expect(card).toContainText('Suggested');
	await noHorizontalScroll(page);

	// A further digit switches to that code (E24); backspace brings E2 back.
	await page.getByRole('button', { name: 'Type 4', exact: true }).click();
	await expect(cards.first()).toHaveAttribute('data-code', 'E24');
	await page.getByRole('button', { name: 'Delete last character' }).click();
	await expect(cards).toHaveCount(1);
	await expect(cards.first()).toHaveAttribute('data-code', 'E2');

	// Confirm the suggestion (editors).
	await card.getByRole('button', { name: 'Confirm code E2' }).click();
	await expect(card).toHaveAttribute('data-status', 'confirmed');
	await expect(card).not.toContainText('Suggested');

	// "p. 3" opens the viewer on that page with E2 highlighted (E24/E20 not).
	await card.getByTestId('code-page-link').click();
	await expect(page).toHaveURL(`${server.url}/view/${dishwasher.doc}#page=3&search=E2`);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-page', '3');
	await expectOnlyHighlighted(page, /^E2$/);
});

test('Home: type E24 → the code panel lists the dishwasher first', async ({ page }) => {
	await page.goto(server.url + '/');
	const box = page.getByRole('searchbox', { name: 'Search all manuals' });
	await box.pressSequentially('E24', { delay: 30 });
	const panel = page.getByTestId('code-panel');
	await expect(panel).toBeVisible();
	await expect(panel.getByRole('heading')).toContainText('E24');
	const devices = panel.getByTestId('code-device');
	await expect(devices.first()).toHaveAttribute('data-device', 'Dishwasher');
	// The card (meaning, remedy, page) comes before pages that only mention E24.
	const first = devices.first();
	await expect(first.getByTestId('code-panel-card').first()).toContainText('Drain blocked');
	await expect(first.getByTestId('code-panel-card').first()).toContainText('p. 3');
	await expect(first.getByTestId('code-panel-page').first()).toContainText('p. 2');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	await first.getByTestId('code-panel-card').first().click();
	await expect(page).toHaveURL(`${server.url}/view/${dishwasher.doc}#page=3&search=E24`);
	await expectOnlyHighlighted(page, /^E24$/);
});

// Display codes (dE, 4C), two-part (F5 E1) and dotted (F.28) codes,
// typed as printed or without their separator.
test('Home: display, two-part and dotted codes reach the code panel and the search', async ({
	page
}) => {
	test.setTimeout(180_000);
	const washer = await addDevice(page.request, 'codes/washer-display-codes.pdf', {
		name: 'LG washer',
		brand: 'LG',
		model: 'F4WV709P1E'
	});
	await page.goto(server.url + '/');
	const box = page.getByRole('searchbox', { name: 'Search all manuals' });
	const panel = page.getByTestId('code-panel');
	for (const [typed, printed] of [
		['dE', 'dE'],
		['4C', '4C'],
		['F5E1', 'F5 E1'],
		['F5 E1', 'F5 E1'],
		['F28', 'F.28'],
		['F.28', 'F.28']
	] as const) {
		await box.fill('');
		await box.pressSequentially(typed, { delay: 30 });
		await expect(panel, typed).toBeVisible();
		const first = panel.getByTestId('code-device').first();
		await expect(first).toHaveAttribute('data-device', 'LG washer');
		await expect(first.getByTestId('code-panel-card').first()).toContainText('p. 2');
		// The library search's first hit is the table page too.
		await expect(page.locator('a.hit').first(), typed).toContainText(printed);
	}
	await noHorizontalScroll(page);
	// Written as a word, "de" opens no code panel.
	await box.fill('');
	await box.pressSequentially('de', { delay: 30 });
	await expect(page.locator('a.hit').first()).toBeVisible();
	await expect(panel).toHaveCount(0);

	// The card opens the table page with the code highlighted as printed.
	await box.fill('');
	await box.pressSequentially('F5E1', { delay: 30 });
	await panel.getByTestId('code-panel-card').first().click();
	await expect(page).toHaveURL(new RegExp(`/view/${washer.doc}#page=2&search=`));
	await expect(page.getByTestId('highlight').first()).toBeVisible();
});
