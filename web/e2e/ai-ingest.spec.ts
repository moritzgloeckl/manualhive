import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// With AI and "Reading new manuals" on (a fake, local
// OpenAI-compatible chat server with scripted JSON answers), the queue
// writes a summary, keywords and questions per page in the household
// languages. A German question then finds the English-only page, labelled
// as found in the AI text, and opens the original page; editors review
// and correct the AI text per document. No real model is contacted.
let server: Server;
let fake: http.Server;
let docId = 0;
let provider = 0;
const GERMAN = 'Kalkablagerungen Kaffeemaschine';

interface ChatBody {
	model: string;
	messages: { role: string; content: string }[];
	response_format?: {
		json_schema?: { name?: string; schema?: Record<string, unknown> };
	};
}

/** The English summary of the descaling page: each model writes its own. */
function descaleSummary(model: string): string {
	if (model === 'chat-b') return 'How to descale the coffee machine again.';
	if (model === 'chat-c') return 'Never shown before.';
	return 'How to descale the coffee machine.';
}

/** The scripted answer to one chat request. */
function answer(body: ChatBody): unknown {
	const name = body.response_format?.json_schema?.name;
	const schema = body.response_format?.json_schema?.schema as
		| { properties?: { languages?: { items?: { properties?: { lang?: { enum?: string[] } } } } } }
		| undefined;
	if (name !== 'page_text') return { sections: [] };
	const langs = schema?.properties?.languages?.items?.properties?.lang?.enum ?? ['en'];
	const user = body.messages.filter((m) => m.role === 'user').at(-1)?.content ?? '';
	const descale = user.includes('descaler');
	return {
		languages: langs.map((lang) =>
			lang === 'de' && descale
				? {
						lang,
						summary: 'So wird die Kaffeemaschine entkalkt.',
						keywords: ['Entkalkung'],
						questions: ['Wie entferne ich Kalkablagerungen aus der Kaffeemaschine?']
					}
				: {
						lang,
						summary: descale ? descaleSummary(body.model) : 'About this page.',
						keywords: descale ? ['descaling'] : [],
						questions: descale ? ['How do I descale the coffee machine?'] : []
					}
		)
	};
}

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

async function upload(request: APIRequestContext, name: string, lines: string[]): Promise<number> {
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
	return id;
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	test.setTimeout(240_000);
	server = await startServer();
	await setupAdmin(request, server.url);
	const langs = await request.put(`${server.url}/api/settings/languages`, {
		headers: CSRF,
		data: { languages: ['en', 'de'] }
	});
	expect(langs.ok(), await langs.text()).toBe(true);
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

	docId = await upload(request, 'coffee.pdf', [
		'Coffee machine care',
		'Descaling: fill the water tank with descaler and start the cleaning program.',
		'Rinse twice afterwards.'
	]);

	// AI on with a chat model and "Reading new manuals" (as in Manage > AI).
	const p = await request.post(`${server.url}/api/ai/providers`, {
		headers: CSRF,
		data: { kind: 'openai', name: 'Home server', base_url: fakeUrl }
	});
	expect(p.status(), await p.text()).toBe(201);
	provider = ((await p.json()) as { id: number }).id;
	const s = await request.put(`${server.url}/api/settings/ai`, {
		headers: CSRF,
		data: {
			enabled: true,
			features: { ingest: true },
			roles: { chat: { provider_id: provider, model: 'chat' } }
		}
	});
	expect(s.ok(), await s.text()).toBe(true);
	// The queue worker writes the AI text in the background; search follows.
	await expect
		.poll(
			async () => {
				const r = (await (
					await request.get(`${server.url}/api/search?q=${encodeURIComponent(GERMAN)}`)
				).json()) as { hits: { source: string }[] };
				return r.hits.some((h) => h.source === 'ai');
			},
			{ timeout: 90_000 }
		)
		.toBe(true);
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('a German question finds the English page through its AI text', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/search?q=${encodeURIComponent(GERMAN)}`);
	const hit = p.getByRole('link').filter({ hasText: 'Wie entferne ich Kalkablagerungen' });
	await expect(hit).toBeVisible();
	await expect(hit.getByTestId('ai-match')).toContainText('Found in an AI question about p. 1');
	// Screen readers hear where the words come from.
	await expect(hit).toContainText('Written by AI from this page.');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// It opens the original page.
	await hit.click();
	await expect(p).toHaveURL(new RegExp(`/view/${docId}#page=1`));
	await expect(p.getByTestId('viewer')).toHaveAttribute('data-page', '1');
});

test('an editor corrects the AI summary of a page', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/view/${docId}/ai`);
	await expect(p.getByRole('heading', { level: 1 })).toContainText('AI summaries of');
	const english = p.locator('[data-testid="ai-page-text"][data-lang="en"]');
	await expect(english.getByTestId('ai-summary')).toHaveText('How to descale the coffee machine.');
	await expect(english.getByTestId('ai-status')).toHaveText('Not reviewed');
	await expect(english).toContainText('chat, prompt v1');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await english.getByRole('button', { name: 'Edit: Page 1 (English)' }).click();
	const summary = p.getByLabel('Summary');
	await expect(summary).toBeFocused();
	await summary.fill('Descale every month with the descaler.');
	await p.getByLabel('Keywords').fill('descaling, monthly care');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await p.getByRole('button', { name: 'Save', exact: true }).click();
	await expect(english.getByTestId('ai-summary')).toHaveText(
		'Descale every month with the descaler.'
	);
	await expect(english.getByTestId('ai-status')).toHaveText('Edited');
	await expect(p.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();

	// Hiding the German text keeps it out of search.
	const german = p.locator('[data-testid="ai-page-text"][data-lang="de"]');
	await german.getByRole('button', { name: 'Hide: Page 1 (German)' }).click();
	await expect(german.getByTestId('ai-status')).toHaveText('Hidden');
	await expect
		.poll(async () => {
			const r = (await (
				await p.request.get(`${server.url}/api/search?q=${encodeURIComponent(GERMAN)}`)
			).json()) as { hits: unknown[] };
			return r.hits.length;
		})
		.toBe(0);
	await german.getByRole('button', { name: 'Show again: Page 1 (German)' }).click();
	await expect(german.getByTestId('ai-status')).toHaveText('Not reviewed');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

test('the viewer links editors to the review and Manage › AI shows progress', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/view/${docId}`);
	await expect(p.getByTestId('ai-review-link').first()).toHaveAttribute(
		'href',
		`/view/${docId}/ai`
	);
	await p.goto(`${server.url}/manage/ai`);
	await expect(p.getByTestId('ai-ingest-progress')).toContainText(
		'Pages with AI summaries: 1 done, 0 waiting.'
	);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

interface ReviewRow {
	id: number;
	lang: string;
	summary: string;
	status: string;
	proposal: { content: { summary: string } } | null;
}

test('Accept all takes only the changes shown and keeps approved text', async ({ page: p }) => {
	await signIn(p);
	const req = p.request;
	const review = async () =>
		(await (await req.get(`${server.url}/api/documents/${docId}/ai`)).json()) as {
			pages: ReviewRow[];
			rerun_pending: boolean;
		};
	const rowOf = async (lang: string) => (await review()).pages.find((r) => r.lang === lang)!;
	const useModel = async (model: string) => {
		const s = await req.put(`${server.url}/api/settings/ai`, {
			headers: CSRF,
			data: { roles: { chat: { provider_id: provider, model } } }
		});
		expect(s.ok(), await s.text()).toBe(true);
	};
	// The German text is approved; a re-run writes the same German text.
	const de = await rowOf('de');
	const approve = await req.patch(`${server.url}/api/ai/page-texts/${de.id}`, {
		headers: CSRF,
		data: { status: 'approved' }
	});
	expect(approve.ok(), await approve.text()).toBe(true);
	const englishBefore = (await rowOf('en')).summary;

	await useModel('chat-b');
	await p.goto(`${server.url}/view/${docId}/ai`);
	await p.getByTestId('ai-rerun').click();
	const change = p.getByTestId('ai-proposal');
	// Only the English change is shown; the unchanged German one is not.
	await expect(change).toHaveCount(1, { timeout: 30_000 });
	await expect(change).toContainText('again');
	const acceptAll = p.getByTestId('ai-accept-all');
	await expect(acceptAll).toBeEnabled();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// Meanwhile, a newer re-run (from another tab) replaces the English
	// proposal with one this page never showed.
	await useModel('chat-c');
	const rerun = await req.post(`${server.url}/api/documents/${docId}/ai/rerun`, {
		headers: CSRF
	});
	expect(rerun.status(), await rerun.text()).toBe(202);
	await expect
		.poll(async () => (await rowOf('en')).proposal?.content.summary, { timeout: 30_000 })
		.toBe('Never shown before.');
	await expect.poll(async () => (await review()).rerun_pending).toBe(false);

	// "Accept all" on the page drawn before: the unseen proposal is not taken.
	await acceptAll.click();
	await expect(p.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();
	let en = await rowOf('en');
	expect(en.summary).toBe(englishBefore);
	expect(en.proposal?.content.summary).toBe('Never shown before.');
	expect((await rowOf('de')).status).toBe('approved');
	// The page now shows it; accepting it takes exactly that change.
	await expect(change).toContainText('Never shown before.');
	await acceptAll.click();
	await expect(change).toHaveCount(0);
	en = await rowOf('en');
	expect(en.summary).toBe('Never shown before.');
	expect(en.status).toBe('draft');
	const german = await rowOf('de');
	expect(german.status).toBe('approved');
	expect(german.summary).toBe(de.summary);
	expect(german.proposal).toBeNull();
	const germanRow = p.locator('[data-testid="ai-page-text"][data-lang="de"]');
	await expect(germanRow.getByTestId('ai-status')).toHaveText('Approved');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await useModel('chat');
});

test('retyping a document to a receipt warns that its AI text goes for good', async ({
	page: p
}) => {
	await signIn(p);
	const req = p.request;
	const dev = await req.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Coffee machine' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	const device = ((await dev.json()) as { id: number }).id;
	const link = await req.put(`${server.url}/api/devices/${device}/documents/${docId}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await p.goto(`${server.url}/device/${device}`);
	await p.getByTestId('device-doc').getByRole('button', { name: /^Edit/ }).click();
	const dialog = p.getByTestId('doc-edit');
	const warning = dialog.getByTestId('doc-edit-ai-lost');
	const type = dialog.getByLabel('Document type');
	await expect(warning).toHaveCount(0);
	await type.selectOption('receipt');
	await expect(warning).toBeVisible();
	await expect(warning).toContainText('deletes the AI summaries and figure text');
	await expect(type).toHaveAccessibleDescription(/AI never reads receipts/);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await type.selectOption('manual');
	await expect(warning).toHaveCount(0);
	await type.selectOption('warranty');
	await expect(warning).toBeVisible();
	await dialog.getByRole('button', { name: 'Save' }).click();
	await expect(dialog).toBeHidden();
	const review = (await (await req.get(`${server.url}/api/documents/${docId}/ai`)).json()) as {
		pages: unknown[];
		outlines: unknown[];
	};
	expect(review.pages).toHaveLength(0);
	expect(review.outlines).toHaveLength(0);
});

test('the edit dialog warns at once and keeps the warning when the lookup fails', async ({
	page: p
}) => {
	// No gap while the lookup runs, and a failed lookup keeps it.
	await signIn(p);
	const req = p.request;
	const id = await upload(req, 'grinder.pdf', ['Grinder care', 'Clean the burrs weekly.']);
	const dev = await req.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Grinder' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	const device = ((await dev.json()) as { id: number }).id;
	const link = await req.put(`${server.url}/api/devices/${device}/documents/${id}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await p.route(`**/api/documents/${id}/ai`, (r) =>
		r.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"boom"}' })
	);
	await p.goto(`${server.url}/device/${device}`);
	await p.getByTestId('device-doc').getByRole('button', { name: /^Edit/ }).click();
	const dialog = p.getByTestId('doc-edit');
	const warning = dialog.getByTestId('doc-edit-ai-lost');
	await dialog.getByLabel('Document type').selectOption('receipt');
	await expect(warning).toBeVisible();
	await p.waitForTimeout(300);
	await expect(warning).toBeVisible();
});

test('filing an Inbox document as a receipt warns that its AI text goes for good', async ({
	page: p
}) => {
	// The same warning as the edit dialog when an Inbox document is
	// filed as a receipt or warranty paper.
	await signIn(p);
	const req = p.request;
	const id = await upload(req, 'kettle.pdf', [
		'Kettle care',
		'Descaling: fill the kettle with descaler and boil it once.',
		'Rinse twice afterwards.'
	]);
	await expect
		.poll(
			async () =>
				(
					(await (await req.get(`${server.url}/api/documents/${id}/ai`)).json()) as {
						pages: unknown[];
					}
				).pages.length,
			{ timeout: 90_000 }
		)
		.toBeGreaterThan(0);
	await p.goto(`${server.url}/inbox`);
	const item = p.getByTestId('inbox-item').filter({ hasText: 'kettle.pdf' });
	await item.getByRole('button', { name: 'Edit before adding' }).click();
	const type = item.getByLabel('Document type');
	const warning = item.getByTestId('inbox-ai-lost');
	await expect(warning).toHaveCount(0);
	await type.selectOption('receipt');
	await expect(warning).toBeVisible();
	await expect(warning).toContainText('deletes the AI summaries and figure text');
	await expect(type).toHaveAccessibleDescription(/AI never reads receipts/);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await type.selectOption('manual');
	await expect(warning).toHaveCount(0);
	await type.selectOption('warranty');
	await expect(warning).toBeVisible();
	await item.getByLabel('Device name').fill('Kettle');
	await item.getByRole('button', { name: 'Create device and add' }).click();
	await expect(p.getByTestId('inbox-done')).toContainText('Added');
	const review = (await (await req.get(`${server.url}/api/documents/${id}/ai`)).json()) as {
		pages: unknown[];
		outlines: unknown[];
	};
	expect(review.pages).toHaveLength(0);
	expect(review.outlines).toHaveLength(0);
});

test('one-click filing from the Inbox as a receipt asks first when the document has AI text', async ({
	page: p
}) => {
	// "Create device and add" files the document with the
	// suggested type; when that is a receipt, the user confirms that its AI
	// text goes for good, and cancelling keeps everything.
	await signIn(p);
	const req = p.request;
	const id = await upload(req, 'bosch-receipt.pdf', [
		'Bosch WAN28K40 receipt',
		'Receipt no. 4711, paid in cash.',
		'Descaling: run the empty machine with descaler once a year.'
	]);
	const aiPages = async () =>
		(
			(await (await req.get(`${server.url}/api/documents/${id}/ai`)).json()) as {
				pages: unknown[];
			}
		).pages.length;
	await expect.poll(aiPages, { timeout: 90_000 }).toBeGreaterThan(0);
	await p.goto(`${server.url}/inbox`);
	const item = p.getByTestId('inbox-item').filter({ hasText: 'bosch-receipt.pdf' });
	await expect(item).toContainText('Receipt');
	const add = item.getByRole('button', { name: 'Create device and add' });
	const dialog = p.getByRole('dialog');
	await add.click();
	await expect(dialog).toBeVisible();
	await expect(dialog).toContainText('will be filed as “Receipt”');
	await expect(dialog).toContainText('deletes its AI summaries and figure text');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(dialog).toBeHidden();
	await expect(item).toBeVisible();
	expect(await aiPages()).toBeGreaterThan(0);
	await add.click();
	await dialog.getByRole('button', { name: 'Delete AI text and add' }).click();
	await expect(p.getByTestId('inbox-done')).toContainText('Added');
	expect(await aiPages()).toBe(0);
	const doc = (await (await req.get(`${server.url}/api/documents/${id}`)).json()) as {
		doc_type: string;
	};
	expect(doc.doc_type).toBe('receipt');
});
