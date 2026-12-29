import { mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf, type FIXTURES } from './support/paths';
import { textPdf } from './support/pdf';
import {
	ADMIN,
	CSRF,
	navigate,
	noHorizontalScroll,
	openMenu,
	setupAdmin,
	signOut
} from './support/seed';
import { startServer, type Server } from './support/server';

// UI-1: the app shell (sidebar, rooms, `/` search, phone tabs with "Add"),
// Home in all its states, and the search results page (best match, device
// chips, indexing note, no-results suggestions).
let server: Server;
const READER = { username: 'kid', password: 'reader-password' };

/** Screenshots for review when MANUALHIVE_E2E_SCREENSHOTS names a directory. */
async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`) });
}

async function signIn(page: Page, user = ADMIN) {
	await page.goto(server.url + '/login');
	await page.getByLabel('Username').fill(user.username);
	await page.getByLabel('Password').fill(user.password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
}

async function post<T>(request: APIRequestContext, url: string, data: unknown): Promise<T> {
	const res = await request.post(server.url + url, { headers: CSRF, data });
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

async function upload(request: APIRequestContext, name: string, buffer: Buffer): Promise<number> {
	const res = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: { file: { name, mimeType: 'application/pdf', buffer } }
	});
	expect(res.status(), await res.text()).toBe(201);
	return ((await res.json()) as { documents: { id: number }[] }).documents[0].id;
}

async function waitReady(request: APIRequestContext, id: number) {
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${id}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 60_000 }
		)
		.toBe('ready');
}

/** Three devices in rooms (one nested), their manuals, essentials, a pin and a favorite. */
async function seedLibrary(request: APIRequestContext) {
	const kitchen = await post<{ id: number }>(request, '/api/locations', { name: 'Kitchen' });
	const basement = await post<{ id: number }>(request, '/api/locations', { name: 'Basement' });
	const laundry = await post<{ id: number }>(request, '/api/locations', {
		name: 'Laundry room',
		parent_id: basement.id
	});
	const devices: [string, string, string, number, (typeof FIXTURES)[number]][] = [
		['Dishwasher', 'Bosch', 'SMV4HCX48E', kitchen.id, 'dishwasher-manual.pdf'],
		['Washing machine', 'Miele', 'WWD320', laundry.id, 'washing-machine-manual.pdf'],
		['Coffee machine', "De'Longhi", 'ECAM22110', kitchen.id, 'coffee-machine-manual.pdf']
	];
	const ids: number[] = [];
	let dishDoc = 0;
	for (const [name, brand, model, location_id, file] of devices) {
		const doc = await upload(request, file, readFileSync(fixturePdf(file)));
		const dev = await post<{ id: number }>(request, '/api/devices', {
			name,
			brand,
			model,
			location_id
		});
		const link = await request.put(`${server.url}/api/devices/${dev.id}/documents/${doc}`, {
			headers: CSRF
		});
		expect(link.status()).toBe(204);
		await waitReady(request, doc);
		ids.push(dev.id);
		if (!dishDoc) dishDoc = doc;
	}
	// One file waits in the Inbox.
	await upload(request, 'unsorted.pdf', textPdf(['Fridge KG36', 'Defrost twice a year']));
	await post(request, '/api/favorites', { device_id: ids[0] });
	await post(request, '/api/favorites', { device_id: ids[1] });
	await post(request, `/api/devices/${ids[0]}/pins`, {
		document_id: dishDoc,
		page_no: 3,
		title: 'Error codes'
	});
	await post(request, '/api/house-essentials', {
		title: 'Water shut-off',
		body: 'Blue valve by the boiler.',
		location_id: basement.id
	});
	await post(request, '/api/house-essentials', {
		title: 'Fuse box',
		body: 'Hallway cupboard, top shelf.'
	});
	await post(request, '/api/house-essentials', {
		title: 'Error codes',
		body: 'Dishwasher error table.',
		document_id: dishDoc,
		page_no: 3
	});
	await post(request, '/api/users', { ...READER, display_name: 'Kid', role: 'reader' });
	// Search finds the indexed pages.
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/search?q=E2`)).json()) as {
						hits: unknown[];
					}
				).hits.length,
			{ timeout: 30_000 }
		)
		.toBe(2);
	return { kitchen: kitchen.id, basement: basement.id, laundry: laundry.id, dishDoc };
}

let seeded: Awaited<ReturnType<typeof seedLibrary>>;

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ playwright }) => {
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

test('first run: a welcome card with the three steps', async ({ page }) => {
	await signIn(page);
	const welcome = page.getByRole('region', { name: 'No manuals yet' });
	await expect(welcome).toBeVisible();
	await expect(welcome.getByRole('listitem')).toHaveCount(3);
	await expect(welcome.getByRole('link', { name: 'Import manuals' })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'Favorites' })).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await shot(page, 'home-empty');
});

test('home: essentials, favorites, inbox banner, recents and pins', async ({
	page,
	playwright
}) => {
	if (!seeded) {
		const request = await playwright.request.newContext();
		await request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
		seeded = await seedLibrary(request);
		await request.dispose();
	}
	await signIn(page);
	// Open a device so it shows under "Recently opened".
	await page.goto(server.url + '/');
	const main = page.locator('main');
	await expect(main.getByRole('heading', { name: 'House essentials' })).toBeVisible();
	const essentials = main.getByRole('region', { name: 'House essentials' });
	await expect(essentials.getByRole('listitem')).toHaveCount(3);
	await expect(essentials).toContainText('Basement');
	await expect(essentials.getByRole('link', { name: /Error codes/ })).toHaveAttribute(
		'href',
		/\/view\/\d+#page=3$/
	);
	const favorites = main.getByRole('region', { name: 'Favorites' });
	await expect(favorites.getByRole('link', { name: /^Dishwasher/ })).toBeVisible();
	await expect(favorites.getByRole('link', { name: /^Washing machine/ })).toBeVisible();
	await expect(favorites.getByRole('link', { name: 'Add a device' })).toBeVisible();
	await expect(favorites.getByRole('link', { name: 'View all devices' })).toHaveAttribute(
		'href',
		/\/browse$/
	);
	await expect(page.getByTestId('inbox-banner')).toHaveText(
		/1 file in the inbox needs a device\s*Review/
	);
	await expect(
		main.getByRole('region', { name: 'Pinned pages' }).getByRole('link', { name: /Error codes/ })
	).toContainText('p.3');
	await expect(page.getByPlaceholder(/Search all manuals|Error code/)).toBeVisible();
	await expect(page.locator('form.search .hint')).toHaveText(/^\d+ pages in 4 documents$/);

	// The device page records the visit in the background; leaving before
	// that request is answered would cancel it.
	const recorded = page.waitForResponse(
		(r) => r.url().endsWith('/api/recents') && r.request().method() === 'POST'
	);
	await favorites.getByRole('link', { name: /^Washing machine/ }).click();
	await expect(page.getByRole('heading', { name: 'Washing machine', level: 1 })).toBeVisible();
	expect((await recorded).ok()).toBe(true);
	await page.goto(server.url + '/');
	const recents = main.getByRole('region', { name: 'Recently opened' });
	await expect(recents.getByRole('link', { name: /Washing machine/ })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await shot(page, 'home');
});

test('sidebar: rooms with counts and disclosure, `/` focuses search', async ({
	page,
	isMobile
}) => {
	await signIn(page);
	await openMenu(page);
	const rooms = page.getByRole('navigation', { name: 'Rooms' });
	await expect(rooms.getByRole('link', { name: /^Kitchen\s*2$/ })).toBeVisible();
	await expect(rooms.getByRole('link', { name: /^Basement\s*1$/ })).toBeVisible();
	// One level of disclosure for nested rooms.
	const toggle = rooms.getByRole('button', { name: 'Rooms in Basement' });
	await expect(toggle).toHaveAttribute('aria-expanded', 'false');
	await expect(rooms.getByRole('link', { name: /Laundry room/ })).toHaveCount(0);
	await toggle.click();
	await expect(toggle).toHaveAttribute('aria-expanded', 'true');
	await rooms.getByRole('link', { name: /Laundry room/ }).click();
	await expect(page).toHaveURL(new RegExp(`/browse\\?location=${seeded.laundry}$`));
	await expect(page.getByRole('main').getByRole('link', { name: /Washing machine/ })).toBeVisible();
	await expect(page.getByRole('main').getByRole('link', { name: /Dishwasher/ })).toHaveCount(0);
	await openMenu(page);
	await expect(
		page.getByRole('navigation', { name: 'Rooms' }).getByRole('link', { name: /Laundry room/ })
	).toHaveAttribute('aria-current', 'page');
	if (isMobile) await page.keyboard.press('Escape');

	// The current nav item is marked; read-only items are hidden for readers (below).
	await navigate(page, 'Browse');
	await expect(page.getByRole('heading', { name: 'Browse', level: 1 })).toBeVisible();
	await openMenu(page);
	await expect(
		page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Browse' })
	).toHaveAttribute('aria-current', 'page');
	await expect(
		page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: /Inbox/ })
	).toContainText('1');
	if (isMobile) await page.keyboard.press('Escape');

	// `/` jumps to the search field; Enter opens the results page.
	await page.locator('body').press('/');
	const quick = page.getByRole('searchbox', { name: 'Search', exact: true });
	await expect(quick).toBeFocused();
	// Focus is visible: a 2px honey-deep outline.
	const outline = await quick.evaluate((el) => {
		const box = el.closest('form') ?? el;
		const s = getComputedStyle(el);
		return { style: s.outlineStyle, width: s.outlineWidth, color: s.outlineColor, box: !!box };
	});
	expect(outline).toMatchObject({ style: 'solid', width: '2px', color: 'rgb(138, 86, 0)' });
	await quick.fill('descale');
	await quick.press('Enter');
	await expect(page).toHaveURL(/\/search\?q=descale$/);
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toHaveValue('descale');
	await expect(page.locator('a.hit').first()).toContainText('p.2');
	expect(await seriousViolations(page)).toEqual([]);
});

test('`/` typed inside a field stays in the field', async ({ page }) => {
	await signIn(page);
	await page.goto(server.url + '/browse');
	await expect(page.getByRole('heading', { name: 'Browse', level: 1 })).toBeVisible();
	const quick = page.getByRole('searchbox', { name: 'Search', exact: true });
	await quick.click();
	await page.keyboard.type('E2/E24');
	await expect(quick).toHaveValue('E2/E24');
	await expect(quick).toBeFocused();
	// The same in the big search on Home: no jump, the `/` is kept.
	await page.goto(server.url + '/');
	const box = page.getByRole('searchbox', { name: 'Search all manuals' });
	await box.click();
	await page.keyboard.type('a/b');
	await expect(box).toHaveValue('a/b');
	await expect(box).toBeFocused();
});

test('keyboard focus is visible on links and buttons', async ({ page, isMobile }) => {
	test.skip(isMobile, 'keyboard navigation on desktop');
	await signIn(page);
	await page.getByRole('link', { name: 'View all devices' }).focus();
	await page.keyboard.press('Shift+Tab');
	await page.keyboard.press('Tab');
	const style = await page.evaluate(() => {
		const el = document.activeElement as HTMLElement;
		const s = getComputedStyle(el);
		return [s.outlineStyle, s.outlineWidth, s.outlineColor];
	});
	expect(style).toEqual(['solid', '2px', 'rgb(138, 86, 0)']);
});

test('search: best match for codes, device chips, indexing note, no results', async ({ page }) => {
	await signIn(page);
	const box = page.getByRole('searchbox', { name: 'Search all manuals' });
	await box.pressSequentially('E2', { delay: 30 });
	const best = page.getByTestId('best-match');
	await expect(best).toContainText('Best match');
	await expect(best).toContainText(/Error codes · .+, p\.3/);
	await expect(best.locator('mark').first()).toHaveText('E2');
	await expect(best).toContainText('Open page');
	await expect(page.getByRole('heading', { name: 'Other matches' })).toBeVisible();
	await expect(page.locator('a.hit')).toHaveCount(2);

	// Device chips filter the hits.
	const chips = page.getByRole('group', { name: 'Filter by device' });
	await expect(chips.getByRole('button', { name: 'All 2' })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await chips.getByRole('button', { name: /^Washing machine/ }).click();
	await expect(chips.getByRole('button', { name: /^Washing machine/ })).toHaveAttribute(
		'aria-pressed',
		'true'
	);
	await expect(page.locator('a.hit')).toHaveCount(1);
	await expect(page.locator('a.hit')).toContainText('Miele');
	await chips.getByRole('button', { name: 'All 2' }).click();
	await expect(page.locator('a.hit')).toHaveCount(2);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The results page with the same query, for review.
	await page.goto(server.url + '/search?q=E2');
	await expect(page.getByTestId('best-match')).toBeVisible();
	await shot(page, 'search');

	// Opening a hit remembers the search for the home screen.
	await page.getByTestId('best-match').click();
	await expect(page).toHaveURL(/\/view\/\d+#page=3&search=E2$/);
	await page.goto(server.url + '/');
	await expect(page.getByRole('link', { name: 'E2', exact: true })).toHaveAttribute(
		'href',
		/\/search\?q=E2$/
	);

	// Indexing still running: say results may be incomplete.
	await page.route('**/api/search?*', async (route) => {
		const res = await route.fetch();
		const json = (await res.json()) as Record<string, unknown>;
		await route.fulfill({ response: res, json: { ...json, indexing: true } });
	});
	await page.goto(server.url + '/search?q=descale');
	await expect(page.getByTestId('search-indexing')).toHaveText(
		'Some documents are still being read — results may be incomplete.'
	);
	await page.unroute('**/api/search?*');

	// No results: other spellings to try.
	await page.goto(server.url + '/search?q=E99');
	const none = page.getByTestId('search-none');
	await expect(none).toContainText('No pages match "E99".');
	await none.getByRole('button', { name: 'E-99' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toHaveValue('E-99');
	await expect(none).toContainText('No pages match "E-99".');
	expect(await seriousViolations(page)).toEqual([]);
});

test('phone: tabs, and "Add" uploads a photo or PDF to the Inbox', async ({ page, isMobile }) => {
	test.skip(!isMobile, 'the tab bar is for phones');
	await signIn(page);
	const tabs = page.getByRole('navigation', { name: 'Shortcuts' });
	await expect(tabs.getByRole('link', { name: 'Home' })).toHaveAttribute('aria-current', 'page');
	// No keyboard popping up over the house essentials on phones.
	await expect(page.getByRole('heading', { name: 'House essentials' })).toBeVisible();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).not.toBeFocused();
	await tabs.getByRole('link', { name: 'Search' }).click();
	await expect(page).toHaveURL(/\/search$/);
	await expect(tabs.getByRole('link', { name: 'Search' })).toHaveAttribute('aria-current', 'page');
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeFocused();
	await page.getByRole('searchbox', { name: 'Search all manuals' }).pressSequentially('E2');
	await expect(page.getByTestId('best-match')).toBeVisible();
	await shot(page, 'search-phone');

	const add = page.getByTestId('add-file');
	// Photos or PDFs from the picker (no forced camera), several at once.
	await expect(add).not.toHaveAttribute('capture');
	await expect(add).toHaveAttribute('multiple');
	await add.setInputFiles([
		{
			name: 'receipt.pdf',
			mimeType: 'application/pdf',
			buffer: textPdf(['Receipt', 'Toaster TX-2'])
		},
		{
			name: 'warranty.pdf',
			mimeType: 'application/pdf',
			buffer: textPdf(['Warranty card', 'Kettle KX-9'])
		}
	]);
	const toast = page.getByTestId('add-toast');
	await expect(toast).toContainText('warranty.pdf is in the Inbox.');
	await toast.getByRole('link', { name: 'Open the Inbox' }).click();
	await expect(page.getByRole('heading', { name: 'Inbox', level: 1 })).toBeVisible();
	for (const name of ['receipt.pdf', 'warranty.pdf']) {
		await expect(page.getByTestId('inbox-item').filter({ hasText: name })).toBeVisible();
	}
	await noHorizontalScroll(page);

	// Tap targets in the shell are at least 44px.
	await page.goto(server.url + '/');
	await expect(page.getByRole('heading', { name: 'House essentials' })).toBeVisible();
	const small = await page.evaluate(() =>
		Array.from(
			document.querySelectorAll<HTMLElement>(
				'main a, main button, main input, header a, header button, nav.tabs a, nav.tabs button'
			)
		)
			.filter((el) => el.getClientRects().length > 0 && !el.classList.contains('skip'))
			.filter((el) => !el.closest('.visually-hidden') && !el.classList.contains('visually-hidden'))
			.map((el) => ({ el: el.outerHTML.slice(0, 80), r: el.getBoundingClientRect() }))
			.filter(({ r }) => r.height < 44 || r.width < 44)
			.map(({ el, r }) => `${Math.round(r.width)}x${Math.round(r.height)} ${el}`)
	);
	expect(small).toEqual([]);
	await shot(page, 'home-phone');

	// The menu holds the rest: nav, rooms, sign out.
	await openMenu(page);
	await expect(page.getByRole('navigation', { name: 'Rooms' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await page.keyboard.press('Escape');
	await expect(page.getByRole('dialog', { name: 'Menu' })).toBeHidden();
});

test('reader: Home, Browse and Account only; no Add, no inbox banner', async ({ page }) => {
	await signIn(page, READER);
	await openMenu(page);
	const nav = page.getByRole('navigation', { name: 'Main' });
	await expect(nav.getByRole('link')).toHaveText(['Home', 'Browse', 'Account']);
	await expect(page.getByRole('link', { name: 'Account', exact: true })).toHaveCount(1);
	await signOut(page);
	await expect(page).toHaveURL(/\/login$/);
	await signIn(page, READER);
	await expect(page.getByTestId('inbox-banner')).toHaveCount(0);
	await expect(page.getByTestId('add-file')).toHaveCount(0);
	await expect(page.getByTestId('essentials-hint')).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'Add a device' })).toHaveCount(0);
});
