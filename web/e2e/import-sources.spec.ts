import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Manage → Import sources shows the watch folder and e-mail import
// with their status (last check, last problem, counts); a file dropped into
// the watch folder lands in the Inbox with where it came from; the IMAP
// password is write-only.
let server: Server;

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
});

test.afterAll(async () => {
	await server?.stop();
});

test('a file dropped into the watch folder is imported and the status shows it', async ({
	page
}, info) => {
	await signIn(page);
	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /Import sources/ }).click();
	await expect(page.getByRole('heading', { name: 'Import sources', level: 1 })).toBeVisible();
	const watch = page.getByTestId('source-watch');
	const drop = path.join(server.dataDir, 'inbox-drop');
	await expect(watch.getByTestId('watch-dir')).toHaveText(drop);
	await expect(watch.getByText('The default folder inside the data folder.')).toBeVisible();

	// Drop a manual into a device subfolder, then check until it is in.
	const name = `Oven ${info.project.name}.pdf`;
	mkdirSync(path.join(drop, 'Oven'), { recursive: true });
	writeFileSync(path.join(drop, 'Oven', name), textPdf([`Oven manual ${info.project.name}`]));
	const check = watch.getByRole('button', { name: 'Check now: watch folder' });
	await expect(async () => {
		await check.click();
		await expect(watch.getByTestId('source-counts-watch')).toContainText(/^[1-9]\d* imported/, {
			timeout: 2_000
		});
	}).toPass({ timeout: 30_000 });
	await expect(watch.getByTestId('source-status-watch')).toContainText('Working');
	await expect(watch.getByTestId('source-status-watch')).toContainText('Last checked');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The Inbox says where it came from.
	await page.goto(`${server.url}/inbox`);
	const item = page.getByTestId('inbox-item').filter({ hasText: name });
	await expect(item.getByTestId('inbox-origin')).toHaveText(`Watch folder: Oven/${name}`);
});

test('e-mail import: settings, write-only password and a reported problem', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage/import-sources`);
	const mail = page.getByTestId('source-email');
	await expect(mail.getByTestId('source-status-email')).toContainText('Switched off');
	const form = mail.getByTestId('email-form');

	// Client-side checks first.
	await form.getByLabel('Import from this mailbox').check();
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(form.getByLabel('Mail server (IMAP)')).toBeFocused();
	await expect(form.getByText('This is required.').first()).toBeVisible();

	// Nothing listens on port 9 of this machine: the check reports it.
	const password = 'Imap-Secret-For-E2E-77';
	await form.getByLabel('Mail server (IMAP)').fill('127.0.0.1');
	await form.locator('#mail-port').fill('9');
	await form.locator('#mail-username').fill('hive');
	await form.locator('#mail-password').fill(password);
	await form.getByLabel('Allowed senders').fill('me@example.com\nscans.example');
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(mail.getByTestId('source-message-email')).toHaveText('Settings saved.');
	await expect(form.getByLabel('Password')).toHaveValue('');
	await expect(form.getByText('A password is saved. Leave empty to keep it.')).toBeVisible();
	await expect(form.getByLabel('Allowed senders')).toHaveValue('me@example.com\n@scans.example');
	expect(await page.content()).not.toContain(password);

	await mail.getByRole('button', { name: 'Check now: mailbox' }).click();
	await expect(mail.getByTestId('source-message-email')).toContainText('cannot connect');
	await expect(mail.getByTestId('source-status-email')).toContainText('Problem');
	await expect(mail.getByTestId('source-status-email')).toContainText(
		'Last problem: cannot connect to 127.0.0.1:9'
	);
	expect(await page.content()).not.toContain(password);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The attempt is in the internet activity log.
	await page.getByRole('link', { name: 'See the internet activity log' }).click();
	const entry = page.getByTestId('ledger').locator('li').first();
	await expect(entry).toContainText('IMAP 127.0.0.1');
	await expect(entry).toContainText('imaps://127.0.0.1:9/INBOX');
});
