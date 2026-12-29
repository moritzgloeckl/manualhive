import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Manage › AI › "Delete all AI data". An admin types the phrase and
// every piece of AI data goes (here: the AI queue and AI usage that a test
// job made against a local fake model server); the settings stay. Readers
// cannot call it. Phone and desktop, axe-checked. No real model is
// contacted.
let server: Server;
let fake: http.Server;
let fakeUrl = '';
const READER = { username: 'rita', password: 'reader password 1' };

type Usage = { today: { requests: number }; today_jobs: { requests: number }; recent: unknown[] };
type Queue = { counts: { done: number; queued: number } };

async function signIn(p: Page, who = ADMIN) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: who });
	expect(res.ok(), await res.text()).toBe(true);
}

/** Queues a test job and waits until the queue ran it (one AI call). */
async function makeAiData(request: APIRequestContext) {
	const q = await request.post(`${server.url}/api/ai/queue/test`, { headers: CSRF, data: {} });
	expect(q.ok(), await q.text()).toBe(true);
	await expect
		.poll(
			async () =>
				((await (await request.get(`${server.url}/api/ai/usage`)).json()) as Usage).recent.length,
			{ timeout: 30_000 }
		)
		.toBeGreaterThan(0);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
	fake = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			const parsed = body ? (JSON.parse(body) as { model?: string }) : {};
			res.writeHead(200, { 'content-type': 'application/json' });
			res.end(
				JSON.stringify({
					id: 'c1',
					object: 'chat.completion',
					model: parsed.model,
					choices: [
						{ index: 0, message: { role: 'assistant', content: 'OK' }, finish_reason: 'stop' }
					],
					usage: { prompt_tokens: 9, completion_tokens: 1, total_tokens: 10 }
				})
			);
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;
	const p = await request.post(`${server.url}/api/ai/providers`, {
		headers: CSRF,
		data: { kind: 'openai', name: 'Home server', base_url: fakeUrl }
	});
	expect(p.status(), await p.text()).toBe(201);
	const provider = ((await p.json()) as { id: number }).id;
	const s = await request.put(`${server.url}/api/settings/ai`, {
		headers: CSRF,
		data: {
			enabled: true,
			features: { ingest: true },
			roles: { chat: { provider_id: provider, model: 'tiny' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	const user = await request.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...READER, role: 'reader' }
	});
	expect(user.status(), await user.text()).toBe(201);
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

// Runs on the phone and the desktop project (e2e/playwright.config.ts).
test('an admin deletes all AI data by typing the phrase', async ({ page: p }) => {
	test.setTimeout(90_000);
	await signIn(p);
	const request = p.request;
	await makeAiData(request);
	await p.goto(`${server.url}/manage/ai`);
	const form = p.getByTestId('ai-delete-all');
	await form.scrollIntoViewIfNeeded();
	await expect(form.getByRole('heading', { name: 'Delete all AI data' })).toBeVisible();
	// AI is on: the admin is told it starts over.
	await expect(form.getByTestId('ai-delete-still-on')).toBeVisible();
	const button = form.getByRole('button', { name: 'Delete all AI data' });
	const phrase = form.getByLabel('Type DELETE AI DATA to confirm');
	await expect(button).toBeDisabled();
	await phrase.fill('delete ai data');
	await expect(button).toBeDisabled();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await phrase.fill('DELETE AI DATA');
	await expect(button).toBeEnabled();
	await button.click();
	await expect(form.getByTestId('ai-delete-message')).toContainText('All AI data was deleted');
	await expect(form.getByTestId('ai-delete-message')).toContainText('AI is still on');
	await expect(phrase).toHaveValue('');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// The queue and the usage log are empty; this month's totals stay, so
	// the budget does not start over; the settings stay.
	const usage = (await (await request.get(`${server.url}/api/ai/usage`)).json()) as Usage;
	expect(usage.recent).toEqual([]);
	expect(usage.today.requests).toBeGreaterThan(0);
	expect(usage.today_jobs.requests).toBeGreaterThan(0);
	const queue = (await (await request.get(`${server.url}/api/ai/queue`)).json()) as Queue;
	expect(queue.counts.done).toBe(0);
	const settings = (await (await request.get(`${server.url}/api/settings/ai`)).json()) as {
		enabled: boolean;
		providers: unknown[];
	};
	expect(settings.enabled).toBe(true);
	expect(settings.providers).toHaveLength(1);
});

test('readers cannot delete AI data', async ({ page: p }) => {
	await signIn(p, READER);
	const res = await p.request.post(`${server.url}/api/ai/delete-all`, {
		headers: CSRF,
		data: { confirm: 'DELETE AI DATA' }
	});
	expect(res.status()).toBe(403);
	// Without the CSRF header even the admin is refused.
	await signIn(p);
	const csrf = await p.request.post(`${server.url}/api/ai/delete-all`, {
		data: { confirm: 'DELETE AI DATA' }
	});
	expect(csrf.status()).toBe(403);
});
