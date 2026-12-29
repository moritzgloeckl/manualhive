import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The AI setup wizard. An admin walks through tier → model server →
// models → features against a fake, local OpenAI-compatible server with
// scripted latency: a tiny model that reads slowly is recommended for
// "pages only", a 4B model that is fast enough writes answers, and the
// configuration ends up saved. No real provider or model is contacted.
let server: Server;
let fake: http.Server;
let fakeUrl = '';
const paths: string[] = [];

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

/** A streamed answer: `first` ms before the first piece, `gap` ms between pieces. */
function stream(
	res: http.ServerResponse,
	model: string,
	first: number,
	gap: number,
	promptTokens: number
) {
	const pieces = 12;
	res.writeHead(200, { 'content-type': 'text/event-stream' });
	const send = (v: unknown) => res.write(`data: ${JSON.stringify(v)}\n\n`);
	let i = 0;
	const tickOnce = () => {
		if (i < pieces) {
			send({
				model,
				choices: [{ index: 0, delta: { content: `w${i} ` }, finish_reason: null }]
			});
			i += 1;
			setTimeout(tickOnce, gap);
			return;
		}
		send({ model, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] });
		send({
			model,
			choices: [],
			usage: { prompt_tokens: promptTokens, completion_tokens: pieces }
		});
		res.end('data: [DONE]\n\n');
	};
	setTimeout(tickOnce, first);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	paths.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	fake = http.createServer((req, res) => {
		const url = new URL(req.url ?? '/', 'http://localhost');
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			paths.push(url.pathname);
			const parsed = body ? (JSON.parse(body) as { model?: string; stream?: boolean }) : {};
			const json = (status: number, v: unknown) => {
				res.writeHead(status, { 'content-type': 'application/json' });
				res.end(JSON.stringify(v));
			};
			if (url.pathname === '/v1/models') {
				json(200, {
					object: 'list',
					data: ['qwen3.5-4b', 'tiny-1b', 'embeddinggemma-270m'].map((id) => ({
						id,
						object: 'model'
					}))
				});
			} else if (url.pathname === '/v1/chat/completions' && parsed.stream) {
				// The tiny model reads 30 tokens in 1.2 s (25 a second: too slow).
				if (parsed.model === 'tiny-1b') stream(res, parsed.model, 1200, 10, 30);
				else stream(res, parsed.model ?? '', 40, 10, 400);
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

test('AI setup wizard: tier, model server, models with speed, features, saved', async ({
	page: p
}) => {
	test.setTimeout(120_000);
	await signIn(p);
	await p.goto(`${server.url}/manage/ai`);
	const wizard = p.getByTestId('ai-wizard');
	await expect(wizard.getByRole('heading', { name: 'Set up AI' })).toBeVisible();
	await wizard.getByRole('button', { name: 'Start setup' }).click();

	// 1. The machine and its tier.
	await expect(wizard.getByRole('heading', { name: 'Step 1 of 4: Machine' })).toBeFocused();
	await expect(wizard.getByTestId('ai-wizard-hardware')).toContainText('This machine');
	await expect(wizard.getByText('Recommended', { exact: true })).toHaveCount(1);
	await wizard.getByRole('radio', { name: /N100-class mini PC/ }).check();
	await expect(wizard.getByText(/Qwen3-VL 4B \(4B\) for Image model/)).toBeVisible();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await wizard.getByRole('button', { name: 'Next' }).click();

	// 2. The model server: a new one (nothing is configured yet).
	await expect(wizard.getByRole('heading', { name: 'Step 2 of 4: Model server' })).toBeVisible();
	await expect(wizard.getByRole('radio', { name: 'Add a model server' })).toBeChecked();
	await wizard.getByLabel('Type').selectOption('openai');
	await wizard.getByLabel('Name').fill('Mini PC');
	await wizard.getByLabel('Address').fill(fakeUrl);
	expect(await seriousViolations(p)).toEqual([]);
	await wizard.getByRole('button', { name: 'Next' }).click();

	// 3. Models: AI is off, so checking turns it on (said on screen).
	await expect(wizard.getByRole('heading', { name: 'Step 3 of 4: Models' })).toBeVisible();
	await expect(wizard.getByText(/Checking the model server turns AI on/)).toBeVisible();
	expect(paths).toEqual([]);
	await wizard.getByRole('button', { name: 'Turn AI on and check the model server' }).click();
	await expect(wizard.getByTestId('ai-wizard-models')).toHaveText('Models on this server: 3.');

	// A tiny, slow model: a warning and "pages only".
	await wizard.getByLabel('Text model').fill('tiny-1b');
	await wizard.getByRole('button', { name: 'Measure speed' }).click();
	const speed = wizard.getByTestId('ai-wizard-speed');
	await expect(speed).toContainText('fewer than 3B parameters', { timeout: 30_000 });
	await expect(speed).toContainText('“Ask” will show the best pages only');

	// A 4B model that is fast enough.
	await wizard.getByLabel('Text model').fill('qwen3.5-4b');
	await wizard.getByLabel('Image model').fill('qwen3.5-4b');
	await wizard.getByLabel('Embedding model').fill('embeddinggemma-270m');
	await wizard.getByRole('button', { name: 'Measure speed' }).click();
	await expect(speed).toContainText('Fast enough: “Ask” writes answers.', { timeout: 30_000 });
	await expect(speed).toContainText('qwen3.5-4b: about 4B parameters.');
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await wizard.getByRole('button', { name: 'Next' }).click();

	// 4. Features, as recommended for the tier.
	await expect(wizard.getByRole('heading', { name: 'Step 4 of 4: Features' })).toBeVisible();
	await expect(wizard.getByTestId('ai-wizard-feature-embeddings')).toBeChecked();
	await expect(wizard.getByTestId('ai-wizard-feature-ask')).toBeChecked();
	await expect(wizard.getByTestId('ai-wizard-pages-only')).not.toBeChecked();
	await wizard.getByTestId('ai-wizard-feature-cheat_sheets').uncheck();
	expect(await seriousViolations(p)).toEqual([]);
	await wizard.getByRole('button', { name: 'Save and finish' }).click();
	await expect(wizard.getByText('AI is set up. You can change everything below.')).toBeVisible();
	await expect(wizard.getByTestId('ai-wizard-tier')).toHaveText('Set up for: N100-class mini PC.');

	// The configuration is saved, and the rest of the page shows it.
	const saved = (await (await p.request.get(`${server.url}/api/settings/ai`)).json()) as {
		enabled: boolean;
		tier: string;
		ask_pages_only: boolean;
		features: Record<string, boolean>;
		roles: Record<string, { model: string } | null>;
	};
	expect(saved.enabled).toBe(true);
	expect(saved.tier).toBe('mini_pc');
	expect(saved.ask_pages_only).toBe(false);
	expect(saved.features).toMatchObject({ ingest: true, embeddings: true, cheat_sheets: false });
	expect(saved.roles.chat?.model).toBe('qwen3.5-4b');
	expect(saved.roles.vision?.model).toBe('qwen3.5-4b');
	expect(saved.roles.embedding?.model).toBe('embeddinggemma-270m');
	await expect(p.getByTestId('ai-settings').getByLabel(/Use AI/)).toBeChecked();
	await expect(p.getByTestId('ai-roles').locator('#ai-role-chat-model')).toHaveValue('qwen3.5-4b');
	await expect(p.getByTestId('ai-queue-state')).toHaveText('Waiting for work.');

	// The probe's calls are in the usage list.
	await expect(p.getByTestId('ai-calls')).toContainText('qwen3.5-4b');
	await p.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
});

test('AI setup wizard: a role on another server is cleared unless kept', async ({ page: p }) => {
	test.setTimeout(120_000);
	await signIn(p);
	// A cloud provider (never contacted here) holds the text and image roles.
	const res = await p.request.post(`${server.url}/api/ai/providers`, {
		headers: CSRF,
		data: {
			kind: 'anthropic',
			name: 'Cloud',
			base_url: 'https://api.anthropic.com',
			api_key: 'sk-ant-e2e-not-real'
		}
	});
	expect(res.ok(), await res.text()).toBe(true);
	const cloud = ((await res.json()) as { id: number }).id;
	const put = await p.request.put(`${server.url}/api/settings/ai`, {
		headers: CSRF,
		data: {
			roles: {
				chat: { provider_id: cloud, model: 'claude-opus-5-5' },
				vision: { provider_id: cloud, model: 'claude-opus-5-5' }
			}
		}
	});
	expect(put.ok(), await put.text()).toBe(true);
	const roles = async () =>
		(await (await p.request.get(`${server.url}/api/settings/ai`)).json()) as {
			roles: Record<string, { provider_id: number; model: string } | null>;
			features: Record<string, boolean>;
		};

	await p.goto(`${server.url}/manage/ai`);
	const wizard = p.getByTestId('ai-wizard');
	const walk = async () => {
		await wizard.getByRole('button', { name: 'Set up again' }).click();
		await wizard.getByRole('radio', { name: /N100-class mini PC/ }).check();
		await wizard.getByRole('button', { name: 'Next' }).click();
		// The home server is chosen by default.
		await expect(wizard.getByRole('radio', { name: /Use Mini PC/ })).toBeChecked();
		await wizard.getByRole('button', { name: 'Next' }).click();
		await expect(wizard.getByRole('heading', { name: 'Step 3 of 4: Models' })).toBeVisible();
	};

	// 1. Kept explicitly: the cloud text model stays, the image model goes.
	await walk();
	const chat = wizard.getByTestId('ai-wizard-current-chat');
	await expect(chat).toContainText('Now: claude-opus-5-5 on Cloud.');
	await expect(chat.getByText('Leaves your home network')).toBeVisible();
	await expect(wizard.getByTestId('ai-wizard-current-vision')).toBeVisible();
	await expect(wizard.getByTestId('ai-wizard-keep-chat')).not.toBeChecked();
	await expect(wizard.getByTestId('ai-wizard-keep-vision')).not.toBeChecked();
	await wizard.getByTestId('ai-wizard-keep-chat').check();
	await expect(wizard.getByLabel('Text model')).toHaveCount(0);
	await expect(wizard.getByLabel('Embedding model')).toHaveValue('embeddinggemma-270m');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);
	await wizard.getByRole('button', { name: 'Next' }).click();
	await expect(wizard.getByTestId('ai-wizard-feature-ask')).toBeChecked();
	await wizard.getByRole('button', { name: 'Save and finish' }).click();
	await expect(wizard.getByText('AI is set up. You can change everything below.')).toBeVisible();
	let saved = await roles();
	expect(saved.roles.chat).toEqual({ provider_id: cloud, model: 'claude-opus-5-5' });
	expect(saved.roles.vision).toBeNull();
	expect(saved.roles.embedding?.model).toBe('embeddinggemma-270m');

	// 2. Not kept (the default) and no text model typed: the cloud role is
	// cleared, and features that need a text model are not suggested.
	await walk();
	await expect(wizard.getByTestId('ai-wizard-current-chat')).toContainText('on Cloud');
	await expect(wizard.getByTestId('ai-wizard-current-vision')).toHaveCount(0);
	await expect(wizard.getByLabel('Text model')).toHaveValue('');
	await wizard.getByRole('button', { name: 'Next' }).click();
	await expect(wizard.getByTestId('ai-wizard-feature-embeddings')).toBeChecked();
	for (const f of ['ask', 'smart_import', 'extraction', 'cheat_sheets']) {
		await expect(wizard.getByTestId(`ai-wizard-feature-${f}`)).not.toBeChecked();
	}
	await expect(wizard.getByTestId('ai-wizard-pages-only')).toBeChecked();
	await wizard.getByRole('button', { name: 'Save and finish' }).click();
	await expect(wizard.getByText('AI is set up. You can change everything below.')).toBeVisible();
	saved = await roles();
	expect(saved.roles.chat).toBeNull();
	expect(saved.roles.vision).toBeNull();
	expect(saved.roles.embedding?.model).toBe('embeddinggemma-270m');
	expect(saved.features).toMatchObject({ ask: false, smart_import: false, embeddings: true });
});
