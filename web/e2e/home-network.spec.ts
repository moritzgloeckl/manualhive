import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import {
	ADMIN,
	addFixtureLibrary,
	CSRF,
	DEVICE,
	noHorizontalScroll,
	setupAdmin,
	signOut,
	viewerPageTools
} from './support/seed';
import { startServer, type Server } from './support/server';

// NFC stickers, read-aloud, offline favorites (service worker) and
// the LAN-trusted reader mode, at 390 px and 1440 px.
let server: Server;
let deviceId: number;
let docId: number;

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	({ deviceId, docId } = await addFixtureLibrary(request, server.url));
	const pin = await request.post(`${server.url}/api/devices/${deviceId}/pins`, {
		headers: CSRF,
		data: { document_id: docId, page_no: 2, title: 'Error codes' }
	});
	expect(pin.status(), await pin.text()).toBe(201);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

async function signIn(page: Page) {
	await page.goto(server.url + '/login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
}

/** Signs in, opens the sticker page and creates a sticker for the device. */
async function stickerReady(page: Page) {
	await signIn(page);
	await page.goto(`${server.url}/device/${deviceId}/sticker`);
	await expect(page.getByRole('heading', { name: 'Print a sticker', level: 1 })).toBeVisible();
	await page.getByRole('button', { name: 'Create sticker PDF' }).click();
	const ready = page.getByTestId('sticker-ready');
	await expect(ready).toBeVisible();
	const heading = await ready.getByRole('heading', { level: 2 }).textContent();
	const code = /Sticker (\w+) is ready/.exec(heading ?? '')?.[1] ?? '';
	expect(code).not.toBe('');
	return { ready, code };
}

test('NFC: hidden without Web NFC, with the address to copy instead', async ({ page }) => {
	const { ready, code } = await stickerReady(page);
	const nfc = ready.getByTestId('nfc');
	await expect(nfc.getByRole('button', { name: 'Write to NFC tag' })).toHaveCount(0);
	await expect(nfc.getByTestId('nfc-unsupported')).toContainText('tag-writer app');
	await expect(nfc.getByLabel('Sticker address')).toHaveValue(`${server.url}/go/${code}`);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
});

test('NFC: writes the /go/<code> URL record with NDEFReader', async ({ page }) => {
	await page.addInitScript(() => {
		const w = window as unknown as { __nfc: unknown[]; NDEFReader: unknown };
		w.__nfc = [];
		w.NDEFReader = class {
			write(message: unknown) {
				w.__nfc.push(message);
				return Promise.resolve();
			}
		};
	});
	const { ready, code } = await stickerReady(page);
	const button = ready.getByRole('button', { name: 'Write to NFC tag' });
	await expect(button).toBeVisible();
	await expect(ready.getByTestId('nfc-unsupported')).toHaveCount(0);
	await button.click();
	await expect(ready.getByTestId('nfc-status')).toContainText('Written');
	expect(await page.evaluate(() => (window as unknown as { __nfc: unknown[] }).__nfc)).toEqual([
		{ records: [{ recordType: 'url', data: `${server.url}/go/${code}` }] }
	]);
});

test('read-aloud speaks the highlighted passage in the page language; pause and stop', async ({
	page
}) => {
	await page.addInitScript(() => {
		const calls: string[] = [];
		const spoken: { text: string; lang: string }[] = [];
		const synth = {
			speaking: false,
			paused: false,
			speak(u: { text: string; lang: string }) {
				spoken.push({ text: u.text, lang: u.lang });
			},
			cancel() {
				calls.push('cancel');
			},
			pause() {
				calls.push('pause');
			},
			resume() {
				calls.push('resume');
			},
			getVoices() {
				return [];
			}
		};
		Object.defineProperty(window, 'speechSynthesis', { value: synth, configurable: true });
		(window as unknown as { SpeechSynthesisUtterance: unknown }).SpeechSynthesisUtterance = class {
			text: string;
			lang = '';
			voice = null;
			onend = null;
			onerror = null;
			constructor(text: string) {
				this.text = text;
			}
		};
		Object.assign(window, { __spoken: spoken, __calls: calls });
	});
	await signIn(page);
	await page.goto(`${server.url}/view/${docId}#page=1`);
	await expect(page.getByTestId('viewer')).toHaveAttribute('data-page', '1');
	await expect(page.getByTestId('viewer').locator('canvas.layer:not(.hidden)')).toBeVisible();
	// Phones: the page text sits in the "This page" sheet.
	await viewerPageTools(page);
	const details = page.locator('details.pagetext').filter({ visible: true });
	await details.locator('summary').click();
	const text = details.locator('p.text');
	await expect(text).not.toBeEmpty();

	// Highlight the first few words of the page text.
	const selected = await text.evaluate((p) => {
		const node = p.firstChild as Text;
		const words = (node.textContent ?? '').split(/\s+/).filter(Boolean).slice(0, 3);
		const wanted = words.join(' ');
		const start = (node.textContent ?? '').indexOf(words[0]);
		const range = document.createRange();
		range.setStart(node, start);
		range.setEnd(node, start + wanted.length);
		const sel = window.getSelection()!;
		sel.removeAllRanges();
		sel.addRange(range);
		return sel.toString();
	});
	expect(selected.length).toBeGreaterThan(3);
	const box = page.getByTestId('read-aloud').filter({ visible: true });
	await box.getByRole('button', { name: 'Read aloud' }).click();
	const spoken = () =>
		page.evaluate(
			() => (window as unknown as { __spoken: { text: string; lang: string }[] }).__spoken
		);
	await expect.poll(spoken).toEqual([{ text: selected, lang: 'en' }]);
	await box.getByRole('button', { name: 'Pause' }).click();
	await box.getByRole('button', { name: 'Resume' }).click();
	await box.getByRole('button', { name: 'Stop reading' }).click();
	const calls = await page.evaluate(() => (window as unknown as { __calls: string[] }).__calls);
	expect(calls).toEqual(expect.arrayContaining(['pause', 'resume', 'cancel']));
	await expect(box.getByRole('button', { name: 'Read aloud' })).toBeVisible();

	// Nothing highlighted: the whole page text is read.
	await page.evaluate(() => window.getSelection()?.removeAllRanges());
	await box.getByRole('button', { name: 'Read aloud' }).click();
	await expect.poll(async () => (await spoken()).length).toBeGreaterThan(1);
	const all = (await spoken()).slice(1);
	const pageText = ((await text.textContent()) ?? '').replace(/\s+/g, ' ').trim();
	expect(all.map((s) => s.text).join(' ')).toBe(pageText);
});

test.describe('offline favorites', () => {
	test.use({ serviceWorkers: 'allow' });

	const offlineCached = (page: Page) => page.evaluate(() => caches.has('manualhive-offline'));

	test('a favorite device, its pinned page and the PDF open offline; sign-out clears them', async ({
		page,
		context
	}) => {
		await signIn(page);
		await page.evaluate(async () => {
			await navigator.serviceWorker.ready;
		});
		await page.goto(`${server.url}/device/${deviceId}`);
		await expect.poll(() => page.evaluate(() => !!navigator.serviceWorker.controller)).toBe(true);
		await expect(page.getByRole('heading', { name: DEVICE.name, level: 1 })).toBeVisible();
		const star = page.getByRole('button', { name: 'Favorite', exact: true });
		await star.click();
		await expect(star).toHaveAttribute('aria-pressed', 'true');
		await expect(page.getByTestId('offline-available')).toHaveText('Available offline');
		await expect(page.getByRole('button', { name: 'Update offline copy' })).toBeEnabled();
		expect(await seriousViolations(page)).toEqual([]);
		await noHorizontalScroll(page);

		await context.setOffline(true);
		try {
			// The device page, from the address bar.
			await page.goto(`${server.url}/device/${deviceId}`);
			await expect(page.getByRole('heading', { name: DEVICE.name, level: 1 })).toBeVisible();
			await expect(page.getByTestId('offline-available')).toBeVisible();
			// Its pinned page opens in the viewer with the PDF drawn.
			await page
				.getByTestId('device-pins')
				.getByRole('link', { name: /Error codes/ })
				.click();
			const viewer = page.getByTestId('viewer');
			await expect(viewer).toHaveAttribute('data-page', '2');
			await expect(viewer.locator('canvas.layer:not(.hidden)')).toBeVisible();
			await expect(page.getByText('This PDF could not be displayed')).toHaveCount(0);
			// And straight from the address bar too.
			await page.goto(`${server.url}/view/${docId}#page=2`);
			await expect(page.getByTestId('viewer')).toHaveAttribute('data-page', '2');
			await expect(page.getByTestId('viewer').locator('canvas.layer:not(.hidden)')).toBeVisible();
			const pdf = await page.evaluate(async (id) => {
				const r = await fetch(`/api/documents/${id}/pdf`);
				const bytes = new Uint8Array(await r.arrayBuffer());
				return { status: r.status, head: String.fromCharCode(...bytes.slice(0, 5)) };
			}, docId);
			expect(pdf).toEqual({ status: 200, head: '%PDF-' });
		} finally {
			await context.setOffline(false);
		}

		const lanReader = (enabled: boolean) =>
			page.request.put(`${server.url}/api/settings/lan-reader`, {
				headers: CSRF,
				data: { enabled, ranges: ['127.0.0.0/8'] }
			});
		const manifestDevices = () =>
			page.evaluate(() =>
				Object.keys(
					(
						JSON.parse(localStorage.getItem('manualhive-offline') ?? '{"devices":{}}') as {
							devices: Record<string, unknown>;
						}
					).devices
				)
			);
		// A home-network visit on this browser leaves the copy alone, and the
		// same user signing in again keeps it.
		expect((await lanReader(true)).status()).toBe(200);
		await context.clearCookies();
		await page.goto(server.url + '/');
		await expect(page.getByTestId('lan-banner')).toBeVisible();
		expect(await offlineCached(page)).toBe(true);
		expect(await manifestDevices()).toEqual([String(deviceId)]);
		await signIn(page);
		expect(await offlineCached(page)).toBe(true);
		expect(await manifestDevices()).toEqual([String(deviceId)]);
		expect((await lanReader(false)).status()).toBe(200);

		// Unstarred elsewhere (another tab or phone): the next app load
		// evicts the copy; starred elsewhere: the next app load makes one.
		const favs = (await (await page.request.get(`${server.url}/api/favorites`)).json()) as {
			id: number;
		}[];
		for (const f of favs) {
			await page.request.delete(`${server.url}/api/favorites/${f.id}`, { headers: CSRF });
		}
		await page.goto(server.url + '/');
		await expect.poll(manifestDevices).toEqual([]);
		await expect.poll(() => offlineCached(page)).toBe(false);
		const fav = await page.request.post(`${server.url}/api/favorites`, {
			headers: CSRF,
			data: { device_id: deviceId }
		});
		expect(fav.status(), await fav.text()).toBe(201);
		await page.goto(server.url + '/');
		await expect.poll(manifestDevices).toEqual([String(deviceId)]);
		expect(await offlineCached(page)).toBe(true);

		// Removing the favorite evicts its copy.
		await page.goto(`${server.url}/device/${deviceId}`);
		await star.click();
		await expect(star).toHaveAttribute('aria-pressed', 'false');
		await expect.poll(() => offlineCached(page)).toBe(false);
		await expect(page.getByTestId('offline-status')).toHaveCount(0);
		// Favorite again, then sign out: the copy goes with the user.
		await star.click();
		await expect(page.getByTestId('offline-available')).toBeVisible();
		expect(await offlineCached(page)).toBe(true);
		await signOut(page);
		await expect(page).toHaveURL(/\/login/);
		await expect.poll(() => offlineCached(page)).toBe(false);
		expect(await page.evaluate(() => localStorage.getItem('manualhive-offline'))).toBeNull();

		// Clean up for the other project: no favorite left behind.
		await signIn(page);
		const left = (await (await page.request.get(`${server.url}/api/favorites`)).json()) as {
			id: number;
		}[];
		for (const f of left) {
			await page.request.delete(`${server.url}/api/favorites/${f.id}`, { headers: CSRF });
		}
	});
});

test('LAN-trusted reader mode: reading on the home network without an account', async ({
	page,
	browser
}) => {
	await signIn(page);
	// A purchase price and seller, and a receipt: none of it for guests.
	const put = await page.request.put(`${server.url}/api/devices/${deviceId}`, {
		headers: CSRF,
		data: { ...DEVICE, price_cents: 64900, currency: 'EUR', seller: 'Elektro Huber' }
	});
	expect(put.status(), await put.text()).toBe(200);
	const receipt = await page.request.post(`${server.url}/api/devices/${deviceId}/attachments`, {
		headers: CSRF,
		multipart: {
			kind: 'receipt',
			file: {
				name: 'receipt.pdf',
				mimeType: 'application/pdf',
				buffer: Buffer.from('%PDF-1.4\n%%EOF\n')
			}
		}
	});
	expect(receipt.status(), await receipt.text()).toBe(201);
	const attachmentId = ((await receipt.json()) as { id: number }).id;
	const on = await page.request.put(`${server.url}/api/settings/lan-reader`, {
		headers: CSRF,
		data: { enabled: true, ranges: ['127.0.0.0/8'] }
	});
	expect(on.status(), await on.text()).toBe(200);
	// The settings page shows the mode and where the admin connects from.
	await page.goto(`${server.url}/manage/settings`);
	const form = page.getByTestId('lan-settings');
	await expect(
		form.getByLabel('Allow reading without an account from these addresses')
	).toBeChecked();
	await expect(form.getByTestId('lan-you')).toContainText('127.0.0.1');
	await expect(form.getByTestId('lan-you')).toContainText('inside the ranges');

	const guest = await browser.newContext({ viewport: page.viewportSize() });
	try {
		const g = await guest.newPage();
		await g.goto(server.url + '/');
		await expect(g.getByTestId('lan-banner')).toContainText('Reading on the home network');
		await expect(g.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
		expect(await seriousViolations(g)).toEqual([]);
		await noHorizontalScroll(g);
		await g.goto(`${server.url}/device/${deviceId}`);
		await expect(g.getByRole('heading', { name: DEVICE.name, level: 1 })).toBeVisible();
		await expect(g.getByRole('button', { name: 'Favorite', exact: true })).toHaveCount(0);
		await expect(g.getByRole('link', { name: 'Edit' })).toHaveCount(0);
		await expect(g.getByTestId('warranty-papers')).toHaveCount(0);
		await expect(g.getByText('Elektro Huber')).toHaveCount(0);
		const detail = (await (
			await g.request.get(`${server.url}/api/devices/${deviceId}`)
		).json()) as {
			price_cents: number | null;
			seller: string | null;
		};
		expect([detail.price_cents, detail.seller]).toEqual([null, null]);
		for (const path of [
			`/api/devices/${deviceId}/attachments`,
			`/api/attachments/${attachmentId}`,
			`/api/devices/${deviceId}/claim-pack`
		]) {
			expect((await g.request.get(server.url + path)).status(), path).toBe(401);
		}
		// Changes need a sign-in.
		const post = await g.request.post(`${server.url}/api/favorites`, {
			headers: CSRF,
			data: { device_id: deviceId }
		});
		expect(post.status()).toBe(401);
		// Signing in is one tap away and comes back here.
		await g.getByTestId('lan-banner').getByRole('link', { name: 'Sign in' }).click();
		await expect(g).toHaveURL(/\/login\?next=/);
		await g.getByLabel('Username').fill(ADMIN.username);
		await g.getByLabel('Password').fill(ADMIN.password);
		await g.getByRole('button', { name: 'Sign in' }).click();
		await expect(g).toHaveURL(`${server.url}/device/${deviceId}`);
		await expect(g.getByTestId('lan-banner')).toHaveCount(0);
		await expect(g.getByRole('button', { name: 'Favorite', exact: true })).toBeVisible();
		await expect(g.getByText('Elektro Huber')).toBeVisible();
		await expect(g.getByTestId('warranty-papers')).toBeVisible();
	} finally {
		await guest.close();
		const off = await page.request.put(`${server.url}/api/settings/lan-reader`, {
			headers: CSRF,
			data: { enabled: false, ranges: ['127.0.0.0/8'] }
		});
		expect(off.status()).toBe(200);
	}
	// Off again: a visitor without an account is sent to sign in.
	const visitor = await browser.newContext();
	try {
		const v = await visitor.newPage();
		await v.goto(server.url + '/');
		await expect(v).toHaveURL(/\/login/);
	} finally {
		await visitor.close();
	}
});
