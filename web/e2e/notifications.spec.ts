import { createHmac } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin adds a webhook channel pointing at a local test server,
// sends a test (success toast, signed payload) and finds it in the ledger;
// a person opts in to a personal channel under Your account.
let server: Server;
let hook: http.Server;
let hookUrl: string;
const received: { path: string; headers: http.IncomingHttpHeaders; body: string }[] = [];

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	received.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	hook = http.createServer((req, res) => {
		let body = '';
		req.on('data', (c: Buffer) => (body += c.toString()));
		req.on('end', () => {
			received.push({ path: req.url ?? '', headers: req.headers, body });
			res.writeHead(204);
			res.end();
		});
	});
	await new Promise<void>((r) => hook.listen(0, '127.0.0.1', r));
	hookUrl = `http://127.0.0.1:${(hook.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => hook?.close(r));
});

test('admin adds a webhook, sends a test and finds it in the ledger', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /Notifications/ }).click();
	await expect(page.getByRole('heading', { name: 'Notifications', level: 1 })).toBeVisible();
	await expect(page.getByText('No channels yet. Add one below.')).toBeVisible();

	const form = page.getByTestId('channel-form');
	// Client-side checks before anything is sent.
	await form.getByRole('button', { name: 'Add channel' }).click();
	await expect(form.getByLabel('Name')).toBeFocused();
	await expect(form.getByText('This is required.').first()).toBeVisible();

	await form.getByLabel('Name').fill('Home automation');
	await expect(form.getByLabel('Type')).toHaveValue('webhook');
	await form.getByLabel('Address').fill(`${hookUrl}/manuals`);
	await form.getByRole('button', { name: 'Generate' }).click();
	const secret = await form.getByLabel('Signing secret').inputValue();
	expect(secret).toMatch(/^[0-9a-f]{32}$/);
	await expect(form.getByLabel('Document ready')).toBeChecked();
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
	await form.getByRole('button', { name: 'Add channel' }).click();

	const toast = page.getByTestId('notify-toast');
	await expect(toast).toContainText('Channel “Home automation” added.');
	const channel = page.getByTestId('channel');
	await expect(channel).toHaveCount(1);
	await expect(channel).toContainText('Webhook (JSON)');
	await expect(channel).toContainText(`${hookUrl}/manuals`);
	// The secret is write-only: never shown again.
	expect(await page.content()).not.toContain(secret);
	await expect(form.getByLabel('Name')).toHaveValue('');

	await channel.getByRole('button', { name: 'Send test over Home automation' }).click();
	await expect(toast).toHaveAttribute('data-kind', 'ok');
	await expect(toast).toContainText('Test sent over “Home automation”.');
	expect(received).toHaveLength(1);
	const got = received[0];
	expect(got.path).toBe('/manuals');
	expect((JSON.parse(got.body) as { event: string }).event).toBe('test');
	const expected = 'sha256=' + createHmac('sha256', secret).update(got.body).digest('hex');
	expect(got.headers['x-manualhive-signature-256']).toBe(expected);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The ledger lists it.
	await page.getByRole('link', { name: 'See every request in Internet activity' }).click();
	await expect(page.getByRole('heading', { name: 'Internet activity', level: 1 })).toBeVisible();
	const entry = page.getByTestId('ledger').locator('li').first();
	await expect(entry).toContainText('POST 127.0.0.1');
	await expect(entry).toContainText('Notifications and webhooks');
	await expect(entry).toContainText(`${hookUrl}/manuals`);
	await expect(entry).toContainText('HTTP 204');
});

test('edit keeps the stored secret on the same server only; a failing test shows the error', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/manage/notifications`);
	const channel = page.getByTestId('channel');
	await channel.getByRole('button', { name: 'Edit Home automation' }).click();
	let form = channel.getByTestId('channel-form');
	await expect(form.getByLabel('Name')).toHaveValue('Home automation');
	await expect(form.getByLabel('Type')).toBeDisabled();
	await expect(form.getByText('Saved. Leave empty to keep it.')).toBeVisible();
	await expect(form.getByText(/Admins can see this address/)).toBeVisible();
	// Another path on the same server: the secret stays.
	await form.getByLabel('Address').fill(`${hookUrl}/other`);
	await form.getByRole('button', { name: 'Save channel' }).click();
	await expect(page.getByTestId('notify-toast')).toContainText('Channel “Home automation” saved.');
	await expect(channel).toContainText(`${hookUrl}/other`);

	// Another server: the secret must be typed again. Nothing listens on
	// port 9 of this machine.
	await channel.getByRole('button', { name: 'Edit Home automation' }).click();
	form = channel.getByTestId('channel-form');
	await form.getByLabel('Address').fill('http://127.0.0.1:9/hook');
	await form.getByRole('button', { name: 'Save channel' }).click();
	await expect(form.getByText('The server changed: enter the secret again')).toBeVisible();
	await expect(form.getByLabel('Signing secret')).toBeFocused();
	expect(await seriousViolations(page)).toEqual([]);
	await form.getByRole('button', { name: 'Generate' }).click();
	await form.getByRole('button', { name: 'Save channel' }).click();
	await expect(page.getByTestId('notify-toast')).toContainText('Channel “Home automation” saved.');
	await expect(channel).toContainText('http://127.0.0.1:9/hook');
	await channel.getByRole('button', { name: 'Send test over Home automation' }).click();
	const toast = page.getByTestId('notify-toast');
	await expect(toast).toHaveAttribute('data-kind', 'error');
	await expect(toast).toContainText('The test over “Home automation” failed');
	expect(await seriousViolations(page)).toEqual([]);
});

test('a person opts in to a personal channel under Your account', async ({ page }) => {
	await signIn(page);
	const res = await page.request.post(`${server.url}/api/notify/channels`, {
		headers: CSRF,
		data: { name: 'Family push', kind: 'ntfy', config: { url: hookUrl, topic: 'house' } }
	});
	expect(res.status(), await res.text()).toBe(201);
	await page.goto(`${server.url}/account`);
	const box = page.getByTestId('my-notifications');
	const opt = box.getByTestId('opt-in');
	await expect(opt).toHaveCount(1);
	await opt.getByLabel('Your own topic (optional)').fill('my-topic');
	await opt.getByRole('checkbox', { name: /Notify me via Family push/ }).check();
	await expect(opt.getByRole('status')).toHaveText('Saved.');
	const mine = (await (await page.request.get(`${server.url}/api/notify/me`)).json()) as {
		subscribed: boolean;
		address: string | null;
	}[];
	expect(mine[0]).toMatchObject({ subscribed: true, address: 'my-topic' });
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await page.goto(`${server.url}/manage/notifications`);
	await expect(page.getByTestId('channel').filter({ hasText: 'Family push' })).toContainText(
		'1 opted in'
	);
});
