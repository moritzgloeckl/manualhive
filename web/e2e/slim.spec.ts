import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { fixturePdf } from './support/paths';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Slim edition of a device — real server, real PDFium page import.
// The kettle manual has English pages 1–2 and German pages 3–4; with only
// English chosen the slim edition holds the pinned German page 4 first,
// then pages 1–2, behind the cover and page map.

let server: Server;
let device: number;

const READER = { username: 'slimreader', password: 'reader-password-1' };
const BUSY_READER = { username: 'slimbusy', password: 'reader-password-2' };

test.beforeAll(async ({ playwright }) => {
	test.setTimeout(180_000);
	server = await startServer();
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const langs = await request.put(`${server.url}/api/settings/languages`, {
		headers: CSRF,
		data: { languages: ['en', 'de'] }
	});
	expect(langs.status(), await langs.text()).toBe(200);
	const up = await request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: {
				name: 'kettle-manual.pdf',
				mimeType: 'application/pdf',
				buffer: readFileSync(fixturePdf('kettle-manual.pdf'))
			}
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const kettle = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await expect
		.poll(
			async () =>
				(
					(await (await request.get(`${server.url}/api/documents/${kettle}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	const typed = await request.put(`${server.url}/api/documents/${kettle}`, {
		headers: CSRF,
		data: { doc_type: 'manual' }
	});
	expect(typed.status(), await typed.text()).toBe(200);
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Kettle', brand: 'Severin', model: 'WK200' }
	});
	expect(dev.status()).toBe(201);
	device = ((await dev.json()) as { id: number }).id;
	const link = await request.put(`${server.url}/api/devices/${device}/documents/${kettle}`, {
		headers: CSRF
	});
	expect(link.ok(), await link.text()).toBe(true);
	const pin = await request.post(`${server.url}/api/devices/${device}/pins`, {
		headers: CSRF,
		data: { document_id: kettle, page_no: 4, title: 'Entkalken' }
	});
	expect(pin.ok(), await pin.text()).toBe(true);
	for (const r of [READER, BUSY_READER]) {
		const user = await request.post(`${server.url}/api/users`, {
			headers: CSRF,
			data: { ...r, role: 'reader' }
		});
		expect(user.status(), await user.text()).toBe(201);
	}
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
});

for (const who of [
	{ label: 'the admin', creds: ADMIN },
	{ label: 'a reader', creds: READER }
]) {
	test(`${who.label} makes and downloads a slim edition`, async ({ page }) => {
		test.setTimeout(90_000);
		const res = await page.request.post(`${server.url}/api/auth/login`, {
			headers: CSRF,
			data: who.creds
		});
		expect(res.status()).toBe(200);
		await page.goto(`${server.url}/device/${device}`);
		const card = page.getByTestId('slim-card');
		await expect(card.getByRole('heading', { name: 'Slim edition' })).toBeVisible();
		const open = card.getByTestId('slim-open');
		await expect(open).toHaveAttribute('aria-expanded', 'false');
		await open.click();
		await expect(open).toHaveAttribute('aria-expanded', 'true');
		const english = card.getByRole('checkbox', { name: 'English' });
		const german = card.getByRole('checkbox', { name: 'German' });
		await expect(english).toBeChecked();
		await expect(german).toBeChecked();
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		// No language chosen: an inline error, nothing started.
		await english.uncheck();
		await german.uncheck();
		await card.getByTestId('slim-make').click();
		await expect(card.getByRole('alert')).toContainText('language');
		await expect(english).toBeFocused();

		await english.check();
		await card.getByTestId('slim-safety').check();
		await card.getByTestId('slim-make').click();
		const download = card.getByTestId('slim-download');
		await expect(download).toBeVisible({ timeout: 60_000 });
		await expect(card.getByTestId('slim-job')).toContainText('Slim edition - Kettle');
		await expect(card.getByTestId('slim-summary')).toBeVisible();
		await noHorizontalScroll(page);
		expect(await seriousViolations(page)).toEqual([]);

		const [file] = await Promise.all([page.waitForEvent('download'), download.click()]);
		expect(file.suggestedFilename()).toMatch(/^Slim edition - Kettle - .*\.pdf$/);
		const href = await download.getAttribute('href');
		const pdf = await page.request.get(`${server.url}${href}`);
		expect(pdf.status()).toBe(200);
		expect(pdf.headers()['content-type']).toBe('application/pdf');
		expect((await pdf.body()).subarray(0, 5).toString()).toBe('%PDF-');
		// The page map as data: the pinned German page first, then English only.
		const job = (await (
			await page.request.get(`${server.url}${href!.replace(/\/file$/, '')}`)
		).json()) as {
			result: { pages: { page_no: number; pinned: boolean }[]; languages: string[] };
		};
		expect(job.result.languages).toEqual(['en']);
		expect(job.result.pages[0]).toMatchObject({ page_no: 4, pinned: true });
		for (const p of job.result.pages.slice(1)) {
			expect(p.pinned).toBe(false);
			expect([1, 2]).toContain(p.page_no);
		}
	});
}

// The print slot is shared; a reader may start 6 slim editions an hour,
// then the card says so instead of starting another.
test('a reader over the hourly limit is told to try later', async ({ page }) => {
	test.setTimeout(120_000);
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: BUSY_READER
	});
	expect(res.status()).toBe(200);
	for (let i = 0; i < 6; i++) {
		const started = await page.request.post(`${server.url}/api/devices/${device}/slim`, {
			headers: CSRF,
			data: {}
		});
		expect(started.status(), await started.text()).toBe(202);
		const id = ((await started.json()) as { id: string }).id;
		await expect
			.poll(
				async () =>
					(
						(await (await page.request.get(`${server.url}/api/slim/${id}`)).json()) as {
							state: string;
						}
					).state,
				{ timeout: 60_000 }
			)
			.toBe('done');
	}
	await page.goto(`${server.url}/device/${device}`);
	const card = page.getByTestId('slim-card');
	await card.getByTestId('slim-open').click();
	await card.getByTestId('slim-make').click();
	await expect(card.getByRole('alert')).toContainText('6 slim editions in the last hour');
	await expect(card.getByTestId('slim-download')).toHaveCount(0);
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
});

/**
 * A one-page English PDF padded past the 32 MiB source cap with a stream no
 * page uses (random bytes, so nothing compresses it): cheap to process, but
 * its stored file is over the cap, so the slim edition leaves it out.
 */
function oversizedPdf(): Buffer {
	const text =
		'Open the door and put the laundry loosely into the drum before you start the program.';
	const content = `BT /F1 12 Tf 72 760 Td (Big scanned manual) Tj 0 -16 Td (${text}) Tj ET`;
	const padding = 33 * 1024 * 1024;
	const objects: Buffer[] = [
		Buffer.from('<< /Type /Catalog /Pages 2 0 R >>'),
		Buffer.from('<< /Type /Pages /Kids [3 0 R] /Count 1 >>'),
		Buffer.from(
			'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R ' +
				'/Resources << /Font << /F1 5 0 R >> >> >>'
		),
		Buffer.from(`<< /Length ${content.length} >>\nstream\n${content}\nendstream`),
		Buffer.from('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'),
		Buffer.concat([
			Buffer.from(`<< /Length ${padding} >>\nstream\n`),
			randomBytes(padding),
			Buffer.from('\nendstream')
		])
	];
	const parts: Buffer[] = [Buffer.from('%PDF-1.7\n')];
	const offsets: number[] = [];
	let at = parts[0].length;
	objects.forEach((body, i) => {
		const obj = Buffer.concat([Buffer.from(`${i + 1} 0 obj\n`), body, Buffer.from('\nendobj\n')]);
		offsets.push(at);
		parts.push(obj);
		at += obj.length;
	});
	const xref =
		`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n` +
		offsets.map((o) => `${String(o).padStart(10, '0')} 00000 n \n`).join('') +
		`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${at}\n%%EOF\n`;
	parts.push(Buffer.from(xref));
	return Buffer.concat(parts);
}

// A document over the per-job source cap is left out and the card says
// so, with its size and its pinned page.
test('a document over the source cap is listed as too large on the card', async ({ page }) => {
	test.setTimeout(180_000);
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.status()).toBe(200);
	const up = await page.request.post(`${server.url}/api/documents`, {
		headers: CSRF,
		multipart: {
			file: { name: 'big-scan.pdf', mimeType: 'application/pdf', buffer: oversizedPdf() }
		}
	});
	expect(up.status(), await up.text()).toBe(201);
	const big = ((await up.json()) as { documents: { id: number }[] }).documents[0].id;
	await expect
		.poll(
			async () =>
				(
					(await (await page.request.get(`${server.url}/api/documents/${big}/status`)).json()) as {
						status: string;
					}
				).status,
			{ timeout: 120_000 }
		)
		.toBe('ready');
	const typed = await page.request.put(`${server.url}/api/documents/${big}`, {
		headers: CSRF,
		data: { doc_type: 'manual', title: 'Big scanned manual' }
	});
	expect(typed.status(), await typed.text()).toBe(200);
	const dev = await page.request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Old dryer' }
	});
	expect(dev.status()).toBe(201);
	const dryer = ((await dev.json()) as { id: number }).id;
	const link = await page.request.put(`${server.url}/api/devices/${dryer}/documents/${big}`, {
		headers: CSRF
	});
	expect(link.ok(), await link.text()).toBe(true);
	const pin = await page.request.post(`${server.url}/api/devices/${dryer}/pins`, {
		headers: CSRF,
		data: { document_id: big, page_no: 1, title: 'Lint filter' }
	});
	expect(pin.ok(), await pin.text()).toBe(true);

	await page.goto(`${server.url}/device/${dryer}`);
	const card = page.getByTestId('slim-card');
	await card.getByTestId('slim-open').click();
	await card.getByTestId('slim-make').click();
	await expect(card.getByTestId('slim-download')).toBeVisible({ timeout: 60_000 });
	const summary = card.getByTestId('slim-summary');
	await expect(summary).toContainText(
		/Big scanned manual: too large for a slim edition \(3\d(\.\d)? MB; at most 32 MB of manuals go into one\)/
	);
	await expect(summary).toContainText('1 of its pinned pages is left out with it');
	await noHorizontalScroll(page);
	expect(await seriousViolations(page)).toEqual([]);
});
