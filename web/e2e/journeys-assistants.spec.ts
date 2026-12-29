import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, addFixtureLibrary, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The Home Assistant and AI assistant journeys, at
// 390 px and 1440 px, each against a fresh real server.
// (a) An admin turns MCP on in Manage › MCP server and creates an `mcp`
//     token; a scripted MCP client (raw JSON-RPC over HTTP) finds E24 on
//     the dishwasher manual's page, with the page link.
// (b) A `home-assistant` token reads the summary (ETag, 304) and marks a
//     reminder done; the app then shows it done, "(Home Assistant)".
// (c) Everything off: no /mcp, /api/ha/summary refuses anonymous
//     and home-network guests, nothing in the outbound ledger.

test.describe.configure({ mode: 'serial' });

async function signIn(page: Page, server: Server) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

/** A fresh server with the admin and the dishwasher manual (E24 on page 3). */
async function libraryServer(request: APIRequestContext) {
	const server = await startServer();
	await setupAdmin(request, server.url);
	const lib = await addFixtureLibrary(request, server.url);
	return { server, ...lib };
}

/** One JSON-RPC request to /mcp, as an assistant sends it (no cookies). */
async function mcp(
	client: APIRequestContext,
	server: Server,
	token: string | null,
	method: string,
	params: Record<string, unknown> = {}
) {
	return client.post(`${server.url}/mcp`, {
		headers: {
			Accept: 'application/json, text/event-stream',
			'Content-Type': 'application/json',
			...(token ? { Authorization: `Bearer ${token}` } : {})
		},
		data: { jsonrpc: '2.0', id: 1, method, params }
	});
}

type Ledger = { items: { feature: string; url: string }[] };

async function ledger(page: Page, server: Server, feature?: string): Promise<Ledger> {
	const q = feature ? `?feature=${feature}` : '';
	const res = await page.request.get(`${server.url}/api/outbound${q}`);
	expect(res.status(), await res.text()).toBe(200);
	return (await res.json()) as Ledger;
}

test('(a) admin turns MCP on, creates an mcp token, a client finds E24 with its page link', async ({
	page,
	playwright
}) => {
	test.setTimeout(240_000);
	const setup = await playwright.request.newContext();
	const { server, docId, deviceId } = await libraryServer(setup);
	const client = await playwright.request.newContext();
	try {
		// Off: there is no MCP endpoint.
		expect((await mcp(client, server, null, 'ping')).status()).toBe(404);

		await signIn(page, server);
		await page.goto(`${server.url}/manage`);
		await page.getByRole('link', { name: /^MCP server/ }).click();
		await expect(page.getByRole('heading', { name: 'MCP server', level: 1 })).toBeVisible();
		await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
		await page.getByLabel('Turn on the MCP server').check();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
		await page.getByLabel('Name of the assistant').fill('Journey client');
		await page.getByRole('button', { name: 'Create MCP token' }).click();
		const secret = (await page.getByTestId('mcp-token-secret').textContent())?.trim() ?? '';
		expect(secret).toMatch(/^mht_/);
		expect(await seriousViolations(page)).toEqual([]);
		await noHorizontalScroll(page);

		// The scripted client: initialize, list the tools, look the code up.
		const init = await mcp(client, server, secret, 'initialize', {
			protocolVersion: '2025-06-18',
			capabilities: {},
			clientInfo: { name: 'journey', version: '1' }
		});
		expect(init.status(), await init.text()).toBe(200);
		const tools = (await (await mcp(client, server, secret, 'tools/list')).json()) as {
			result: { tools: { name: string }[] };
		};
		expect(tools.result.tools.map((t) => t.name)).toContain('lookup_code');
		expect(tools.result.tools.map((t) => t.name)).toContain('search_manuals');

		type Called = { result: { structuredContent: Record<string, unknown>; isError: boolean } };
		const looked = (await (
			await mcp(client, server, secret, 'tools/call', {
				name: 'lookup_code',
				arguments: { code: 'E24', device: 'dishwasher' }
			})
		).json()) as Called;
		expect(looked.result.isError).toBe(false);
		const matches = looked.result.structuredContent.matches as {
			device: { id: number };
			cards: { code: string; page: { page: number; link: string } }[];
		}[];
		expect(matches[0].device.id).toBe(deviceId);
		const card = matches[0].cards.find((c) => c.code === 'E24');
		expect(card, JSON.stringify(matches)).toBeDefined();
		expect(card!.page.link).toBe(`${server.url}/view/${docId}#page=${card!.page.page}`);

		const searched = (await (
			await mcp(client, server, secret, 'tools/call', {
				name: 'search_manuals',
				arguments: { query: 'E24', device: 'dishwasher' }
			})
		).json()) as Called;
		const hits = searched.result.structuredContent.results as {
			page: number;
			link: string;
			document: { id: number };
			snippet: { untrusted: boolean; text: string };
		}[];
		const hit = hits.find((h) => h.document.id === docId && h.page === card!.page.page);
		expect(hit, JSON.stringify(hits)).toBeDefined();
		expect(hit!.snippet.untrusted).toBe(true);
		expect(hit!.snippet.text).toContain('E24');

		// The link opens that page in the app.
		await page.goto(card!.page.link);
		await expect(page.getByTestId('pdf-page')).toHaveAttribute(
			'data-page',
			String(card!.page.page)
		);
		// MCP made no outbound request.
		expect((await ledger(page, server)).items).toEqual([]);
	} finally {
		await client.dispose();
		await setup.dispose();
		await server.stop();
	}
});

test('(b) Home Assistant reads the summary and checks a reminder off; the app shows it', async ({
	page,
	playwright
}) => {
	test.setTimeout(240_000);
	const setup = await playwright.request.newContext();
	const { server, deviceId } = await libraryServer(setup);
	const ha = await playwright.request.newContext();
	try {
		const past = new Date(Date.now() - 5 * 86_400_000).toISOString().slice(0, 10);
		const created = await setup.post(`${server.url}/api/devices/${deviceId}/tasks`, {
			headers: CSRF,
			data: { title: 'Clean the filter', every: 1, unit: 'month', next_due: past }
		});
		expect(created.status(), await created.text()).toBe(201);
		const taskId = ((await created.json()) as { id: number }).id;

		// The admin creates the integration's token in the UI.
		await signIn(page, server);
		await page.goto(`${server.url}/manage/home-assistant`);
		const box = page.getByTestId('ha-integration');
		await box.getByLabel('Token name').fill('Home Assistant');
		await box.getByRole('button', { name: 'Create token' }).click();
		const secret = (await box.getByTestId('ha-integration-secret').textContent())?.trim() ?? '';
		expect(secret).toMatch(/^mht_/);
		const auth = { Authorization: `Bearer ${secret}` };

		// The summary: the dishwasher with its overdue reminder; ETag and 304.
		const first = await ha.get(`${server.url}/api/ha/summary`, { headers: auth });
		expect(first.status(), await first.text()).toBe(200);
		type Summary = {
			instance_id: string;
			counts: { reminders_overdue: number };
			devices: { id: number; next_reminder: { id: number } | null }[];
			reminders: { id: number; status: string; last_done: string | null }[];
		};
		const s1 = (await first.json()) as Summary;
		expect(s1.instance_id).toMatch(/^[0-9a-f]{32}$/);
		expect(s1.devices.find((d) => d.id === deviceId)?.next_reminder?.id).toBe(taskId);
		expect(s1.reminders.find((r) => r.id === taskId)?.status).toBe('overdue');
		expect(s1.counts.reminders_overdue).toBe(1);
		const etag = first.headers()['etag'];
		expect(etag).toBeTruthy();
		const same = await ha.get(`${server.url}/api/ha/summary`, {
			headers: { ...auth, 'If-None-Match': etag }
		});
		expect(same.status()).toBe(304);

		// Checked off in Home Assistant's to-do list; a retry adds nothing.
		for (let i = 0; i < 2; i++) {
			const done = await ha.post(`${server.url}/api/tasks/${taskId}/done`, {
				headers: { ...auth, 'Content-Type': 'application/json' },
				data: {}
			});
			expect(done.status(), await done.text()).toBe(200);
		}
		const changed = await ha.get(`${server.url}/api/ha/summary`, {
			headers: { ...auth, 'If-None-Match': etag }
		});
		expect(changed.status()).toBe(200);
		const s2 = (await changed.json()) as Summary;
		const r2 = s2.reminders.find((r) => r.id === taskId)!;
		expect(r2.status).toBe('upcoming');
		expect(r2.last_done).not.toBeNull();
		expect(s2.counts.reminders_overdue).toBe(0);
		// The token does nothing else.
		expect((await ha.get(`${server.url}/api/devices`, { headers: auth })).status()).toBe(403);

		// The app shows it done, attributed to Home Assistant, logged once.
		await page.goto(`${server.url}/device/${deviceId}`);
		const task = page.getByTestId('maintenance').getByTestId('task');
		await expect(task).toHaveCount(1);
		await expect(task.getByTestId('task-due')).not.toContainText('Overdue');
		const log = page.getByTestId('device-log').getByTestId('log-entry');
		await expect(log).toHaveCount(1);
		await expect(log).toHaveAttribute('data-kind', 'maintenance');
		await expect(log).toContainText('Clean the filter');
		await expect(log).toContainText('(Home Assistant)');
		await page.goto(server.url);
		await expect(page.getByTestId('due-soon')).toHaveCount(0);
		await page.goto(`${server.url}/device/${deviceId}`);
		await expect(log).toHaveCount(1);
		expect(await seriousViolations(page)).toEqual([]);
		await noHorizontalScroll(page);
		expect((await ledger(page, server)).items).toEqual([]);
	} finally {
		await ha.dispose();
		await setup.dispose();
		await server.stop();
	}
});

test('(c) everything off: no /mcp, no summary for anonymous or home-network guests, no ledger', async ({
	page,
	playwright,
	browser
}) => {
	test.setTimeout(240_000);
	const setup = await playwright.request.newContext();
	const { server } = await libraryServer(setup);
	const anon = await playwright.request.newContext();
	try {
		// A fresh server: MCP is off, for every caller and method.
		for (const method of ['ping', 'initialize', 'tools/list']) {
			expect((await mcp(anon, server, null, method)).status(), method).toBe(404);
		}
		expect((await anon.get(`${server.url}/mcp`)).status()).toBe(404);
		expect((await mcp(setup, server, null, 'ping')).status()).toBe(404);

		// The summary refuses anonymous callers ...
		expect((await anon.get(`${server.url}/api/ha/summary`)).status()).toBe(401);
		// ... and home-network guests while the LAN reader is on.
		await signIn(page, server);
		const on = await page.request.put(`${server.url}/api/settings/lan-reader`, {
			headers: CSRF,
			data: { enabled: true, ranges: ['127.0.0.0/8'] }
		});
		expect(on.status(), await on.text()).toBe(200);
		const guest = await browser.newContext({ viewport: page.viewportSize() });
		try {
			const g = await guest.newPage();
			await g.goto(server.url + '/');
			await expect(g.getByTestId('lan-banner')).toContainText('Reading on the home network');
			// The guest reads the library, but not the summary.
			expect((await g.request.get(`${server.url}/api/devices`)).status()).toBe(200);
			expect((await g.request.get(`${server.url}/api/ha/summary`)).status()).toBe(401);
			expect((await mcp(g.request, server, null, 'ping')).status()).toBe(404);
			expect(await seriousViolations(g)).toEqual([]);
			await noHorizontalScroll(g);
		} finally {
			await guest.close();
		}

		// The MCP page says it is off; no tokens of either kind exist.
		await page.goto(`${server.url}/manage/mcp`);
		await expect(page.getByRole('heading', { name: 'MCP server', level: 1 })).toBeVisible();
		await expect(page.getByLabel('Turn on the MCP server')).not.toBeChecked();
		const tokens = (await (await page.request.get(`${server.url}/api/tokens`)).json()) as {
			scope: string;
		}[];
		expect(tokens.filter((t) => t.scope !== 'api')).toEqual([]);

		// Nothing went out: no ha_app or mcp rows, an empty ledger.
		expect((await ledger(page, server, 'ha_app')).items).toEqual([]);
		expect((await ledger(page, server, 'mcp')).items).toEqual([]);
		expect((await ledger(page, server)).items).toEqual([]);
	} finally {
		await anon.dispose();
		await setup.dispose();
		await server.stop();
	}
});
