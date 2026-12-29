import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, openMenu, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Spaces, at 390 px and 1440 px against a fresh real server. An
// admin adds "Holiday flat", creates a person who is a member of only that
// space and adds a device there. That person sees only the flat's devices;
// the original household member does not see it until they are a member
// too, and then the space switcher shows. A single-space install shows no
// switcher at all.

test.describe.configure({ mode: 'serial' });

const FLAT_USER = { username: 'flatguest', password: 'holiday flat key 1' };
const HOME_USER = { username: 'homeuser', password: 'home sweet home 12' };

/** Signs `who` in with a fresh cookie and opens `path`. */
async function signInAs(page: Page, server: Server, who: typeof ADMIN, path = '/') {
	await page.context().clearCookies();
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: who
	});
	expect(res.ok(), await res.text()).toBe(true);
	await page.goto(`${server.url}${path}`);
}

/** The device names on Manage › Devices. */
async function deviceNames(page: Page, server: Server): Promise<string[]> {
	await page.goto(`${server.url}/manage/devices`);
	await expect(page.getByRole('heading', { name: 'Devices', level: 1 })).toBeVisible();
	await expect(page.getByRole('status').filter({ hasText: 'Loading' })).toHaveCount(0);
	return (await page.locator('main .row-title').allTextContents()).map((s) => s.trim()).sort();
}

async function switcherCount(page: Page): Promise<number> {
	await openMenu(page);
	return page.getByTestId('space-switcher').filter({ visible: true }).count();
}

test('an admin adds a holiday flat with its own member and device', async ({ page }) => {
	test.setTimeout(180_000);
	const server = await startServer();
	try {
		await setupAdmin(page.request, server.url);
		await signInAs(page, server, ADMIN);
		// One space: everything looks as before, no switcher.
		await expect(page.getByRole('heading', { level: 1 }).first()).toBeVisible();
		expect(await switcherCount(page)).toBe(0);
		const home = await page.request.post(`${server.url}/api/devices`, {
			headers: CSRF,
			data: { name: 'Dishwasher' }
		});
		expect(home.status(), await home.text()).toBe(201);
		const hu = await page.request.post(`${server.url}/api/users`, {
			headers: CSRF,
			data: { ...HOME_USER, role: 'editor' }
		});
		expect(hu.status(), await hu.text()).toBe(201);
		const homeUserId = ((await hu.json()) as { id: number }).id;

		// Manage › Spaces: add "Holiday flat".
		await page.goto(`${server.url}/manage`);
		await page.getByRole('link', { name: /^Spaces/ }).click();
		await expect(page.getByRole('heading', { name: 'Spaces', level: 1 })).toBeVisible();
		await page.getByLabel('Name', { exact: true }).fill('Holiday flat');
		await page.getByRole('button', { name: 'Add space' }).click();
		await expect(
			page.getByRole('status').filter({ hasText: 'Added “Holiday flat”.' })
		).toBeVisible();
		await expect(page.getByTestId('space')).toHaveCount(2);
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);
		// A space with a device in it cannot be deleted: the reason is shown.
		await page.getByRole('button', { name: 'Delete Home' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click();
		await expect(page.getByTestId('space-error')).toContainText('still holds 1 devices');

		// Manage › People: a person who is a member of the flat only.
		await page.goto(`${server.url}/manage/users`);
		await expect(page.getByRole('heading', { name: 'People and roles', level: 1 })).toBeVisible();
		await page.getByLabel('Username').fill(FLAT_USER.username);
		await page.getByLabel('Password', { exact: true }).fill(FLAT_USER.password);
		await page.getByRole('radio', { name: /^Editor/ }).check();
		const spaces = page.getByTestId('new-user-spaces');
		await spaces.getByLabel('Home').selectOption('');
		await spaces.getByLabel('Holiday flat').selectOption('editor');
		await page.getByRole('button', { name: 'Add person' }).click();
		await expect(page.getByRole('status').filter({ hasText: 'Added flatguest.' })).toBeVisible();
		await noHorizontalScroll(page);

		// The admin now has two spaces: the switcher shows. A device added
		// in the flat lands there.
		expect(await switcherCount(page)).toBe(1);
		await page.goto(`${server.url}/manage/devices/new`);
		await page.getByLabel('Space', { exact: true }).selectOption({ label: 'Holiday flat' });
		await page.getByLabel('Name', { exact: true }).fill('Flat boiler');
		await page.getByRole('button', { name: 'Add device' }).click();
		await expect(page.getByRole('heading', { name: 'Flat boiler', level: 1 })).toBeVisible();
		expect(await deviceNames(page, server)).toEqual(['Dishwasher', 'Flat boiler']);

		// The flat's member: only the flat's device, and no switcher.
		await signInAs(page, server, FLAT_USER);
		expect(await deviceNames(page, server)).toEqual(['Flat boiler']);
		expect(await switcherCount(page)).toBe(0);
		await noHorizontalScroll(page);

		// The original household member does not see it.
		await signInAs(page, server, HOME_USER);
		expect(await deviceNames(page, server)).toEqual(['Dishwasher']);
		expect(await switcherCount(page)).toBe(0);

		// Made a member of both (by the admin): the switcher shows and
		// narrows the lists to one space.
		await signInAs(page, server, ADMIN, '/manage/users');
		await page.getByRole('button', { name: `Spaces of ${HOME_USER.username}` }).click();
		const form = page.getByTestId('user-spaces');
		await form.getByLabel('Holiday flat').selectOption('reader');
		await form.getByRole('button', { name: 'Save' }).click();
		await expect(page.getByRole('status').filter({ hasText: 'Spaces saved.' })).toBeVisible();
		const m = await page.request.get(`${server.url}/api/users/${homeUserId}/spaces`);
		expect(((await m.json()) as { spaces: unknown[] }).spaces).toHaveLength(2);

		await signInAs(page, server, HOME_USER);
		expect(await deviceNames(page, server)).toEqual(['Dishwasher', 'Flat boiler']);
		expect(await switcherCount(page)).toBe(1);
		await page
			.getByTestId('space-switcher')
			.filter({ visible: true })
			.getByLabel('Show space')
			.selectOption({ label: 'Holiday flat' });
		expect(await deviceNames(page, server)).toEqual(['Flat boiler']);
		expect(await seriousViolations(page)).toEqual([]);
	} finally {
		await server.stop();
	}
});
