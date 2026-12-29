import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { textPdf } from './support/pdf';
import { ADMIN, navigate, noHorizontalScroll, openMenu, setupAdmin, signOut } from './support/seed';
import { startServer, type Server } from './support/server';

// Drop 2 PDFs → both appear in the Inbox with suggestions →
// accept one → the device page lists the document; an invalid URL in URL
// import shows an inline error; the admin creates a reader; signed in as the
// reader, management screens are not reachable (403 message).
let server: Server;

const FILES = [
	{
		name: 'Miele_G7100SC_Gebrauchsanweisung.pdf',
		buffer: textPdf(['Miele G 7100 SC', 'Gebrauchsanweisung Geschirrspüler', 'Descale monthly.'])
	},
	{
		name: 'Bosch_WAN28K40_washing_machine_manual.pdf',
		buffer: textPdf(['Bosch WAN28K40', 'Washing machine', 'Instruction manual'])
	}
].map((f) => ({ ...f, mimeType: 'application/pdf' }));

async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`), fullPage: true });
}

/** Drops files on the import screen the way a browser does (DataTransfer with Files). */
async function dropFiles(page: Page, files: typeof FILES) {
	const payload = files.map((f) => ({
		name: f.name,
		type: f.mimeType,
		data: f.buffer.toString('base64')
	}));
	const dataTransfer = await page.evaluateHandle((list) => {
		const dt = new DataTransfer();
		for (const f of list) {
			const bytes = Uint8Array.from(atob(f.data), (c) => c.charCodeAt(0));
			dt.items.add(new File([bytes], f.name, { type: f.type }));
		}
		return dt;
	}, payload);
	const zone = page.getByTestId('dropzone');
	await zone.dispatchEvent('dragenter', { dataTransfer });
	await zone.dispatchEvent('dragover', { dataTransfer });
	await expect(page.getByTestId('dropzone')).toHaveClass(/active/);
	await zone.dispatchEvent('drop', { dataTransfer });
}

test.beforeAll(async () => {
	server = await startServer();
});

test.afterAll(async () => {
	await server?.stop();
});

test('import → inbox → accept; URL check; reader cannot manage', async ({ page, isMobile }) => {
	await page.goto(server.url + '/');
	await setupAdmin(page.request, server.url);
	await page.goto(server.url + '/');
	await expect(page.getByRole('heading', { name: 'No manuals yet' })).toBeVisible();
	await page.getByRole('link', { name: 'Import manuals' }).click();
	await expect(page.getByRole('heading', { name: 'Import manuals', level: 1 })).toBeVisible();
	await noHorizontalScroll(page);

	// Phones have no drag and drop: they use the file picker.
	if (isMobile) {
		await page.getByTestId('file-input').setInputFiles(FILES);
	} else {
		await dropFiles(page, FILES);
	}
	const uploads = page.getByTestId('upload');
	await expect(uploads).toHaveCount(2);
	for (const f of FILES) {
		const item = uploads.filter({ hasText: f.name });
		await expect(item).toHaveAttribute('data-state', 'done', { timeout: 60_000 });
		await expect(item.getByTestId('upload-status')).toHaveText('Ready: 1 page');
	}
	await expect(page.getByText('2 documents are waiting in the Inbox.')).toBeVisible();
	await shot(page, 'import-done');

	// Inbox: both documents with suggestions.
	await page.getByRole('link', { name: 'Sort them in the Inbox' }).click();
	await expect(page.getByRole('heading', { name: 'Inbox', level: 1 })).toBeVisible();
	await expect(page.getByTestId('inbox-total')).toHaveText('2 documents');
	const miele = page.getByTestId('inbox-item').filter({ hasText: FILES[0].name });
	const bosch = page.getByTestId('inbox-item').filter({ hasText: FILES[1].name });
	await expect(miele.getByTestId('suggestion')).toContainText(['Miele', 'G7100SC']);
	await expect(bosch.getByTestId('suggestion')).toContainText(['Bosch', 'WAN28K40']);
	await noHorizontalScroll(page);
	await shot(page, 'inbox');

	// One tap: create the device and add the document.
	await miele.getByRole('button', { name: 'Create device and add' }).click();
	const done = page.getByTestId('inbox-done');
	// Filed under the suggested title, not the file name.
	await expect(done).toContainText(/Added “Miele G7100SC[^”]*” to/);
	await expect(page.getByTestId('inbox-item')).toHaveCount(1);
	await expect(page.getByTestId('inbox-total')).toHaveText('1 document');
	await done.getByRole('link').click();
	await expect(page.getByRole('heading', { level: 1 })).toHaveText(/Miele/);
	await expect(
		page.getByTestId('device-doc').getByRole('link', { name: /^Miele G7100SC/ })
	).toBeVisible();

	// URL import: an address that is not a URL is caught inline.
	await navigate(page, 'Import');
	const urlField = page.getByLabel('Link to the PDF');
	await urlField.fill('manual dishwasher');
	await page.getByRole('button', { name: 'Import', exact: true }).click();
	await expect(page.locator('#url-error')).toHaveText(
		'This is not a web address. It should start with https:// or http://.'
	);
	await expect(urlField).toHaveAttribute('aria-invalid', 'true');
	await expect(urlField).toBeFocused();
	// The server's refusal (a private address) is shown on the field too.
	await urlField.fill('http://127.0.0.1/manual.pdf');
	await expect(page.locator('#url-error')).toHaveCount(0);
	await page.getByRole('button', { name: 'Import', exact: true }).click();
	await expect(page.locator('#url-error')).toContainText(/private|local|address/i);
	await shot(page, 'import-url-error');

	// The admin adds a reader.
	await navigate(page, 'Manage');
	await page.getByRole('link', { name: /People and roles/ }).click();
	await expect(page.getByRole('heading', { name: 'People and roles', level: 1 })).toBeVisible();
	const form = page.getByTestId('add-user');
	await form.getByRole('button', { name: 'Add person' }).click();
	await expect(page.locator('#user-name-error')).toHaveText('Please enter a username.');
	await form.getByLabel('Username').fill('kid');
	await form.getByLabel('Name', { exact: true }).fill('Kid');
	await form.getByLabel('Password').fill('short');
	await form.getByRole('button', { name: 'Add person' }).click();
	await expect(page.locator('#user-password-error')).toHaveText(
		'The password needs at least 8 characters.'
	);
	await form.getByLabel('Password').fill('reader-password');
	await expect(form.getByRole('radio', { name: /Reader/ })).toBeChecked();
	await form.getByRole('button', { name: 'Add person' }).click();
	await expect(page.getByRole('status')).toHaveText('Added Kid.');
	await expect(page.getByTestId('user').filter({ hasText: 'Kid' })).toBeVisible();
	await noHorizontalScroll(page);
	await shot(page, 'users');

	// Signed in as the reader: no management in the menu, and no way in.
	await signOut(page);
	await expect(page).toHaveURL(/\/login$/);
	await page.getByLabel('Username').fill('kid');
	await page.getByLabel('Password').fill('reader-password');
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
	await openMenu(page);
	const nav = page.getByRole('navigation', { name: 'Main' });
	await expect(nav.getByRole('link', { name: 'Browse' })).toBeVisible();
	await expect(nav.getByRole('link', { name: 'Account' })).toBeVisible();
	for (const name of ['Import', 'Inbox', 'Manage']) {
		await expect(nav.getByRole('link', { name })).toHaveCount(0);
	}
	for (const route of ['/import', '/inbox', '/manage', '/manage/users', '/manage/devices/new']) {
		await page.goto(server.url + route);
		await expect(
			page.getByRole('heading', { name: 'Not available for your account' }),
			route
		).toBeVisible();
	}
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'reader-403');
	// The reader can still change their own password.
	await page.goto(server.url + '/account');
	await expect(page.getByRole('heading', { name: 'Your account', level: 1 })).toBeVisible();
});

test('the admin password can be changed from the account screen', async ({ page }) => {
	// Normally the install from the first test; a fresh one after a failure.
	const st = (await (await page.request.get(`${server.url}/api/setup`)).json()) as {
		needs_setup: boolean;
	};
	if (st.needs_setup) {
		await setupAdmin(page.request, server.url);
	} else {
		await page.goto(server.url + '/login');
		await page.getByLabel('Username').fill(ADMIN.username);
		await page.getByLabel('Password').fill(ADMIN.password);
		await page.getByRole('button', { name: 'Sign in' }).click();
		await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
	}
	await page.goto(server.url + '/account');
	await page.getByLabel('Current password').fill('not my password');
	await page.getByLabel('New password', { exact: true }).fill('another password');
	await page.getByLabel('Repeat new password').fill('another password');
	await page.getByRole('button', { name: 'Change password' }).click();
	await expect(page.locator('#pw-current-error')).toHaveText('The current password is wrong.');
	await page.getByLabel('Current password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Change password' }).click();
	await expect(page.getByRole('status')).toContainText('Password changed');
	// Change it back so the shared admin password stays valid.
	await page.getByLabel('Current password').fill('another password');
	await page.getByLabel('New password', { exact: true }).fill(ADMIN.password);
	await page.getByLabel('Repeat new password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Change password' }).click();
	await expect(page.getByRole('status')).toContainText('Password changed');
});

test('retry resumes status polling; leaving with unsent files asks first', async ({ page }) => {
	const st = (await (await page.request.get(`${server.url}/api/setup`)).json()) as {
		needs_setup: boolean;
	};
	if (st.needs_setup) await setupAdmin(page.request, server.url);
	await page.goto(server.url + '/login');
	if (page.url().endsWith('/login')) {
		await page.getByLabel('Username').fill(ADMIN.username);
		await page.getByLabel('Password').fill(ADMIN.password);
		await page.getByRole('button', { name: 'Sign in' }).click();
		await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
	}
	await page.goto(server.url + '/import');

	// The upload succeeds but following its processing fails once.
	let failStatus = true;
	await page.route('**/api/documents/*/status', (route) =>
		failStatus ? route.abort() : route.continue()
	);
	await page.getByTestId('file-input').setInputFiles([
		{
			name: 'Miele_G7100_retry.pdf',
			mimeType: 'application/pdf',
			buffer: textPdf(['Miele G7100', 'Retry check'])
		}
	]);
	const item = page.getByTestId('upload').filter({ hasText: 'Miele_G7100_retry' });
	await expect(item).toHaveAttribute('data-state', 'error');
	failStatus = false;
	await item.getByRole('button', { name: 'Retry' }).click();
	await expect(item).toHaveAttribute('data-state', /processing|done/);
	await expect(item).toHaveAttribute('data-state', 'done');
	await expect(item.getByTestId('upload-status')).not.toContainText('Already');

	// An upload still running when the user navigates away.
	let release: () => void = () => {};
	const held = new Promise<void>((r) => (release = r));
	await page.route('**/api/documents', async (route) => {
		if (route.request().method() === 'POST') await held;
		await route.continue();
	});
	await page.getByTestId('file-input').setInputFiles([
		{
			name: 'Miele_G7100_slow.pdf',
			mimeType: 'application/pdf',
			buffer: textPdf(['Miele G7100', 'Slow upload'])
		}
	]);
	const slow = page.getByTestId('upload').filter({ hasText: 'Miele_G7100_slow' });
	await expect(slow).toHaveAttribute('data-state', 'uploading');
	// The navigation is held back, so the phone menu stays open.
	await openMenu(page);
	await page
		.getByRole('navigation', { name: 'Main' })
		.getByRole('link', { name: 'Manage', exact: true })
		.click();
	const dialog = page.getByRole('dialog', { name: 'Are you sure?' });
	await expect(dialog).toContainText('not uploaded yet');
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(page.getByRole('heading', { name: 'Import manuals', level: 1 })).toBeVisible();
	release();
	await expect(slow).toHaveAttribute('data-state', /processing|done/);
	// Nothing pending any more: navigation is not interrupted.
	await navigate(page, 'Manage');
	await expect(page.getByRole('heading', { name: 'Manage', level: 1 })).toBeVisible();
});
