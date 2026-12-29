import { readFileSync } from 'node:fs';
import { expect, test, type Page } from '@playwright/test';
import { ADMIN, addFixtureLibrary, CSRF, setupAdmin, signOut } from './support/seed';
import { textPdf } from './support/pdf';
import { startPrefixProxy, type Proxy } from './support/proxy';
import { startServer, type Server } from './support/server';

// Installable web app (manifest + service worker caching the app shell),
// the content security policy and pdf.js' bundled fonts, directly and under
// a Home Assistant Ingress-style prefix. The service worker must stay inside
// the prefix, never cache the API and not get in the way of signing in and
// out or of downloads.
const PREFIX = '/api/hassio_ingress/pwa42/';
test.use({ serviceWorkers: 'allow' });

let server: Server;
let proxy: Proxy;
let symbolDoc: number;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	proxy = await startPrefixProxy(server.url, PREFIX);
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	await addFixtureLibrary(request, server.url);
	// A PDF whose text uses the non-embedded Symbol font: pdf.js renders it
	// with the bundled Foxit font.
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'symbol.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(['abgd'], undefined, 'Symbol')
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	symbolDoc = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${symbolDoc}/status`)).json()) as {
						status: string;
					}
				).status
		)
		.toBe('ready');
	await request.dispose();
});

test.afterAll(async () => {
	await proxy?.close();
	await server?.stop();
});

/** Collects CSP violations (DOM events and console reports). */
async function trackCsp(page: Page): Promise<() => Promise<string[]>> {
	await page.addInitScript(() => {
		const w = window as unknown as { __csp: string[] };
		w.__csp = [];
		document.addEventListener('securitypolicyviolation', (e) =>
			w.__csp.push(`${e.effectiveDirective} ${e.blockedURI}`)
		);
	});
	const reported: string[] = [];
	page.on('console', (m) => {
		if (/content.security.policy/i.test(m.text())) reported.push(m.text());
	});
	return async () => [
		...(await page.evaluate(() => (window as unknown as { __csp: string[] }).__csp)),
		...reported
	];
}

async function signIn(page: Page, appUrl: string) {
	await page.goto(appUrl);
	await expect(page).toHaveURL(appUrl + 'login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(appUrl);
}

/** The scope of the active service worker (waits for it). */
function workerScope(page: Page): Promise<string> {
	return page.evaluate(async () => (await navigator.serviceWorker.ready).scope);
}

/** Every URL in the page's caches. */
function cachedUrls(page: Page): Promise<string[]> {
	return page.evaluate(async () => {
		const urls: string[] = [];
		for (const key of await caches.keys()) {
			const cache = await caches.open(key);
			for (const req of await cache.keys()) urls.push(req.url);
		}
		return urls;
	});
}

test('the web app manifest is served with a name and icons', async ({ page }) => {
	await page.goto(server.url + '/');
	const link = page.locator('link[rel="manifest"]');
	// hooks.client.ts rewrites the href once the app starts: wait for it.
	await expect(link).toHaveAttribute('href', '/manifest.webmanifest');
	await expect(link).toHaveAttribute('crossorigin', 'use-credentials');
	const href = await link.getAttribute('href');
	const manifestUrl = new URL(href!, server.url).href;
	const res = await page.request.get(manifestUrl);
	expect(res.status()).toBe(200);
	expect(res.headers()['content-type']).toContain('manifest+json');
	const manifest = (await res.json()) as {
		name: string;
		short_name: string;
		start_url: string;
		scope: string;
		display: string;
		icons: { src: string; sizes: string; type: string; purpose: string }[];
		share_target: {
			action: string;
			method: string;
			enctype: string;
			params: { files: { name: string; accept: string[] }[] };
		};
	};
	expect(manifest.name).toBe('Manual Hive');
	expect(manifest.short_name).toBeTruthy();
	expect(manifest.display).toBe('standalone');
	expect(manifest.start_url).toBe('./');
	expect(manifest.scope).toBe('./');
	// A relative share target (stays inside an ingress prefix).
	expect(manifest.share_target).toMatchObject({
		action: 'share',
		method: 'POST',
		enctype: 'multipart/form-data'
	});
	expect(manifest.share_target.params.files[0].accept).toContain('application/pdf');
	const sizes = manifest.icons.filter((i) => i.type === 'image/png').map((i) => i.sizes);
	expect(sizes).toEqual(expect.arrayContaining(['192x192', '512x512']));
	expect(manifest.icons.some((i) => i.purpose === 'maskable')).toBe(true);
	for (const icon of manifest.icons) {
		const r = await page.request.get(new URL(icon.src, manifestUrl).href);
		expect(r.status(), icon.src).toBe(200);
		expect(r.headers()['content-type']).toBe(icon.type);
	}
});

test('the service worker caches only the app shell and keeps sign-in working', async ({ page }) => {
	const violations = await trackCsp(page);
	await signIn(page, server.url + '/');
	expect(await workerScope(page)).toBe(server.url + '/');
	await page.reload();
	await expect
		.poll(() => page.evaluate(() => navigator.serviceWorker.controller !== null))
		.toBe(true);
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();

	const urls = await cachedUrls(page);
	expect(urls).toContain(server.url + '/');
	expect(urls.some((u) => u.includes('/_app/immutable/'))).toBe(true);
	expect(urls.filter((u) => !u.startsWith(server.url + '/'))).toEqual([]);
	expect(urls.filter((u) => /\/(api|go)\/|\.pdf$|\/pdfjs\//.test(u))).toEqual([]);

	// Signing out and in again works while the worker controls the page.
	await signOut(page);
	await expect(page).toHaveURL(server.url + '/login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).toHaveURL(server.url + '/');
	expect(await violations()).toEqual([]);
});

test('under an ingress prefix: worker, manifest, fonts, backup download and CSP', async ({
	page
}) => {
	const violations = await trackCsp(page);
	const fontRequests: string[] = [];
	page.on('response', (r) => {
		if (r.url().includes('/pdfjs/')) fontRequests.push(`${r.status()} ${r.url()}`);
	});
	await signIn(page, proxy.appUrl);
	expect(await workerScope(page)).toBe(proxy.appUrl);

	// The Symbol-font PDF renders with the bundled Foxit font, fetched from
	// inside the prefix.
	await page.goto(`${proxy.appUrl}view/${symbolDoc}#page=1`);
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	expect(fontRequests).toContain(`200 ${proxy.appUrl}pdfjs/standard_fonts/FoxitSymbol.pfb`);
	const liberation = await page.request.get(
		`${proxy.appUrl}pdfjs/standard_fonts/LiberationSans-Regular.ttf`
	);
	expect(liberation.status()).toBe(404);
	const cmap = await page.request.get(`${proxy.appUrl}pdfjs/cmaps/UniJIS-UCS2-H.bcmap`);
	expect(cmap.status()).toBe(200);

	// After client-side navigation to a deeper route the manifest link still
	// points inside the prefix.
	const manifest = await page.evaluate(
		() => document.querySelector<HTMLLinkElement>('link[rel="manifest"]')!.href
	);
	expect(manifest).toBe(`${proxy.appUrl}manifest.webmanifest`);
	const urls = await cachedUrls(page);
	expect(urls).toContain(proxy.appUrl);
	expect(urls.filter((u) => !u.startsWith(proxy.appUrl))).toEqual([]);
	expect(urls.filter((u) => u.startsWith(`${proxy.appUrl}api/`))).toEqual([]);

	// Admin: refresh the offline copy and download a backup (a plain link the
	// worker leaves alone).
	await page.goto(`${proxy.appUrl}manage/settings`);
	await page.getByRole('button', { name: 'Refresh offline copy now' }).click();
	await expect(page.getByTestId('export-status')).toContainText('Offline copy updated', {
		timeout: 30_000
	});
	await page.getByRole('button', { name: 'Create backup' }).click();
	const link = page.getByRole('link', { name: /^Download manualhive-backup-.*\.zip$/ });
	await expect(link).toBeVisible();
	const [download] = await Promise.all([page.waitForEvent('download'), link.click()]);
	expect(download.suggestedFilename()).toMatch(/^manualhive-backup-\d{8}-\d{6}\.zip$/);
	const zip = readFileSync(await download.path());
	expect(zip.subarray(0, 2).toString('latin1')).toBe('PK');

	// Sign out under the prefix.
	await signOut(page);
	await expect(page).toHaveURL(proxy.appUrl + 'login');

	expect(proxy.escaped).toEqual([]);
	expect(await violations()).toEqual([]);
});
