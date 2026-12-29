import type { NormRect, WordBox } from './api/types';

/**
 * The words of a page as plain text for the selection field: words joined
 * by spaces, a line break where a new line of text starts. `starts` and
 * `ends` are each word's offsets in `text` (UTF-16 units, as a textarea's
 * selection counts them).
 */
export interface WordText {
	text: string;
	starts: number[];
	ends: number[];
}

/** Whether word `b` starts a new line after word `a`. */
function newLine(a: WordBox, b: WordBox): boolean {
	const overlap = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
	return overlap < 0.5 * Math.min(a.h, b.h) || b.x < a.x - b.h;
}

export function wordText(words: readonly WordBox[]): WordText {
	let text = '';
	const starts: number[] = [];
	const ends: number[] = [];
	words.forEach((w, i) => {
		if (i > 0) text += newLine(words[i - 1], w) ? '\n' : ' ';
		starts.push(text.length);
		text += w.t;
		ends.push(text.length);
	});
	return { text, starts, ends };
}

/**
 * The words `[from, to)` a selection `[a, b)` of {@link wordText} touches;
 * `null` when it touches none (only spaces, or nothing selected).
 */
export function wordRange(t: WordText, a: number, b: number): [number, number] | null {
	const lo = Math.min(a, b);
	const hi = Math.max(a, b);
	if (hi <= lo) return null;
	let from = -1;
	let to = -1;
	for (let i = 0; i < t.starts.length; i++) {
		if (t.ends[i] > lo && t.starts[i] < hi) {
			if (from < 0) from = i;
			to = i + 1;
		}
	}
	return from < 0 ? null : [from, to];
}

/** The words `[from, to)` as the server quotes them (single spaces). */
export function quoteOf(words: readonly WordBox[], from: number, to: number): string {
	return words
		.slice(from, to)
		.map((w) => w.t.trim())
		.filter((t) => t !== '')
		.join(' ');
}

/** One box per line for words `[from, to)` (the server's rule, for the preview). */
export function lineRects(words: readonly WordBox[], from: number, to: number): NormRect[] {
	const out: NormRect[] = [];
	for (const w of words.slice(from, to)) {
		if (!w.t.trim() || !(w.w > 0 && w.h > 0)) continue;
		const last = out[out.length - 1];
		if (last) {
			const overlap = Math.min(last.y + last.h, w.y + w.h) - Math.max(last.y, w.y);
			if (overlap >= 0.5 * Math.min(last.h, w.h) && w.x >= last.x - w.h) {
				const x = Math.min(last.x, w.x);
				const y = Math.min(last.y, w.y);
				last.w = Math.max(last.x + last.w, w.x + w.w) - x;
				last.h = Math.max(last.y + last.h, w.y + w.h) - y;
				last.x = x;
				last.y = y;
				continue;
			}
		}
		out.push({ x: w.x, y: w.y, w: w.w, h: w.h });
	}
	return out;
}

/** The word range between two word indexes (either order), as `[from, to)`. */
export function spanRange(a: number, b: number): [number, number] {
	return [Math.min(a, b), Math.max(a, b) + 1];
}

/** A click at `(clientX, clientY)` as a point 0..1 of `box`; null outside it. */
export function pointIn(
	box: { left: number; top: number; width: number; height: number },
	clientX: number,
	clientY: number
): { x: number; y: number } | null {
	if (box.width <= 0 || box.height <= 0) return null;
	const x = (clientX - box.left) / box.width;
	const y = (clientY - box.top) / box.height;
	if (x < 0 || x > 1 || y < 0 || y > 1) return null;
	return { x: round4(x), y: round4(y) };
}

const round4 = (v: number) => Math.round(v * 10_000) / 10_000;

/** A short one-line excerpt (for labels). */
export function excerpt(s: string, max = 60): string {
	const one = s.replace(/\s+/g, ' ').trim();
	const chars = Array.from(one);
	return chars.length <= max ? one : `${chars.slice(0, max - 1).join('')}…`;
}

/** Longest note text the server accepts (characters). */
export const MAX_NOTE_CHARS = 2000;

/**
 * Invisible format characters the server refuses in notes (bidi overrides
 * and isolates, zero-width spaces and the like; joiners are allowed).
 */
const FORMAT_RANGES: [number, number][] = [
	[0xad, 0xad],
	[0x600, 0x605],
	[0x61c, 0x61c],
	[0x6dd, 0x6dd],
	[0x70f, 0x70f],
	[0x890, 0x891],
	[0x8e2, 0x8e2],
	[0x180e, 0x180e],
	[0x200b, 0x200b],
	[0x200e, 0x200f],
	[0x202a, 0x202e],
	[0x2060, 0x2064],
	[0x2066, 0x206f],
	[0xfeff, 0xfeff],
	[0xfff9, 0xfffb],
	[0x110bd, 0x110bd],
	[0x110cd, 0x110cd],
	[0x13430, 0x1343f],
	[0x1bca0, 0x1bca3],
	[0x1d173, 0x1d17a],
	[0xe0001, 0xe0001],
	[0xe0020, 0xe007f]
];

export function hasFormatControl(s: string): boolean {
	for (const ch of s) {
		const c = ch.codePointAt(0) ?? 0;
		if (FORMAT_RANGES.some(([lo, hi]) => c >= lo && c <= hi)) return true;
	}
	return false;
}

/**
 * The page a link to an annotation on `page` opens: the page itself, or the
 * document's last page when re-processing removed it. `pages`
 * unknown or zero: the page as stored.
 */
export function linkPage(page: number, pages: number | null | undefined): number {
	if (!pages || pages < 1) return page;
	return Math.min(page, pages);
}
