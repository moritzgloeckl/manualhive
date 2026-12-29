import { expect, test } from '@playwright/test';
import {
	ADMIN,
	addFixtureLibrary,
	DEVICE_LABEL,
	noHorizontalScroll,
	signOut
} from './support/seed';
import { startServer, type Server } from './support/server';
import { seriousViolations } from './support/axe';

// journey 1 (UI part): first-run wizard → sign in → search
// "descale" → the result names the device and page → the viewer route opens.
let server: Server;

test.beforeAll(async () => {
	server = await startServer();
});

test.afterAll(async () => {
	await server?.stop();
});

test('setup wizard → login → search "descale" → viewer', async ({ page }) => {
	await page.goto(server.url + '/');

	// Fresh install: every route leads to the setup wizard.
	await expect(page).toHaveURL(/\/setup$/);
	await expect(page.getByRole('heading', { name: 'Welcome to Manual Hive' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);

	// Step 1: validation errors are shown inline.
	await page.getByRole('button', { name: 'Next' }).click();
	await expect(page.getByText('Please enter a username.')).toBeVisible();
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password', { exact: true }).fill(ADMIN.password);
	await page.getByLabel('Repeat password').fill('something else');
	await page.getByRole('button', { name: 'Next' }).click();
	await expect(page.getByText('The passwords do not match.')).toBeVisible();
	await page.getByLabel('Repeat password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Next' }).click();

	// Step 2: languages (English preselected), add German.
	await expect(page.getByRole('heading', { name: /Which languages/ })).toBeVisible();
	await expect(page.getByRole('checkbox', { name: 'English' })).toBeChecked();
	await page.getByRole('checkbox', { name: 'German' }).check();
	await page.getByRole('button', { name: 'Finish setup' }).click();

	// Signed in on an empty home screen.
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'No manuals yet' })).toBeVisible();

	// Add the fixture manual with the admin's browser session (import UI is M11).
	const base = server.url;
	const { docId } = await addFixtureLibrary(page.request, base);

	// Sign out, then sign in through the login screen.
	await signOut(page);
	await expect(page).toHaveURL(/\/login$/);
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill('wrong password');
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('alert')).toHaveText('Wrong username or password.');
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in' }).click();

	const box = page.getByRole('searchbox', { name: 'Search all manuals' });
	await expect(box).toBeVisible();
	await expect(page.getByRole('link', { name: 'View all devices' })).toBeVisible();
	await noHorizontalScroll(page);

	// Search as you type.
	await box.pressSequentially('descale', { delay: 40 });
	const hit = page.locator('a.hit').first();
	await expect(hit).toBeVisible();
	await expect(hit).toContainText(DEVICE_LABEL);
	await expect(hit).toContainText('p.2');
	await expect(hit.locator('mark')).toHaveText(/^descale$/i);
	await expect(page).toHaveURL(/[?&]q=descale/);
	await noHorizontalScroll(page);

	// Keyboard: ArrowDown moves from the box to the first result.
	await box.press('ArrowDown');
	await expect(hit).toBeFocused();

	await hit.click();
	await expect(page).toHaveURL(new RegExp(`/view/${docId}#page=2&search=descale$`));
	const viewer = page.getByTestId('viewer');
	await expect(viewer.getByRole('heading', { name: 'Dishwasher – Document' })).toBeVisible();
	await expect(viewer).toContainText('Page 2');
	await expect(viewer).toContainText('Search: descale');
	await expect(page.getByTestId('pdf-page')).toHaveAttribute('data-rendered', 'true');
	await expect(page.getByTestId('highlight').first()).toHaveAttribute('data-word', /^Descale$/i);

	// Back returns to the results for the same query.
	await page.goBack();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toHaveValue('descale');
	await expect(page.locator('a.hit').first()).toContainText('p.2');
});
