import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { seriousViolations } from './support/axe';
import { startBeagle, type Beagle } from './support/beagle';
import { fixturePdf } from './support/paths';
import { textPdf } from './support/pdf';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Nameplate photos → device drafts → accept, merge, discard.
// journey (a): the new devices then get their manuals from the finder
// (a fake, local Manual Beagle server), filed straight onto the device.
let server: Server;
let beagle: Beagle;
let dishwasher: number;
const mieleManual = textPdf(
	['Miele WWD320', 'Operating instructions', 'Washing machine'],
	'WWD320'
);

interface Attachment {
	kind: string;
	filename: string;
}

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

function photo(name: 'bosch-nameplate.jpg' | 'miele-nameplate.jpg' | 'siemens-nameplate.jpg') {
	return { name, mimeType: 'image/jpeg', buffer: readFileSync(fixturePdf(name)) };
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	server = await startServer();
	await setupAdmin(request, server.url);
	const res = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Kitchen dishwasher', brand: 'Bosch', model: 'SMV 4HCX48E' }
	});
	expect(res.ok(), await res.text()).toBe(true);
	dishwasher = ((await res.json()) as { id: number }).id;
	beagle = await startBeagle([
		{
			model: 'WWD320',
			title: 'Miele WWD320 operating instructions',
			file: '/files/wwd320.pdf',
			pdf: mieleManual
		}
	]);
});

test.afterAll(async () => {
	await server?.stop();
	await beagle?.close();
});

test('3 nameplate photos → 3 drafts → accept 2, merge 1 → devices with nameplate photos', async ({
	page
}) => {
	test.setTimeout(180_000);
	await signIn(page);
	await page.goto(`${server.url}/nameplates`);
	await expect(page.getByRole('heading', { name: 'Nameplate photos', level: 1 })).toBeVisible();
	await expect(page.getByText('No nameplate photos waiting')).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);

	const uploaded = page.waitForResponse(
		(r) => r.url().endsWith('/api/nameplates') && r.request().method() === 'POST'
	);
	await page
		.getByTestId('nameplate-file-input')
		.setInputFiles([
			photo('bosch-nameplate.jpg'),
			photo('miele-nameplate.jpg'),
			photo('siemens-nameplate.jpg')
		]);
	expect((await uploaded).status()).toBe(201);

	const drafts = page.getByTestId('nameplate-draft');
	await expect(drafts).toHaveCount(3);
	await expect(page.getByTestId('nameplate-count')).toHaveText('3 drafts');
	// OCR runs in the background; the list refreshes until every photo is read.
	await expect(page.locator('[data-testid="nameplate-draft"][data-status="ready"]')).toHaveCount(
		3,
		{ timeout: 120_000 }
	);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	const bosch = drafts.filter({ hasText: 'SMV4HCX48E' });
	const miele = drafts.filter({ hasText: 'WWD320' });
	const siemens = drafts.filter({ hasText: 'WM14N2G1' });
	await expect(bosch).toContainText('Bosch');
	await expect(bosch).toContainText('450123987');
	await expect(miele).toContainText('Miele');
	await expect(siemens).toContainText('Siemens');

	// The Bosch plate matches the existing dishwasher (normalised model).
	await expect(bosch).toContainText('Kitchen dishwasher');
	await bosch.getByTestId('nameplate-merge').click();
	await expect(page.getByTestId('nameplate-notice')).toContainText('Kitchen dishwasher');
	await expect(drafts).toHaveCount(2);

	await miele.getByTestId('nameplate-accept').click();
	await expect(page.getByTestId('nameplate-notice')).toContainText('Miele');
	await expect(drafts).toHaveCount(1);
	await siemens.getByTestId('nameplate-accept').click();
	await expect(page.getByTestId('nameplate-notice')).toContainText('Siemens');
	await expect(drafts).toHaveCount(0);
	await expect(page.getByText('No nameplate photos waiting')).toBeVisible();

	// The devices list has the two new devices next to the merged one.
	const devices = (await (await page.request.get(`${server.url}/api/devices`)).json()) as {
		id: number;
		name: string;
		model: string | null;
		serial: string | null;
	}[];
	expect(devices).toHaveLength(3);
	expect(devices.find((d) => d.id === dishwasher)?.serial).toBe('450123987');
	expect(devices.map((d) => d.model).sort()).toEqual(['SMV 4HCX48E', 'WM14N2G1/24', 'WWD320']);
	await page.goto(`${server.url}/manage/devices`);
	const main = page.locator('main');
	for (const d of devices) await expect(main).toContainText(d.name);
	for (const d of devices) {
		const res = await page.request.get(`${server.url}/api/devices/${d.id}/attachments`);
		const list = (await res.json()) as Attachment[];
		expect(list.map((a) => a.kind)).toEqual(['nameplate']);
	}

	// The device page shows the nameplate photo with the warranty papers.
	await page.goto(`${server.url}/device/${dishwasher}`);
	const papers = page.getByTestId('warranty-papers');
	await expect(papers.getByTestId('attachments-nameplate')).toContainText('bosch-nameplate');
	expect(await seriousViolations(page)).toEqual([]);
});

test('a nameplate device → Find a manual → the finder suggests it → imported onto the device', async ({
	page
}) => {
	test.setTimeout(120_000);
	await signIn(page);
	// The admin has pointed the finder at the household's Manual Beagle
	// server and switched it on (finder.spec.ts drives those screens).
	const settings = await page.request.put(`${server.url}/api/settings/finder`, {
		headers: CSRF,
		data: { manual_beagle_url: beagle.url }
	});
	expect(settings.ok(), await settings.text()).toBe(true);
	const on = await page.request.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { features: { finder: true } }
	});
	expect(on.ok(), await on.text()).toBe(true);

	const devices = (await (await page.request.get(`${server.url}/api/devices`)).json()) as {
		id: number;
		name: string;
		model: string | null;
	}[];
	const miele = devices.find((d) => d.model === 'WWD320')!;
	expect(miele, JSON.stringify(devices)).toBeTruthy();

	// The new device has no manual yet: its page offers the finder.
	await page.goto(`${server.url}/device/${miele.id}`);
	await expect(page.getByRole('heading', { name: miele.name, level: 1 })).toBeVisible();
	await expect(page.getByTestId('device-empty')).toBeVisible();
	await page.getByTestId('device-find').click();
	await expect(page).toHaveURL(`${server.url}/find?device=${miele.id}`);
	await expect(page.getByTestId('finder-device')).toHaveText(`Will be added to ${miele.name}.`);
	// Brand and model come from the nameplate; nothing is asked before Find.
	await expect(page.getByTestId('finder-brand')).toHaveValue('Miele');
	await expect(page.getByTestId('finder-model')).toHaveValue('WWD320');
	expect(beagle.searches).toEqual([]);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await page.getByTestId('finder-search').click();
	const candidate = page.getByTestId('finder-candidate');
	await expect(candidate).toHaveCount(1);
	await expect(candidate).toHaveAttribute('data-source', 'manual_beagle');
	await expect(candidate).toContainText('Miele WWD320 operating instructions');
	expect(beagle.searches).toEqual(['model=WWD320&brand=Miele']);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await candidate.getByTestId('finder-import').click();
	const imported = page.getByTestId('finder-imported');
	await expect(imported).toContainText(`was added to ${miele.name}.`, { timeout: 30_000 });

	// Filed on the device (not left in the Inbox), with its provenance.
	await imported.getByRole('link', { name: 'Open the device' }).click();
	await expect(page).toHaveURL(`${server.url}/device/${miele.id}`);
	await expect(page.getByTestId('device-empty')).toHaveCount(0);
	const docs = (await (await page.request.get(`${server.url}/api/documents`)).json()) as {
		id: number;
		found_by: string | null;
		source_url: string | null;
	}[];
	const doc = docs.find((d) => d.found_by === 'manual_beagle');
	expect(doc, JSON.stringify(docs)).toBeTruthy();
	expect(doc!.source_url).toBe(`${beagle.url}/files/wwd320.pdf`);
	const detail = (await (
		await page.request.get(`${server.url}/api/devices/${miele.id}`)
	).json()) as { documents: { id: number }[] };
	expect(detail.documents.map((d) => d.id)).toEqual([doc!.id]);
	await expect(page.locator(`main a[href*="view/${doc!.id}"]`).first()).toBeVisible();
	const inbox = (await (await page.request.get(`${server.url}/api/inbox`)).json()) as {
		total: number;
	};
	expect(inbox.total).toBe(0);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
});
