import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// smart import: with AI, the `smart_import` feature and a chat model on
// (a fake, local OpenAI-compatible server with a scripted JSON answer), an
// Inbox document whose model number the rules could not read gets an AI
// suggestion, labelled as such, next to the rule-based one. Nothing is used
// until the editor takes it; accepting files the document with the AI's
// model. An invented number is shown as not in the document and never
// offered. No real model is contacted.
let server: Server;
let fake: http.Server;

function fields(user: string) {
	return user.includes('CN 4315')
		? { brand: 'Liebherr', model: 'CN 4315', device_type: 'Fridge-freezer', doc_type: 'manual' }
		: { brand: 'Liebherr', model: 'KGN 39VL 45', device_type: '', doc_type: '' };
}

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
			const b = JSON.parse(body) as {
				model: string;
				messages: { role: string; content: unknown }[];
			};
			const user = JSON.stringify(b.messages.filter((m) => m.role === 'user'));
			res.writeHead(200, { 'content-type': 'application/json' });
			res.end(
				JSON.stringify({
					id: 'chatcmpl-1',
					object: 'chat.completion',
					model: b.model,
					choices: [
						{
							index: 0,
							message: { role: 'assistant', content: JSON.stringify(fields(user)) },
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

	for (const [name, lines] of [
		[
			'scan_0042.pdf',
			[
				'Instructions for use',
				'Thank you for choosing Liebherr.',
				'Valid for: CN 4315 Index 20',
				'Read carefully before use.'
			]
		],
		[
			'scan_0043.pdf',
			['Instructions for use', 'Thank you for choosing Liebherr.', 'Read carefully.']
		]
	] as const) {
		const up = await request.post(`${server.url}/api/documents`, {
			headers: CSRF,
			multipart: {
				file: { name, mimeType: 'application/pdf', buffer: textPdf([...lines]) }
			}
		});
		expect(up.status(), await up.text()).toBe(201);
	}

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
			features: { smart_import: true },
			roles: { chat: { provider_id: provider, model: 'reader-8b' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	// The queue reads both Inbox documents.
	await expect
		.poll(
			async () => {
				const r = (await (await request.get(`${server.url}/api/inbox`)).json()) as {
					items: { ai?: unknown }[];
				};
				return r.items.length === 2 && r.items.every((i) => !!i.ai);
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

test('the Inbox shows an AI suggestion labelled as such; taking it files the document', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/inbox`);
	await expect(p.getByRole('heading', { name: 'Inbox', level: 1 })).toBeVisible();
	const item = p.getByTestId('inbox-item').filter({ hasText: 'scan_0042.pdf' });
	const ai = item.getByTestId('inbox-ai');
	await expect(ai.getByRole('heading', { name: 'AI AI suggestion' })).toBeVisible();
	await expect(ai.getByTestId('ai-label')).toHaveText('AI');
	await expect(ai).toContainText(`Read by the AI model`);
	const model = ai.getByTestId('ai-field').filter({ hasText: 'Model' });
	await expect(model).toHaveAttribute('data-status', 'fill');
	await expect(model).toContainText('CN 4315');
	await expect(model).toContainText('not found by the rules');
	// The rule-based brand stays; the AI only agrees.
	await expect(item.getByTestId('suggestion')).toContainText(['Liebherr']);
	await expect(ai.getByTestId('ai-field').filter({ hasText: 'Brand' })).toContainText(
		'same as above'
	);

	// An invented model number is not offered.
	const other = p.getByTestId('inbox-item').filter({ hasText: 'scan_0043.pdf' });
	const invented = other.getByTestId('ai-field').filter({ hasText: 'Model' });
	await expect(invented).toHaveAttribute('data-status', 'unverified');
	await expect(invented).toContainText('not in the document: not used');
	await expect(other.getByTestId('inbox-ai-use')).toHaveCount(0);

	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Nothing was used yet; taking the suggestion fills the form.
	await item.getByTestId('inbox-ai-use').click();
	await expect(item.getByLabel('Model', { exact: true })).toHaveValue('CN 4315');
	await expect(item.getByLabel('Brand', { exact: true })).toHaveValue('Liebherr');
	await expect(item.getByLabel('Device type', { exact: true })).toHaveValue('Fridge-freezer');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await item.getByRole('button', { name: 'Create device and add' }).click();
	await expect(p.getByTestId('inbox-done')).toContainText('Added');
	await expect(p.getByTestId('inbox-item')).toHaveCount(1);

	// Filed: the device has the AI's model.
	const devices = (await (await p.request.get(`${server.url}/api/devices`)).json()) as {
		id: number;
		model: string | null;
	}[];
	const list = Array.isArray(devices) ? devices : (devices as { devices: typeof devices }).devices;
	expect(list.map((d) => d.model)).toContain('CN 4315');
});
