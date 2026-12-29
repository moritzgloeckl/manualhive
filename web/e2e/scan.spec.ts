import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Open Scan, feed two photos through the file input (no
// camera permission), adjust a corner by drag and with the arrow keys,
// upload → one document with 2 pages in the Inbox, OCR'd.
let server: Server;

test.beforeAll(async () => {
	server = await startServer();
});

test.afterAll(async () => {
	await server?.stop();
});

const PAGES = [
	[
		'Miele G 7100 SC',
		'Dishwasher operating manual',
		'Error F24: the drain is blocked.',
		'Clean the filter every month.'
	],
	[
		'Page two',
		'Descaling the water softener',
		'Use coarse dishwasher salt only.',
		'Refill when the light is on.'
	]
];

async function shot(page: Page, name: string) {
	const dir = process.env.MANUALHIVE_E2E_SCREENSHOTS;
	if (!dir) return;
	mkdirSync(dir, { recursive: true });
	const width = page.viewportSize()?.width ?? 0;
	await page.screenshot({ path: path.join(dir, `${name}-${width}.png`), fullPage: true });
}

/**
 * A phone photo of a printed page, drawn in the browser: a white sheet with
 * text, rotated a little, on a dark wooden-looking table with uneven light.
 */
async function photo(page: Page, lines: string[], angle: number): Promise<Buffer> {
	const b64 = await page.evaluate(
		({ lines, angle }) => {
			const c = document.createElement('canvas');
			c.width = 1600;
			c.height = 1200;
			const ctx = c.getContext('2d')!;
			const bg = ctx.createLinearGradient(0, 0, 1600, 1200);
			bg.addColorStop(0, '#4a3b2c');
			bg.addColorStop(1, '#2a2119');
			ctx.fillStyle = bg;
			ctx.fillRect(0, 0, 1600, 1200);
			ctx.translate(800, 600);
			ctx.rotate((angle * Math.PI) / 180);
			const paper = ctx.createLinearGradient(-420, 0, 420, 0);
			paper.addColorStop(0, '#f4f1ea');
			paper.addColorStop(1, '#d9d5cc');
			ctx.fillStyle = paper;
			ctx.fillRect(-420, -540, 840, 1080);
			ctx.fillStyle = '#1b1b1b';
			ctx.font = 'bold 46px sans-serif';
			ctx.fillText(lines[0], -350, -420);
			ctx.font = '38px sans-serif';
			lines.slice(1).forEach((l, i) => ctx.fillText(l, -350, -300 + i * 90));
			return c.toDataURL('image/jpeg', 0.92).split(',')[1];
		},
		{ lines, angle }
	);
	return Buffer.from(b64, 'base64');
}

/** Marker of the camera metadata added to the first photo (must not reach the PDF). */
const GPS_MARKER = 'GPS 52.5200N 13.4050E Phone-XYZ';

/** Adds an EXIF block with a (fake) GPS position after the JPEG's SOI marker. */
function withGps(jpeg: Buffer): Buffer {
	const tiff = Buffer.alloc(26);
	tiff.write('II', 0, 'latin1');
	tiff.writeUInt16LE(42, 2);
	tiff.writeUInt32LE(8, 4);
	tiff.writeUInt16LE(1, 8);
	tiff.writeUInt16LE(0x8825, 10); // GPS IFD pointer
	tiff.writeUInt16LE(4, 12);
	tiff.writeUInt32LE(1, 14);
	tiff.writeUInt32LE(26, 18);
	const body = Buffer.concat([Buffer.from('Exif\0\0', 'latin1'), tiff, Buffer.from(GPS_MARKER)]);
	const head = Buffer.from([0xff, 0xe1, (body.length + 2) >> 8, (body.length + 2) & 0xff]);
	return Buffer.concat([jpeg.subarray(0, 2), head, body, jpeg.subarray(2)]);
}

test('scan two pages → one 2-page PDF in the Inbox, OCR’d', async ({ page, isMobile }) => {
	test.setTimeout(150_000);
	await page.goto(server.url + '/');
	await setupAdmin(page.request, server.url);
	await page.goto(server.url + '/');

	// Phones: the Add sheet leads to Scan; desktops: the Import page.
	if (isMobile) {
		await page.getByTestId('add-tab').click();
		await page.getByTestId('add-scan').click();
	} else {
		await page.goto(server.url + '/import');
		await page.getByTestId('import-scan').click();
	}
	await expect(page.getByRole('heading', { name: 'Scan pages', level: 1 })).toBeVisible();
	await expect(page.getByTestId('scan-empty')).toBeVisible();
	await noHorizontalScroll(page);

	// The live camera is refused here (no permission, no device): the page
	// says so and the file input keeps working.
	const live = page.getByTestId('scan-live');
	if (await live.isVisible()) {
		await live.click();
		await expect(page.getByTestId('camera-error')).toBeVisible();
	}

	const first = withGps(await photo(page, PAGES[0], -6));
	expect(first.toString('latin1')).toContain(GPS_MARKER);
	const second = await photo(page, PAGES[1], 4);
	// Two selections, the second while the first photo is still being processed
	// (both go through the one processing queue).
	const input = page.getByTestId('scan-file-input');
	await input.setInputFiles([{ name: 'IMG_0001.jpg', mimeType: 'image/jpeg', buffer: first }]);
	await input.setInputFiles([{ name: 'IMG_0002.jpg', mimeType: 'image/jpeg', buffer: second }]);
	const items = page.getByTestId('scan-page');
	await expect(items).toHaveCount(2);
	for (const item of await items.all()) {
		await expect(item).toHaveAttribute('data-ready', 'true', { timeout: 30_000 });
	}
	// Edges were found on both photos.
	await expect(page.getByTestId('scan-not-found')).toHaveCount(0);
	await noHorizontalScroll(page);
	await shot(page, 'scan-pages');

	// Adjust page 1: the detected top-left corner sits on the sheet's corner.
	await items.first().getByTestId('scan-adjust').click();
	const editor = page.getByTestId('corner-editor');
	await expect(editor).toBeVisible();
	const tl = editor.getByTestId('corner-top-left');
	// Sheet corner (-420, -540) rotated by -6° around (800, 600) in a 1600×1200 photo.
	const a = (-6 * Math.PI) / 180;
	const ex = (800 + -420 * Math.cos(a) - -540 * Math.sin(a)) / 1600;
	const ey = (600 + -420 * Math.sin(a) + -540 * Math.cos(a)) / 1200;
	expect(Math.abs(Number(await tl.getAttribute('data-x')) - ex)).toBeLessThan(0.03);
	expect(Math.abs(Number(await tl.getAttribute('data-y')) - ey)).toBeLessThan(0.03);
	expect(await seriousViolations(page)).toEqual([]);
	await shot(page, 'scan-corners');

	// Drag the top-left corner outwards a little (onto the table).
	const before = Number(await tl.getAttribute('data-x'));
	const box = (await tl.boundingBox())!;
	await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
	await page.mouse.down();
	await page.mouse.move(box.x + box.width / 2 - 6, box.y + box.height / 2 - 4, { steps: 4 });
	await page.mouse.move(box.x + box.width / 2 - 12, box.y + box.height / 2 - 8, { steps: 4 });
	await page.mouse.up();
	await expect.poll(async () => Number(await tl.getAttribute('data-x'))).toBeLessThan(before);
	// Keyboard: arrow keys move the focused corner.
	const tr = editor.getByTestId('corner-top-right');
	const trX = Number(await tr.getAttribute('data-x'));
	await tr.focus();
	await page.keyboard.press('ArrowRight');
	await page.keyboard.press('Shift+ArrowRight');
	await expect
		.poll(async () => Number(await tr.getAttribute('data-x')))
		.toBeCloseTo(Math.min(1, trX + 0.035), 3);
	await expect(tr).toHaveAccessibleName(/^Top-right corner, \d+% from the left/);
	await editor.getByTestId('corner-apply').click();
	await expect(editor).toBeHidden();
	await expect(items.first()).toHaveAttribute('data-ready', 'true', { timeout: 30_000 });

	// Reorder twice (back to the original order) to exercise the list.
	await page.getByRole('button', { name: 'Move page 2 up' }).click();
	await expect(items.first().locator('img')).toHaveAttribute('alt', 'Page 1 after straightening');
	await page.getByRole('button', { name: 'Move page 2 up' }).click();

	await page.getByTestId('scan-upload').click();
	const result = page.getByTestId('scan-result');
	await expect(result.getByRole('heading', { name: 'The scan is in the Inbox.' })).toBeVisible({
		timeout: 30_000
	});
	await expect(result.getByTestId('scan-status')).toHaveAttribute('data-status', 'ready', {
		timeout: 90_000
	});
	await expect(result.getByTestId('scan-status')).toHaveText('Ready: 2 pages');
	await shot(page, 'scan-done');
	await noHorizontalScroll(page);

	const href = await result.getByRole('link', { name: 'Open the scan' }).getAttribute('href');
	const docId = Number(/view\/(\d+)/.exec(href ?? '')?.[1]);
	expect(docId).toBeGreaterThan(0);

	// One document, two OCR'd pages in the original order, original photos attached.
	const doc = (await (await page.request.get(`${server.url}/api/documents/${docId}`)).json()) as {
		page_count: number;
		original_filename?: string;
	};
	expect(doc.page_count).toBe(2);
	for (const [n, words] of [
		[1, /dishwasher|filter|drain/i],
		[2, /descaling|softener|salt/i]
	] as const) {
		const res = await page.request.get(`${server.url}/api/documents/${docId}/pages/${n}`);
		expect(res.ok()).toBe(true);
		const p = (await res.json()) as { text: string; ocr: boolean };
		expect(p.ocr).toBe(true);
		expect(p.text).toMatch(words);
	}
	const pdf = await page.request.get(`${server.url}/api/documents/${docId}/file`);
	const bytes = (await pdf.body()).toString('latin1');
	expect(bytes).toContain('/EmbeddedFile');
	expect(bytes).toContain('(page-01-photo.jpg)');
	// The attached photo lost its GPS position and camera details.
	expect(bytes).not.toContain(GPS_MARKER);

	// The Inbox lists it.
	await result.getByRole('link', { name: 'Open the Inbox' }).click();
	await expect(page.getByRole('heading', { name: 'Inbox', level: 1 })).toBeVisible();
	await expect(page.getByTestId('inbox-item').filter({ hasText: /Scan|Miele/ })).toHaveCount(1);
});
