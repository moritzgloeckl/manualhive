import { describe, expect, it } from 'vitest';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { buildPdf, jpegInfo, pageSize, safeName } from './pdf';

/**
 * A tiny baseline JPEG header (SOI, APP0, SOF0 with the given size and
 * components). Not decodable image data, which is fine for the structure
 * checks; pdf.js only parses page dictionaries here.
 */
function fakeJpeg(width: number, height: number, components = 3): Uint8Array {
	const sof = [
		0xff,
		0xc0,
		0,
		8 + 3 * components,
		8,
		height >> 8,
		height & 255,
		width >> 8,
		width & 255,
		components
	];
	for (let c = 0; c < components; c++) sof.push(c + 1, 0x11, 0);
	return new Uint8Array([
		0xff,
		0xd8,
		0xff,
		0xe0,
		0,
		16,
		0x4a,
		0x46,
		0x49,
		0x46,
		0,
		1,
		1,
		0,
		0,
		1,
		0,
		1,
		0,
		0,
		...sof,
		0xff,
		0xd9
	]);
}

describe('jpegInfo', () => {
	it('reads size and components from the frame header', () => {
		expect(jpegInfo(fakeJpeg(1240, 1754))).toEqual({ width: 1240, height: 1754, components: 3 });
		expect(jpegInfo(fakeJpeg(10, 20, 1)).components).toBe(1);
	});

	it('rejects files that are not JPEGs', () => {
		expect(() => jpegInfo(new Uint8Array([0x89, 0x50, 0x4e, 0x47]))).toThrow();
		expect(() => jpegInfo(new Uint8Array([0xff, 0xd8, 0xff, 0xd9]))).toThrow();
	});
});

describe('buildPdf', () => {
	it('writes one page per image, sized like the server wrapper, with originals attached', async () => {
		const pdf = buildPdf(
			[{ jpeg: fakeJpeg(1240, 1754) }, { jpeg: fakeJpeg(1754, 1240, 1) }],
			[
				{ name: 'page-02-photo.png', mime: 'image/png', data: new Uint8Array([1, 2, 3]) },
				{ name: 'page-01-photo.jpg', mime: 'image/jpeg', data: new Uint8Array([4, 5]) }
			],
			{ title: 'Scan (test) \\ 1', created: new Date(Date.UTC(2026, 11, 10, 9, 5, 0)) }
		);
		const text = new TextDecoder('latin1').decode(pdf);
		expect(text.startsWith('%PDF-1.7')).toBe(true);
		expect(text).toContain('/DeviceGray');
		expect(text).toContain('/Title (Scan \\(test\\) \\\\ 1)');
		expect(text).toContain('/CreationDate (D:20261210090500Z)');
		// Name tree keys sorted.
		expect(text.indexOf('(page-01-photo.jpg)')).toBeLessThan(text.indexOf('(page-02-photo.png)'));

		const task = getDocument({ data: pdf.slice() });
		const doc = await task.promise;
		expect(doc.numPages).toBe(2);
		const p1 = await doc.getPage(1);
		const [, , w1, h1] = p1.view;
		expect(Math.max(w1, h1)).toBeCloseTo(842, 1);
		expect(w1 / h1).toBeCloseTo(1240 / 1754, 3);
		const p2 = await doc.getPage(2);
		expect(p2.view[2]).toBeCloseTo(842, 1);
		const files = (await doc.getAttachments())!;
		const list = [];
		for (const [id, f] of files) {
			list.push([f.filename, Array.from((await doc.getAttachmentContent(id)) ?? [])]);
		}
		expect(list.sort()).toEqual([
			['page-01-photo.jpg', [4, 5]],
			['page-02-photo.png', [1, 2, 3]]
		]);
		const meta = await doc.getMetadata();
		expect((meta.info as { Producer?: string }).Producer).toBe('Manual Hive scan');
		await task.destroy();
	});

	it('a valid cross-reference table (every offset points at its object)', () => {
		const pdf = buildPdf([{ jpeg: fakeJpeg(100, 100) }]);
		const text = new TextDecoder('latin1').decode(pdf);
		const start = Number(/startxref\n(\d+)/.exec(text)![1]);
		expect(text.slice(start, start + 4)).toBe('xref');
		const rows = text.slice(start).split('\n').slice(3);
		const count = Number(/\/Size (\d+)/.exec(text)![1]);
		for (let n = 1; n < count; n++) {
			const off = Number(rows[n - 1].slice(0, 10));
			expect(text.slice(off, off + `${n} 0 obj`.length)).toBe(`${n} 0 obj`);
		}
	});

	it('needs a page; page sizes and names are safe', () => {
		expect(() => buildPdf([])).toThrow();
		expect(pageSize(2000, 1000)).toEqual({ width: 842, height: 421 });
		expect(safeName('Fotó (1)/x.jpg')).toBe('Fot_ _1__x.jpg');
		expect(safeName('')).toBe('file');
	});
});
