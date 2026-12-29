import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin points Manual Hive at a (fake, local) Paperless-ngx
// server; an editor links a Paperless document from the Import page, finds
// it by its Paperless text and opens it (the file comes through the proxy).
let server: Server;
let paperless: http.Server;
let paperlessUrl = '';
const TOKEN = 'pl-e2e-7f3a9c';
const seen: { path: string; auth: string }[] = [];
const manual = textPdf(['Miele G7000 dishwasher', 'Zahnriemen check every year'], 'Miele G7000');

const doc = {
	id: 7,
	correspondent: null,
	document_type: 1,
	storage_path: null,
	title: 'Miele G7000 manual',
	content: 'Miele G7000 dishwasher\nZahnriemen check every year.',
	tags: [3],
	created: '2022-11-04',
	created_date: '2022-11-04',
	modified: '2023-01-01T10:00:00+01:00',
	added: '2022-11-04T10:00:00+01:00',
	archive_serial_number: null,
	original_file_name: 'miele-g7000.pdf',
	archived_file_name: '2022-11-04 Miele G7000 manual.pdf',
	owner: 1,
	notes: [],
	custom_fields: [],
	page_count: 1,
	mime_type: 'application/pdf'
};

function page(results: unknown[]) {
	return { count: results.length, next: null, previous: null, results };
}

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	seen.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	paperless = http.createServer((req, res) => {
		const url = new URL(req.url ?? '/', 'http://localhost');
		const auth = req.headers.authorization ?? '';
		seen.push({ path: url.pathname, auth });
		const json = (v: unknown) => {
			res.writeHead(200, { 'content-type': 'application/json' });
			res.end(JSON.stringify(v));
		};
		if (auth !== `Token ${TOKEN}`) {
			res.writeHead(401, { 'content-type': 'application/json' });
			res.end('{"detail":"Invalid token."}');
		} else if (url.pathname === '/api/documents/') {
			const q = (url.searchParams.get('query') ?? '').toLowerCase();
			const hit = !q || `${doc.title} ${doc.content}`.toLowerCase().includes(q);
			json(page(hit ? [doc] : []));
		} else if (url.pathname === '/api/documents/7/') {
			json(doc);
		} else if (url.pathname === '/api/document_types/') {
			json(page([{ id: 1, slug: 'manual', name: 'Manual' }]));
		} else if (url.pathname === '/api/tags/') {
			json(page([{ id: 3, slug: 'kitchen', name: 'Kitchen' }]));
		} else if (url.pathname === '/api/documents/7/download/') {
			res.writeHead(200, {
				'content-type': 'application/pdf',
				'content-disposition': 'attachment; filename="miele-g7000.pdf"'
			});
			res.end(manual);
		} else {
			res.writeHead(404);
			res.end();
		}
	});
	await new Promise<void>((r) => paperless.listen(0, '127.0.0.1', r));
	paperlessUrl = `http://127.0.0.1:${(paperless.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => paperless?.close(r));
});

test('admin sets up Paperless-ngx; the token is write-only', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/manage`);
	await p.getByRole('link', { name: /Paperless-ngx and Homebox/ }).click();
	await expect(
		p.getByRole('heading', { name: 'Paperless-ngx and Homebox', level: 1 })
	).toBeVisible();
	await expect(p.getByTestId('integrations-off')).toBeVisible();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	const form = p.getByTestId('paperless-settings');
	await form.getByLabel('Address').fill(paperlessUrl);
	await form.getByLabel('API token').fill(TOKEN);
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(form.getByText('Saved.', { exact: true })).toBeVisible();
	await expect(form.getByLabel('API token')).toHaveValue('');
	await expect(form.getByText(/^A token is saved./)).toBeVisible();
	const view = await (await p.request.get(`${server.url}/api/settings/paperless`)).text();
	expect(view).not.toContain(TOKEN);
	expect(JSON.parse(view)).toEqual({ url: paperlessUrl, token_set: true });
	// Nothing was sent to Paperless while the switch is off.
	expect(seen).toEqual([]);

	const on = await p.request.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { features: { integrations: true } }
	});
	expect(on.ok(), await on.text()).toBe(true);
});

test('Import → Paperless-ngx → link a document → it is searchable and opens', async ({
	page: p
}) => {
	test.setTimeout(120_000);
	await signIn(p);
	await p.goto(`${server.url}/import`);
	await p.getByRole('tab', { name: 'Paperless-ngx' }).click();
	await expect(p.getByRole('tab', { name: 'Paperless-ngx' })).toHaveAttribute(
		'aria-selected',
		'true'
	);
	const results = p.getByTestId('paperless-result');
	await expect(results).toHaveCount(1);
	await p.getByTestId('paperless-query').fill('zahnriemen');
	await p.getByRole('button', { name: 'Search', exact: true }).click();
	await expect(results).toHaveCount(1);
	await expect(results.first()).toContainText('Miele G7000 manual');
	await expect(results.first()).toContainText('Becomes: Manual');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await results.first().getByTestId('paperless-link').click();
	await expect(p.getByTestId('paperless-notice')).toContainText('is linked');
	await expect(results.first()).toContainText('Linked');
	expect(seen.some((s) => s.path.endsWith('/download/'))).toBe(false);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Searchable by the Paperless text.
	await p.goto(`${server.url}/`);
	await p.getByRole('searchbox', { name: 'Search all manuals' }).fill('Zahnriemen');
	const hit = p.locator('a.hit').first();
	await expect(hit).toBeVisible({ timeout: 30_000 });
	await hit.click();

	// The viewer streams the file from Paperless (once; then from the cache).
	await expect(p.getByTestId('paperless-linked')).toBeVisible();
	await expect(p.locator('[data-testid="pdf-page"][data-rendered="true"]').first()).toBeVisible({
		timeout: 30_000
	});
	const downloads = seen.filter((s) => s.path === '/api/documents/7/download/');
	expect(downloads.length).toBe(1);
	expect(downloads[0].auth).toBe(`Token ${TOKEN}`);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Every request is in the ledger under the integrations switch.
	const ledger = await (
		await p.request.get(`${server.url}/api/outbound?feature=integrations`)
	).text();
	expect(ledger).toContain('/api/documents/7/download/');
	expect(ledger).not.toContain(TOKEN);
});
