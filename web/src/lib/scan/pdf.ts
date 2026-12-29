/**
 * A minimal PDF writer for scanned pages: one JPEG per page, embedded as is
 * (DCTDecode, no re-encoding), each page sized like the server's image
 * wrapper (longer side 842 pt, the height of A4). The original photos can be
 * attached to the same file as PDF embedded files, so the scan that is
 * stored keeps them (any PDF reader can save them out).
 */

export interface JpegInfo {
	width: number;
	height: number;
	/** 1 = gray, 3 = YCbCr/RGB, 4 = CMYK. */
	components: number;
}

/** Reads the size and colour components from a JPEG's start-of-frame marker. */
export function jpegInfo(bytes: Uint8Array): JpegInfo {
	if (bytes.length < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) throw new Error('not a JPEG');
	let i = 2;
	while (i + 4 <= bytes.length) {
		if (bytes[i] !== 0xff) {
			i++;
			continue;
		}
		const marker = bytes[i + 1];
		if (marker === 0xff) {
			i++;
			continue;
		}
		// Markers without a length.
		if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
			i += 2;
			continue;
		}
		const len = (bytes[i + 2] << 8) | bytes[i + 3];
		// SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
		if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
			if (i + 9 >= bytes.length) break;
			const height = (bytes[i + 5] << 8) | bytes[i + 6];
			const width = (bytes[i + 7] << 8) | bytes[i + 8];
			const components = bytes[i + 9];
			if (!width || !height || ![1, 3, 4].includes(components)) break;
			return { width, height, components };
		}
		if (marker === 0xda || len < 2) break;
		i += 2 + len;
	}
	throw new Error('JPEG without a readable frame header');
}

export interface PdfPage {
	jpeg: Uint8Array;
}

export interface PdfAttachment {
	/** File name shown by PDF readers (kept to safe ASCII). */
	name: string;
	/** MIME type, e.g. image/jpeg. */
	mime: string;
	data: Uint8Array;
	/** Modification date of the original file. */
	modified?: Date;
}

export interface PdfOptions {
	title?: string;
	created?: Date;
}

/** Longer page side in points (A4 height), as crates/ingest/src/imagewrap.rs. */
export const PAGE_LONG_SIDE_PT = 842;

/** Page size in points for an image of w×h pixels. */
export function pageSize(w: number, h: number): { width: number; height: number } {
	const s = PAGE_LONG_SIDE_PT / Math.max(w, h);
	return { width: round2(w * s), height: round2(h * s) };
}

function round2(n: number): number {
	return Math.round(n * 100) / 100;
}

/** A PDF literal string of printable ASCII (others become '_'). */
function pdfString(s: string): string {
	let out = '';
	for (const ch of s) {
		const c = ch.codePointAt(0) ?? 0;
		if (c < 0x20 || c > 0x7e) out += '_';
		else if (ch === '(' || ch === ')' || ch === '\\') out += '\\' + ch;
		else out += ch;
	}
	return `(${out})`;
}

/** A file name of safe printable ASCII, at most 100 characters. */
export function safeName(s: string): string {
	const out = s.replace(/[^A-Za-z0-9._ -]/g, '_').slice(0, 100);
	return out || 'file';
}

/** A PDF name (`/image#2Fjpeg`), escaping everything outside safe ASCII. */
function pdfName(s: string): string {
	let out = '/';
	for (const ch of s) {
		const c = ch.codePointAt(0) ?? 0;
		if (/[A-Za-z0-9.+_-]/.test(ch) && c < 0x80) out += ch;
		else if (c < 0x100) out += '#' + c.toString(16).toUpperCase().padStart(2, '0');
	}
	return out;
}

/** `D:YYYYMMDDHHmmSSZ` (UTC). */
export function pdfDate(d: Date): string {
	const p = (n: number) => String(n).padStart(2, '0');
	return (
		`(D:${d.getUTCFullYear()}${p(d.getUTCMonth() + 1)}${p(d.getUTCDate())}` +
		`${p(d.getUTCHours())}${p(d.getUTCMinutes())}${p(d.getUTCSeconds())}Z)`
	);
}

const enc = new TextEncoder();

/** Builds the PDF. Pages must be JPEG files (canvas `toBlob('image/jpeg')`). */
export function buildPdf(
	pages: readonly PdfPage[],
	attachments: readonly PdfAttachment[] = [],
	opts: PdfOptions = {}
): Uint8Array<ArrayBuffer> {
	if (!pages.length) throw new Error('a scan needs at least one page');
	const chunks: Uint8Array[] = [];
	let length = 0;
	const offsets: number[] = [];
	const push = (b: Uint8Array | string) => {
		const bytes = typeof b === 'string' ? enc.encode(b) : b;
		chunks.push(bytes);
		length += bytes.length;
	};
	/** Object numbers are assigned up front so references can point forward. */
	let nextObj = 1;
	const alloc = () => nextObj++;
	const object = (num: number, body: string, stream?: Uint8Array) => {
		offsets[num] = length;
		push(`${num} 0 obj\n${body}\n`);
		if (stream) {
			push('stream\n');
			push(stream);
			push('\nendstream\n');
		}
		push('endobj\n');
	};

	const catalog = alloc();
	const pagesObj = alloc();
	const info = alloc();
	const pageObjs = pages.map(() => ({ page: alloc(), image: alloc(), content: alloc() }));
	const files = attachments
		.map((a, i) => ({ a, i, name: safeName(a.name) }))
		// Name trees must be sorted by key (byte order; names are ASCII).
		.sort((x, y) => (x.name < y.name ? -1 : x.name > y.name ? 1 : x.i - y.i))
		.map(({ a, name }) => ({ a, name, spec: alloc(), stream: alloc() }));

	push('%PDF-1.7\n%\xe2\xe3\xcf\xd3\n');
	const names = files.length
		? ` /Names << /EmbeddedFiles << /Names [${files
				.map((f) => `${pdfString(f.name)} ${f.spec} 0 R`)
				.join(' ')}] >> >>`
		: '';
	object(catalog, `<< /Type /Catalog /Pages ${pagesObj} 0 R${names} >>`);
	object(
		pagesObj,
		`<< /Type /Pages /Kids [${pageObjs.map((p) => `${p.page} 0 R`).join(' ')}] /Count ${pages.length} >>`
	);
	const created = pdfDate(opts.created ?? new Date());
	object(
		info,
		`<< /Producer (Manual Hive scan)${opts.title ? ` /Title ${pdfString(opts.title)}` : ''} /CreationDate ${created} >>`
	);
	pages.forEach((pg, n) => {
		const ji = jpegInfo(pg.jpeg);
		const { width, height } = pageSize(ji.width, ji.height);
		const ids = pageObjs[n];
		const cs =
			ji.components === 1 ? '/DeviceGray' : ji.components === 4 ? '/DeviceCMYK' : '/DeviceRGB';
		object(
			ids.page,
			`<< /Type /Page /Parent ${pagesObj} 0 R /MediaBox [0 0 ${width} ${height}] ` +
				`/Resources << /XObject << /Im0 ${ids.image} 0 R >> >> /Contents ${ids.content} 0 R >>`
		);
		object(
			ids.image,
			`<< /Type /XObject /Subtype /Image /Width ${ji.width} /Height ${ji.height} ` +
				`/ColorSpace ${cs} /BitsPerComponent 8 /Filter /DCTDecode /Length ${pg.jpeg.length} >>`,
			pg.jpeg
		);
		const content = enc.encode(`q ${width} 0 0 ${height} 0 0 cm /Im0 Do Q`);
		object(ids.content, `<< /Length ${content.length} >>`, content);
	});
	for (const f of files) {
		const mod = f.a.modified ? ` /ModDate ${pdfDate(f.a.modified)}` : '';
		object(
			f.spec,
			`<< /Type /Filespec /F ${pdfString(f.name)} /UF ${pdfString(f.name)} ` +
				`/Desc (Original photo) /AFRelationship /Source /EF << /F ${f.stream} 0 R >> >>`
		);
		object(
			f.stream,
			`<< /Type /EmbeddedFile /Subtype ${pdfName(f.a.mime)} /Length ${f.a.data.length} ` +
				`/Params << /Size ${f.a.data.length}${mod} >> >>`,
			f.a.data
		);
	}
	const xref = length;
	const count = nextObj;
	let table = `xref\n0 ${count}\n0000000000 65535 f \n`;
	for (let n = 1; n < count; n++) table += `${String(offsets[n]).padStart(10, '0')} 00000 n \n`;
	push(table);
	push(
		`trailer\n<< /Size ${count} /Root ${catalog} 0 R /Info ${info} 0 R >>\nstartxref\n${xref}\n%%EOF\n`
	);

	const out = new Uint8Array(length);
	let at = 0;
	for (const c of chunks) {
		out.set(c, at);
		at += c.length;
	}
	return out;
}
