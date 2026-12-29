import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// structured extraction, "Accept and replace": the rules
// mis-read a code table whose two columns the text layer joins (E01's remedy
// gets E07's row glued on); the AI's E01 (a fake, local OpenAI-compatible
// server with a scripted answer) is offered as a replacement of the rules'
// card. Accepting sends `replaces`, the old card disappears from the codes,
// and restoring it is refused with a clear message.
let server: Server;
let fake: http.Server;
let device = 0;

const ANSWER = {
	codes: [
		{
			code: 'E01',
			meaning: 'No water supply',
			remedy: 'Open the tap',
			quote: 'E01 No water supply. Open the tap.'
		}
	],
	tasks: [],
	parts: []
};

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(180_000);
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);

	fake = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			if (req.url !== '/v1/chat/completions') {
				res.writeHead(404, { 'content-type': 'application/json' });
				res.end(JSON.stringify({ error: { message: 'not found' } }));
				return;
			}
			const b = JSON.parse(body) as { model: string };
			res.writeHead(200, { 'content-type': 'application/json' });
			res.end(
				JSON.stringify({
					id: 'chatcmpl-1',
					object: 'chat.completion',
					model: b.model,
					choices: [
						{
							index: 0,
							message: { role: 'assistant', content: JSON.stringify(ANSWER) },
							finish_reason: 'stop'
						}
					],
					usage: { prompt_tokens: 50, completion_tokens: 20, total_tokens: 70 }
				})
			);
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	const fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;

	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'washer.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf([
					'Washer WX-7 error codes',
					'E01 No water supply. Open the tap. E07 Door open. Close the door.',
					'E02 Drain pump blocked. Clean the filter. E08 Motor overload. Reduce the load.'
				])
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const doc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Washer', brand: 'Acme', model: 'WX-7' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	device = ((await dev.json()) as { id: number }).id;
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
			features: { extraction: true },
			roles: { chat: { provider_id: provider, model: 'reader-8b' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	await expect
		.poll(
			async () => {
				const r = (await (
					await request.get(`${server.url}/api/devices/${device}/ai/extractions`)
				).json()) as { items: { replaces?: unknown }[] };
				return r.items.some((i) => !!i.replaces);
			},
			{ timeout: 120_000 }
		)
		.toBe(true);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('"Accept and replace" sends `replaces` and the rules\' card disappears', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/device/${device}`);
	const item = p.getByTestId('ai-extraction').filter({ hasText: 'E01' });
	await expect(item.getByTestId('ai-extraction-replaces')).toContainText('E07 Door open');
	const sent = p.waitForRequest(
		(r) => r.method() === 'POST' && /\/api\/ai\/extractions\/\d+\/accept$/.test(r.url())
	);
	await item.getByRole('button', { name: /Accept and replace/ }).click();
	const body = (await sent).postDataJSON() as { replaces?: number };
	expect(typeof body.replaces).toBe('number');
	await expect(item).toHaveCount(0);

	await p.goto(`${server.url}/device/${device}/blinking`);
	const e01 = p.getByTestId('code-cards').locator('[data-testid="code-card"][data-code="E01"]');
	await expect(e01).toHaveCount(1);
	await expect(e01).toHaveAttribute('data-status', 'confirmed');
	await expect(e01).toContainText('Open the tap');
	await expect(e01).not.toContainText('E07 Door open');

	// Restoring the replaced card is refused with a clear message.
	await p.getByRole('button', { name: /Hidden codes/ }).click();
	const old = p.locator('.hidden-cards [data-testid="code-card"][data-code="E01"]');
	await old.getByRole('button', { name: /Restore/ }).click();
	await expect(p.getByRole('alert')).toContainText('An accepted AI card replaced this card');
});
