import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Maintenance suggestions quoted from a real processed manual,
// approve → overdue on Home → done moves the next due date; category
// presets; the warranty chip on device cards (Home, Browse/rooms).
let server: Server;
let coffee: number;
let manual: number;
let dishwasher: number;

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

async function send<T>(request: APIRequestContext, url: string, data: unknown): Promise<T> {
	const res = await request.post(server.url + url, { headers: CSRF, data });
	expect(res.ok(), await res.text()).toBe(true);
	return (await res.json()) as T;
}

/** `YYYY-MM-DD`, `days` from today (local time, as the UI counts). */
function day(days: number, months = 0): string {
	const d = new Date();
	d.setDate(d.getDate() + days);
	if (months) d.setMonth(d.getMonth() + months);
	const p = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/**
 * `date` plus `months` with the server's month-end clamping (Jan 31 + 1
 * month = Feb 28/29). Expected dates are computed from dates the server
 * reported, never from the browser's clock: the server counts "today" in
 * UTC, so around midnight the two can differ by a day.
 */
function addMonths(date: string, months: number): string {
	const [y, m, d] = date.split('-').map(Number);
	const total = y * 12 + (m - 1) + months;
	const year = Math.floor(total / 12);
	const month = (total % 12) + 1;
	const last = new Date(Date.UTC(year, month, 0)).getUTCDate();
	const p = (n: number) => String(n).padStart(2, '0');
	return `${year}-${p(month)}-${p(Math.min(d, last))}`;
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	test.setTimeout(180_000);
	server = await startServer();
	await setupAdmin(request, server.url);
	const kitchen = (await send<{ id: number }>(request, '/api/locations', { name: 'Kitchen' })).id;
	coffee = (
		await send<{ id: number }>(request, '/api/devices', {
			name: 'Coffee machine',
			brand: 'Jura',
			model: 'E8'
		})
	).id;
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'coffee-manual.pdf',
				mimeType: 'application/pdf',
				buffer: textPdf(['Care and cleaning', 'Descale every 3 months.', 'Use only fresh water.'])
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	manual = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	const link = await request.put(`${server.url}/api/devices/${coffee}/documents/${manual}`, {
		headers: CSRF
	});
	expect(link.status()).toBe(204);
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${manual}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	dishwasher = (
		await send<{ id: number }>(request, '/api/devices', {
			name: 'Dishwasher',
			brand: 'Bosch',
			location_id: kitchen,
			purchase_date: day(-700),
			warranty_end: day(20)
		})
	).id;
	await send(request, '/api/favorites', { device_id: dishwasher });
});

test.afterAll(async () => {
	await server?.stop();
});

test('suggestion with quote and page → approve → overdue on Home → done moves it 3 months', async ({
	page
}) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${coffee}`);
	await expect(page.getByRole('heading', { name: 'Coffee machine', level: 1 })).toBeVisible();
	const box = page.getByTestId('maintenance');
	const suggestion = box.getByTestId('suggestion').filter({ hasText: 'Descale' });
	await expect(suggestion).toHaveCount(1);
	await expect(suggestion.getByTestId('suggestion-quote')).toHaveText('Descale every 3 months.');
	await expect(suggestion).toContainText('every 3 months');
	const pageLink = suggestion.getByTestId('suggestion-page');
	await expect(pageLink).toHaveText('From the manual, p.1');
	await expect(pageLink).toHaveAttribute('href', new RegExp(`/view/${manual}#page=1$`));
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Edit and approve, with a first due date in the past.
	await suggestion.getByRole('button', { name: /Edit and approve/ }).click();
	const form = box.getByTestId('task-form');
	await expect(form.getByLabel('Task')).toHaveValue('Descale');
	await expect(form.getByLabel('Every')).toHaveValue('3');
	await form.getByLabel('First due').fill(day(-3));
	await form.getByRole('button', { name: 'Approve' }).click();
	const task = box.getByTestId('task');
	await expect(task).toHaveCount(1);
	await expect(task).toContainText('Descale');
	await expect(task.getByTestId('task-due')).toContainText('Overdue since');
	await expect(task.getByRole('link', { name: 'Open page 1 of the manual' })).toBeVisible();
	await expect(box.getByTestId('suggestion').filter({ hasText: 'Descale' })).toHaveCount(0);

	// Home lists it under "Due soon".
	await page.goto(server.url);
	const due = page.getByTestId('due-soon');
	await expect(due.getByRole('heading', { name: 'Due soon' })).toBeVisible();
	const row = due.getByTestId('due-task');
	await expect(row).toHaveCount(1);
	await expect(row).toContainText('Descale');
	await expect(row).toContainText('Coffee machine');
	await expect(row).toContainText('Overdue');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Done: next due 3 months from today, logged in the history.
	await row.click();
	await expect(page).toHaveURL(new RegExp(`/device/${coffee}$`));
	const t2 = page.getByTestId('maintenance').getByTestId('task');
	// The reminder leads to the manual page it came from (journey c).
	await t2.getByRole('link', { name: 'Open page 1 of the manual' }).click();
	await expect(page).toHaveURL(new RegExp(`/view/${manual}#page=1$`));
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-page', '1');
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await page.goBack();
	await expect(page).toHaveURL(new RegExp(`/device/${coffee}$`));
	await t2.getByRole('button', { name: /Done/ }).click();
	await expect(page.getByTestId('maintenance').getByRole('status')).toContainText(
		'“Descale” done.'
	);
	// Done "today" as the server counts it: next due three months later.
	const [saved] = (await (
		await page.request.get(`${server.url}/api/devices/${coffee}/tasks`)
	).json()) as { last_done: string; next_due: string }[];
	expect(saved.next_due).toBe(addMonths(saved.last_done, 3));
	await expect(t2).toHaveAttribute('data-due', saved.next_due);
	expect(Math.abs(Date.parse(saved.last_done) - Date.parse(day(0)))).toBeLessThanOrEqual(
		86_400_000
	);
	const log = page.getByTestId('device-log').getByTestId('log-entry');
	await expect(log).toHaveCount(1);
	await expect(log).toHaveAttribute('data-kind', 'maintenance');
	await expect(log).toContainText('Descale');
	await page.goto(server.url);
	await expect(page.getByTestId('due-soon')).toHaveCount(0);
});

test('an existing task can be edited; its page reference stays', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/device/${coffee}`);
	const box = page.getByTestId('maintenance');
	const task = box.getByTestId('task');
	await expect(task).toHaveCount(1);
	const due = await task.getAttribute('data-due');
	await task.getByRole('button', { name: 'Edit Descale' }).click();
	const form = task.getByTestId('task-form');
	await expect(form.getByLabel('Task')).toHaveValue('Descale');
	await expect(form.getByLabel('Every')).toHaveValue('3');
	await form.getByLabel('Task').fill('Descale the machine');
	await form.getByLabel('Every').fill('2');
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
	await form.getByRole('button', { name: 'Save task' }).click();
	await expect(box.getByTestId('task-form')).toHaveCount(0);
	await expect(box.getByRole('status')).toContainText('Saved “Descale the machine”.');
	await expect(task).toContainText('Descale the machine');
	await expect(task).toContainText('every 2 months');
	await expect(task).toHaveAttribute('data-due', due!);
	await expect(task.getByRole('link', { name: 'Open page 1 of the manual' })).toBeVisible();
	// Saved on the server, not just on screen.
	await page.reload();
	await expect(page.getByTestId('maintenance').getByTestId('task')).toContainText(
		'Descale the machine'
	);
});

test('Home: the due list shows an error with a retry when it cannot load', async ({ page }) => {
	await signIn(page);
	// Fault injection: the due list request fails once.
	let fail = true;
	await page.route('**/api/maintenance/due*', (route) =>
		fail
			? route.fulfill({
					status: 503,
					contentType: 'application/json',
					body: JSON.stringify({ error: 'unavailable', message: 'Service unavailable' })
				})
			: route.continue()
	);
	await page.goto(server.url);
	const due = page.getByTestId('due-soon');
	await expect(due.getByRole('heading', { name: 'Due soon' })).toBeVisible();
	await expect(due.getByRole('alert')).toBeVisible();
	fail = false;
	await due.getByRole('button', { name: 'Try again' }).click();
	// Nothing is due any more (done above): the section goes away.
	await expect(page.getByTestId('due-soon')).toHaveCount(0);
});

test('a category preset suggests tasks and parts; approving a part adds it', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage/devices/${dishwasher}`);
	await page.getByLabel('Category').fill('Dishwasher');
	await page.getByRole('button', { name: 'Save changes' }).click();
	await expect(page.getByRole('status').filter({ hasText: 'Saved.' })).toBeVisible();

	await page.goto(`${server.url}/device/${dishwasher}`);
	const box = page.getByTestId('maintenance');
	await expect(
		box.getByTestId('suggestion').filter({ hasText: 'Clean the filters' })
	).toBeVisible();
	await expect(box.getByTestId('preset-pins')).toContainText('Error codes');
	const salt = box.getByTestId('suggestion').filter({ hasText: 'Dishwasher salt' });
	await salt.getByRole('button', { name: /^Approve/ }).click();
	await expect(salt).toHaveCount(0);
	await expect(page.getByTestId('consumables').getByTestId('consumable')).toContainText(
		'Dishwasher salt'
	);
	await page.evaluate(() => window.scrollTo(0, 0));
	expect(await seriousViolations(page)).toEqual([]);
});

test('warranty chip on device cards: Home and the room list', async ({ page }) => {
	await signIn(page);
	await page.goto(server.url);
	const card = page.getByRole('link', { name: /Dishwasher/ }).filter({
		has: page.getByTestId('warranty-chip')
	});
	await expect(card.getByTestId('warranty-chip')).toHaveText(/Warranty ends in (19|20|21) days/);
	await expect(card.getByTestId('warranty-chip')).toHaveAttribute('data-state', 'expiring');
	// The "Warranties ending soon" list on Home links to the device.
	const ending = page.getByTestId('warranties-ending');
	await expect(ending.getByRole('heading', { name: 'Warranties ending soon' })).toBeVisible();
	await expect(ending.getByTestId('warranty-ending')).toHaveCount(1);
	await expect(ending.getByTestId('warranty-ending')).toContainText('Dishwasher');
	await expect(ending.getByTestId('warranty-ending')).toHaveAttribute(
		'href',
		new RegExp(`/device/${dishwasher}$`)
	);
	expect(await seriousViolations(page)).toEqual([]);

	await page.goto(`${server.url}/browse`);
	const chip = page.getByTestId('warranty-chip');
	await expect(chip).toHaveCount(1);
	await expect(chip).toHaveText(/Warranty ends in/);
	// The room view (sidebar "Rooms") shows it too.
	const kitchen = (
		(await (await page.request.get(`${server.url}/api/locations`)).json()) as {
			id: number;
			name: string;
		}[]
	).find((l) => l.name === 'Kitchen')!;
	await page.goto(`${server.url}/browse?location=${kitchen.id}`);
	await expect(page.getByTestId('warranty-chip')).toHaveText(/Warranty ends in/);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
});
