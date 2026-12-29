/**
 * Document titles as shown everywhere: the document's own title; else a
 * meaningful PDF metadata title; else "{device} – {document type}" when it
 * belongs to a device; else the file name without extension.
 * (The server uses the same rules without the device step, see
 * `manualhive_core::titles`.)
 */
import type { Document } from './api/types';
import { t } from './i18n/index';

const JUNK = new Set([
	'untitled',
	'untitled document',
	'no title',
	'notitle',
	'title',
	'titel',
	'ohne titel',
	'sans titre',
	'unknown',
	'document',
	'dokument',
	'default',
	'new document',
	'neues dokument',
	'presentation',
	'powerpoint presentation',
	'powerpoint-präsentation',
	'pdf',
	'print',
	'none',
	'null'
]);
const JUNK_PREFIXES = [
	'microsoft word - ',
	'microsoft powerpoint - ',
	'microsoft excel - ',
	'untitled-'
];
const FILE_EXT =
	/\.(pdf|docx?|indd|qxd|qxp|fm|ps|txt|rtf|odt|xlsx?|pptx?|ai|eps|tiff?|jpg|png|html?)$/i;

/** Control characters except tab and newline, PDFium's hyphen marker and soft hyphens. */
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f­￾￿]/g;

/** Symbol-font (Wingdings, Symbol) bullets mapped into the Private Use Area. */
const SYMBOL_BULLET = /[\uF06C\uF0A7\uF0B7\uF0D8\uF0FC]/g;
/** The rest of the Private Use Areas: U+E000–U+F8FF and planes 15 and 16. */
const PRIVATE_USE = /[\uE000-\uF8FF\u{F0000}-\u{10FFFF}]/gu;

/**
 * Removes characters that show as boxes or nothing, and turns symbol-font
 * bullets into "•" (defensive; mirrors the server's `clean_text`).
 */
export function cleanText(s: string): string {
	return s.replace(CONTROL, '').replace(SYMBOL_BULLET, '•').replace(PRIVATE_USE, '');
}

function stem(filename: string): string {
	const i = filename.lastIndexOf('.');
	return i > 0 ? filename.slice(0, i) : filename;
}

const comparable = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, '');

/** The PDF metadata title when it means something (not "Untitled", not the file name, …). */
export function meaningfulMetaTitle(title: unknown, filename: string): string | null {
	if (typeof title !== 'string') return null;
	const s = cleanText(title).split(/\s+/).filter(Boolean).join(' ');
	const lower = s.toLowerCase();
	const n = [...s].length;
	if (n < 3 || n > 200) return null;
	if (JUNK.has(lower) || JUNK_PREFIXES.some((p) => lower.startsWith(p)) || FILE_EXT.test(lower))
		return null;
	const noDigits = lower.replace(/[\d ]+$/, '');
	if (noDigits.length < lower.length && JUNK.has(noDigits)) return null;
	if ((s.match(/\p{L}/gu) ?? []).length < 2) return null;
	const key = comparable(s);
	if (key === comparable(filename) || key === comparable(stem(filename))) return null;
	return s;
}

/** The label of a document type ("Manual"); "other" reads as "Document". */
export function docTypeLabel(type: string): string {
	if (type === 'other') return t.titles.document;
	return (t.docTypes as Record<string, string>)[type] ?? t.titles.document;
}

type TitleSource = Pick<Document, 'title' | 'original_filename' | 'doc_type'> & {
	pdf_metadata?: Record<string, unknown> | null;
};

/** The title shown for a document (see the module docs). */
export function docTitle(doc: TitleSource, deviceName?: string | null): string {
	const own = doc.title?.trim();
	if (own) return own;
	const meta = meaningfulMetaTitle(doc.pdf_metadata?.Title, doc.original_filename);
	if (meta) return meta;
	if (deviceName?.trim()) return `${deviceName.trim()} – ${docTypeLabel(doc.doc_type)}`;
	return stem(doc.original_filename).trim() || doc.original_filename;
}

/**
 * A title to prefill when filing a document: the server's suggestion (a
 * meaningful PDF title or one built from the cover), else "{brand} {model}
 * {type}", else "{device} {type}". Never the file name.
 */
export function suggestTitle(opts: {
	suggested?: string | null;
	brand?: string | null;
	model?: string | null;
	deviceName?: string | null;
	docType?: string | null;
	filename: string;
}): string {
	const type = docTypeLabel(opts.docType || 'manual');
	const candidates = [
		opts.suggested?.trim(),
		[opts.brand, opts.model].filter((v) => v?.trim()).length
			? [opts.brand?.trim(), opts.model?.trim(), type].filter(Boolean).join(' ')
			: '',
		opts.deviceName?.trim() ? `${opts.deviceName.trim()} ${type.toLowerCase()}` : ''
	];
	const notFile = (c: string) =>
		comparable(c) !== comparable(opts.filename) &&
		comparable(c) !== comparable(stem(opts.filename));
	return candidates.find((c): c is string => !!c && notFile(c)) ?? '';
}
