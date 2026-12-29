/**
 * A minimal one-page PDF with lines of text in a non-embedded standard font
 * (Helvetica by default; valid xref, so PDFium opens it without repair).
 * Enough for import tests that need distinct documents with known text; no
 * binary fixtures in the repository.
 */
export function textPdf(lines: string[], title?: string, baseFont = 'Helvetica'): Buffer {
	const esc = (s: string) => s.replace(/[\\()]/g, (c) => `\\${c}`);
	const content = lines
		.map((l, i) => `BT /F1 ${i === 0 ? 20 : 12} Tf 72 ${760 - i * 24} Td (${esc(l)}) Tj ET`)
		.join('\n');
	const objects = [
		'<< /Type /Catalog /Pages 2 0 R >>',
		'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
		'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>',
		`<< /Type /Font /Subtype /Type1 /BaseFont /${baseFont} >>`,
		`<< /Length ${Buffer.byteLength(content, 'latin1')} >>\nstream\n${content}\nendstream`
	];
	if (title) objects.push(`<< /Title (${esc(title)}) >>`);
	let out = '%PDF-1.4\n';
	const offsets: number[] = [];
	objects.forEach((body, i) => {
		offsets.push(Buffer.byteLength(out, 'latin1'));
		out += `${i + 1} 0 obj\n${body}\nendobj\n`;
	});
	const xref = Buffer.byteLength(out, 'latin1');
	out += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
	for (const o of offsets) out += `${String(o).padStart(10, '0')} 00000 n \n`;
	out += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R${title ? ` /Info ${objects.length} 0 R` : ''} >>\nstartxref\n${xref}\n%%EOF\n`;
	return Buffer.from(out, 'latin1');
}

/**
 * A multi-page PDF with a document outline (bookmarks): one page per entry of
 * `pages` (lines of text), and one top-level bookmark per `outline` entry
 * pointing at its 1-based page.
 */
export function outlinePdf(
	pages: string[][],
	outline: { title: string; page: number }[],
	title?: string
): Buffer {
	const esc = (s: string) => s.replace(/[\\()]/g, (c) => `\\${c}`);
	const objects: string[] = [];
	/** Appends an object and returns its number. */
	const add = (body: string) => objects.push(body);
	// 1 catalog, 2 pages, 3 font, 4 outlines root: filled in below.
	objects.push('', '', '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>', '');
	const pageIds: number[] = [];
	for (const lines of pages) {
		const content = lines
			.map((l, i) => `BT /F1 ${i === 0 ? 18 : 12} Tf 72 ${760 - i * 22} Td (${esc(l)}) Tj ET`)
			.join('\n');
		const contentId = add(
			`<< /Length ${Buffer.byteLength(content, 'latin1')} >>\nstream\n${content}\nendstream`
		);
		pageIds.push(
			add(
				`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents ${contentId} 0 R >>`
			)
		);
	}
	const first = objects.length + 1;
	outline.forEach((o, i) => {
		const id = first + i;
		const prev = i > 0 ? ` /Prev ${id - 1} 0 R` : '';
		const next = i < outline.length - 1 ? ` /Next ${id + 1} 0 R` : '';
		objects.push(
			`<< /Title (${esc(o.title)}) /Parent 4 0 R /Dest [${pageIds[o.page - 1]} 0 R /Fit]${prev}${next} >>`
		);
	});
	objects[0] = '<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /PageMode /UseOutlines >>';
	objects[1] = `<< /Type /Pages /Kids [${pageIds.map((p) => `${p} 0 R`).join(' ')}] /Count ${pageIds.length} >>`;
	objects[3] = outline.length
		? `<< /Type /Outlines /First ${first} 0 R /Last ${first + outline.length - 1} 0 R /Count ${outline.length} >>`
		: '<< /Type /Outlines /Count 0 >>';
	let info = 0;
	if (title) info = add(`<< /Title (${esc(title)}) >>`);
	let out = '%PDF-1.4\n';
	const offsets: number[] = [];
	objects.forEach((body, i) => {
		offsets.push(Buffer.byteLength(out, 'latin1'));
		out += `${i + 1} 0 obj\n${body}\nendobj\n`;
	});
	const xref = Buffer.byteLength(out, 'latin1');
	out += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
	for (const o of offsets) out += `${String(o).padStart(10, '0')} 00000 n \n`;
	out += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R${info ? ` /Info ${info} 0 R` : ''} >>\nstartxref\n${xref}\n%%EOF\n`;
	return Buffer.from(out, 'latin1');
}

/** A `size`×`size` RGB icon (a dark symbol on white), raw 8-bit samples. */
function iconSamples(size: number, shade: number): Buffer {
	const out = Buffer.alloc(size * size * 3, 255);
	for (let y = 0; y < size; y++) {
		for (let x = 0; x < size; x++) {
			const c = size / 2;
			const onCross = Math.abs(x - c) < 2 || Math.abs(y - c) < 2 || Math.abs(x - y) < 2;
			if (onCross) out.fill(shade, (y * size + x) * 3, (y * size + x) * 3 + 3);
		}
	}
	return out;
}

/**
 * A two-page PDF: page 1 text only, page 2 a control-panel symbol legend
 * (an embedded image per symbol with its meaning printed to its right).
 * `legend`: the meanings, top to bottom.
 */
export function legendPdf(intro: string[], heading: string, legend: string[]): Buffer {
	const esc = (s: string) => s.replace(/[\\()]/g, (c) => `\\${c}`);
	const objects: string[] = [];
	const add = (body: string) => objects.push(body);
	// 1 catalog, 2 pages, 3 font: filled in below.
	objects.push(
		'<< /Type /Catalog /Pages 2 0 R >>',
		'',
		'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'
	);
	const stream = (dict: string, data: string) =>
		`<< ${dict} /Length ${Buffer.byteLength(data, 'latin1')} >>\nstream\n${data}\nendstream`;
	const text = intro
		.map((l, i) => `BT /F1 ${i === 0 ? 20 : 12} Tf 72 ${760 - i * 24} Td (${esc(l)}) Tj ET`)
		.join('\n');
	const c1 = add(stream('', text));
	const p1 = add(
		`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents ${c1} 0 R >>`
	);
	const images = legend.map((_, i) =>
		add(
			stream(
				'/Type /XObject /Subtype /Image /Width 32 /Height 32 /ColorSpace /DeviceRGB /BitsPerComponent 8',
				iconSamples(32, 40 + i * 30).toString('latin1')
			)
		)
	);
	const rows = legend
		.map((meaning, i) => {
			const y = 640 - i * 60;
			return `q 24 0 0 24 72 ${y} cm /Im${i} Do Q\nBT /F1 12 Tf 108 ${y + 7} Td (${esc(meaning)}) Tj ET`;
		})
		.join('\n');
	const c2 = add(stream('', `BT /F1 20 Tf 72 760 Td (${esc(heading)}) Tj ET\n${rows}`));
	const xobjects = images.map((id, i) => `/Im${i} ${id} 0 R`).join(' ');
	const p2 = add(
		`<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> /XObject << ${xobjects} >> >> /Contents ${c2} 0 R >>`
	);
	objects[1] = `<< /Type /Pages /Kids [${p1} 0 R ${p2} 0 R] /Count 2 >>`;
	let out = '%PDF-1.4\n';
	const offsets: number[] = [];
	objects.forEach((body, i) => {
		offsets.push(Buffer.byteLength(out, 'latin1'));
		out += `${i + 1} 0 obj\n${body}\nendobj\n`;
	});
	const xref = Buffer.byteLength(out, 'latin1');
	out += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
	for (const o of offsets) out += `${String(o).padStart(10, '0')} 00000 n \n`;
	out += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
	return Buffer.from(out, 'latin1');
}
