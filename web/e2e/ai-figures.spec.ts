import { expect, request, test, type APIRequestContext, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { legendPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// With AI, "Reading new manuals" and a vision model on (a fake,
// local OpenAI-compatible server with scripted JSON answers), the queue
// finds the pictures of a manual's pages and describes them. Readers see
// none of that AI text until an editor approves it: before, "what
// does the snowflake mean" finds no legend text for them. The editor's
// review page lists the picture with an instruction ("Press START to
// begin") first, marked "Check carefully", and "Approve all for this
// manual" shows readers the text as the editor saw it. Then the reader's
// search finds the legend page through the snowflake icon's description,
// and opening the hit outlines the icon on the page. No real model is
// contacted.
let server: Server;
let fake: http.Server;
let docId = 0;
const QUERY = 'what does the snowflake mean';
const LEGEND = ['Super freeze', 'Eco mode', 'Door alarm', 'Press START to begin'];
const SYMBOLS = ['snowflake', 'leaf', 'bell', 'hand'];
const READER = { username: 'kim', password: 'reader password 1' };
const RISKY_QUERY = 'hand';
let calls = 0;

interface ChatBody {
	model: string;
	messages: { role: string; content: string | { type: string; text?: string }[] }[];
	response_format?: { json_schema?: { name?: string } };
}

/** The scripted answer: the icon named by the meaning read from it. */
function answer(body: ChatBody): unknown {
	if (body.response_format?.json_schema?.name !== 'figure_text') return {};
	const user = body.messages.find((m) => m.role === 'user')?.content;
	const text = Array.isArray(user) ? (user.find((p) => p.type === 'text')?.text ?? '') : '';
	const read = (text.split('Text read from the picture:\n')[1] ?? '').toLowerCase();
	let i = LEGEND.findIndex((m) => read.includes(m.split(' ')[0].toLowerCase()));
	if (i < 0) i = calls % LEGEND.length;
	calls += 1;
	if (i === 3) {
		// An instruction: checked first, description and legend alike.
		return {
			description: 'Press the hand symbol to start.',
			labels: [],
			legend: [{ symbol: SYMBOLS[i], meaning: LEGEND[i] }]
		};
	}
	return {
		description: `A ${SYMBOLS[i]} symbol of the control panel.`,
		labels: [],
		legend: [{ symbol: SYMBOLS[i], meaning: LEGEND[i] }]
	};
}

async function signIn(p: Page, who: { username: string; password: string } = ADMIN) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: who });
	expect(res.ok(), await res.text()).toBe(true);
}

interface Hits {
	hits: {
		page: number;
		snippet: { text: string };
		ai?: { kind: string; figure?: { id: number } | null } | null;
	}[];
}

/** The reader's search hits for `q` (signed in as the reader in `request`). */
async function readerHits(request: APIRequestContext, q: string): Promise<Hits['hits']> {
	const r = await request.get(`${server.url}/api/search?q=${encodeURIComponent(q)}`);
	expect(r.ok(), await r.text()).toBe(true);
	return ((await r.json()) as Hits).hits;
}

async function upload(request: APIRequestContext, name: string, pdf: Buffer): Promise<number> {
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name, mimeType: 'application/pdf', buffer: pdf } }
	});
	expect(up.status(), await up.text()).toBe(201);
	const id = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${id}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	return id;
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	test.setTimeout(240_000);
	server = await startServer();
	await setupAdmin(request, server.url);
	fake = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			res.setHeader('content-type', 'application/json');
			if (req.url !== '/v1/chat/completions') {
				res.writeHead(404);
				res.end(JSON.stringify({ error: { message: 'not found' } }));
				return;
			}
			const parsed = JSON.parse(body) as ChatBody;
			res.writeHead(200);
			res.end(
				JSON.stringify({
					id: 'chatcmpl-1',
					object: 'chat.completion',
					model: parsed.model,
					choices: [
						{
							index: 0,
							message: { role: 'assistant', content: JSON.stringify(answer(parsed)) },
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

	docId = await upload(
		request,
		'fridge.pdf',
		legendPdf(
			['Fridge-freezer FR-200', 'Read this manual before you use the appliance.'],
			'Control panel symbols',
			LEGEND
		)
	);

	// AI on with a vision model and "Reading new manuals" (as in Manage > AI).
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
			roles: { vision: { provider_id: provider, model: 'vision' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	// The queue worker describes the pictures in the background (the
	// admin, an editor, finds the text before anyone approves it).
	await expect
		.poll(
			async () => {
				const r = (await (
					await request.get(`${server.url}/api/search?q=${encodeURIComponent(QUERY)}`)
				).json()) as { hits: { ai?: { kind: string } | null }[] };
				return r.hits.some((h) => h.ai?.kind === 'figure');
			},
			{ timeout: 90_000 }
		)
		.toBe(true);
	// Every picture is described.
	await expect
		.poll(
			async () => {
				const r = (await (await request.get(`${server.url}/api/documents/${docId}/ai`)).json()) as {
					figures: { model: string | null }[];
				};
				return r.figures.length === LEGEND.length && r.figures.every((f) => f.model);
			},
			{ timeout: 90_000 }
		)
		.toBe(true);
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

/** A request context signed in as the reader. */
async function readerRequest(): Promise<APIRequestContext> {
	const reader = await request.newContext();
	const login = await reader.post(`${server.url}/api/auth/login`, { headers: CSRF, data: READER });
	expect(login.ok(), await login.text()).toBe(true);
	return reader;
}

test('before an editor approves, readers see no AI text of the pictures', async ({ page: p }) => {
	const reader = await readerRequest();
	for (const q of [QUERY, 'snowflake', RISKY_QUERY]) {
		const hits = await readerHits(reader, q);
		// The page may be found through its own text, never through the AI's.
		expect(hits.filter((h) => h.ai)).toEqual([]);
		expect(JSON.stringify(hits).toLowerCase()).not.toContain('snowflake');
		expect(JSON.stringify(hits).toLowerCase()).not.toContain('hand symbol');
	}
	expect((await reader.get(`${server.url}/api/documents/${docId}/ai`)).status()).toBe(403);
	const approve = await reader.post(`${server.url}/api/documents/${docId}/ai/figures/approve`, {
		headers: CSRF,
		data: { figures: [{ id: 1, generated_at: 1 }] }
	});
	expect(approve.status()).toBe(403);
	await reader.dispose();

	await signIn(p, READER);
	const searched = p.waitForResponse((r) => r.url().includes('/api/search?'));
	await p.goto(`${server.url}/search?q=${encodeURIComponent(QUERY)}`);
	await searched;
	await expect(
		p.getByTestId('search-none').or(p.getByRole('link', { name: /fridge/i }).first())
	).toBeVisible();
	await expect(p.getByTestId('ai-match')).toHaveCount(0);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

test('the review page lists the picture to check carefully first and approves all', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/view/${docId}/ai`);
	await expect(p.getByTestId('ai-awaiting-notice')).toHaveText(
		'4 pictures are not shown to readers until you approve them.'
	);
	const figures = p.getByTestId('ai-figure');
	await expect(figures).toHaveCount(4);
	// The instruction comes first, marked, with the lines to compare.
	const first = figures.first();
	await expect(first.getByTestId('ai-check-carefully')).toHaveText('Check carefully');
	await expect(first.getByTestId('ai-figure-description')).toHaveText(
		'Press the hand symbol to start.'
	);
	const risky = first.getByRole('group', { name: 'Check these lines against the page' });
	await expect(risky.getByTestId('ai-risky-description')).toHaveText(
		'Press the hand symbol to start.'
	);
	await expect(risky).toContainText('hand: Press START to begin');
	await expect(p.getByTestId('ai-check-carefully')).toHaveCount(1);
	const snowflake = figures.filter({ hasText: 'A snowflake symbol' });
	await expect(snowflake.getByTestId('ai-figure-description')).toHaveText(
		'A snowflake symbol of the control panel.'
	);
	await expect(snowflake).toContainText('snowflake: Super freeze');
	await expect(snowflake.getByTestId('ai-status')).toHaveText('Not reviewed');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await p.getByRole('button', { name: 'Approve all for this manual' }).click();
	await expect(p.getByRole('status')).toHaveText('4 pictures approved.');
	await expect(p.getByTestId('ai-awaiting-notice')).toHaveCount(0);
	await expect(p.getByTestId('ai-approve-all')).toHaveCount(0);
	await expect(p.getByTestId('ai-check-carefully')).toHaveCount(0);
	for (const status of await p.getByTestId('ai-status').allTextContents()) {
		expect(status).toBe('Approved');
	}
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await snowflake.getByRole('link', { name: 'Show on p. 2' }).click();
	await expect(p.getByTestId('figure-highlight')).toBeVisible();
});

test('once approved, "what does the snowflake mean" opens the legend page with the icon outlined', async ({
	page: p
}) => {
	const reader = await readerRequest();
	await expect
		.poll(async () => (await readerHits(reader, QUERY)).some((h) => h.ai?.figure), {
			timeout: 30_000
		})
		.toBe(true);
	// The instruction too, in the picture it describes.
	expect((await readerHits(reader, RISKY_QUERY)).some((h) => h.ai?.figure)).toBe(true);
	await reader.dispose();

	await signIn(p, READER);
	await p.goto(`${server.url}/search?q=${encodeURIComponent(QUERY)}`);
	const hit = p
		.getByRole('link')
		.filter({ has: p.getByTestId('ai-match') })
		.first();
	await expect(hit.getByTestId('ai-match')).toContainText(
		'Found in the AI description of a picture on p. 2'
	);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await hit.click();
	await expect(p).toHaveURL(new RegExp(`/view/${docId}#page=2&search=.*&fig=`));
	await expect(p.getByTestId('viewer')).toHaveAttribute('data-page', '2');
	const outline = p.getByTestId('figure-highlight');
	await expect(outline).toBeVisible();
	// The page picture (inside the page, next to its notes and highlights).
	await expect(
		p
			.getByTestId('pdf-page')
			.getByRole('img', { name: /The picture your search found is outlined\./ })
	).toBeVisible();
	// The outline sits at the snowflake, the top icon of the legend.
	const page = await p.getByTestId('pdf-page').boundingBox();
	const box = await outline.boundingBox();
	expect(page && box).toBeTruthy();
	const top = (box!.y - page!.y) / page!.height;
	const left = (box!.x - page!.x) / page!.width;
	expect(top).toBeGreaterThan(0.15);
	expect(top).toBeLessThan(0.25);
	expect(left).toBeLessThan(0.2);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Another page drops the outline.
	await p.keyboard.press('ArrowLeft');
	await expect(p.getByTestId('viewer')).toHaveAttribute('data-page', '1');
	await expect(outline).toHaveCount(0);
});
