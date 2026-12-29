/** One piece of a text, marked when it is one of the matched tokens. */
export interface Piece {
	text: string;
	mark: boolean;
}

function escapeRe(s: string): string {
	return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/**
 * Splits `text` into pieces, marking every occurrence of the `tokens` the
 * recall matcher found (case-insensitive; longer tokens first). Plain text
 * only: the caller renders the pieces, nothing is parsed as HTML.
 */
export function highlight(text: string, tokens: string[]): Piece[] {
	const words = [...new Set(tokens.map((t) => t.trim()).filter((t) => t.length >= 2))].sort(
		(a, b) => b.length - a.length
	);
	if (!text) return [];
	if (!words.length) return [{ text, mark: false }];
	const re = new RegExp(`(${words.map(escapeRe).join('|')})`, 'gi');
	const out: Piece[] = [];
	let last = 0;
	for (const m of text.matchAll(re)) {
		const at = m.index ?? 0;
		if (at > last) out.push({ text: text.slice(last, at), mark: false });
		out.push({ text: m[0], mark: true });
		last = at + m[0].length;
	}
	if (last < text.length) out.push({ text: text.slice(last), mark: false });
	return out;
}

/** Whether any token occurs in `text`. */
export function mentions(text: string, tokens: string[]): boolean {
	return highlight(text, tokens).some((p) => p.mark);
}

/** Only http(s) links are shown as links. */
export function safeUrl(url: string | null): string | null {
	if (!url) return null;
	try {
		const u = new URL(url);
		return u.protocol === 'https:' || u.protocol === 'http:' ? u.href : null;
	} catch {
		return null;
	}
}
