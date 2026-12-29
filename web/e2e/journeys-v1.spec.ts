import { execFileSync } from 'node:child_process';
import { cpSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import AxeBuilder from '@axe-core/playwright';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { binaryPath, fixturePdf, REPO_DIR } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll } from './support/seed';
import { startServer, type Server } from './support/server';

// The v1.0 journey across all three phases, at 390 px and 1440 px,
// against one real server (and the server restored from its backup):
// (a) first-run setup → import a manual → accept the Inbox suggestion →
//     the error code from the keypad → a slim edition;
// (b) a second space and a reader → a share link and a technician pass;
// (c) recall alerts with local stand-ins for CPSC and Safety Gate: an
//     editor confirms one and dismisses the other;
// (d) MCP and Home Assistant tokens issued in the app and used;
// (e) a backup from the app → `manualhive restore` → the restored server
//     revokes the links, keeps the library, and its offline copy opens
//     from file://.
// Everything stays on 127.0.0.1; no request leaves the machine.

test.describe.configure({ mode: 'serial' });

const READER = { username: 'rita', password: 'reader password 88' };

let server: Server;
let feeds: http.Server;
const feedRequests: string[] = [];
let deviceId = 0;
let docId = 0;
let sharePath = '';
let passPath = '';
let mcpToken = '';
let backupZip = '';
let work = '';

const day = (offset: number) => new Date(Date.now() + offset * 86_400_000);
const iso = (d: Date) => d.toISOString().slice(0, 10);
const euDate = (d: Date, sep: string) => iso(d).split('-').reverse().join(sep);

/** Local stand-ins for the two recall sources (as in recalls.spec.ts). */
function feedBody(pathname: string): { body: string; type: string } | null {
	if (pathname === '/cpsc')
		return {
			type: 'application/json',
			body: JSON.stringify([
				{
					RecallID: 11116,
					RecallDate: `${iso(day(-10))}T00:00:00`,
					Title: 'Black & Decker Recalls Certain DEWALT Circular Saw Blades Due to Injury Hazard',
					Description:
						'This recall involves DEWALT circular saw blades, models DWA11060 and DWA11080.',
					URL: 'https://www.cpsc.gov/Recalls/2027/Black-Decker-Recalls-DEWALT-Saw-Blades',
					Products: [{ Name: 'DEWALT DWA11060 and DWA11080 Circular Saw Blades', Model: '' }],
					Hazards: [{ Name: 'The saw blade teeth can detach during use.' }],
					Remedies: [{ Name: 'Stop using the blades and contact DEWALT for a refund.' }]
				}
			])
		};
	const xml = 'application/xml;charset=UTF-8';
	if (pathname === '/sg/list/xml/en')
		return {
			type: xml,
			body: `<?xml version="1.0" encoding="UTF-8"?><Safety-Gate>
<weeklyReport><reference>Report</reference><publicationDate>${euDate(day(-3), '/')}</publicationDate>
<URL>https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/detail/xml/10000336?language=en&amp;search=WEB_REPORT%7C:%7C10000336,</URL></weeklyReport>
</Safety-Gate>`
		};
	if (pathname.startsWith('/sg/detail/xml/'))
		return {
			type: xml,
			body: `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Safety-Gate>
<notifications><caseNumber>SR/03768/26</caseNumber><publicationDate>${euDate(day(-4), '-')}</publicationDate>
<reference>https://ec.europa.eu/safety-gate-alerts/screen/webReport/alertDetail/10119015</reference>
<product>Bicycle helmet</product><brand>VERVE</brand><name>Bike Helmet</name>
<type_numberOfModel>207089</type_numberOfModel><barcode>5390946202602</barcode>
<riskType>Injuries</riskType><danger>The shock absorption capacity is insufficient.</danger>
<measures>Category of measure(s): Recall of the product from end usersDate of entry into force: 08/12/2026</measures>
</notifications></Safety-Gate>`
		};
	return null;
}

async function signIn(page: Page, who: { username: string; password: string } = ADMIN) {
	await page.goto('about:blank');
	await page.context().clearCookies();
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: who
	});
	expect(res.ok(), await res.text()).toBe(true);
}

async function json<T>(res: Awaited<ReturnType<APIRequestContext['get']>>): Promise<T> {
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

/** Serious or critical axe findings on a page without the app shell. */
async function guestViolations(page: Page): Promise<string[]> {
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'])
		.analyze();
	return result.violations
		.filter((v) => v.impact === 'serious' || v.impact === 'critical')
		.flatMap((v) => v.nodes.map((n) => `${v.id}: ${n.target.join(' ')}`));
}

function serverEnv(port: number) {
	return {
		MANUALHIVE_RECALL_CPSC_URL: `http://127.0.0.1:${port}/cpsc`,
		MANUALHIVE_RECALL_SAFETY_GATE_URL: `http://127.0.0.1:${port}/sg`
	};
}

test.beforeAll(async () => {
	feeds = http.createServer((req, res) => {
		const url = req.url ?? '/';
		feedRequests.push(url);
		const found = feedBody(new URL(url, 'http://x').pathname);
		res.writeHead(found ? 200 : 404, { 'content-type': found?.type ?? 'text/plain' });
		res.end(found?.body ?? 'not found');
	});
	await new Promise<void>((r) => feeds.listen(0, '127.0.0.1', r));
	server = await startServer({ env: serverEnv((feeds.address() as AddressInfo).port) });
	work = mkdtempSync(path.join(tmpdir(), 'manualhive-e2e-v1-'));
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => feeds?.close(r));
	if (work) rmSync(work, { recursive: true, force: true });
});

test('(a) first run → import a manual → the code from the keypad → a slim edition', async ({
	page
}) => {
	test.setTimeout(240_000);

	// First-run setup in the wizard.
	await page.goto(server.url + '/');
	await expect(page).toHaveURL(/\/setup$/);
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password', { exact: true }).fill(ADMIN.password);
	await page.getByLabel('Repeat password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Next' }).click();
	await page.getByRole('button', { name: 'Finish setup' }).click();
	await expect(page.getByRole('heading', { name: 'No manuals yet' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);

	// Import the dishwasher manual with the file picker.
	await page.getByRole('link', { name: 'Import manuals' }).click();
	await page.getByTestId('file-input').setInputFiles(fixturePdf('dishwasher-manual.pdf'));
	const upload = page.getByTestId('upload');
	await expect(upload).toHaveAttribute('data-state', 'done', { timeout: 120_000 });
	await expect(upload.getByTestId('upload-status')).toHaveText('Ready: 4 pages');
	await noHorizontalScroll(page);

	// The Inbox suggests brand and model; accept.
	await page.getByRole('link', { name: 'Sort them in the Inbox' }).click();
	const item = page.getByTestId('inbox-item');
	await expect(item).toHaveCount(1);
	await expect(item.getByTestId('suggestion').filter({ hasText: 'SMV4HCX48E' })).toHaveCount(1);
	expect(await seriousViolations(page)).toEqual([]);
	await item.getByRole('button', { name: 'Create device and add' }).click();
	await expect(page.getByTestId('inbox-done')).toContainText('Added “');
	const devices = await json<{ id: number; model: string | null }[]>(
		await page.request.get(`${server.url}/api/devices`)
	);
	expect(devices).toHaveLength(1);
	deviceId = devices[0].id;
	const docs = await json<{ id: number }[]>(
		await page.request.get(`${server.url}/api/devices/${deviceId}/documents`)
	);
	docId = docs[0].id;

	// The display blinks "E24": the keypad on the device page finds the card.
	await page.goto(`${server.url}/device/${deviceId}`);
	await page.getByTestId('blinking-button').click();
	await expect(page.getByRole('heading', { name: 'What does the display show?' })).toBeVisible();
	for (const key of ['E', '2', '4']) {
		await page.getByRole('button', { name: `Type ${key}`, exact: true }).click();
	}
	const cards = page.getByTestId('code-card');
	await expect(cards).toHaveCount(1);
	await expect(cards.first()).toHaveAttribute('data-code', 'E24');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await cards.first().getByTestId('code-page-link').click();
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=\\d+&search=E24$`));
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('highlight').first()).toHaveAttribute('data-word', 'E24');

	// The same code from Home's search box.
	await page.goto(server.url + '/');
	await page
		.getByRole('searchbox', { name: 'Search all manuals' })
		.pressSequentially('E24', { delay: 30 });
	await expect(page.locator('a.hit').first()).toContainText('Bosch');

	// A slim edition of the device for the drawer.
	await page.goto(`${server.url}/device/${deviceId}`);
	const slim = page.getByTestId('slim-card');
	await slim.getByTestId('slim-open').click();
	await expect(slim.getByRole('checkbox', { name: 'English' })).toBeChecked();
	await slim.getByTestId('slim-make').click();
	const download = slim.getByTestId('slim-download');
	await expect(download).toBeVisible({ timeout: 60_000 });
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	const pdf = await page.request.get(`${server.url}${await download.getAttribute('href')}`);
	expect(pdf.status()).toBe(200);
	expect((await pdf.body()).subarray(0, 5).toString()).toBe('%PDF-');
});

test('(b) a second space and a reader; a share link and a technician pass', async ({
	page,
	browser
}) => {
	test.setTimeout(180_000);
	await signIn(page);

	// Manage › Spaces: a second space; Manage › People: a reader of Home.
	await page.goto(`${server.url}/manage/spaces`);
	await page.getByLabel('Name', { exact: true }).fill('Holiday flat');
	await page.getByRole('button', { name: 'Add space' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Added “Holiday flat”.' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await page.goto(`${server.url}/manage/users`);
	await page.getByLabel('Username').fill(READER.username);
	await page.getByLabel('Password', { exact: true }).fill(READER.password);
	await page.getByRole('radio', { name: /^Reader/ }).check();
	await page.getByRole('button', { name: 'Add person' }).click();
	await expect(
		page.getByRole('status').filter({ hasText: `Added ${READER.username}.` })
	).toBeVisible();
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// Share links on (Manage › Settings); a link for a guest from the device page.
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
	await page.goto(`${server.url}/device/${deviceId}`);
	const box = page.getByTestId('share-links');
	await box.getByLabel('Who is it for?').fill('Sam (house sitter)');
	await box.getByRole('button', { name: 'Create link' }).click();
	const shown = (await page.getByTestId('share-link-url').textContent()) ?? '';
	sharePath = /\/s\/[A-Za-z0-9_-]{43}/.exec(shown)?.[0] ?? '';
	expect(sharePath, shown).not.toBe('');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	// The technician pass for the repair visit (through the API).
	const pass = await json<{ path: string }>(
		await page.request.post(`${server.url}/api/share-links`, {
			headers: CSRF,
			data: {
				device_id: deviceId,
				kind: 'technician',
				recipient: 'Bosch service',
				expires_in_days: 7
			}
		})
	);
	passPath = pass.path;

	// A guest (no cookies) opens both.
	const context = await browser.newContext({ viewport: page.viewportSize() ?? undefined });
	try {
		const guest = await context.newPage();
		for (const p of [sharePath, passPath]) {
			const res = await guest.goto(`${server.url}${p}`);
			expect(res?.status()).toBe(200);
			expect(res!.headers()['x-robots-tag']).toContain('noindex');
			await expect(guest.getByRole('heading', { level: 1 })).toBeVisible();
			await noHorizontalScroll(guest);
			expect(await guestViolations(guest)).toEqual([]);
		}
		expect(await context.cookies()).toEqual([]);
	} finally {
		await context.close();
	}

	// The reader sees the device and its code but changes nothing.
	await signIn(page, READER);
	await page.goto(`${server.url}/device/${deviceId}`);
	await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
	await expect(page.getByTestId('share-links')).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	const write = await page.request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Not allowed' }
	});
	expect(write.status()).toBe(403);
});

test('(c) recall alerts: check the local feeds, confirm one, dismiss the other', async ({
	page
}) => {
	test.setTimeout(150_000);
	await signIn(page);
	const mk = async (data: object) =>
		(
			await json<{ id: number }>(
				await page.request.post(`${server.url}/api/devices`, { headers: CSRF, data })
			)
		).id;
	const saw = await mk({ name: 'Workshop saw', brand: 'DeWalt', model: 'DWA11060' });
	const helmet = await mk({ name: 'Kids helmet', brand: 'Verve', model: '207089' });

	// Off until the admin turns it on: nothing was fetched.
	expect(feedRequests).toEqual([]);
	await page.goto(`${server.url}/manage/recalls`);
	await expect(page.getByTestId('recalls-off')).toBeVisible();
	await page.getByTestId('recall-switch').check();
	await page.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByText('Saved.')).toBeVisible();
	await page.getByTestId('recall-check').click();
	await expect
		.poll(
			async () => {
				const s = await json<{ running: boolean; last_run_at: number | null }>(
					await page.request.get(`${server.url}/api/settings/recalls`)
				);
				return !s.running && s.last_run_at !== null;
			},
			{ timeout: 90_000 }
		)
		.toBe(true);
	// The feeds were asked for dates and reports, never for a device.
	for (const r of feedRequests) {
		for (const word of ['DeWalt', 'DWA11060', 'Verve', '207089', 'Bosch', 'SMV4HCX48E']) {
			expect(r).not.toContain(word);
		}
	}
	await page.reload();
	await expect(page.getByTestId('recall-suggestions').getByTestId('recall-card')).toHaveCount(2);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	await page.goto(`${server.url}/device/${saw}`);
	const card = page.getByTestId('device-recalls').getByTestId('recall-card');
	await expect(card).toContainText('No match does not mean a product is safe');
	await card.getByTestId('recall-confirm').click();
	await expect(card).toHaveAttribute('data-status', 'confirmed');
	expect(await seriousViolations(page)).toEqual([]);

	await page.goto(`${server.url}/device/${helmet}`);
	await page
		.getByTestId('device-recalls')
		.getByTestId('recall-card')
		.getByTestId('recall-dismiss')
		.click();
	await expect(page.getByTestId('recall-decided')).toContainText('will not be suggested again');
	await expect(page.getByTestId('device-recalls')).toHaveCount(0);

	// The household's own device never matched anything.
	await page.goto(`${server.url}/device/${deviceId}`);
	await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
	await expect(page.getByTestId('device-recalls')).toHaveCount(0);
});

test('(d) MCP and Home Assistant tokens are issued in the app and work', async ({
	page,
	playwright
}) => {
	test.setTimeout(120_000);
	await signIn(page);
	const client = await playwright.request.newContext();
	try {
		await page.goto(`${server.url}/manage/mcp`);
		await expect(page.getByRole('heading', { name: 'MCP server', level: 1 })).toBeVisible();
		await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
		await page.getByLabel('Turn on the MCP server').check();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
		await page.getByLabel('Name of the assistant').fill('Kitchen assistant');
		await page.getByRole('button', { name: 'Create MCP token' }).click();
		mcpToken = (await page.getByTestId('mcp-token-secret').textContent())?.trim() ?? '';
		expect(mcpToken).toMatch(/^mht_/);
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		const called = await client.post(`${server.url}/mcp`, {
			headers: {
				Accept: 'application/json, text/event-stream',
				'Content-Type': 'application/json',
				Authorization: `Bearer ${mcpToken}`
			},
			data: {
				jsonrpc: '2.0',
				id: 1,
				method: 'tools/call',
				params: { name: 'lookup_code', arguments: { code: 'E24' } }
			}
		});
		expect(called.status(), await called.text()).toBe(200);
		const body = (await called.json()) as {
			result: { isError: boolean; structuredContent: { matches: { device: { id: number } }[] } };
		};
		expect(body.result.isError).toBe(false);
		expect(body.result.structuredContent.matches[0].device.id).toBe(deviceId);

		await page.goto(`${server.url}/manage/home-assistant`);
		const ha = page.getByTestId('ha-integration');
		await ha.getByLabel('Token name').fill('Home Assistant');
		await ha.getByRole('button', { name: 'Create token' }).click();
		const haToken = (await ha.getByTestId('ha-integration-secret').textContent())?.trim() ?? '';
		expect(haToken).toMatch(/^mht_/);
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);
		const summary = await client.get(`${server.url}/api/ha/summary`, {
			headers: { Authorization: `Bearer ${haToken}` }
		});
		expect(summary.status(), await summary.text()).toBe(200);
		const s = (await summary.json()) as { devices: { id: number }[] };
		expect(s.devices.map((d) => d.id)).toContain(deviceId);
		// Read-only to the outside: the token reaches nothing else.
		const other = await client.get(`${server.url}/api/devices`, {
			headers: { Authorization: `Bearer ${haToken}` }
		});
		expect(other.status()).toBe(403);
	} finally {
		await client.dispose();
	}
});

test('(e) backup → restore: links revoked, library kept, offline copy opens from file://', async ({
	page
}) => {
	test.setTimeout(240_000);
	await signIn(page);

	// Manage › Settings › Backup and offline copy.
	await page.goto(`${server.url}/manage/settings`);
	await page.getByRole('button', { name: 'Create backup' }).click();
	const link = page.locator('a.download');
	await expect(link).toBeVisible({ timeout: 60_000 });
	expect(await seriousViolations(page)).toEqual([]);
	const zip = await page.request.get(`${server.url}${await link.getAttribute('href')}`);
	expect(zip.status()).toBe(200);
	backupZip = path.join(work, 'backup.zip');
	writeFileSync(backupZip, await zip.body());

	// The old server goes away; the backup is restored into a new folder.
	const port = (feeds.address() as AddressInfo).port;
	await server.stop();
	const restored = path.join(work, 'restored');
	const out = execFileSync(binaryPath(), ['restore', backupZip, '--data', restored], {
		cwd: REPO_DIR,
		encoding: 'utf8'
	});
	expect(out).toContain('Revoked 1 share link and 1 technician pass');
	server = await startServer({ dataDir: restored, env: serverEnv(port) });

	// The links of the backup are gone for good.
	for (const p of [sharePath, passPath]) {
		const res = await page.request.get(`${server.url}${p}`);
		expect(res.status(), p).toBe(404);
	}
	// The library, accounts and decisions came back.
	await signIn(page);
	const hits = await json<{ hits: { document: { id: number } }[] }>(
		await page.request.get(`${server.url}/api/search?q=E24`)
	);
	expect(hits.hits.some((h) => h.document.id === docId)).toBe(true);
	await page.goto(`${server.url}/manage/settings`);
	const notice = page.getByTestId('share-link-restore-notice');
	await expect(notice).toContainText('1 share link');
	await expect(notice).toContainText('1 technician pass');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await page.goto(`${server.url}/manage/recalls`);
	await expect(page.getByTestId('recall-confirmed').getByTestId('recall-card')).toHaveCount(1);

	// The offline copy, refreshed from the restored server, opened from file://.
	await page.goto(`${server.url}/manage/settings`);
	await page.getByRole('button', { name: 'Refresh offline copy now' }).click();
	await expect(page.getByTestId('export-status')).toContainText('Offline copy updated', {
		timeout: 60_000
	});
	const copy = path.join(work, 'usb-stick');
	cpSync(path.join(server.dataDir, 'export'), copy, { recursive: true });
	await server.stop();
	await page.goto(pathToFileURL(path.join(copy, 'index.html')).href);
	await expect(page.getByRole('heading', { name: 'Manual Hive', level: 1 })).toBeVisible();
	await page.getByRole('searchbox', { name: 'Search all manuals' }).fill('E24');
	const result = page.locator('#results li.result').first();
	await expect(result).toBeVisible();
	await expect(result.locator('mark').first()).toHaveText('E24');
	await expect(result.getByRole('link', { name: /p\. \d+$/ })).toHaveAttribute(
		'href',
		/^files\/[^/]+\.pdf#page=\d+$/
	);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
});
