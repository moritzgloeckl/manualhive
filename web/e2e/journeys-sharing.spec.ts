import { readFileSync } from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import AxeBuilder from '@axe-core/playwright';
import { expect, test, type APIRequestContext, type Browser, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { textPdf } from './support/pdf';
import {
	ADMIN,
	CSRF,
	addFixtureLibrary,
	noHorizontalScroll,
	openMenu,
	setupAdmin,
	viewerCloseSheet
} from './support/seed';
import { startServer, type Server } from './support/server';

// The sharing and spaces journeys, at 390 px
// and 1440 px, each against a fresh real server.
// (a) An admin adds "Holiday flat" and a person who is a member of that
//     space only: they see only its devices, and search, Ask and error
//     codes find nothing of Home.
// (b) An admin switches share links on; an editor shares a location with
//     its files; a guest (new context, no cookies) sees notes, house
//     essentials, official links and page images but no receipt and no
//     price; revoked, the guest gets the 404.
// (c) A technician pass for one device shows the serial number, the photo
//     and the fault history; an ordinary link for the same device does not.
// (d) A highlight and a sticky note survive a reload and re-processing; a
//     reader sees but cannot change them; a guest never sees them.

test.describe.configure({ mode: 'serial' });

type Who = { username: string; password: string };
const FLAT = { username: 'flatmember', password: 'holiday flat key 1' };
const EDITOR = { username: 'eddie', password: 'editor password 77' };
const READER = { username: 'rita', password: 'reader password 88' };

/** Signs `who` in on `page` with a fresh cookie (and leaves the app, so the
 * next navigation loads it again, even to the same address). */
async function signIn(page: Page, server: Server, who: Who) {
	await page.goto('about:blank');
	await page.context().clearCookies();
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: who
	});
	expect(res.ok(), await res.text()).toBe(true);
}

async function createUser(request: APIRequestContext, server: Server, who: Who, role: string) {
	const res = await request.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...who, role }
	});
	expect(res.status(), await res.text()).toBe(201);
}

async function json<T>(res: Awaited<ReturnType<APIRequestContext['get']>>): Promise<T> {
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

/** Uploads a one-page text PDF; returns its id once it is processed. */
async function uploadText(
	request: APIRequestContext,
	server: Server,
	name: string,
	lines: string[]
): Promise<number> {
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: { name, mimeType: 'application/pdf', buffer: textPdf(lines, lines[0]) }
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const id = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await waitReady(request, server, id);
	return id;
}

async function waitReady(request: APIRequestContext, server: Server, doc: number) {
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
}

async function linkDoc(request: APIRequestContext, server: Server, device: number, doc: number) {
	const res = await request.put(`${server.url}/api/devices/${device}/documents/${doc}`, {
		headers: CSRF
	});
	expect(res.status()).toBe(204);
}

async function shareLinksOn(request: APIRequestContext, server: Server) {
	const on = await request.put(`${server.url}/api/settings/share-links`, {
		headers: CSRF,
		data: { enabled: true }
	});
	expect(on.ok(), await on.text()).toBe(true);
}

/** Serious or critical axe findings on a guest page (no app shell). */
async function guestViolations(page: Page): Promise<string[]> {
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'])
		.analyze();
	return result.violations
		.filter((v) => v.impact === 'serious' || v.impact === 'critical')
		.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(' ')}`));
}

/** A guest: a new browser context without any cookie, at the page's size. */
async function guestPage(browser: Browser, page: Page) {
	const context = await browser.newContext({ viewport: page.viewportSize() ?? undefined });
	return { context, guest: await context.newPage() };
}

/** The `/s/...` path in a created link's shown address. */
async function createdPath(page: Page): Promise<string> {
	const text = (await page.getByTestId('share-link-url').textContent()) ?? '';
	const path = /\/s\/[A-Za-z0-9_-]{43}/.exec(text)?.[0];
	expect(path, text).toBeTruthy();
	return path!;
}

/** The device names on Manage › Devices. */
async function deviceNames(page: Page, server: Server): Promise<string[]> {
	await page.goto(`${server.url}/manage/devices`);
	await expect(page.getByRole('heading', { name: 'Devices', level: 1 })).toBeVisible();
	await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
	return (await page.locator('main .row-title').allTextContents()).map((s) => s.trim()).sort();
}

/** A local OpenAI-compatible fake that records every prompt and declines. */
async function fakeModel() {
	const prompts: string[] = [];
	const fake = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			prompts.push(body);
			const model = (JSON.parse(body || '{}') as { model?: string }).model ?? 'm';
			res.writeHead(200, { 'content-type': 'text/event-stream' });
			const chunk = { model, choices: [{ index: 0, delta: { content: 'NOT_IN_MANUALS' } }] };
			res.write(`data: ${JSON.stringify(chunk)}\n\n`);
			res.write(
				`data: ${JSON.stringify({ model, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] })}\n\n`
			);
			res.end('data: [DONE]\n\n');
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	return {
		url: `http://127.0.0.1:${(fake.address() as AddressInfo).port}`,
		prompts,
		close: () => new Promise((r) => fake.close(r))
	};
}

/** The pages Ask retrieved for `question` (its first server-sent event). */
async function askPages(page: Page, server: Server, question: string): Promise<string> {
	const res = await page.request.post(`${server.url}/api/ask`, {
		headers: CSRF,
		data: { question }
	});
	expect(res.status(), await res.text()).toBe(200);
	const text = await res.text();
	const data = /event: pages\ndata: (.*)\n/.exec(text)?.[1];
	expect(data, text).toBeTruthy();
	return data!;
}

test('(a) a member of only the holiday flat sees nothing of Home', async ({ page, playwright }) => {
	test.setTimeout(240_000);
	const server = await startServer();
	const setup = await playwright.request.newContext();
	const model = await fakeModel();
	try {
		await setupAdmin(setup, server.url);
		await addFixtureLibrary(setup, server.url);
		// Ask on, with the local fake model: retrieval decides what it sees.
		const p = await setup.post(`${server.url}/api/ai/providers`, {
			headers: CSRF,
			data: { kind: 'openai', name: 'Home server', base_url: model.url }
		});
		expect(p.status(), await p.text()).toBe(201);
		const provider = ((await p.json()) as { id: number }).id;
		const ai = await setup.put(`${server.url}/api/settings/ai`, {
			headers: CSRF,
			data: {
				enabled: true,
				features: { ask: true },
				roles: { chat: { provider_id: provider, model: 'answer-8b' } }
			}
		});
		expect(ai.ok(), await ai.text()).toBe(true);

		// Manage › Spaces: the admin adds "Holiday flat".
		await signIn(page, server, ADMIN);
		await page.goto(`${server.url}/manage`);
		await page.getByRole('link', { name: /^Spaces/ }).click();
		await expect(page.getByRole('heading', { name: 'Spaces', level: 1 })).toBeVisible();
		await page.getByLabel('Name', { exact: true }).fill('Holiday flat');
		await page.getByRole('button', { name: 'Add space' }).click();
		await expect(
			page.getByRole('status').filter({ hasText: 'Added “Holiday flat”.' })
		).toBeVisible();
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		// Manage › People: a member of the flat only.
		await page.goto(`${server.url}/manage/users`);
		await expect(page.getByRole('heading', { name: 'People and roles', level: 1 })).toBeVisible();
		await page.getByLabel('Username').fill(FLAT.username);
		await page.getByLabel('Password', { exact: true }).fill(FLAT.password);
		await page.getByRole('radio', { name: /^Editor/ }).check();
		const spaces = page.getByTestId('new-user-spaces');
		await spaces.getByLabel('Home').selectOption('');
		await spaces.getByLabel('Holiday flat').selectOption('editor');
		await page.getByRole('button', { name: 'Add person' }).click();
		await expect(
			page.getByRole('status').filter({ hasText: `Added ${FLAT.username}.` })
		).toBeVisible();
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		// A device in the flat (the admin works in both spaces).
		const list = await json<{ id: number; name: string }[]>(
			await page.request.get(`${server.url}/api/spaces`)
		);
		const flat = list.find((s) => s.name === 'Holiday flat')!;
		const boiler = await page.request.post(`${server.url}/api/devices`, {
			headers: CSRF,
			data: { name: 'Flat boiler', space_id: flat.id }
		});
		expect(boiler.status(), await boiler.text()).toBe(201);
		expect(await deviceNames(page, server)).toEqual(['Dishwasher', 'Flat boiler']);
		// The admin's Ask finds the dishwasher page (the control).
		expect(await askPages(page, server, 'What does error E24 mean?')).toContain('Dishwasher');

		// The flat's member: only the flat's device, no switcher.
		await signIn(page, server, FLAT);
		expect(await deviceNames(page, server)).toEqual(['Flat boiler']);
		await openMenu(page);
		await expect(page.getByTestId('space-switcher').filter({ visible: true })).toHaveCount(0);

		// Search finds nothing of Home.
		await page.goto(`${server.url}/`);
		const box = page.getByRole('searchbox', { name: 'Search all manuals' });
		await box.pressSequentially('descale', { delay: 30 });
		await expect(page.getByTestId('search-none')).toContainText('No pages match "descale".');
		await expect(page.locator('a.hit')).toHaveCount(0);
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);
		const search = await json<{ hits: unknown[] }>(
			await page.request.get(`${server.url}/api/search?q=E24`)
		);
		expect(search.hits).toEqual([]);

		// Error codes: nothing.
		const codes = await json<{ devices: unknown[]; other_pages: unknown[] }>(
			await page.request.get(`${server.url}/api/codes/E24`)
		);
		expect(codes.devices).toEqual([]);
		expect(codes.other_pages).toEqual([]);

		// Ask: no page of Home is retrieved, and none reaches the model.
		const before = model.prompts.length;
		const pages = await askPages(page, server, 'What does error E24 mean?');
		expect((JSON.parse(pages) as { pages: unknown[] }).pages).toEqual([]);
		expect(pages).not.toContain('Dishwasher');
		for (const prompt of model.prompts.slice(before)) {
			expect(prompt).not.toMatch(/drain|Dishwasher|descale/i);
		}

		// Home's device by id: not found.
		const homeDevices = await json<{ id: number; name: string }[]>(
			await setup.get(`${server.url}/api/devices`)
		);
		const dishwasher = homeDevices.find((d) => d.name === 'Dishwasher')!;
		const byId = await page.request.get(`${server.url}/api/devices/${dishwasher.id}`);
		expect(byId.status()).toBe(404);
	} finally {
		await setup.dispose();
		await model.close();
		await server.stop();
	}
});

test('(b) an editor shares a location with a guest until it is revoked', async ({
	page,
	browser,
	playwright
}) => {
	test.setTimeout(240_000);
	const server = await startServer();
	const setup = await playwright.request.newContext();
	try {
		await setupAdmin(setup, server.url);
		await createUser(setup, server, EDITOR, 'editor');
		const kitchen = await json<{ id: number }>(
			await setup.post(`${server.url}/api/locations`, {
				headers: CSRF,
				data: { name: 'Kitchen' }
			})
		);
		const dev = await json<{ id: number }>(
			await setup.post(`${server.url}/api/devices`, {
				headers: CSRF,
				data: {
					name: 'Dishwasher',
					brand: 'Bosch',
					model: 'SMV4HCX48E',
					location_id: kitchen.id,
					price_cents: 64900,
					currency: 'EUR',
					seller: 'Elektro Maier'
				}
			})
		);
		const manual = await uploadText(setup, server, 'dishwasher-manual.pdf', [
			'Dishwasher manual',
			'Clean the filter every week.'
		]);
		await linkDoc(setup, server, dev.id, manual);
		const receipt = await uploadText(setup, server, 'receipt.pdf', [
			'Receipt Elektro Maier',
			'Dishwasher 649,00 EUR'
		]);
		const typed = await setup.put(`${server.url}/api/documents/${receipt}`, {
			headers: CSRF,
			data: { title: 'Receipt from Elektro Maier', doc_type: 'receipt' }
		});
		expect(typed.ok(), await typed.text()).toBe(true);
		await linkDoc(setup, server, dev.id, receipt);
		const note = await setup.post(`${server.url}/api/devices/${dev.id}/notes`, {
			headers: CSRF,
			data: { body: 'Use two tablets, not one.' }
		});
		expect(note.status(), await note.text()).toBe(201);
		const essential = await setup.post(`${server.url}/api/house-essentials`, {
			headers: CSRF,
			data: {
				title: 'Water main',
				body: 'Under the kitchen sink, turn clockwise.',
				location_id: kitchen.id,
				sort: 0
			}
		});
		expect(essential.status(), await essential.text()).toBe(201);
		const web = await setup.post(`${server.url}/api/links`, {
			headers: CSRF,
			data: {
				url: 'https://manuals.example/smv4hcx48e',
				title: 'Bosch online help',
				notes: '',
				timestamps: [],
				doc_type: 'web_manual',
				device_id: dev.id
			}
		});
		expect(web.status(), await web.text()).toBe(201);

		// The admin switches share links on in Manage › Settings.
		await signIn(page, server, ADMIN);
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

		// The editor shares the kitchen, with the manual files.
		await signIn(page, server, EDITOR);
		await page.goto(`${server.url}/manage/locations`);
		await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
		await page.getByRole('button', { name: 'Share Kitchen' }).click();
		const share = page.getByTestId('share-links');
		await share.getByLabel('Who is it for?').fill('Sam (house sitter)');
		await share.getByLabel('Works for').selectOption({ label: '1 week' });
		await share.getByRole('checkbox', { name: /Include the manual files/ }).check();
		await share.getByRole('button', { name: 'Create link' }).click();
		const path = await createdPath(page);
		await expect(share.getByTestId('share-link-list')).toContainText('Sam (house sitter)');
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		const { context, guest } = await guestPage(browser, page);
		try {
			const res = await guest.goto(`${server.url}${path}`);
			expect(res?.status()).toBe(200);
			expect(res!.headers()['x-robots-tag']).toContain('noindex');
			expect(res!.headers()['referrer-policy']).toBe('no-referrer');
			expect(res!.headers()['set-cookie']).toBeUndefined();
			const body = guest.locator('body');
			await expect(guest.getByRole('heading', { level: 1 })).toContainText('Kitchen');
			await expect(body).toContainText('Use two tablets, not one.');
			await expect(body).toContainText('Water main');
			await expect(body).toContainText('Under the kitchen sink, turn clockwise.');
			await expect(guest.getByRole('link', { name: /Bosch online help/ })).toHaveAttribute(
				'href',
				'https://manuals.example/smv4hcx48e'
			);
			// No receipt, no price, no seller.
			for (const secret of ['Receipt', 'Elektro Maier', '649', 'EUR']) {
				await expect(body).not.toContainText(secret);
			}
			await expect(guest.locator(`a[href*="/manual/${receipt}"]`)).toHaveCount(0);
			const receiptPage = await context.request.get(`${server.url}${path}/manual/${receipt}`);
			expect(receiptPage.status()).toBe(404);
			await noHorizontalScroll(guest);
			expect(await guestViolations(guest)).toEqual([]);

			// The manual's page images.
			await guest.locator(`a[href*="/manual/${manual}"]`).first().click();
			const img = guest.getByRole('img', { name: /^Page 1 of/ });
			await expect(img).toBeVisible();
			await expect
				.poll(() => img.evaluate((i: HTMLImageElement) => i.complete && i.naturalWidth))
				.toBeGreaterThan(100);
			await noHorizontalScroll(guest);
			expect(await guestViolations(guest)).toEqual([]);
			expect(await context.cookies()).toEqual([]);

			// The editor revokes it; the guest gets the 404 everywhere.
			await page.reload();
			await page.getByRole('button', { name: 'Share Kitchen' }).click();
			const item = share.getByTestId('share-link-list').locator('li').first();
			await item.getByRole('button', { name: 'Revoke: Sam (house sitter)' }).click();
			await page.getByRole('dialog').getByRole('button', { name: 'Revoke' }).click();
			await expect(item).toContainText('Revoked');
			const gone = await guest.goto(`${server.url}${path}`);
			expect(gone?.status()).toBe(404);
			await expect(guest.getByRole('heading', { level: 1 })).toHaveText(
				'This link is not available'
			);
			const goneImage = await context.request.get(`${server.url}${path}/manual/${manual}/page/1`);
			expect(goneImage.status()).toBe(404);
			expect(await guestViolations(guest)).toEqual([]);
		} finally {
			await context.close();
		}
	} finally {
		await setup.dispose();
		await server.stop();
	}
});

test('(c) a technician pass shows serial, photo and faults; an ordinary link does not', async ({
	page,
	browser,
	playwright
}) => {
	test.setTimeout(240_000);
	const server = await startServer();
	const setup = await playwright.request.newContext();
	try {
		await setupAdmin(setup, server.url);
		await shareLinksOn(setup, server);
		const dev = await json<{ id: number }>(
			await setup.post(`${server.url}/api/devices`, {
				headers: CSRF,
				data: { name: 'Washer', brand: 'Bosch', model: 'WAX32M', serial: 'SN-WASH-4711' }
			})
		);
		const photo = await setup.put(`${server.url}/api/devices/${dev.id}/photo`, {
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
		const log = await setup.post(`${server.url}/api/devices/${dev.id}/log`, {
			headers: CSRF,
			data: {
				kind: 'fault',
				date: '2026-12-01',
				description: 'Drum stops at max spin',
				cost_cents: 12000,
				currency: 'EUR',
				who: 'Uncle Bob'
			}
		});
		expect(log.status(), await log.text()).toBe(201);
		// An ordinary link for the same device (through the API).
		const plain = await json<{ path: string }>(
			await setup.post(`${server.url}/api/share-links`, {
				headers: CSRF,
				data: { device_id: dev.id, recipient: 'Neighbour', expires_in_days: 3 }
			})
		);

		// The technician pass, from the device page.
		await signIn(page, server, ADMIN);
		await page.goto(`${server.url}/device/${dev.id}`);
		const box = page.getByTestId('share-links');
		await expect(box.getByRole('heading', { name: 'Share links' })).toBeVisible();
		await box.getByRole('radio', { name: /Technician pass/ }).check();
		await box.getByLabel('Who is it for?').fill('Bosch service');
		await box
			.getByLabel('Note for the technician (optional)')
			.fill('It started after the power cut.');
		await box.getByRole('button', { name: 'Create technician pass' }).click();
		const pass = await createdPath(page);
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		const { context, guest } = await guestPage(browser, page);
		try {
			// The pass: serial, photo, fault history (without cost or who).
			const res = await guest.goto(`${server.url}${pass}`);
			expect(res?.status()).toBe(200);
			await expect(guest.getByRole('heading', { level: 1 })).toHaveText('Washer');
			await expect(guest.locator('dl')).toContainText('SN-WASH-4711');
			await expect(guest.getByText('Drum stops at max spin')).toBeVisible();
			await expect(guest.getByText('It started after the power cut.')).toBeVisible();
			const img = guest.getByRole('img', { name: 'Device photo of Washer' });
			await expect(img).toBeVisible();
			await expect
				.poll(() => img.evaluate((i: HTMLImageElement) => i.complete && i.naturalWidth))
				.toBeGreaterThan(10);
			for (const secret of ['Uncle Bob', 'EUR', '120']) {
				await expect(guest.locator('body')).not.toContainText(secret);
			}
			expect((await context.request.get(`${server.url}${pass}/nameplate`)).status()).toBe(200);
			await noHorizontalScroll(guest);
			expect(await guestViolations(guest)).toEqual([]);

			// The ordinary link: the device, but no serial, photo or faults.
			const other = await guest.goto(`${server.url}${plain.path}`);
			expect(other?.status()).toBe(200);
			await expect(guest.getByRole('heading', { level: 1 })).toContainText('Washer');
			const body = guest.locator('body');
			await expect(body).not.toContainText('SN-WASH-4711');
			await expect(body).not.toContainText('Drum stops at max spin');
			await expect(guest.getByRole('img')).toHaveCount(0);
			const noPhoto = await context.request.get(`${server.url}${plain.path}/nameplate`);
			expect(noPhoto.status()).toBe(404);
			await noHorizontalScroll(guest);
			expect(await guestViolations(guest)).toEqual([]);
			expect(await context.cookies()).toEqual([]);
		} finally {
			await context.close();
		}
	} finally {
		await setup.dispose();
		await server.stop();
	}
});

test('(d) highlights and sticky notes survive reprocessing, readers only read, guests never see them', async ({
	page,
	browser,
	playwright
}) => {
	test.setTimeout(240_000);
	const server = await startServer();
	const setup = await playwright.request.newContext();
	try {
		await setupAdmin(setup, server.url);
		await createUser(setup, server, EDITOR, 'editor');
		await createUser(setup, server, READER, 'reader');
		await shareLinksOn(setup, server);
		const doc = await uploadText(setup, server, 'kettle-care.pdf', [
			'Kettle care',
			'Descale the kettle every month with citric acid.',
			'Never fill above the maximum mark.'
		]);
		const dev = await json<{ id: number }>(
			await setup.post(`${server.url}/api/devices`, {
				headers: CSRF,
				data: { name: 'Kettle' }
			})
		);
		await linkDoc(setup, server, dev.id, doc);

		const openViewer = async () => {
			await page.goto(`${server.url}/view/${doc}#page=1`);
			await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
		};
		const marksList = async () => {
			const toggle = page.getByRole('button', { name: 'This page', exact: true });
			if (await toggle.isVisible()) await toggle.click();
			const list = page.getByTestId('annotations');
			await expect(list).toBeVisible();
			return list;
		};

		// The editor highlights "citric acid" (keyboard path) and adds a note.
		await signIn(page, server, EDITOR);
		await openViewer();
		await (await marksList()).getByTestId('start-highlight').click();
		const bar = page.getByTestId('annotate-bar');
		const field = bar.getByTestId('select-text');
		const text = await field.inputValue();
		const start = text.indexOf('citric acid');
		await field.evaluate(
			(el: HTMLTextAreaElement, [a, b]) => {
				el.focus();
				el.setSelectionRange(a, b);
				el.dispatchEvent(new Event('select'));
			},
			[start, start + 'citric acid'.length]
		);
		await expect(bar.getByTestId('selected-quote')).toHaveText('Selected: “citric acid.”');
		await bar.getByTestId('annotation-body').fill('Lemon juice works too.');
		await bar.getByTestId('save-annotation').click();
		await expect(bar).toBeHidden();
		await (await marksList()).getByTestId('start-note').click();
		const placer = page.getByTestId('note-placer');
		const box = (await placer.boundingBox())!;
		await placer.click({ position: { x: box.width / 2, y: box.height / 3 } });
		await bar.getByTestId('annotation-body').fill('Spare filter in the drawer');
		expect(await seriousViolations(page)).toEqual([]);
		await bar.getByTestId('save-annotation').click();
		await expect(bar).toBeHidden();
		await expect(page.getByTestId('sticky-note')).toHaveCount(1);
		await expect(page.getByTestId('annotation-highlight').first()).toBeVisible();
		await noHorizontalScroll(page);

		// A reload, then re-processing: both still there, not approximate.
		const stillThere = async () => {
			await page.reload();
			await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
			await expect(page.getByTestId('sticky-note')).toHaveAccessibleName(
				'Sticky note by eddie: Spare filter in the drawer'
			);
			await expect(page.getByTestId('annotation-highlight').first()).toBeVisible();
			const list = await marksList();
			await expect(list.getByTestId('annotation')).toHaveCount(2);
			await expect(list).toContainText('“citric acid.”');
			await expect(list).not.toContainText('Position approximate');
			await viewerCloseSheet(page);
		};
		await stillThere();
		const again = await page.request.post(`${server.url}/api/documents/${doc}/reprocess`, {
			headers: CSRF
		});
		expect(again.status(), await again.text()).toBe(202);
		await waitReady(page.request, server, doc);
		await stillThere();
		expect(await seriousViolations(page)).toEqual([]);

		// The reader sees both and cannot change them.
		await signIn(page, server, READER);
		await openViewer();
		await expect(page.getByTestId('sticky-note')).toHaveCount(1);
		const list = await marksList();
		await expect(list.getByTestId('annotation')).toHaveCount(2);
		await expect(list.getByTestId('start-highlight')).toHaveCount(0);
		await expect(list.getByRole('button', { name: 'Edit' })).toHaveCount(0);
		await expect(list.getByRole('button', { name: 'Delete' })).toHaveCount(0);
		expect(await seriousViolations(page)).toEqual([]);
		await viewerCloseSheet(page);
		const marks = await json<{ annotations: { id: number }[] }>(
			await page.request.get(`${server.url}/api/documents/${doc}/annotations?page=1`)
		);
		const change = await page.request.patch(
			`${server.url}/api/annotations/${marks.annotations[0].id}`,
			{ headers: CSRF, data: { body: 'changed' } }
		);
		expect(change.status()).toBe(403);

		// The admin changes the editor's note: it shows "edited by admin".
		await signIn(page, server, ADMIN);
		const note = (
			await json<{ annotations: { id: number; kind: string }[] }>(
				await page.request.get(`${server.url}/api/documents/${doc}/annotations?page=1`)
			)
		).annotations.find((a) => a.kind === 'note')!;
		const edited = await page.request.patch(`${server.url}/api/annotations/${note.id}`, {
			headers: CSRF,
			data: { body: 'Spare filter: kitchen drawer' }
		});
		expect(edited.ok(), await edited.text()).toBe(true);
		await openViewer();
		const adminList = await marksList();
		await expect(adminList.getByTestId('annotation-edited-by')).toHaveText('edited by admin');
		await viewerCloseSheet(page);

		// A guest with the manual files never sees them.
		const link = await json<{ path: string }>(
			await page.request.post(`${server.url}/api/share-links`, {
				headers: CSRF,
				data: {
					device_id: dev.id,
					recipient: 'Visitor',
					expires_in_days: 1,
					include_files: true
				}
			})
		);
		const { context, guest } = await guestPage(browser, page);
		try {
			for (const path of [link.path, `${link.path}/manual/${doc}`]) {
				const res = await guest.goto(`${server.url}${path}`);
				expect(res?.status()).toBe(200);
				const html = await guest.content();
				for (const secret of ['Lemon juice', 'Spare filter', 'kitchen drawer']) {
					expect(html).not.toContain(secret);
				}
				expect(await guestViolations(guest)).toEqual([]);
			}
		} finally {
			await context.close();
		}
	} finally {
		await setup.dispose();
		await server.stop();
	}
});
