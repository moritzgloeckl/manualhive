/**
 * Removes metadata (EXIF with GPS position and camera details, XMP, IPTC,
 * comments) from the original photos attached to a scan. Only the
 * EXIF orientation is kept, as a minimal EXIF block, so viewers still show
 * the photo upright. Colour data (ICC profile, Adobe colour transform) is
 * kept. Pure byte manipulation, so it is unit tested.
 *
 * Supported: JPEG, PNG, WebP. Other formats (HEIC, TIFF) cannot be cleaned
 * here: `stripMetadata` returns null and the caller does not attach them.
 */

/** Orientation tag of EXIF IFD0. */
const ORIENTATION = 0x0112;

function u16(b: Uint8Array, o: number, le: boolean): number {
	return le ? b[o] | (b[o + 1] << 8) : (b[o] << 8) | b[o + 1];
}

function u32(b: Uint8Array, o: number, le: boolean): number {
	return le
		? (b[o] | (b[o + 1] << 8) | (b[o + 2] << 16) | (b[o + 3] << 24)) >>> 0
		: ((b[o] << 24) | (b[o + 1] << 16) | (b[o + 2] << 8) | b[o + 3]) >>> 0;
}

function ascii(b: Uint8Array, o: number, n: number): string {
	return String.fromCharCode(...b.subarray(o, o + n));
}

/** The orientation (1–8) in a TIFF block (the body of an EXIF block), or 1. */
export function tiffOrientation(tiff: Uint8Array): number {
	if (tiff.length < 8) return 1;
	const order = ascii(tiff, 0, 2);
	if (order !== 'II' && order !== 'MM') return 1;
	const le = order === 'II';
	if (u16(tiff, 2, le) !== 42) return 1;
	const ifd = u32(tiff, 4, le);
	if (ifd + 2 > tiff.length) return 1;
	const count = u16(tiff, ifd, le);
	for (let i = 0; i < count; i++) {
		const e = ifd + 2 + i * 12;
		if (e + 12 > tiff.length) break;
		if (u16(tiff, e, le) === ORIENTATION && u16(tiff, e + 2, le) === 3) {
			const v = u16(tiff, e + 8, le);
			return v >= 1 && v <= 8 ? v : 1;
		}
	}
	return 1;
}

/** A TIFF block holding only the orientation tag. */
export function orientationTiff(orientation: number): Uint8Array {
	// Big endian: header, IFD0 at offset 8 with one SHORT entry, no next IFD.
	return new Uint8Array([
		0x4d,
		0x4d,
		0x00,
		0x2a,
		0x00,
		0x00,
		0x00,
		0x08,
		0x00,
		0x01,
		0x01,
		0x12,
		0x00,
		0x03,
		0x00,
		0x00,
		0x00,
		0x01,
		0x00,
		orientation & 0xff,
		0x00,
		0x00,
		0x00,
		0x00,
		0x00,
		0x00
	]);
}

const EXIF_HEADER = [0x45, 0x78, 0x69, 0x66, 0x00, 0x00]; // "Exif\0\0"

function concat(parts: Uint8Array[]): Uint8Array {
	const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
	let o = 0;
	for (const p of parts) {
		out.set(p, o);
		o += p.length;
	}
	return out;
}

// ------------------------------------------------------------- JPEG --

function isExifBody(b: Uint8Array, o: number, n: number): boolean {
	return n >= 6 && EXIF_HEADER.every((c, i) => b[o + i] === c);
}

/** JPEG: keeps image data, JFIF, ICC and Adobe segments; drops the rest. */
function stripJpeg(b: Uint8Array): Uint8Array | null {
	if (b.length < 4 || b[0] !== 0xff || b[1] !== 0xd8) return null;
	const keep: Uint8Array[] = [b.subarray(0, 2)];
	let orientation = 1;
	let exifAt = -1;
	let o = 2;
	for (;;) {
		if (o + 2 > b.length) return null;
		if (b[o] !== 0xff) return null;
		const marker = b[o + 1];
		if (marker === 0xff) {
			o++; // fill byte
			continue;
		}
		if (marker === 0xd9) {
			keep.push(b.subarray(o, o + 2));
			break; // EOI: anything after it (e.g. MPF preview images) is dropped
		}
		if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
			keep.push(b.subarray(o, o + 2));
			o += 2;
			continue;
		}
		if (o + 4 > b.length) return null;
		const len = u16(b, o + 2, false);
		if (len < 2 || o + 2 + len > b.length) return null;
		const body = o + 4;
		const n = len - 2;
		const segment = b.subarray(o, o + 2 + len);
		const app = marker >= 0xe0 && marker <= 0xef;
		if (marker === 0xe1 && isExifBody(b, body, n)) {
			if (exifAt < 0) {
				orientation = tiffOrientation(b.subarray(body + 6, body + n));
				exifAt = keep.length;
			}
		} else if (
			(app &&
				!(marker === 0xe0 && ascii(b, body, 4) === 'JFIF') &&
				!(marker === 0xe2 && ascii(b, body, 11) === 'ICC_PROFILE') &&
				!(marker === 0xee && ascii(b, body, 5) === 'Adobe')) ||
			marker === 0xfe // comment
		) {
			// dropped
		} else {
			keep.push(segment);
		}
		o += 2 + len;
		if (marker === 0xda) {
			// Entropy-coded data up to the next real marker.
			let e = o;
			while (e + 1 < b.length) {
				if (b[e] === 0xff) {
					const m = b[e + 1];
					if (m !== 0x00 && !(m >= 0xd0 && m <= 0xd7) && m !== 0xff) break;
				}
				e++;
			}
			if (e + 1 >= b.length) return null;
			keep.push(b.subarray(o, e));
			o = e;
		}
	}
	if (orientation !== 1) {
		const tiff = orientationTiff(orientation);
		const len = 2 + EXIF_HEADER.length + tiff.length;
		const app1 = concat([new Uint8Array([0xff, 0xe1, len >> 8, len & 0xff, ...EXIF_HEADER]), tiff]);
		// Where the EXIF block was (it must come before the frame).
		keep.splice(exifAt, 0, app1);
	}
	return concat(keep);
}

// -------------------------------------------------------------- PNG --

const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const PNG_DROP = new Set(['eXIf', 'tEXt', 'iTXt', 'zTXt', 'tIME']);

let crcTable: Uint32Array | null = null;

export function crc32(data: Uint8Array): number {
	if (!crcTable) {
		crcTable = new Uint32Array(256);
		for (let n = 0; n < 256; n++) {
			let c = n;
			for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
			crcTable[n] = c >>> 0;
		}
	}
	let c = 0xffffffff;
	for (const x of data) c = crcTable[(c ^ x) & 0xff] ^ (c >>> 8);
	return (c ^ 0xffffffff) >>> 0;
}

function be32(n: number): Uint8Array {
	return new Uint8Array([n >>> 24, (n >>> 16) & 0xff, (n >>> 8) & 0xff, n & 0xff]);
}

function pngChunk(type: string, data: Uint8Array): Uint8Array {
	const td = concat([new Uint8Array([...type].map((c) => c.charCodeAt(0))), data]);
	return concat([be32(data.length), td, be32(crc32(td))]);
}

function stripPng(b: Uint8Array): Uint8Array | null {
	if (b.length < 8 || !PNG_SIGNATURE.every((c, i) => b[i] === c)) return null;
	const keep: Uint8Array[] = [b.subarray(0, 8)];
	let orientation = 1;
	let o = 8;
	while (o + 12 <= b.length) {
		const len = u32(b, o, false);
		const type = ascii(b, o + 4, 4);
		const end = o + 12 + len;
		if (end > b.length) return null;
		if (type === 'eXIf') {
			const body = b.subarray(o + 8, o + 8 + len);
			orientation = tiffOrientation(isExifBody(body, 0, len) ? body.subarray(6) : body);
		} else if (type === 'IDAT' && orientation !== 1) {
			// eXIf must come before the image data.
			keep.push(pngChunk('eXIf', orientationTiff(orientation)));
			orientation = 1;
		}
		if (!PNG_DROP.has(type)) keep.push(b.subarray(o, end));
		o = end;
		if (type === 'IEND') return concat(keep);
	}
	return null;
}

// ------------------------------------------------------------- WebP --

function le32(n: number): Uint8Array {
	return new Uint8Array([n & 0xff, (n >>> 8) & 0xff, (n >>> 16) & 0xff, n >>> 24]);
}

function stripWebp(b: Uint8Array): Uint8Array | null {
	if (b.length < 12 || ascii(b, 0, 4) !== 'RIFF' || ascii(b, 8, 4) !== 'WEBP') return null;
	const chunks: Uint8Array[] = [];
	let orientation = 1;
	let vp8x = -1;
	let o = 12;
	while (o + 8 <= b.length) {
		const type = ascii(b, o, 4);
		const len = u32(b, o + 4, true);
		const end = o + 8 + len + (len & 1);
		if (o + 8 + len > b.length) return null;
		if (type === 'EXIF') {
			const body = b.subarray(o + 8, o + 8 + len);
			orientation = tiffOrientation(isExifBody(body, 0, len) ? body.subarray(6) : body);
		} else if (type !== 'XMP ') {
			if (type === 'VP8X') vp8x = chunks.length;
			chunks.push(b.slice(o, Math.min(end, b.length)));
		}
		o = end;
	}
	if (vp8x >= 0) {
		const flags = chunks[vp8x];
		// Clear the EXIF (0x08) and XMP (0x04) flags; EXIF is set again below.
		flags[8] &= ~0x0c;
		if (orientation !== 1) {
			flags[8] |= 0x08;
			const tiff = orientationTiff(orientation);
			const pad = tiff.length & 1 ? [0] : [];
			// EXIF goes after the image data, at the end.
			chunks.push(
				concat([
					new Uint8Array([0x45, 0x58, 0x49, 0x46]),
					le32(tiff.length),
					tiff,
					new Uint8Array(pad)
				])
			);
		}
	}
	const body = concat(chunks);
	return concat([
		new Uint8Array([0x52, 0x49, 0x46, 0x46]),
		le32(body.length + 4),
		b.subarray(8, 12),
		body
	]);
}

/**
 * The photo without metadata except orientation, or null when the format
 * cannot be cleaned (unknown or damaged file).
 */
export function stripMetadata(bytes: Uint8Array): Uint8Array | null {
	return stripJpeg(bytes) ?? stripPng(bytes) ?? stripWebp(bytes);
}

/** Width and height of a JPEG, PNG or WebP as displayed (EXIF orientation applied), or null. */
export function displaySize(head: Uint8Array): { width: number; height: number } | null {
	const size = rawSize(head);
	if (!size) return null;
	return size.orientation >= 5
		? { width: size.height, height: size.width }
		: { width: size.width, height: size.height };
}

function rawSize(b: Uint8Array): { width: number; height: number; orientation: number } | null {
	if (b.length > 24 && PNG_SIGNATURE.every((c, i) => b[i] === c) && ascii(b, 12, 4) === 'IHDR') {
		return { width: u32(b, 16, false), height: u32(b, 20, false), orientation: 1 };
	}
	if (b.length >= 30 && ascii(b, 0, 4) === 'RIFF' && ascii(b, 8, 4) === 'WEBP') {
		const type = ascii(b, 12, 4);
		if (type === 'VP8X') {
			const w = 1 + (b[24] | (b[25] << 8) | (b[26] << 16));
			const h = 1 + (b[27] | (b[28] << 8) | (b[29] << 16));
			return { width: w, height: h, orientation: 1 };
		}
		if (type === 'VP8 ') {
			return {
				width: u16(b, 26, true) & 0x3fff,
				height: u16(b, 28, true) & 0x3fff,
				orientation: 1
			};
		}
		if (type === 'VP8L') {
			const bits = u32(b, 21, true);
			return { width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1, orientation: 1 };
		}
		return null;
	}
	if (b.length < 4 || b[0] !== 0xff || b[1] !== 0xd8) return null;
	let orientation = 1;
	let o = 2;
	while (o + 9 < b.length) {
		if (b[o] !== 0xff) return null;
		const marker = b[o + 1];
		if (marker === 0xff) {
			o++;
			continue;
		}
		const len = u16(b, o + 2, false);
		if (len < 2) return null;
		const body = o + 4;
		if (marker === 0xe1 && isExifBody(b, body, len - 2) && body + len - 2 <= b.length) {
			orientation = tiffOrientation(b.subarray(body + 6, body + len - 2));
		}
		const sof = marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker);
		if (sof) {
			return { height: u16(b, body + 1, false), width: u16(b, body + 3, false), orientation };
		}
		if (marker === 0xda || marker === 0xd9) return null;
		o += 2 + len;
	}
	return null;
}
