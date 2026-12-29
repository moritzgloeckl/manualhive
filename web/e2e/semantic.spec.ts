import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// With AI, the `embeddings` feature and an embedding model on (a
// fake, local OpenAI-compatible server with deterministic vectors), the
// background queue embeds the pages; a paraphrase then finds a page that
// shares no word with it, and only that hit carries the quiet "Semantic
// match" tag. A code query looks exactly as without AI. No real model is
// contacted.
let server: Server;
let fake: http.Server;
let fakeUrl = '';
const embedCalls: string[][] = [];
const PARAPHRASE = "water won't drain";

/** The fake model: concept dimensions plus small hashed word weights. */
function vector(text: string): number[] {
	const v = new Array<number>(16).fill(0);
	const stop = new Set(['the', 'a', 'and', 'of', 'to', 'through', 'out', 'won', 't', 'behind']);
	const concept: Record<string, number> = {
		drain: 0,
		pump: 0,
		empty: 0,
		water: 1,
		liquid: 1,
		descale: 2
	};
	for (const w of text.toLowerCase().split(/[^\p{L}\p{N}]+/u)) {
		if (!w || stop.has(w)) continue;
		if (w in concept) v[concept[w]] += 1;
		else {
			let h = 7;
			for (const c of w) h = (h * 31 + c.charCodeAt(0)) % 1_000_003;
			v[3 + (h % 13)] += 0.05;
		}
	}
	return v;
}

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

async function upload(request: APIRequestContext, name: string, lines: string[]) {
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name, mimeType: 'application/pdf', buffer: textPdf(lines) } }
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
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	test.setTimeout(240_000);
	embedCalls.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	fake = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			const parsed = body ? (JSON.parse(body) as { model?: string; input?: string[] }) : {};
			res.writeHead(req.url === '/v1/embeddings' ? 200 : 404, {
				'content-type': 'application/json'
			});
			if (req.url !== '/v1/embeddings') {
				res.end(JSON.stringify({ error: { message: 'not found' } }));
				return;
			}
			const input = parsed.input ?? [];
			embedCalls.push(input);
			res.end(
				JSON.stringify({
					object: 'list',
					model: parsed.model,
					data: input.map((t, index) => ({ object: 'embedding', index, embedding: vector(t) })),
					usage: { prompt_tokens: 3, total_tokens: 3 }
				})
			);
		});
	});
	await new Promise<void>((r) => fake.listen(0, '127.0.0.1', r));
	fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;

	await upload(request, 'dishwasher.pdf', [
		'Dishwasher manual',
		'Error E24: drain blocked.',
		'Clean the filters and check the drain pump.'
	]);
	await upload(request, 'washer.pdf', [
		'Laundry care',
		'Pump out the remaining liquid through the emergency hose behind the flap.'
	]);

	// Both pages are in the text index (it follows processing closely).
	for (const q of ['blocked', 'emergency']) {
		await expect
			.poll(
				async () => {
					const r = (await (await request.get(`${server.url}/api/search?q=${q}`)).json()) as {
						hits: unknown[];
						indexing: boolean;
					};
					return r.hits.length > 0 && !r.indexing;
				},
				{ timeout: 60_000 }
			)
			.toBe(true);
	}

	// AI on with the embedding model (as an admin would in Manage > AI).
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
			features: { embeddings: true },
			roles: { embedding: { provider_id: provider, model: 'embed' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	// The queue worker chunks and embeds the pages in the background.
	await expect
		.poll(
			async () => {
				const q = (await (await request.get(`${server.url}/api/ai/queue`)).json()) as {
					embeddings: { chunks: number; embedded: number };
				};
				return q.embeddings.chunks > 0 && q.embeddings.embedded === q.embeddings.chunks;
			},
			{ timeout: 60_000 }
		)
		.toBe(true);
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('a paraphrase finds a page by meaning, labelled as a semantic match', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/search?q=${encodeURIComponent(PARAPHRASE)}`);
	const washer = p.getByRole('link').filter({ hasText: 'Pump out the remaining liquid' });
	await expect(washer).toBeVisible();
	await expect(washer.getByTestId('semantic-match')).toHaveText('Semantic match');
	// Screen readers also hear what the label means.
	await expect(washer).toContainText('Found by meaning: the page may use other words.');
	// The text match carries no tag.
	const dishwasher = p.getByRole('link').filter({ hasText: 'drain blocked' });
	await expect(dishwasher).toBeVisible();
	await expect(dishwasher.getByTestId('semantic-match')).toHaveCount(0);
	await expect(p.getByTestId('semantic-match')).toHaveCount(1);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Opening it goes to the page, as for any hit.
	await washer.click();
	await expect(p).toHaveURL(/\/view\/\d+/);
});

test('a code query looks exactly as without AI', async ({ page: p }) => {
	await signIn(p);
	const calls = embedCalls.length;
	await p.goto(`${server.url}/search?q=E24`);
	await expect(p.getByTestId('best-match')).toContainText('drain blocked');
	await expect(p.getByTestId('semantic-match')).toHaveCount(0);
	// The code query was never embedded.
	expect(embedCalls.length).toBe(calls);
	expect(await seriousViolations(p)).toEqual([]);
});

test('Manage › AI shows how far the embedding has come', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/manage/ai`);
	await expect(p.getByTestId('ai-embedding-progress')).toHaveText(
		/Meaning-based search: (\d+) of \1 passages ready\./
	);
	await expect(p.locator('#ai-reranker-provider option')).toHaveText(['Not set', 'Home server']);
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});
