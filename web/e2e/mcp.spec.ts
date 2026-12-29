import { readFileSync } from 'node:fs';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin turns the MCP server on in Manage › MCP server,
// creates an MCP token, and a scripted MCP client (plain HTTP, as an
// assistant would send it) finds E24 on the dishwasher manual's page via
// lookup_code and search_manuals. Real server, real extraction.

let server: Server;
let dishwasher: { doc: number; device: number };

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
		data: { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' }
	});
	expect(dev.status()).toBe(201);
	const device = ((await dev.json()) as { id: number }).id;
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
			{ timeout: 120_000 }
		)
		.toBe('ready');
	dishwasher = { doc, device };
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

/** One MCP request (legacy era: no protocol headers needed). */
async function mcp(request: APIRequestContext, token: string | null, method: string, params = {}) {
	return request.post(`${server.url}/mcp`, {
		headers: {
			Accept: 'application/json, text/event-stream',
			'Content-Type': 'application/json',
			...(token ? { Authorization: `Bearer ${token}` } : {})
		},
		data: { jsonrpc: '2.0', id: 1, method, params }
	});
}

async function openMcp(page: Page) {
	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /^MCP server/ }).click();
	await expect(page.getByRole('heading', { name: 'MCP server', level: 1 })).toBeVisible();
	await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
}

test.describe.configure({ mode: 'serial' });

test('admin turns MCP on, creates a token, and a client finds E24', async ({
	page,
	playwright
}) => {
	const client = await playwright.request.newContext();
	// Off by default: the endpoint does not exist.
	expect((await mcp(client, null, 'ping')).status()).toBe(404);

	await signIn(page);
	await openMcp(page);
	await expect(page.getByTestId('mcp-endpoint')).toHaveText(`${server.url}/mcp`);
	await page.getByLabel('Turn on the MCP server').check();
	// The home-network option warns as soon as it is ticked.
	await page.getByLabel('Allow assistants on the home network without a token').check();
	await expect(page.getByTestId('mcp-lan-warning')).toBeVisible();
	await page.getByLabel('Allow assistants on the home network without a token').uncheck();
	await expect(page.getByTestId('mcp-lan-warning')).toBeHidden();
	await page.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();

	// Create a token: shown once, and filled into the snippets.
	await page.getByRole('button', { name: 'Create MCP token' }).click();
	await expect(page.locator('#mcp-token-name-error')).toHaveText('Give the token a name.');
	await page.getByLabel('Name of the assistant').fill('Claude Code');
	await page.getByRole('button', { name: 'Create MCP token' }).click();
	const secret = (await page.getByTestId('mcp-token-secret').textContent())?.trim() ?? '';
	expect(secret).toMatch(/^mht_/);
	await expect(page.getByTestId('mcp-tokens')).toContainText('Claude Code');
	await expect(page.getByTestId('mcp-snippet-claude-code')).toContainText(
		`claude mcp add --transport http manualhive ${server.url}/mcp --header 'Authorization: Bearer ${secret}'`
	);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// The signed-in browser's session cookie alone does not open MCP.
	expect((await mcp(page.request, null, 'ping')).status()).toBe(401);

	// A scripted MCP client with the token.
	const init = await mcp(client, secret, 'initialize', {
		protocolVersion: '2025-06-18',
		capabilities: {},
		clientInfo: { name: 'e2e', version: '1' }
	});
	expect(init.status(), await init.text()).toBe(200);
	const tools = (await (await mcp(client, secret, 'tools/list')).json()) as {
		result: { tools: { name: string }[] };
	};
	expect(tools.result.tools.map((t) => t.name)).toEqual([
		'search_manuals',
		'lookup_code',
		'list_devices',
		'device_facts'
	]);

	type Called = { result: { structuredContent: Record<string, unknown>; isError: boolean } };
	const code = (await (
		await mcp(client, secret, 'tools/call', {
			name: 'lookup_code',
			arguments: { code: 'E24', device: 'dishwasher' }
		})
	).json()) as Called;
	const matches = code.result.structuredContent.matches as {
		device: { id: number };
		cards: { code: string; page: { page: number; link: string } }[];
	}[];
	expect(matches[0].device.id).toBe(dishwasher.device);
	const card = matches[0].cards[0];
	expect(card.code).toBe('E24');
	expect(card.page.page).toBe(3);
	expect(card.page.link).toBe(`${server.url}/view/${dishwasher.doc}#page=3`);

	const search = (await (
		await mcp(client, secret, 'tools/call', {
			name: 'search_manuals',
			arguments: { query: 'E24', device: 'Bosch dishwasher' }
		})
	).json()) as Called;
	const hits = search.result.structuredContent.results as {
		page: number;
		document: { id: number };
		snippet: { untrusted: boolean; text: string };
	}[];
	// The error table's page is among the hits, with its text marked untrusted.
	const table = hits.find((h) => h.document.id === dishwasher.doc && h.page === 3);
	expect(table, JSON.stringify(hits)).toBeDefined();
	expect(table!.snippet.untrusted).toBe(true);
	expect(table!.snippet.text).toContain('E24');

	// The link opens that page in the app.
	await page.goto(card.page.link);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-page', '3');

	// Revoking the token locks the client out at once.
	await openMcp(page);
	await page.getByRole('button', { name: 'Revoke: Claude Code' }).click();
	await page
		.getByRole('dialog', { name: 'Are you sure?' })
		.getByRole('button', { name: 'Revoke' })
		.click();
	await expect(page.getByRole('status').filter({ hasText: 'Revoked.' })).toBeVisible();
	expect((await mcp(client, secret, 'ping')).status()).toBe(401);
	await client.dispose();
});

// Both projects run this: the phone (390 px) and desktop (1440 px) layouts.
for (const scheme of ['light', 'dark'] as const) {
	test(`the MCP page is accessible (${scheme})`, async ({ page }, info) => {
		await page.emulateMedia({ colorScheme: scheme });
		await signIn(page);
		await openMcp(page);
		await page.getByLabel('Allow assistants on the home network without a token').check();
		await expect(page.getByTestId('mcp-lan-warning')).toBeVisible();
		await page.getByLabel('Name of the assistant').fill(`Assistant ${info.project.name} ${scheme}`);
		await page.getByRole('button', { name: 'Create MCP token' }).click();
		await expect(page.getByTestId('mcp-token-created')).toBeVisible();
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);
	});
}
