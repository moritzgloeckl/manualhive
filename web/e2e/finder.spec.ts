import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { seriousViolations } from './support/axe';
import { startBeagle, type Beagle } from './support/beagle';
import { fixturePdf } from './support/paths';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// The drawer purge. A photographed manual cover is read by OCR, the
// finder asks a (fake, local) Manual Beagle server, the official PDF is
// imported after the user confirms and lands in the Inbox with provenance.
let server: Server;
let beagle: Beagle;
let beagleUrl = '';
let searches: string[] = [];
const manual = textPdf(['Bosch SMV4HCX48E', 'Instruction manual', 'Dishwasher'], 'SMV4HCX48E');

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
	beagle = await startBeagle([
		{
			model: 'SMV4HCX48E',
			title: 'Bosch SMV4HCX48E instruction manual',
			file: '/files/smv4hcx48e.pdf',
			pdf: manual,
			pageUrl: 'https://www.bosch-home.example/support/smv4hcx48e'
		}
	]);
	beagleUrl = beagle.url;
	searches = beagle.searches;
});

test.afterAll(async () => {
	await server?.stop();
	await beagle?.close();
});

test('admin points the finder at a Manual Beagle server and switches it on', async ({ page }) => {
	await signIn(page);
	await page.goto(`${server.url}/manage`);
	await page.getByRole('link', { name: /Manual finder/ }).click();
	await expect(page.getByRole('heading', { name: 'Manual finder', level: 1 })).toBeVisible();
	await expect(page.getByTestId('finder-settings-off')).toBeVisible();
	await expect(page.getByTestId('finder-no-adapters')).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await page.getByLabel('Server address').fill(beagleUrl);
	await page.getByLabel('API key').fill('eprel-secret-key');
	await page.getByTestId('finder-settings-save').click();
	await expect(page.getByTestId('finder-settings-message')).toHaveText('Finder settings saved.');
	// The key is write-only: the field is cleared and only "saved" is shown.
	await expect(page.getByLabel('API key')).toHaveValue('');
	await expect(page.getByText('Saved (hidden). Type a new one to replace it.')).toBeVisible();
	const view = await (await page.request.get(`${server.url}/api/settings/finder`)).text();
	expect(view).not.toContain('eprel-secret-key');
	expect(JSON.parse(view)).toMatchObject({ manual_beagle_url: beagleUrl, eprel_key_set: true });
	// No EPREL in this test: remove the key again (EPREL is a real internet host).
	await page.getByLabel('Remove the saved key').check();
	await page.getByTestId('finder-settings-save').click();
	await expect(page.getByTestId('finder-settings-message')).toHaveText('Finder settings saved.');
	await expect(page.getByText('Saved (hidden). Type a new one to replace it.')).toHaveCount(0);

	// Switched off: the finder page says so and asks nothing.
	await page.goto(`${server.url}/find`);
	await page.getByTestId('finder-mode-model').click();
	await page.getByTestId('finder-brand').fill('Bosch');
	await page.getByTestId('finder-model').fill('SMV4HCX48E');
	await page.getByTestId('finder-search').click();
	await expect(page.getByTestId('finder-disabled')).toBeVisible();
	expect(searches).toEqual([]);

	const on = await page.request.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { features: { finder: true } }
	});
	expect(on.ok(), await on.text()).toBe(true);
});

test('drawer purge: cover photo → official PDF found → import → Inbox with provenance', async ({
	page
}) => {
	test.setTimeout(120_000);
	await signIn(page);
	await page.goto(`${server.url}/find?purge=1`);
	await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await page.getByTestId('finder-cover-input').setInputFiles({
		name: 'bosch-cover.jpg',
		mimeType: 'image/jpeg',
		buffer: readFileSync(fixturePdf('bosch-cover.jpg'))
	});
	await expect(page.getByTestId('finder-cover-note')).toContainText('SMV4HCX48E', {
		timeout: 60_000
	});
	await expect(page.getByTestId('finder-brand')).toHaveValue('Bosch');
	await expect(page.getByTestId('finder-model')).toHaveValue('SMV4HCX48E');
	await expect(page.getByTestId('finder-verdict')).toHaveAttribute('data-outcome', 'official', {
		timeout: 30_000
	});
	await expect(page.getByTestId('finder-verdict')).toHaveText(
		'An official PDF exists — import it and recycle the paper.'
	);
	const candidates = page.getByTestId('finder-candidate');
	await expect(candidates).toHaveCount(2);
	const candidate = candidates.first();
	await expect(candidate).toHaveAttribute('data-source', 'manual_beagle');
	await expect(candidate).toContainText('Bosch SMV4HCX48E instruction manual');
	await expect(candidate.getByTestId('finder-trust')).toHaveText('Official');
	// A link-only find is a page to open, never a download.
	const pageOnly = candidates.nth(1);
	await expect(pageOnly.getByTestId('finder-import')).toHaveCount(0);
	await expect(pageOnly.getByTestId('finder-open-page')).toHaveAttribute(
		'href',
		'https://www.bosch-home.example/support/smv4hcx48e'
	);
	await expect(pageOnly.getByTestId('finder-trust')).toHaveText('Third party');
	expect(searches).toHaveLength(1);
	expect(searches[0]).toContain('model=SMV4HCX48E');
	await expect(page.getByTestId('finder-scan-it')).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await candidate.getByTestId('finder-import').click();
	await expect(page.getByTestId('finder-imported')).toBeVisible({ timeout: 30_000 });

	const docs = (await (await page.request.get(`${server.url}/api/documents`)).json()) as
		{ items: Record<string, unknown>[] } | Record<string, unknown>[];
	const list = Array.isArray(docs) ? docs : docs.items;
	const doc = list.find((d) => d.found_by === 'manual_beagle');
	expect(doc, JSON.stringify(list)).toBeTruthy();
	expect(doc!.source_url).toBe(`${beagleUrl}/files/smv4hcx48e.pdf`);

	// The ledger tags every finder request.
	const ledger = await (await page.request.get(`${server.url}/api/outbound?feature=finder`)).text();
	expect(ledger).toContain('/api/find');

	await page.getByTestId('finder-imported').getByRole('link', { name: /Inbox/ }).click();
	const finder = page.getByTestId('inbox-finder');
	await expect(finder.first()).toBeVisible({ timeout: 30_000 });
	await expect(finder.first()).toContainText('Found by the manual finder (Manual Beagle)');
	await expect(finder.first()).toContainText(`${beagleUrl}/files/smv4hcx48e.pdf`);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
});

test('drawer purge: nothing found → scan it', async ({ page }) => {
	await signIn(page);
	// A prefilled code or model never searches by itself.
	const before = searches.length;
	await page.goto(`${server.url}/find?code=4006381333931&model=XY999`);
	await expect(page.getByTestId('finder-code')).toHaveValue('4006381333931');
	await expect(page.getByTestId('finder-search')).toBeVisible();
	await page.waitForLoadState('networkidle');
	await expect(page.getByTestId('finder-count')).toHaveCount(0);
	expect(searches.length).toBe(before);

	await page.goto(`${server.url}/find?purge=1&brand=Acme&model=XY123`);
	await page.getByTestId('finder-mode-model').click();
	await expect(page.getByTestId('finder-model')).toHaveValue('XY123');
	await page.getByTestId('finder-search').click();
	await expect(page.getByTestId('finder-count')).toHaveText('0 results');
	await expect(page.getByText('No download found')).toBeVisible();
	await expect(page.getByTestId('finder-verdict')).toHaveAttribute('data-outcome', 'none');
	await expect(page.getByTestId('finder-verdict')).toHaveText('No official PDF found — scan it.');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await page.getByTestId('finder-scan-it').click();
	await expect(page).toHaveURL(/\/scan$/);
});
