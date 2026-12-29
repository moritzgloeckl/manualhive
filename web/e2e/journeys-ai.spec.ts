import { expect, request, test, type APIRequestContext, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { legendPdf, textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The AI journeys end to end, on one server, against one fake,
// local OpenAI-compatible model server (scripted answers; no real model is
// ever contacted):
//   (a) an admin sets AI up with the wizard → the queue reads the manuals →
//       a German question finds the English-only page;
//   (b) the pictures are described, an editor approves them, then a
//       reader's "what does the snowflake mean" opens the legend page with
//       the icon outlined;
//   (c) a reader asks on a device page → cited answer → the citation opens
//       the page; a question the manuals do not cover is refused;
//   (d) the device's cheat sheet in print preview and as a one-page PDF;
//   (e) meaning-based search on (a signed-in search embeds its query), then
//       AI switched off in Manage › AI: search, the device page and the cheat
//       sheet still work and nothing reaches the model server, not even a
//       query embedding.
// The other specs run with AI off: every spec starts a fresh server with
// an empty data directory, where AI is off by default (the last test here
// checks that default on a second fresh server).

let server: Server;
let fake: http.Server;
let fakeUrl = '';
let coffeeDoc = 0;
let fridgeDoc = 0;
let washerDoc = 0;
let washer = 0;
/** Every request the model server got (method and path). */
const calls: string[] = [];

const MODEL = 'journey-4b';
const GERMAN = 'Kalkablagerungen Kaffeemaschine';
const SNOWFLAKE = 'what does the snowflake mean';
const LEGEND = ['Super freeze', 'Eco mode', 'Door alarm'];
const SYMBOLS = ['snowflake', 'leaf', 'bell'];
const READER = { username: 'robin', password: 'reader password 1' };
const EDITOR = { username: 'eddie', password: 'editor password 1' };
const EMBED_MODEL = 'journey-embed';
let figureCalls = 0;

interface ChatBody {
	model: string;
	stream?: boolean;
	messages: { role: string; content: string | { type: string; text?: string }[] }[];
	response_format?: {
		json_schema?: { name?: string; schema?: Record<string, unknown> };
	};
}

function userText(body: ChatBody): string {
	const user = body.messages.filter((m) => m.role === 'user').at(-1)?.content ?? '';
	return Array.isArray(user) ? (user.find((p) => p.type === 'text')?.text ?? '') : user;
}

/** page text: a German question for the descaling page. */
function pageText(body: ChatBody): unknown {
	const schema = body.response_format?.json_schema?.schema as
		| { properties?: { languages?: { items?: { properties?: { lang?: { enum?: string[] } } } } } }
		| undefined;
	const langs = schema?.properties?.languages?.items?.properties?.lang?.enum ?? ['en'];
	const descale = userText(body).includes('descaler');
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
						summary: descale ? 'How to descale the coffee machine.' : 'About this page.',
						keywords: descale ? ['descaling'] : [],
						questions: descale ? ['How do I descale the coffee machine?'] : []
					}
		)
	};
}

/** figure text: the icon named by the meaning read next to it. */
function figureText(body: ChatBody): unknown {
	const read = (userText(body).split('Text read from the picture:\n')[1] ?? '').toLowerCase();
	let i = LEGEND.findIndex((m) => read.includes(m.split(' ')[0].toLowerCase()));
	if (i < 0) i = figureCalls % LEGEND.length;
	figureCalls += 1;
	return {
		description: `A ${SYMBOLS[i]} symbol of the control panel.`,
		labels: [],
		legend: [{ symbol: SYMBOLS[i], meaning: LEGEND[i] }]
	};
}

/** embeddings: hashed word weights (deterministic, never all zero). */
function vector(text: string): number[] {
	const v = new Array<number>(16).fill(0);
	v[0] = 0.1;
	for (const w of text.toLowerCase().split(/[^\p{L}\p{N}]+/u)) {
		if (!w) continue;
		let h = 7;
		for (const c of w) h = (h * 31 + c.charCodeAt(0)) % 1_000_003;
		v[1 + (h % 15)] += 1;
	}
	return v;
}

/** Ask: cites the page with the code, or declines. */
function askAnswer(user: string): string {
	const question = user.split('Question: ').pop() ?? '';
	if (!/E24/i.test(question)) return 'NOT_IN_MANUALS';
	const n = /\[(\d+)\][^\n]*\n[^[]*E24/.exec(user)?.[1] ?? '1';
	return (
		`Error E24 means the drain pump is blocked [${n}]. ` +
		`Clean the drain filter and restart the programme [${n}].`
	);
}

/** A streamed chat answer, `gap` ms between pieces. */
function stream(res: http.ServerResponse, model: string, pieces: string[], promptTokens: number) {
	res.writeHead(200, { 'content-type': 'text/event-stream' });
	const send = (v: unknown) => res.write(`data: ${JSON.stringify(v)}\n\n`);
	let i = 0;
	const tick = () => {
		if (i < pieces.length) {
			send({ model, choices: [{ index: 0, delta: { content: pieces[i] }, finish_reason: null }] });
			i += 1;
			setTimeout(tick, 10);
			return;
		}
		send({ model, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] });
		send({
			model,
			choices: [],
			usage: { prompt_tokens: promptTokens, completion_tokens: pieces.length }
		});
		res.end('data: [DONE]\n\n');
	};
	setTimeout(tick, 40);
}

function startFake(): Promise<void> {
	fake = http.createServer((req, res) => {
		const url = new URL(req.url ?? '/', 'http://localhost');
		let raw = '';
		req.on('data', (c: Buffer) => (raw += c.toString()));
		req.on('end', () => {
			calls.push(`${req.method} ${url.pathname}`);
			const json = (status: number, v: unknown) => {
				res.writeHead(status, { 'content-type': 'application/json' });
				res.end(JSON.stringify(v));
			};
			if (url.pathname === '/v1/embeddings') {
				// Journey (e): a small deterministic vector per text.
				const input = (JSON.parse(raw) as { input?: string[] }).input ?? [];
				json(200, {
					object: 'list',
					model: EMBED_MODEL,
					data: input.map((t, index) => ({ object: 'embedding', index, embedding: vector(t) })),
					usage: { prompt_tokens: 3, total_tokens: 3 }
				});
				return;
			}
			if (url.pathname === '/v1/models') {
				json(200, { object: 'list', data: [{ id: MODEL, object: 'model' }] });
				return;
			}
			if (url.pathname !== '/v1/chat/completions') {
				json(404, { error: { message: 'not found' } });
				return;
			}
			const body = JSON.parse(raw) as ChatBody;
			if (body.stream) {
				const user = userText(body);
				// Ask (its prompt lists the manual pages) or the wizard's speed probe.
				if (user.includes('Manual pages:')) {
					stream(res, body.model, askAnswer(user).split(/(?<= )/), 200);
				} else {
					stream(
						res,
						body.model,
						Array.from({ length: 12 }, (_, i) => `w${i} `),
						400
					);
				}
				return;
			}
			const name = body.response_format?.json_schema?.name;
			const content =
				name === 'page_text'
					? JSON.stringify(pageText(body))
					: name === 'figure_text'
						? JSON.stringify(figureText(body))
						: name
							? JSON.stringify({ sections: [] })
							: 'OK';
			json(200, {
				id: 'chatcmpl-1',
				object: 'chat.completion',
				model: body.model,
				choices: [{ index: 0, message: { role: 'assistant', content }, finish_reason: 'stop' }],
				usage: { prompt_tokens: 50, completion_tokens: 20, total_tokens: 70 }
			});
		});
	});
	return new Promise<void>((r) =>
		fake.listen(0, '127.0.0.1', () => {
			fakeUrl = `http://127.0.0.1:${(fake.address() as AddressInfo).port}`;
			r();
		})
	);
}

async function signIn(p: Page, who: { username: string; password: string } = ADMIN) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: who });
	expect(res.ok(), await res.text()).toBe(true);
}

async function upload(req: APIRequestContext, name: string, pdf: Buffer): Promise<number> {
	const up = await req.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name, mimeType: 'application/pdf', buffer: pdf } }
	});
	expect(up.status(), await up.text()).toBe(201);
	const id = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await expect
		.poll(
			async () =>
				(
					(await (await req.get(`${server.url}/api/documents/${id}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	return id;
}

interface Hit {
	page: number;
	source?: string;
	ai?: { kind: string; figure?: { id: number } | null } | null;
}

async function hits(req: APIRequestContext, q: string): Promise<Hit[]> {
	const r = await req.get(`${server.url}/api/search?q=${encodeURIComponent(q)}`);
	expect(r.ok(), await r.text()).toBe(true);
	return ((await r.json()) as { hits: Hit[] }).hits;
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(240_000);
	calls.length = 0;
	figureCalls = 0;
	await startFake();
	server = await startServer();
	const req = await playwright.request.newContext();
	await setupAdmin(req, server.url);
	// The household reads English and German (Manage › Languages).
	const langs = await req.put(`${server.url}/api/settings/languages`, {
		headers: CSRF,
		data: { languages: ['en', 'de'] }
	});
	expect(langs.ok(), await langs.text()).toBe(true);
	const user = await req.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...READER, role: 'reader' }
	});
	expect(user.status(), await user.text()).toBe(201);
	const editor = await req.post(`${server.url}/api/users`, {
		headers: CSRF,
		data: { ...EDITOR, role: 'editor' }
	});
	expect(editor.status(), await editor.text()).toBe(201);
	// Three manuals, read before AI is set up (AI is off by default).
	coffeeDoc = await upload(
		req,
		'coffee.pdf',
		textPdf([
			'Coffee machine care',
			'Descaling: fill the water tank with descaler and start the cleaning program.',
			'Rinse twice afterwards.'
		])
	);
	fridgeDoc = await upload(
		req,
		'fridge.pdf',
		legendPdf(
			['Fridge-freezer FR-200', 'Read this manual before you use the appliance.'],
			'Control panel symbols',
			LEGEND
		)
	);
	washerDoc = await upload(
		req,
		'washer.pdf',
		textPdf(
			[
				'Washer manual',
				'Error E24: the drain pump is blocked.',
				'Clean the drain filter and restart the programme.'
			],
			'Washer manual'
		)
	);
	const dev = await req.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Washer', brand: 'Bosch', model: 'WAX32' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	washer = ((await dev.json()) as { id: number }).id;
	const link = await req.put(`${server.url}/api/devices/${washer}/documents/${washerDoc}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	// The household's own code card (confirmed data): the cheat sheet finds
	// its page in the manual.
	const card = await req.post(`${server.url}/api/devices/${washer}/codes`, {
		headers: CSRF,
		data: { code: 'E24', meaning: 'Drain pump blocked', remedy: 'Clean the drain filter' }
	});
	expect(card.status(), await card.text()).toBe(201);
	const settings = (await (await req.get(`${server.url}/api/settings/ai`)).json()) as {
		enabled: boolean;
	};
	expect(settings.enabled, 'AI is off by default').toBe(false);
	await req.dispose();
	expect(calls, 'nothing reaches the model server while AI is off').toEqual([]);
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => fake?.close(r));
});

test('(a) set up AI with the wizard; a German question finds the English page', async ({
	page: p
}) => {
	test.setTimeout(180_000);
	await signIn(p);
	// A slow hardware check must not replace the machine type picked meanwhile.
	let releaseHardware = () => {};
	const hardwareHeld = new Promise<void>((r) => (releaseHardware = r));
	await p.route('**/api/ai/hardware', async (route) => {
		await hardwareHeld;
		// Detection recommends another tier than the one picked (as on a CI runner).
		const response = await route.fetch();
		const detected = (await response.json()) as Record<string, unknown>;
		await route.fulfill({ response, json: { ...detected, tier: 'pi' } });
	});
	await p.goto(`${server.url}/manage/ai`);
	const wizard = p.getByTestId('ai-wizard');
	await wizard.getByRole('button', { name: 'Start setup' }).click();

	await expect(wizard.getByRole('heading', { name: 'Step 1 of 4: Machine' })).toBeFocused();
	const n100 = wizard.getByRole('radio', { name: /N100-class mini PC/ });
	await wizard.getByRole('radio', { name: /Raspberry Pi/ }).check();
	await n100.check();
	const hardware = p.waitForResponse('**/api/ai/hardware');
	releaseHardware();
	await hardware;
	await expect(wizard.getByText('Recommended')).toBeVisible();
	await expect(n100).toBeChecked();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await wizard.getByRole('button', { name: 'Next' }).click();

	await expect(wizard.getByRole('heading', { name: 'Step 2 of 4: Model server' })).toBeVisible();
	await wizard.getByLabel('Type').selectOption('openai');
	await wizard.getByLabel('Name').fill('Home server');
	await wizard.getByLabel('Address').fill(fakeUrl);
	await wizard.getByRole('button', { name: 'Next' }).click();

	await expect(wizard.getByRole('heading', { name: 'Step 3 of 4: Models' })).toBeVisible();
	await wizard.getByRole('button', { name: 'Turn AI on and check the model server' }).click();
	await expect(wizard.getByTestId('ai-wizard-models')).toHaveText('Models on this server: 1.');
	await wizard.getByLabel('Text model').fill(MODEL);
	await wizard.getByLabel('Image model').fill(MODEL);
	await wizard.getByRole('button', { name: 'Measure speed' }).click();
	await expect(wizard.getByTestId('ai-wizard-speed')).toContainText(
		'Fast enough: “Ask” writes answers.',
		{ timeout: 30_000 }
	);
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await wizard.getByRole('button', { name: 'Next' }).click();

	// Reading new manuals, Ask and cheat sheets; nothing this journey does not use.
	await expect(wizard.getByRole('heading', { name: 'Step 4 of 4: Features' })).toBeVisible();
	for (const [f, on] of [
		['ingest', true],
		['ask', true],
		['cheat_sheets', true],
		['embeddings', false],
		['smart_import', false],
		['extraction', false]
	] as const) {
		await wizard.getByTestId(`ai-wizard-feature-${f}`).setChecked(on);
	}
	await expect(wizard.getByTestId('ai-wizard-pages-only')).not.toBeChecked();
	expect(await seriousViolations(p)).toEqual([]);
	await wizard.getByRole('button', { name: 'Save and finish' }).click();
	await expect(wizard.getByText('AI is set up. You can change everything below.')).toBeVisible();

	// The queue reads the manuals in the background.
	await expect
		.poll(async () => (await hits(p.request, GERMAN)).some((h) => h.source === 'ai'), {
			timeout: 120_000
		})
		.toBe(true);
	await p.goto(`${server.url}/manage/ai`);
	await expect(p.getByTestId('ai-ingest-progress')).toContainText('Pages with AI summaries:');

	await signIn(p, READER);
	await p.goto(`${server.url}/search?q=${encodeURIComponent(GERMAN)}`);
	const hit = p.getByRole('link').filter({ hasText: 'Wie entferne ich Kalkablagerungen' });
	await expect(hit).toBeVisible();
	await expect(hit.getByTestId('ai-match')).toContainText('Found in an AI question about p. 1');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await hit.click();
	await expect(p).toHaveURL(new RegExp(`/view/${coffeeDoc}#page=1`));
	await expect(p.getByTestId('viewer')).toHaveAttribute('data-page', '1');
});

test('(b) an editor approves the pictures; "what does the snowflake mean" outlines the icon', async ({
	page: p
}) => {
	test.setTimeout(180_000);
	await signIn(p);
	// Every picture is described in the background.
	await expect
		.poll(
			async () => {
				const r = (await (
					await p.request.get(`${server.url}/api/documents/${fridgeDoc}/ai`)
				).json()) as { figures: { model: string | null }[] };
				return r.figures.length === LEGEND.length && r.figures.every((f) => f.model);
			},
			{ timeout: 120_000 }
		)
		.toBe(true);

	// Before the editor approves, the reader gets no AI text of the pictures.
	const reader = await request.newContext();
	const login = await reader.post(`${server.url}/api/auth/login`, { headers: CSRF, data: READER });
	expect(login.ok(), await login.text()).toBe(true);
	expect((await hits(reader, SNOWFLAKE)).filter((h) => h.ai?.figure)).toEqual([]);

	// The editor (not the admin) reviews and approves them.
	await signIn(p, EDITOR);
	const me = (await (await p.request.get(`${server.url}/api/me`)).json()) as {
		user: { role: string };
	};
	expect(me.user.role).toBe('editor');
	await p.goto(`${server.url}/view/${fridgeDoc}/ai`);
	await expect(p.getByTestId('ai-awaiting-notice')).toHaveText(
		'3 pictures are not shown to readers until you approve them.'
	);
	const snowflake = p.getByTestId('ai-figure').filter({ hasText: 'A snowflake symbol' });
	await expect(snowflake).toContainText('snowflake: Super freeze');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await p.getByRole('button', { name: 'Approve all for this manual' }).click();
	await expect(p.getByRole('status')).toHaveText('3 pictures approved.');

	await expect
		.poll(async () => (await hits(reader, SNOWFLAKE)).some((h) => h.ai?.figure), {
			timeout: 30_000
		})
		.toBe(true);
	await reader.dispose();

	await signIn(p, READER);
	await p.goto(`${server.url}/search?q=${encodeURIComponent(SNOWFLAKE)}`);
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
	await expect(p).toHaveURL(new RegExp(`/view/${fridgeDoc}#page=2&search=.*&fig=`));
	await expect(p.getByTestId('figure-highlight')).toBeVisible();
	// The page picture (inside the page, next to its notes and highlights).
	await expect(
		p
			.getByTestId('pdf-page')
			.getByRole('img', { name: /The picture your search found is outlined\./ })
	).toBeVisible();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

test('(c) Ask on a device: cited answer opens the page; an unsupported question is refused', async ({
	page: p
}) => {
	await signIn(p, READER);
	await p.goto(`${server.url}/device/${washer}`);
	const ask = p.getByTestId('ask');
	await expect(ask.getByRole('heading', { name: 'Ask about this device' })).toBeVisible();
	await ask.getByRole('textbox', { name: 'Your question' }).fill('What does error E24 mean?');
	await ask.getByRole('button', { name: 'Ask' }).click();
	await expect(ask.getByTestId('ask-pages')).toContainText('Washer manual');
	const answer = ask.getByTestId('ask-answer');
	await expect(answer).toHaveAttribute('data-state', 'answered');
	await expect(answer).toContainText('Error E24 means the drain pump is blocked');
	const cites = answer.getByTestId('ask-citation');
	await expect(cites).toHaveCount(2);
	await expect(cites.first()).toHaveAccessibleName(
		'Open page 1 of Washer manual, cited as source 1'
	);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await cites.first().click();
	await expect(p).toHaveURL(new RegExp(`/view/${washerDoc}#page=1&search=`));
	await expect(p.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(p.getByTestId('highlight').first()).toBeVisible();

	await p.goto(server.url);
	const home = p.getByTestId('ask');
	await home.getByRole('textbox', { name: 'Your question' }).fill('What is the capital of France?');
	await home.getByRole('button', { name: 'Ask' }).click();
	await expect(home.getByTestId('ask-refused')).toContainText("Your manuals don't cover this");
	await expect(home.getByTestId('ask-answer')).toHaveAttribute('data-state', 'refused');
	await expect(home.getByTestId('ask-citation')).toHaveCount(0);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

/** Device page → cheat sheet → print preview → one-page PDF. */
async function cheatSheetPrinted(p: Page) {
	await p.goto(`${server.url}/device/${washer}`);
	await p.getByTestId('cheat-card').getByRole('link', { name: 'Open the cheat sheet' }).click();
	await expect(p).toHaveURL(`${server.url}/device/${washer}/cheat-sheet`);
	const sheet = p.getByTestId('cheat-sheet');
	const codes = sheet.getByRole('region', { name: 'Error codes' });
	await expect(codes).toContainText('E24');
	await expect(sheet.locator('a.page').first()).toHaveAttribute(
		'href',
		new RegExp(`/view/${washerDoc}#page=1`)
	);
	await p.getByRole('button', { name: 'Print preview' }).click();
	await expect(p.getByRole('button', { name: 'Print preview' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await expect(codes).toContainText('E24');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await p.emulateMedia({ media: 'print' });
	await expect(p.getByRole('button', { name: 'Print', exact: true })).toBeHidden();
	await expect(sheet).toBeVisible();
	await noHorizontalScroll(p);
	await p.emulateMedia({ media: 'screen' });
	const href = await p.getByRole('link', { name: 'PDF (A4)' }).getAttribute('href');
	const res = await p.request.get(new URL(href ?? '', server.url).toString());
	expect(res.status()).toBe(200);
	expect(res.headers()['content-type']).toBe('application/pdf');
	expect((await res.body()).toString('latin1').match(/\/Type \/Page /g)?.length).toBe(1);
}

test('(d) the cheat sheet is printed', async ({ page: p }) => {
	await signIn(p);
	await cheatSheetPrinted(p);
});

test('(e) with AI switched off, search, devices and cheat sheets work without the model', async ({
	page: p
}) => {
	test.setTimeout(180_000);
	await signIn(p);
	// Meaning-based search on first, so switching AI off has a query
	// embedding to stop: an embedding model on the same server.
	const current = (await (await p.request.get(`${server.url}/api/settings/ai`)).json()) as {
		providers: { id: number }[];
	};
	const on = await p.request.put(`${server.url}/api/settings/ai`, {
		headers: CSRF,
		data: {
			features: { embeddings: true },
			roles: { embedding: { provider_id: current.providers[0].id, model: EMBED_MODEL } }
		}
	});
	expect(on.ok(), await on.text()).toBe(true);
	await expect
		.poll(
			async () => {
				const q = (await (await p.request.get(`${server.url}/api/ai/queue`)).json()) as {
					embeddings: { chunks: number; embedded: number };
				};
				return q.embeddings.chunks > 0 && q.embeddings.embedded === q.embeddings.chunks;
			},
			{ timeout: 120_000 }
		)
		.toBe(true);
	// A signed-in search now embeds its query.
	const embedded = calls.filter((c) => c === 'POST /v1/embeddings').length;
	await signIn(p, READER);
	await hits(p.request, 'remove limescale buildup');
	expect(calls.filter((c) => c === 'POST /v1/embeddings').length).toBeGreaterThan(embedded);

	await signIn(p);
	await p.goto(`${server.url}/manage/ai`);
	const settings = p.getByTestId('ai-settings');
	await settings.getByLabel(/Use AI/).uncheck();
	await settings.getByRole('button', { name: 'Save AI settings' }).click();
	await expect(settings.getByText('AI settings saved.')).toBeVisible();
	// Let a call already under way finish, then count.
	await p.waitForTimeout(1500);
	const before = calls.length;

	await signIn(p, READER);
	// Plain text search; no query embedding (a query never searched before,
	// so no cached vector could hide a call).
	const found = await hits(p.request, 'descaler');
	expect(found.length).toBeGreaterThan(0);
	await hits(p.request, 'how do I clean the coffee machine');
	await p.goto(`${server.url}/search?q=descaler`);
	await expect(
		p
			.getByRole('link')
			.filter({ hasText: /Coffee machine/i })
			.first()
	).toBeVisible();
	// No Ask box while AI is off; the device page is otherwise unchanged.
	await p.goto(`${server.url}/device/${washer}`);
	await expect(p.getByTestId('cheat-card')).toBeVisible();
	await expect(p.getByTestId('ask')).toHaveCount(0);
	const ask = await p.request.post(`${server.url}/api/ask`, {
		headers: CSRF,
		data: { question: 'What does error E24 mean?' }
	});
	expect(ask.status()).toBe(409);
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await signIn(p);
	await cheatSheetPrinted(p);
	expect(calls.slice(before), 'nothing reached the model server').toEqual([]);
});

test('(e) a fresh server — as every other spec starts one — has AI off', async ({ playwright }) => {
	const fresh = await startServer();
	try {
		const req = await playwright.request.newContext();
		await setupAdmin(req, fresh.url);
		const s = (await (await req.get(`${fresh.url}/api/settings/ai`)).json()) as {
			enabled: boolean;
			features: Record<string, boolean>;
		};
		expect(s.enabled).toBe(false);
		const status = (await (await req.get(`${fresh.url}/api/ask`)).json()) as {
			available: boolean;
		};
		expect(status.available).toBe(false);
		const queue = (await (await req.get(`${fresh.url}/api/ai/queue`)).json()) as {
			worker_running: boolean;
		};
		expect(queue.worker_running).toBe(false);
		await req.dispose();
	} finally {
		await fresh.stop();
	}
});
