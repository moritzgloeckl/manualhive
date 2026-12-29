import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { startPrefixProxy, type Proxy } from './support/proxy';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// With AI, the `ask` feature and a chat model on (a
// fake, local OpenAI-compatible server that streams a scripted answer), a
// question shows the best pages first, then the answer sentence by sentence,
// each citing a page; a citation opens the viewer on that page with the cited
// words highlighted. A question the manuals do not cover is refused with the
// pages. All of it under a Home Assistant Ingress prefix (relative paths,
// streaming through the proxy). No real model is contacted.
const PREFIX = '/api/hassio_ingress/ask123/';
let server: Server;
let proxy: Proxy;
let fake: http.Server;
let fakeUrl = '';
let docId = 0;
let deviceId = 0;
const questions: string[] = [];

/** The scripted answer: cites the page with the code, or declines. */
function answer(user: string): string {
	const question = user.split('Question: ').pop() ?? '';
	questions.push(question);
	if (!/E24/i.test(question)) return 'NOT_IN_MANUALS';
	const n = /\[(\d+)\][^\n]*\n[^[]*E24/.exec(user)?.[1] ?? '1';
	return (
		`Error E24 means the drain pump is blocked [${n}]. ` +
		`Clean the drain filter and restart the programme [${n}]. ` +
		`Call 0800 555 1234 for help [${n}].`
	);
}

function streamAnswer(res: http.ServerResponse, model: string, text: string) {
	res.writeHead(200, { 'content-type': 'text/event-stream' });
	const pieces = text.split(/(?<= )/);
	let i = 0;
	const tick = () => {
		if (i < pieces.length) {
			const chunk = { model, choices: [{ index: 0, delta: { content: pieces[i] } }] };
			res.write(`data: ${JSON.stringify(chunk)}\n\n`);
			i += 1;
			setTimeout(tick, 15);
			return;
		}
		res.write(
			`data: ${JSON.stringify({ model, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] })}\n\n`
		);
		res.write(
			`data: ${JSON.stringify({ model, choices: [], usage: { prompt_tokens: 200, completion_tokens: pieces.length } })}\n\n`
		);
		res.end('data: [DONE]\n\n');
	};
	tick();
}

async function signIn(p: Page) {
	const res = await p.request.post(`${proxy.appUrl}api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(180_000);
	server = await startServer();
	proxy = await startPrefixProxy(server.url, PREFIX);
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
				messages: { role: string; content: string }[];
			};
			const user = b.messages.filter((m) => m.role === 'user').pop()?.content ?? '';
			streamAnswer(res, b.model, answer(user));
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;

	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'washer.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(
					[
						'Washer manual',
						'Error E24: the drain pump is blocked.',
						'Clean the drain filter and restart the programme.'
					],
					'Washer manual'
				)
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	docId = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Washer' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	deviceId = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${deviceId}/documents/${docId}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await expect
		.poll(
			async () => {
				const r = (await (await request.get(`${server.url}/api/search?q=E24`)).json()) as {
					hits: { devices: unknown[] }[];
				};
				return r.hits.length > 0 && r.hits[0].devices.length > 0;
			},
			{ timeout: 120_000 }
		)
		.toBe(true);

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
			features: { ask: true },
			roles: { chat: { provider_id: provider, model: 'answer-8b' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	await request.dispose();
});

test.afterAll(async () => {
	await proxy?.close();
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('a device question shows pages, then a cited answer that opens the page', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${proxy.appUrl}device/${deviceId}`);
	const ask = p.getByTestId('ask');
	await expect(ask.getByRole('heading', { name: 'Ask about this device' })).toBeVisible();
	await ask.getByRole('textbox', { name: 'Your question' }).fill('What does error E24 mean?');
	await ask.getByRole('button', { name: 'Ask' }).click();

	const pages = ask.getByTestId('ask-pages');
	await expect(pages.getByRole('link')).toHaveCount(1);
	await expect(pages).toContainText('Washer manual');
	const answer = ask.getByTestId('ask-answer');
	await expect(answer).toHaveAttribute('data-state', 'answered');
	await expect(answer).toContainText('Error E24 means the drain pump is blocked');
	await expect(answer).toContainText('Clean the drain filter and restart the programme');
	// The sentence with a number that is not on the page was removed.
	await expect(answer).not.toContainText('0800');
	await expect(answer).toContainText('1 sentence without support on the pages was left out.');
	const cites = answer.getByTestId('ask-citation');
	await expect(cites).toHaveCount(2);
	await expect(cites.first()).toHaveAccessibleName(
		'Open page 1 of Washer manual, cited as source 1'
	);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Rating.
	await ask.getByRole('button', { name: 'Helpful', exact: true }).click();
	await expect(ask.getByText('Thanks for the feedback.')).toBeVisible();

	// The citation opens the viewer on the page, the cited words highlighted.
	await cites.first().click();
	await expect(p).toHaveURL(new RegExp(`${PREFIX}view/${docId}#page=1&search=`));
	await expect(p.getByTestId('viewer')).toContainText('Page 1');
	await expect(p.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(p.getByTestId('highlight').first()).toBeVisible();
	const words = await p
		.getByTestId('highlight')
		.evaluateAll((els) => els.map((e) => e.getAttribute('data-word')));
	expect(words.join(' ')).toMatch(/E24/);
	expect(proxy.escaped).toEqual([]);
});

test('a question the manuals do not cover is refused with the pages', async ({ page: p }) => {
	await signIn(p);
	await p.goto(proxy.appUrl);
	const ask = p.getByTestId('ask');
	await expect(ask.getByRole('heading', { name: 'Ask your manuals' })).toBeVisible();
	await ask.getByRole('textbox', { name: 'Your question' }).fill('What is the capital of France?');
	await ask.getByRole('button', { name: 'Ask' }).click();
	const refused = ask.getByTestId('ask-refused');
	await expect(refused).toContainText("Your manuals don't cover this");
	await expect(ask.getByTestId('ask-answer')).toHaveAttribute('data-state', 'refused');
	await expect(ask.getByTestId('ask-citation')).toHaveCount(0);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// A follow-up keeps the conversation (and its scope).
	await ask.getByRole('textbox', { name: 'Follow-up question' }).fill('And error E24?');
	await ask.getByRole('button', { name: 'Ask a follow-up' }).click();
	await expect(ask.getByRole('heading', { name: 'And error E24?' })).toBeVisible();
	await expect(ask.getByTestId('ask-answer').last()).toHaveAttribute('data-state', 'answered');
	await expect(ask.getByTestId('ask-answer').last()).toContainText(
		'Error E24 means the drain pump is blocked'
	);
	expect(proxy.escaped).toEqual([]);
});
