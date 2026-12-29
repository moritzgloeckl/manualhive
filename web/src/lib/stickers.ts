import type { Label, StickerLayout } from './api/types';

/** Crockford base32: digits and letters without I, L, O and U. */
const ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';

/**
 * A typed or scanned sticker code in its canonical form (`7k-2q` → `7K2Q`;
 * `O` reads as `0`, `I`/`L` as `1`), or null when it is not a code. Mirrors
 * the server's `labels::normalize_id`.
 */
export function normalizeCode(raw: string): string | null {
	let out = '';
	for (const ch of raw.trim().toUpperCase()) {
		if (ch === '-' || ch === ' ') continue;
		const c = ch === 'O' ? '0' : ch === 'I' || ch === 'L' ? '1' : ch;
		if (!ALPHABET.includes(c) || out.length === 6) return null;
		out += c;
	}
	return out.length >= 4 ? out : null;
}

export interface LayoutInfo {
	id: StickerLayout;
	/** Positions per sheet (1 for label printers). */
	positions: number;
	cols: number;
}

export const LAYOUTS: LayoutInfo[] = [
	{ id: 'avery-l7160', positions: 21, cols: 3 },
	{ id: 'brother-ql-62', positions: 1, cols: 1 }
];

/**
 * Whether a path is a Home Assistant Ingress address (cannot go on stickers):
 * it has the path segments `api/hassio_ingress`, with or without anything
 * after them. Mirrors the server's check.
 */
export function isIngressPath(pathname: string): boolean {
	return /(^|\/)api\/hassio_ingress(\/|$)/i.test(pathname);
}

/** Typographic marks WinAnsi has beyond Latin-1 (0x80–0x9F, see `printable`). */
const WIN_ANSI_EXTRA = '€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ';
/** Characters printed as ASCII stand-ins (→ as "->"), as on the server. */
const FALLBACKS = '→⇒➔←⇐↔≤≥≠−\u2010\u2011\u2009\u202f\u2007';

/**
 * Whether sticker text can show `ch`. Stickers use the PDF base fonts with
 * WinAnsi encoding (Latin-1 plus a few marks), so Greek, Cyrillic, CJK, emoji
 * and the like print as `?`. Mirrors the server's `pdfwrite::printable`.
 */
export function printable(ch: string): boolean {
	const u = ch.codePointAt(0) ?? 0;
	return (
		(u >= 0x20 && u <= 0x7e) ||
		(u >= 0xa0 && u <= 0xff) ||
		WIN_ANSI_EXTRA.includes(ch) ||
		FALLBACKS.includes(ch)
	);
}

/** The distinct characters of `text` a sticker cannot print, in order. */
export function unprintableChars(text: string): string[] {
	const out: string[] = [];
	for (const ch of text) if (!printable(ch) && !out.includes(ch)) out.push(ch);
	return out;
}

/**
 * The text printed under the code: the caption, else the device name (and
 * the pinned page's title). Mirrors the server's `Label::print_caption`.
 */
export function printCaption(
	caption: string | null | undefined,
	deviceName: string | null | undefined,
	pinTitle?: string | null
): string {
	if (caption) return caption;
	if (deviceName && pinTitle) return `${deviceName} · ${pinTitle}`;
	return deviceName || pinTitle || '';
}

/** The app root as the browser sees it (`https://host/sub`, no trailing slash). */
export function appRoot(href: string, base: string): string {
	const u = new URL(base, href);
	return (u.origin + u.pathname).replace(/\/+$/, '');
}

/**
 * The address to prefill in the print dialog: the saved one, else (outside
 * Ingress) the address this browser uses, else the server's suggestion. The
 * user always sees and confirms it before printing.
 */
export function initialBaseUrl(opts: {
	saved: string | null;
	suggested: string | null;
	ingress: boolean;
	browserRoot: string;
}): string {
	if (opts.saved) return opts.saved;
	if (opts.ingress || isIngressPath(opts.browserRoot)) return '';
	return opts.browserRoot || opts.suggested || '';
}

export type BaseUrlProblem = 'empty' | 'invalid' | 'ingress' | null;

/** Client-side check of a public address (the server checks again). */
export function baseUrlProblem(raw: string): BaseUrlProblem {
	const s = raw.trim();
	if (!s) return 'empty';
	let u: URL;
	try {
		u = new URL(s);
	} catch {
		return 'invalid';
	}
	if (!/^https?:$/.test(u.protocol) || !u.hostname || u.username || u.password) return 'invalid';
	if (u.search || u.hash || s.includes('?') || s.includes('#')) return 'invalid';
	if (isIngressPath(u.pathname)) return 'ingress';
	return null;
}

/** What a scanned sticker opens: `<base>/go/<code>`. */
export function stickerUrl(base: string, code: string): string {
	return `${base.trim().replace(/\/+$/, '')}/go/${code}`;
}

/** The app-relative path a label opens, or null when unassigned. */
export function labelPath(l: Label): string | null {
	if (l.target === 'device' && l.device_id !== null) return `/device/${l.device_id}`;
	if (l.target === 'page' && l.document_id !== null && l.page_no !== null)
		return `/view/${l.document_id}#page=${l.page_no}`;
	return null;
}

/** The first label already pointing at a device or one of its pins. */
export function existingLabel(
	labels: Label[],
	target: { device_id?: number; pin_id?: number }
): Label | null {
	return (
		labels.find((l) =>
			target.pin_id !== undefined
				? l.target === 'page' && l.pin_id === target.pin_id
				: l.target === 'device' && l.device_id === target.device_id
		) ?? null
	);
}

/** Row and column (1-based) of a sheet position. */
export function positionCell(position: number, cols: number): { row: number; col: number } {
	return { row: Math.floor((position - 1) / cols) + 1, col: ((position - 1) % cols) + 1 };
}
