import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Manage › PDF folder against the real server: a client reads a manual over
// WebDAV with a password made on the page, and a
// share fills up; an assistant's "add and edit" token adds a file.

let server: Server;
let share: string;
const pdf = readFileSync(fixturePdf('dishwasher-manual.pdf'));

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	share = mkdtempSync(path.join(tmpdir(), 'manualhive-e2e-share-'));
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name: 'Dishwasher.pdf', mimeType: 'application/pdf', buffer: pdf } }
	});
	expect(up.status(), await up.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
	if (share) rmSync(share, { recursive: true, force: true });
});

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test('the folder opens over WebDAV and is copied to a share', async ({ page, playwright }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /^PDF folder/ }).click();
	await expect(page.getByRole('heading', { name: 'PDF folder', level: 1 })).toBeVisible();

	const dav = page.getByTestId('pdf-dav');
	await dav.getByLabel('Turn on the WebDAV folder').check();
	await dav.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(page.getByTestId('dav-url')).toHaveText(`${server.url}/dav/`);
	await dav.getByLabel('Name of the device or app').fill('Tablet');
	await dav.getByRole('button', { name: 'Create password' }).click();
	const token = (await page.getByTestId('dav-token').textContent())?.trim() ?? '';
	expect(token).toMatch(/^mht_/);

	const client = await playwright.request.newContext({
		httpCredentials: { username: 'tablet', password: token }
	});
	const list = await client.fetch(`${server.url}/dav/Inbox/`, {
		method: 'PROPFIND',
		headers: { Depth: '1' }
	});
	expect(list.status()).toBe(207);
	const href = /<D:href>([^<]+\.pdf)<\/D:href>/.exec(await list.text())?.[1] ?? '';
	const got = await client.get(server.url + href);
	expect(got.status()).toBe(200);
	expect((await got.body()).equals(pdf)).toBe(true);

	const folder = page.getByTestId('pdf-folder');
	await folder.getByLabel('Folder', { exact: true }).fill('/no/such/folder');
	await folder.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(folder.getByRole('alert')).toContainText('does not exist');
	await folder.getByLabel('Folder', { exact: true }).fill(share);
	await folder.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(page.getByTestId('pdf-status-folder')).toContainText('Up to date', {
		timeout: 20_000
	});
	const [name] = readdirSync(path.join(share, 'Inbox'));
	expect(readFileSync(path.join(share, 'Inbox', name)).equals(pdf)).toBe(true);

	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	await dav.getByRole('button', { name: 'Revoke: Tablet' }).click();
	await page
		.getByRole('dialog', { name: 'Are you sure?' })
		.getByRole('button', { name: 'Revoke' })
		.click();
	await expect(dav).toContainText('No WebDAV passwords yet.');
	expect((await client.get(server.url + href)).status()).toBe(401);
	await client.dispose();
});

test('an assistant with an "add and edit" token uploads a manual', async ({ page, playwright }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage/mcp`);
	await page.getByLabel('Turn on the MCP server').check();
	await page.getByRole('button', { name: 'Save', exact: true }).click();
	await page.getByLabel('Name of the assistant').fill('Claude Code');
	await page.getByLabel('Read, add and edit').check();
	await page.getByRole('button', { name: 'Create MCP token' }).click();
	const token = (await page.getByTestId('mcp-token-secret').textContent())?.trim() ?? '';
	await expect(page.getByTestId('mcp-tokens')).toContainText('Read, add and edit');

	const client = await playwright.request.newContext();
	const call = async (name: string, args: object) => {
		const res = await client.post(`${server.url}/mcp`, {
			headers: {
				Accept: 'application/json, text/event-stream',
				Authorization: `Bearer ${token}`
			},
			data: {
				jsonrpc: '2.0',
				id: 1,
				method: 'tools/call',
				params: { name, arguments: args }
			}
		});
		const body = (await res.json()) as {
			result: { isError?: boolean; structuredContent: Record<string, unknown> };
		};
		expect(body.result.isError, JSON.stringify(body)).toBeFalsy();
		return body.result.structuredContent;
	};
	await call('create_device', { name: 'Kettle' });
	const up = await call('request_manual_upload', {
		filename: 'kettle.pdf',
		title: 'Kettle guide',
		device: 'Kettle'
	});
	// The command an assistant would run.
	execFileSync('curl', ['-fsS', '-T', fixturePdf('kettle-manual.pdf'), up.upload_url as string]);
	await expect
		.poll(() => existsSync(path.join(share, 'No location', 'Kettle', 'Kettle guide.pdf')), {
			timeout: 40_000
		})
		.toBe(true);
	await client.dispose();
});
