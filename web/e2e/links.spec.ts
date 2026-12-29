import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { startPrefixProxy, type Proxy } from './support/proxy';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The share target and web links, under a Home Assistant ingress
// prefix: a PDF shared to the installed app lands in the Inbox after
// the user confirms; a YouTube link with a timestamp added to a device shows
// on the device page with a link that starts the video there.
const PREFIX = '/api/hassio_ingress/share42/';
let server: Server;
let proxy: Proxy;
let deviceId: number;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	proxy = await startPrefixProxy(server.url, PREFIX);
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Coffee machine', brand: 'Jura', model: 'E8' }
	});
	expect(dev.status(), await dev.text()).toBe(201);
	deviceId = ((await dev.json()) as { id: number }).id;
	await request.dispose();
});

test.afterAll(async () => {
	await proxy?.close();
	await server?.stop();
});

async function signIn(page: Page) {
	await page.goto(proxy.appUrl + 'login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(proxy.appUrl);
}

test('a PDF shared to the app lands in the Inbox after confirming', async ({ page }) => {
	await signIn(page);
	// What the browser does for the manifest's share_target: a multipart POST
	// to `share` (relative to the app, so inside the prefix).
	const res = await page.request.post(proxy.appUrl + 'share', {
		multipart: {
			title: 'Kettle manual',
			files: {
				name: 'Kettle_K200_manual.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(['Kettle K200', 'Instruction manual', 'Descale the kettle monthly.'])
			}
		},
		maxRedirects: 0
	});
	expect(res.status()).toBe(303);
	const location = res.headers()['location'];
	expect(location).toMatch(/^import\?share=[\w-]+$/);
	const target = new URL(location, proxy.appUrl + 'share').href;
	expect(target.startsWith(proxy.appUrl + 'import?share=')).toBe(true);

	await page.goto(target);
	const shared = page.getByTestId('shared');
	await expect(shared).toContainText('Kettle_K200_manual.pdf');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	// Nothing is imported before the click.
	const before = await page.request.get(proxy.appUrl + 'api/inbox');
	expect(((await before.json()) as { total: number }).total).toBe(0);

	await shared.getByRole('button', { name: 'Import' }).click();
	await expect(page.getByText('Imported. They are waiting in the Inbox.')).toBeVisible();
	await expect(page.getByTestId('upload-status').first()).toContainText(/^\s*Ready/, {
		timeout: 60_000
	});
	await page.getByRole('link', { name: 'Sort them in the Inbox' }).click();
	await expect(page.getByTestId('inbox-item')).toHaveCount(1);
	await expect(page.getByTestId('inbox-item')).toContainText('Kettle');

	// The same share again is gone once imported.
	await page.goto(target);
	await expect(page.getByTestId('share-error')).toContainText('gone');

	// Signed out, the share target sends you to sign in (nothing is stored).
	const anon = await page.context().browser()!.newContext();
	const out = await anon.request.post(proxy.appUrl + 'share', {
		multipart: { url: 'https://example.com/manual' },
		maxRedirects: 0
	});
	expect(out.status()).toBe(303);
	expect(out.headers()['location']).toBe('import?share_error=signin');
	await anon.close();
	expect(proxy.escaped, 'requests outside the ingress prefix').toEqual([]);
});

test('a YouTube link with a timestamp shows on the device page', async ({ page }) => {
	await signIn(page);
	await page.goto(`${proxy.appUrl}device/${deviceId}`);
	await expect(page.getByRole('heading', { name: 'Coffee machine', level: 1 })).toBeVisible();
	await page.getByRole('button', { name: 'Add a link' }).click();
	const form = page.getByTestId('link-form');
	await form.getByLabel('Address (URL)').fill('https://www.youtube.com/watch?v=dQw4w9WgXcQ');
	await form.getByLabel('Title').fill('Descaling the Jura E8');
	await form.getByLabel('Timestamps').fill('Descaling — 03:12\nRinse 1:02:03');
	await expect(form.getByLabel('Kind')).toContainText('Video');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
	await form.getByRole('button', { name: 'Save link' }).click();

	await expect(page.getByText('“Descaling the Jura E8” is saved.')).toBeVisible();
	const row = page.locator('[data-testid="device-doc"][data-kind="link"]');
	await expect(row).toContainText('Descaling the Jura E8');
	await expect(row).toContainText('Video · www.youtube.com');
	const stamp = row.getByRole('link', { name: /3:12\s*Descaling/ });
	await expect(stamp).toHaveAttribute('href', 'https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=192');
	await expect(stamp).toHaveAttribute('target', '_blank');
	await expect(row.getByRole('link', { name: /1:02:03\s*Rinse/ })).toHaveAttribute(
		'href',
		/t=3723$/
	);
	// After a reload too (it is stored, not just shown).
	await page.reload();
	await expect(row.getByRole('link', { name: /3:12\s*Descaling/ })).toBeVisible();

	// The link's own page: open, deep links, devices.
	await row.getByRole('link', { name: 'Descaling the Jura E8' }).click();
	await expect(page).toHaveURL(new RegExp(`^${proxy.appUrl}link/\\d+$`));
	await expect(
		page.getByRole('heading', { name: 'Descaling the Jura E8', level: 1 })
	).toBeVisible();
	await expect(page.getByTestId('link-open')).toHaveAttribute(
		'href',
		'https://www.youtube.com/watch?v=dQw4w9WgXcQ'
	);
	await expect(page.getByTestId('link-timestamps').getByRole('link')).toHaveCount(2);
	await expect(page.getByRole('link', { name: 'Coffee machine' })).toBeVisible();
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);

	// Search finds it by the timestamp label.
	await expect
		.poll(async () => {
			const r = await page.request.get(proxy.appUrl + 'api/search?q=rinse');
			const body = (await r.json()) as { hits: { document: { kind: string } }[] };
			return body.hits[0]?.document.kind ?? null;
		})
		.toBe('link');
	expect(proxy.escaped, 'requests outside the ingress prefix').toEqual([]);
});

test('a shared link prefills the web link form', async ({ page }) => {
	await signIn(page);
	const res = await page.request.post(proxy.appUrl + 'share', {
		multipart: { title: 'Boiler guide', text: 'See https://example.com/boiler-guide for details' },
		maxRedirects: 0
	});
	expect(res.status()).toBe(303);
	const location = res.headers()['location'];
	expect(location).toContain('import?url=');
	await page.goto(new URL(location, proxy.appUrl + 'share').href);
	await expect(page.getByTestId('shared-link')).toBeVisible();
	const form = page.getByTestId('link-form');
	await expect(form.getByLabel('Address (URL)')).toHaveValue('https://example.com/boiler-guide');
	await expect(form.getByLabel('Title')).toHaveValue('Boiler guide');
	await expect(page.getByTestId('bookmarklet')).toHaveAttribute('href', /^javascript:/);
	const href = await page.getByTestId('bookmarklet').getAttribute('href');
	expect(decodeURI(href!)).toContain(JSON.stringify(proxy.appUrl + 'import'));
});

test('on the home network a link whose address names a price has no Open button', async ({
	playwright,
	browser
}) => {
	const admin = await playwright.request.newContext();
	const guest = await browser.newContext();
	try {
		const login = await admin.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
		expect(login.status(), await login.text()).toBe(200);
		const add = async (url: string, title: string) => {
			const res = await admin.post(`${server.url}/api/links`, {
				headers: CSRF,
				data: { url, title, notes: '', timestamps: [], doc_type: 'web_manual', device_id: deviceId }
			});
			expect(res.status(), await res.text()).toBe(201);
			const body = (await res.json()) as { id?: number; document?: { id: number } };
			return body.document?.id ?? body.id!;
		};
		// The price is percent-encoded in the address ("499€").
		const priced = await add('https://shop.example/p/499%E2%82%AC', 'Grinder offer');
		const plain = await add('https://manuals.example/jura-e8', 'Jura E8 manual');
		const on = await admin.put(`${server.url}/api/settings/lan-reader`, {
			headers: CSRF,
			data: { enabled: true, ranges: ['127.0.0.0/8'] }
		});
		expect(on.status(), await on.text()).toBe(200);

		const g = await guest.newPage();
		await g.goto(`${server.url}/link/${priced}`);
		await expect(g.getByTestId('lan-banner')).toBeVisible();
		await expect(g.getByRole('heading', { name: 'Grinder offer', level: 1 })).toBeVisible();
		await expect(g.getByText('[redacted]')).toBeVisible();
		await expect(g.getByTestId('link-open')).toHaveCount(0);
		await expect(g.locator('a[href*="shop.example"]')).toHaveCount(0);
		// An ordinary link keeps its button.
		await g.goto(`${server.url}/link/${plain}`);
		await expect(g.getByRole('heading', { name: 'Jura E8 manual', level: 1 })).toBeVisible();
		await expect(g.getByTestId('link-open')).toHaveAttribute(
			'href',
			'https://manuals.example/jura-e8'
		);
	} finally {
		await guest.close();
		const off = await admin.put(`${server.url}/api/settings/lan-reader`, {
			headers: CSRF,
			data: { enabled: false, ranges: ['127.0.0.0/8'] }
		});
		expect(off.status()).toBe(200);
		await admin.dispose();
	}
});
