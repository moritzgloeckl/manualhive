import { describe, expect, it } from 'vitest';
import { crc32, displaySize, orientationTiff, stripMetadata, tiffOrientation } from './exif';

const enc = (s: string) => new Uint8Array([...s].map((c) => c.charCodeAt(0)));

function cat(...parts: (Uint8Array | number[])[]): Uint8Array {
	const arrays = parts.map((p) => (p instanceof Uint8Array ? p : new Uint8Array(p)));
	const out = new Uint8Array(arrays.reduce((n, a) => n + a.length, 0));
	let o = 0;
	for (const a of arrays) {
		out.set(a, o);
		o += a.length;
	}
	return out;
}

function segment(marker: number, body: Uint8Array): Uint8Array {
	const len = body.length + 2;
	return cat([0xff, marker, len >> 8, len & 0xff], body);
}

/** A little-endian TIFF block with orientation and a GPS IFD pointer plus GPS text. */
function cameraTiff(orientation: number): Uint8Array {
	const b = new Uint8Array(64);
	const v = new DataView(b.buffer);
	b.set(enc('II'), 0);
	v.setUint16(2, 42, true);
	v.setUint32(4, 8, true);
	v.setUint16(8, 2, true);
	// Orientation, SHORT.
	v.setUint16(10, 0x0112, true);
	v.setUint16(12, 3, true);
	v.setUint32(14, 1, true);
	v.setUint16(18, orientation, true);
	// GPS IFD pointer, LONG.
	v.setUint16(22, 0x8825, true);
	v.setUint16(24, 4, true);
	v.setUint32(26, 1, true);
	v.setUint32(30, 40, true);
	b.set(enc('GPS 52.5200N 13.4050E'), 40);
	return b;
}

function exifBody(orientation: number): Uint8Array {
	return cat(enc('Exif\0\0'), cameraTiff(orientation));
}

/** Entropy-coded data with a stuffed 0xFF00 and a restart marker. */
const SCAN = new Uint8Array([0x12, 0xff, 0x00, 0x34, 0xff, 0xd3, 0x56]);

function jpeg(orientation: number, trailer = true): Uint8Array {
	return cat(
		[0xff, 0xd8],
		segment(0xe0, enc('JFIF\0\x01\x01\0\0\x01\0\x01\0\0')),
		segment(0xe1, exifBody(orientation)),
		segment(0xe1, enc('http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>Phone XYZ</x:xmpmeta>')),
		segment(0xe2, enc('ICC_PROFILE\0\x01\x01profile')),
		segment(0xed, enc('Photoshop 3.0\0IPTC city')),
		segment(0xfe, enc('taken at home')),
		segment(0xdb, new Uint8Array(65)),
		segment(0xc0, new Uint8Array([8, 0, 16, 0, 16, 1, 1, 0x11, 0])),
		segment(0xda, new Uint8Array([1, 1, 0, 0, 63, 0])),
		SCAN,
		[0xff, 0xd9],
		// An MPF preview image after the end, with its own EXIF.
		trailer ? cat([0xff, 0xd8], segment(0xe1, exifBody(1)), [0xff, 0xd9]) : []
	);
}

function text(b: Uint8Array): string {
	return String.fromCharCode(...b);
}

function find(b: Uint8Array, needle: Uint8Array): number {
	outer: for (let i = 0; i + needle.length <= b.length; i++) {
		for (let j = 0; j < needle.length; j++) if (b[i + j] !== needle[j]) continue outer;
		return i;
	}
	return -1;
}

/** The orientation of a JPEG's first EXIF segment (1 when it has none). */
function jpegOrientation(b: Uint8Array): number {
	const at = find(b, enc('Exif\0\0'));
	return at < 0 ? 1 : tiffOrientation(b.subarray(at + 6));
}

describe('stripMetadata', () => {
	it('JPEG: drops GPS, XMP, IPTC and comments; keeps orientation, ICC and image data', () => {
		const out = stripMetadata(jpeg(6))!;
		const s = text(out);
		expect(s).not.toContain('GPS');
		expect(s).not.toContain('xmpmeta');
		expect(s).not.toContain('IPTC');
		expect(s).not.toContain('taken at home');
		expect(s).toContain('JFIF');
		expect(s).toContain('ICC_PROFILE');
		expect(jpegOrientation(out)).toBe(6);
		// The image data is unchanged and the file ends at the first EOI.
		expect(find(out, SCAN)).toBeGreaterThan(0);
		expect(Array.from(out.subarray(-2))).toEqual([0xff, 0xd9]);
		expect(find(out, new Uint8Array([0xff, 0xd8]))).toBe(0);
		expect(out.subarray(2).indexOf(0xd8)).toBe(-1);
		// The orientation EXIF comes before the frame header.
		expect(find(out, enc('Exif'))).toBeLessThan(find(out, new Uint8Array([0xff, 0xc0])));
	});

	it('JPEG: a file that ends at its EOI marker (the usual case)', () => {
		const out = stripMetadata(jpeg(3, false))!;
		expect(out).not.toBeNull();
		expect(text(out)).not.toContain('GPS');
		expect(jpegOrientation(out)).toBe(3);
		expect(Array.from(out.subarray(-2))).toEqual([0xff, 0xd9]);
	});

	it('JPEG: an upright photo keeps no EXIF at all', () => {
		const out = stripMetadata(jpeg(1))!;
		expect(text(out)).not.toContain('Exif');
		expect(jpegOrientation(out)).toBe(1);
	});

	it('PNG: drops text and EXIF chunks, keeps orientation with valid CRCs', () => {
		const chunk = (type: string, data: Uint8Array) => {
			const td = cat(enc(type), data);
			const n = data.length;
			const c = crc32(td);
			return cat([n >>> 24, (n >>> 16) & 255, (n >>> 8) & 255, n & 255], td, [
				c >>> 24,
				(c >>> 16) & 255,
				(c >>> 8) & 255,
				c & 255
			]);
		};
		const png = cat(
			[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
			chunk('IHDR', new Uint8Array(13)),
			chunk('eXIf', cameraTiff(8)),
			chunk('tEXt', enc('Location\0Kitchen')),
			chunk('IDAT', new Uint8Array([1, 2, 3])),
			chunk('IEND', new Uint8Array())
		);
		const out = stripMetadata(png)!;
		const s = text(out);
		expect(s).not.toContain('GPS');
		expect(s).not.toContain('Kitchen');
		expect(s.indexOf('eXIf')).toBeLessThan(s.indexOf('IDAT'));
		const at = s.indexOf('eXIf');
		const len = new DataView(out.buffer).getUint32(at - 4);
		const body = out.subarray(at + 4, at + 4 + len);
		expect(tiffOrientation(body)).toBe(8);
		const crc = new DataView(out.buffer).getUint32(at + 4 + len);
		expect(crc).toBe(crc32(out.subarray(at, at + 4 + len)));
		expect(s.endsWith('IEND\xae\x42\x60\x82')).toBe(true);
	});

	it('WebP: drops EXIF and XMP chunks, fixes the flags and the RIFF size', () => {
		const chunk = (type: string, data: Uint8Array) => {
			const n = data.length;
			return cat(enc(type), [n & 255, (n >>> 8) & 255, 0, 0], data, n & 1 ? [0] : []);
		};
		const flags = new Uint8Array(10);
		flags[0] = 0x0c; // EXIF + XMP
		const body = cat(
			enc('WEBP'),
			chunk('VP8X', flags),
			chunk('VP8 ', new Uint8Array([9, 9, 9])),
			chunk('EXIF', exifBody(3)),
			chunk('XMP ', enc('<x:xmpmeta/>'))
		);
		const n = body.length;
		const webp = cat(enc('RIFF'), [n & 255, (n >>> 8) & 255, 0, 0], body);
		const out = stripMetadata(webp)!;
		const s = text(out);
		expect(s).not.toContain('GPS');
		expect(s).not.toContain('xmpmeta');
		expect(new DataView(out.buffer).getUint32(4, true)).toBe(out.length - 8);
		expect(out[20] & 0x0c).toBe(0x08);
		const at = s.indexOf('EXIF');
		expect(tiffOrientation(out.subarray(at + 8))).toBe(3);
	});

	it('refuses formats it cannot clean', () => {
		expect(stripMetadata(enc('....ftypheic....'))).toBeNull();
		expect(stripMetadata(new Uint8Array([0xff, 0xd8, 0xff]))).toBeNull();
	});

	it('writes a readable orientation-only TIFF block', () => {
		for (let o = 1; o <= 8; o++) expect(tiffOrientation(orientationTiff(o))).toBe(o);
	});
});

describe('displaySize', () => {
	it('reads JPEG frame sizes and swaps them for rotated photos', () => {
		const sof = (w: number, h: number) =>
			segment(0xc0, new Uint8Array([8, h >> 8, h & 255, w >> 8, w & 255, 1, 1, 0x11, 0]));
		const photo = (orientation: number) =>
			cat([0xff, 0xd8], segment(0xe1, exifBody(orientation)), sof(4000, 3000), [0xff, 0xd9]);
		expect(displaySize(photo(1))).toEqual({ width: 4000, height: 3000 });
		expect(displaySize(photo(6))).toEqual({ width: 3000, height: 4000 });
	});

	it('reads PNG and WebP sizes', () => {
		const ihdr = new Uint8Array(13);
		new DataView(ihdr.buffer).setUint32(0, 640);
		new DataView(ihdr.buffer).setUint32(4, 480);
		const png = cat(
			[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13],
			enc('IHDR'),
			ihdr
		);
		expect(displaySize(png)).toEqual({ width: 640, height: 480 });
		const vp8x = cat(enc('RIFF'), [0, 0, 0, 0], enc('WEBPVP8X'), [10, 0, 0, 0, 0, 0, 0, 0]);
		const webp = cat(vp8x, [0x7f, 0x02, 0x00, 0xdf, 0x01, 0x00]); // 640 × 480
		expect(displaySize(webp)).toEqual({ width: 640, height: 480 });
		expect(displaySize(enc('not an image at all, really'))).toBeNull();
	});
});
