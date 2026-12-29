import { readFileSync } from 'node:fs';
import path from 'node:path';
import { expect, type APIRequestContext } from '@playwright/test';
import { fixturePdf } from './paths';

export const CSRF = { 'X-ManualHive-CSRF': '1' };
export const ADMIN = { username: 'admin', password: 'correct horse battery' };
export const DEVICE = { name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' };
export const DEVICE_LABEL = 'Dishwasher (Bosch SMV4HCX48E)';

/** `request` must carry an editor session (its cookies come from the browser context or setup). */
export async function addFixtureLibrary(request: APIRequestContext, base: string) {
	const file = fixturePdf();
	const up = await request.post(`${base}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: path.basename(file),
				mimeType: 'application/pdf',
				buffer: readFileSync(file)
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const docId = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;

	const dev = await request.post(`${base}/api/devices`, { headers: CSRF, data: DEVICE });
	expect(dev.status(), await dev.text()).toBe(201);
	const deviceId = ((await dev.json()) as { id: number }).id;

	const link = await request.put(`${base}/api/devices/${deviceId}/documents/${docId}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);

	// Processing (PDFium) then indexing: wait until search finds the page.
	await expect
		.poll(
			async () => {
				const st = (await (await request.get(`${base}/api/documents/${docId}/status`)).json()) as {
					status: string;
					pdfium_available: boolean;
				};
				if (!st.pdfium_available) throw new Error('PDFium is not available to the server');
				if (st.status === 'failed') throw new Error('fixture processing failed');
				return st.status;
			},
			{ timeout: 60_000 }
		)
		.toBe('ready');
	await expect
		.poll(
			async () => {
				const r = (await (await request.get(`${base}/api/search?q=descale`)).json()) as {
					hits: { devices: unknown[] }[];
				};
				return r.hits.length > 0 && r.hits[0].devices.length > 0;
			},
			{ timeout: 30_000 }
		)
		.toBe(true);
	return { docId, deviceId };
}

/** First-run setup through the API; `request` keeps the admin session cookie. */
export async function setupAdmin(request: APIRequestContext, base: string) {
	const res = await request.post(`${base}/api/setup`, {
		headers: CSRF,
		data: { ...ADMIN, languages: ['en'] }
	});
	expect(res.status(), await res.text()).toBe(201);
}

export async function noHorizontalScroll(page: import('@playwright/test').Page) {
	const { scroll, inner } = await page.evaluate(() => ({
		scroll: document.documentElement.scrollWidth,
		inner: window.innerWidth
	}));
	expect(scroll, `page is ${scroll}px wide in a ${inner}px viewport`).toBeLessThanOrEqual(inner);
}

/** Phones: opens the menu drawer (sidebar) when its button is shown. */
export async function openMenu(page: import('@playwright/test').Page) {
	const menu = page.getByRole('button', { name: 'Menu', exact: true });
	if (await page.getByRole('dialog', { name: 'Menu' }).isVisible()) return;
	if (await menu.isVisible()) {
		await menu.click();
		await expect(page.getByRole('dialog', { name: 'Menu' })).toBeVisible();
	}
}

/** Signs out through the sidebar (or the phone menu). */
export async function signOut(page: import('@playwright/test').Page) {
	await openMenu(page);
	await page.getByRole('button', { name: 'Sign out' }).click();
}

/** Follows a link of the main navigation (opening the phone menu first). */
export async function navigate(page: import('@playwright/test').Page, name: string) {
	await openMenu(page);
	await page
		.getByRole('navigation', { name: 'Main' })
		.getByRole('link', { name, exact: true })
		.click();
	// Phones: the menu closes once the new page is shown.
	await expect(page.getByRole('dialog', { name: 'Menu' })).toBeHidden();
}

/**
 * Viewer: the find field (behind the "Find" button on phones). Returns the
 * search box.
 */
export async function viewerFind(page: import('@playwright/test').Page) {
	const box = page.getByRole('searchbox', { name: 'Find in this document' });
	if (!(await box.isVisible()))
		await page.getByRole('button', { name: 'Find', exact: true }).click();
	await expect(box).toBeVisible();
	return box;
}

/** Viewer: shows the contents and thumbnails (a sheet on phones). */
export async function viewerContents(page: import('@playwright/test').Page) {
	const toggle = page.getByRole('button', { name: 'Contents', exact: true });
	if (await toggle.isVisible()) await toggle.click();
	await expect(page.getByRole('heading', { name: 'Contents', exact: true })).toBeVisible();
}

/** Viewer: shows the pin and the notes of this page (a sheet on phones). */
export async function viewerPageTools(page: import('@playwright/test').Page) {
	const toggle = page.getByRole('button', { name: 'This page', exact: true });
	if (await toggle.isVisible()) await toggle.click();
	await expect(page.getByRole('heading', { name: 'Notes on this page' })).toBeVisible();
}

/** Viewer: closes an open sheet (phones). */
export async function viewerCloseSheet(page: import('@playwright/test').Page) {
	const dialog = page.getByRole('dialog');
	if (await dialog.isVisible()) {
		await dialog.getByRole('button', { name: 'Close' }).click();
		await expect(dialog).toBeHidden();
	}
}
