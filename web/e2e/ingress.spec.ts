import { expect, test } from '@playwright/test';
import {
	ADMIN,
	addFixtureLibrary,
	CSRF,
	DEVICE_LABEL,
	setupAdmin,
	viewerPageTools
} from './support/seed';
import { startPrefixProxy, type Proxy } from './support/proxy';
import { startServer, type Server } from './support/server';

// The SPA must work under a path prefix (Home Assistant Ingress), including
// deep links served with depth-adjusted relative asset paths.
const PREFIX = '/api/hassio_ingress/abc123/';
let server: Server;
let proxy: Proxy;
let docId: number;
let deviceId: number;
let sticker: string;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	proxy = await startPrefixProxy(server.url, PREFIX);
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ docId, deviceId } = await addFixtureLibrary(request, server.url));
	const label = await request.post(`${server.url}/api/labels`, {
		headers: CSRF,
		data: { device_id: deviceId }
	});
	sticker = ((await label.json()) as { id: string }).id;
	await request.dispose();
});

test.afterAll(async () => {
	await proxy?.close();
	await server?.stop();
});

test('login, search and viewer work under an ingress prefix', async ({ page }) => {
	const failed: string[] = [];
	page.on('response', (r) => {
		if (r.status() >= 400 && !r.url().endsWith('/api/me')) failed.push(`${r.status()} ${r.url()}`);
	});

	await page.goto(proxy.appUrl);
	await expect(page).toHaveURL(proxy.appUrl + 'login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(proxy.appUrl);

	await page.getByRole('searchbox', { name: 'Search all manuals' }).pressSequentially('descale');
	const hit = page.locator('a.hit').first();
	await expect(hit).toContainText(DEVICE_LABEL);
	await expect(hit).toContainText('p.2');
	await hit.click();
	await expect(page).toHaveURL(`${proxy.appUrl}view/${docId}#page=2&search=descale`);
	const viewer = page.getByTestId('viewer');
	await expect(viewer).toContainText('Page 2');
	await expect(viewer).toContainText('Search: descale');
	// pdf.js (module worker, bundled wasm) loads under the prefix, fetches the
	// PDF with ranges through it, and draws the page with its highlight.
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('highlight').first()).toHaveAttribute('data-word', /^Descale$/i);
	// (On phones the link is in the "This page" sheet.)
	await viewerPageTools(page);
	await expect(page.getByRole('link', { name: 'Open the PDF' })).toHaveAttribute(
		'href',
		`${PREFIX}api/documents/${docId}/file#page=2`
	);

	// A full reload of the deep link (two levels below the prefix) still boots
	// the app: the server rewrote ./_app to ../_app for this depth.
	await page.reload();
	await expect(viewer).toContainText('Page 2');
	await expect(viewer.getByRole('heading', { name: 'Dishwasher – Document' })).toBeVisible();
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('highlight').first()).toBeVisible();
	// The scanned page 4 (OCR word boxes) through the prefix too.
	await page.goto(`${proxy.appUrl}view/${docId}#page=4&search=F05`);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-page', '4');
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('highlight').first()).toBeVisible();
	await page.goto(`${proxy.appUrl}view/${docId}#page=2&search=descale`);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');

	// Device page (another depth-2 route), then home via the logo.
	await viewer.getByRole('link', { name: /Dishwasher/ }).click();
	await expect(page).toHaveURL(new RegExp(`^${proxy.appUrl}device/\\d+$`));
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
	await page.reload();
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
	await page.getByRole('link', { name: 'Manual Hive' }).click();
	await expect(page).toHaveURL(proxy.appUrl);

	expect(proxy.escaped, 'requests outside the ingress prefix').toEqual([]);
	expect(failed).toEqual([]);
});

test('a signed-out deep link returns to the same page after login', async ({ page }) => {
	await page.goto(`${proxy.appUrl}view/${docId}#page=3&search=E24`);
	await expect(page).toHaveURL(/\/login\?next=/);
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(`${proxy.appUrl}view/${docId}#page=3&search=E24`);
	await expect(page.getByTestId('viewer')).toContainText('Page 3');
	await expect(page.getByTestId('viewer')).toContainText('Search: E24');
	await expect(page.getByTestId('highlight').first()).toHaveAttribute('data-word', /^E24/);
	expect(proxy.escaped).toEqual([]);
});

test('a sticker link (/go) stays under the ingress prefix', async ({ page }) => {
	await page.goto(`${proxy.appUrl}go/${sticker}`);
	await expect(page).toHaveURL(/\/login\?next=/);
	expect(page.url().startsWith(proxy.appUrl)).toBe(true);
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(`${proxy.appUrl}device/${deviceId}`);
	await expect(page.getByRole('heading', { name: 'Dishwasher', level: 1 })).toBeVisible();
	// Unknown codes land on the (prefixed) landing page.
	await page.goto(`${proxy.appUrl}go/ZZZZ/`);
	await expect(page).toHaveURL(`${proxy.appUrl}label/ZZZZ`);
	await expect(page.getByTestId('landing-status')).toBeVisible();
	// Under Ingress the print dialog never offers the Ingress address.
	await page.goto(`${proxy.appUrl}device/${deviceId}/sticker`);
	await expect(page.getByLabel('Address on the sticker', { exact: true })).toHaveValue('');
	await expect(page.getByTestId('ingress-warning')).toBeVisible();
	expect(proxy.escaped).toEqual([]);
});
