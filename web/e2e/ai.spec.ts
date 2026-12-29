import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin turns AI on, adds a (fake, local) OpenAI-compatible model
// server with an API key, tests the connection, picks the text model and
// queues a test job that the AI queue runs; usage and the queue show it.
// A cloud provider is flagged as leaving the home network. No real
// provider or model is contacted.
let server: Server;
let fake: http.Server;
let fakeUrl = '';
const KEY = 'sk-e2e-ai-5b8d1f';
const seen: { path: string; auth: string; model?: string }[] = [];

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	seen.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	fake = http.createServer((req, res) => {
		const url = new URL(req.url ?? '/', 'http://localhost');
		const auth = req.headers.authorization ?? '';
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			const parsed = body ? (JSON.parse(body) as { model?: string }) : {};
			seen.push({ path: url.pathname, auth, model: parsed.model });
			const json = (status: number, v: unknown) => {
				res.writeHead(status, { 'content-type': 'application/json' });
				res.end(JSON.stringify(v));
			};
			if (auth !== `Bearer ${KEY}`) {
				json(401, { error: { message: 'invalid api key' } });
			} else if (url.pathname === '/v1/models') {
				json(200, { object: 'list', data: [{ id: 'tiny', object: 'model' }] });
			} else if (url.pathname === '/v1/chat/completions') {
				json(200, {
					id: 'c1',
					object: 'chat.completion',
					model: parsed.model,
					choices: [
						{ index: 0, message: { role: 'assistant', content: 'OK' }, finish_reason: 'stop' }
					],
					usage: { prompt_tokens: 9, completion_tokens: 1, total_tokens: 10 }
				});
			} else {
				json(404, { error: { message: 'not found' } });
			}
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('Manage › AI: provider, test connection, models, switches, queue and usage', async ({
	page: p
}) => {
	test.setTimeout(120_000);
	await signIn(p);
	await p.goto(`${server.url}/manage`);
	await p.getByRole('link', { name: /^AI/ }).click();
	await expect(p.getByRole('heading', { name: 'AI', level: 1 })).toBeVisible();
	await expect(p.getByTestId('ai-queue-state')).toHaveText('AI is off: nothing runs.');
	await expect(p.getByText('No providers yet.')).toBeVisible();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// A provider in the home network, with a key.
	await p.getByTestId('ai-add-provider').click();
	const form = p.getByTestId('ai-provider-form');
	await form.getByLabel('Type').selectOption('openai');
	await form.getByLabel('Name').fill('Home server');
	await form.getByLabel('Address').fill(fakeUrl);
	await form.getByLabel('API key').fill(KEY);
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await form.getByRole('button', { name: 'Save provider' }).click();
	await expect(p.getByText('Provider saved.')).toBeVisible();
	const item = p
		.getByTestId('ai-providers')
		.getByRole('listitem')
		.filter({ hasText: 'Home server' });
	await expect(item.getByText('Stays in your home network')).toBeVisible();
	await expect(item.getByText('Key stored')).toBeVisible();
	const view = await (await p.request.get(`${server.url}/api/settings/ai`)).text();
	expect(view).not.toContain(KEY);
	// Nothing was sent while AI is off.
	expect(seen).toEqual([]);

	// A cloud provider is flagged (no request is made to it).
	await p.getByTestId('ai-add-provider').click();
	await form.getByLabel('Type').selectOption('anthropic');
	await expect(form.getByLabel('Address')).toHaveValue('https://api.anthropic.com');
	await expect(form.getByLabel('Effort')).toBeVisible();
	await form.getByRole('button', { name: 'Save provider' }).click();
	const cloud = p
		.getByTestId('ai-providers')
		.getByRole('listitem')
		.filter({ hasText: 'Anthropic' });
	await expect(cloud.getByText('Leaves your home network', { exact: true })).toBeVisible();

	// AI on, with one feature.
	const settings = p.getByTestId('ai-settings');
	await settings.getByLabel(/Use AI/).check();
	await settings.getByLabel(/Reading new manuals/).check();
	await settings.getByRole('button', { name: 'Save AI settings' }).click();
	await expect(settings.getByText('AI settings saved.')).toBeVisible();
	await expect(p.getByTestId('ai-queue-state')).toHaveText('Waiting for work.');

	// Test connection.
	await item.getByLabel('Model to try').fill('tiny');
	await item.getByRole('button', { name: 'Test connection to Home server' }).click();
	const result = item.getByRole('status').filter({ hasText: 'Connected.' });
	await expect(result).toBeVisible();
	await expect(result).toContainText('1 model available');
	await expect(result).toContainText('Reply from tiny: “OK”');
	expect(seen.map((s) => s.path)).toEqual(['/v1/models', '/v1/chat/completions']);

	// The text model.
	const roles = p.getByTestId('ai-roles');
	await roles.getByLabel('Provider').first().selectOption({ label: 'Home server' });
	await roles.getByLabel('Model').first().fill('tiny');
	await roles.getByRole('button', { name: 'Save models' }).click();
	await expect(roles.getByText('Models saved.')).toBeVisible();
	// Anthropic cannot be the embedding provider.
	await expect(roles.locator('#ai-role-embedding-provider option')).toHaveText([
		'Not set',
		'Home server'
	]);

	// A test job runs through the queue.
	const queue = p.getByTestId('ai-queue');
	await queue.getByRole('button', { name: 'Queue a test job' }).click();
	await expect(queue.getByText('Test job queued.')).toBeVisible();
	// The counts and the recent jobs are read separately: refresh until both
	// show the finished job (the counts may lag one refresh).
	await expect(async () => {
		await queue.getByRole('button', { name: 'Refresh' }).click();
		await expect(queue.getByTestId('ai-jobs').getByRole('listitem').first()).toContainText('done', {
			timeout: 1000
		});
		await expect(queue.getByTestId('ai-queue-counts')).toContainText('Done 1', { timeout: 1000 });
	}).toPass({ timeout: 30_000 });
	const usage = p.getByTestId('ai-usage');
	await expect(usage.getByText(/^Today \(UTC\): 2 calls/)).toBeVisible();
	await expect(usage.getByTestId('ai-calls').getByRole('listitem')).toHaveCount(3);

	// Pause and resume.
	await queue.getByRole('button', { name: 'Pause' }).click();
	await expect(p.getByTestId('ai-queue-state')).toHaveText('Paused.');
	await queue.getByRole('button', { name: 'Resume' }).click();
	await expect(p.getByTestId('ai-queue-state')).toHaveText('Waiting for work.');

	// Scanned from the top (the phone tab bar covers whatever sits under it).
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	const page = await (await p.request.get(`${server.url}/api/ai/usage`)).text();
	expect(page).not.toContain(KEY);
});
