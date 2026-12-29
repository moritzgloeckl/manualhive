import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The source watch. Two manuals imported from a (fake, local) site:
// one gets a new revision, the other disappears. "Check now" finds both;
// the new revision is imported as a new version linked to the old one.
let server: Server;
let site: http.Server;
let port = 0;
const state = { oven: 1, hobGone: false };
const watchAgents: string[] = [];

const oven = (v: number) =>
	textPdf(
		v === 1
			? ['Oven HB676', 'Instruction manual']
			: ['Oven HB676', 'Instruction manual', 'Revised edition 2026'],
		'Oven manual'
	);
const hob = textPdf(['Hob PKN645', 'Instruction manual'], 'Hob manual');

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

let ovenId = 0;
let hobId = 0;

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
	site = http.createServer((req, res) => {
		const ua = req.headers['user-agent'] ?? '';
		if (ua.startsWith('ManualHive-linkcheck/')) watchAgents.push(`${req.method} ${req.url}`);
		const path = new URL(req.url ?? '/', 'http://x').pathname;
		let body: Buffer | null = null;
		if (path === '/files/oven.pdf') body = oven(state.oven);
		else if (path === '/files/hob.pdf' && !state.hobGone) body = hob;
		if (!body) {
			res.writeHead(404, { 'content-type': 'text/plain' });
			res.end('not found');
			return;
		}
		res.writeHead(200, {
			'content-type': 'application/pdf',
			'content-length': String(body.length)
		});
		res.end(req.method === 'HEAD' ? undefined : body);
	});
	await new Promise<void>((r) => site.listen(0, '127.0.0.1', r));
	port = (site.address() as AddressInfo).port;
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => site?.close(r));
});

test('source watch: removed and new revision → import the new version', async ({ page }) => {
	test.setTimeout(120_000);
	await signIn(page);
	const api = page.request;
	const put = await api.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { allow_private_network_imports: true }
	});
	expect(put.ok(), await put.text()).toBe(true);
	// Two hosts (127.0.0.1 and localhost): each waits its own 10 s gap.
	const imp = async (url: string) => {
		const r = await api.post(`${server.url}/api/import/url`, {
			headers: CSRF,
			data: { url, official: true }
		});
		expect(r.ok(), await r.text()).toBe(true);
		return ((await r.json()) as { document: { id: number } }).document.id;
	};
	ovenId = await imp(`http://127.0.0.1:${port}/files/oven.pdf`);
	hobId = await imp(`http://localhost:${port}/files/hob.pdf`);

	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /Source watch/ }).click();
	await expect(page.getByRole('heading', { name: 'Source watch', level: 1 })).toBeVisible();
	await expect(page.getByTestId('watch-off')).toBeVisible();
	await expect(page.getByTestId('watch-no-findings')).toBeVisible();
	await expect(page.getByTestId('watch-item')).toHaveCount(2);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	const on = await api.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { features: { link_check: true } }
	});
	expect(on.ok(), await on.text()).toBe(true);
	state.oven = 2;
	state.hobGone = true;
	await page.reload();
	await expect(page.getByTestId('watch-off')).toHaveCount(0);
	const item = (id: number) => page.locator(`[data-testid="watch-item"][data-doc="${id}"]`);
	await item(ovenId).getByTestId('watch-check').click();
	await item(hobId).getByTestId('watch-check').click();
	const findings = page.getByTestId('watch-findings');
	await expect(findings.getByTestId('watch-item')).toHaveCount(2, { timeout: 40_000 });
	await expect(item(hobId).getByTestId('watch-finding')).toHaveText(
		'Removed at the source. Good thing you have a copy.'
	);
	await expect(item(ovenId).getByTestId('watch-finding')).toContainText('New revision available');
	expect(watchAgents.some((r) => r.startsWith('HEAD /files/oven.pdf'))).toBe(true);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	const ledger = (await (
		await api.get(`${server.url}/api/outbound?feature=link_check&limit=50`)
	).json()) as { items: unknown[] };
	expect(ledger.items.length).toBe(watchAgents.length);

	// The removed manual's page says so.
	await page.goto(`${server.url}/view/${hobId}`);
	await expect(page.getByTestId('source-removed')).toContainText('Good thing you have a copy.');

	// Import the new revision from the document page: the viewer opens the
	// new version, which points back to the kept old one.
	await page.goto(`${server.url}/view/${ovenId}`);
	await expect(page.getByTestId('source-revision')).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await page.getByTestId('source-import').click();
	await expect(page.getByTestId('older-version')).toBeVisible({ timeout: 30_000 });
	expect(page.url()).not.toContain(`/view/${ovenId}`);
	await page.getByTestId('older-version').getByRole('link').click();
	await expect(page.getByTestId('newer-version')).toBeVisible();
	await expect(page).toHaveURL(new RegExp(`/view/${ovenId}`));

	// The list now watches the new version; the old one has handed over.
	await page.goto(`${server.url}/manage/source-watch`);
	await expect(page.getByTestId('watch-item')).toHaveCount(2);
	await expect(item(ovenId)).toHaveCount(0);
	await expect(page.getByTestId('watch-findings').getByTestId('watch-item')).toHaveCount(1);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
});
