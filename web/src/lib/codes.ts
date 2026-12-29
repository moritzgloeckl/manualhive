import type { CodeCard } from './api/types';

/**
 * Error-code keys, as on the server (`manualhive_core::normalize_code`): letters and digits only; `ERROR`/`FEHLER`/`ERR` become `ERR`;
 * otherwise a letter prefix (letters that do not look like digits) and a
 * number part whose look-alikes fold to digits (O→0, S→5, I/i/l→1, B→8,
 * Z→2) without leading zeros. `F-05`, `FOS`, `f05` → `F5`; `Err 5` → `ERR5`;
 * `F.28` → `F28`. Two-part codes (`F5 E1`, `F5E1`, `F05-E01`) → `F5E1`.
 * Other inputs give their letters and digits uppercased (display codes:
 * `dE` → `DE`, `4C` → `4C`).
 */
export function normalizeCode(input: string): string {
	const alnum = input.replace(/[^A-Za-z0-9]/g, '');
	const parts = splitCode(alnum);
	if (parts) return parts.prefix + parts.digits;
	return twoPartKey(alnum) ?? alnum.toUpperCase();
}

/**
 * Prefixes of two letters or fewer that never start a two-part code, as on
 * the server (`STOP_PREFIXES` and `TECH_PREFIXES` in
 * `crates/core/src/codes.rs`).
 */
const LISTED_PREFIXES = new Set([
	'AB',
	'AM',
	'AN',
	'AS',
	'AT',
	'AU',
	'BY',
	'CA',
	'DA',
	'DE',
	'DO',
	'DU',
	'EL',
	'EN',
	'ES',
	'ET',
	'GO',
	'IF',
	'IL',
	'IM',
	'IN',
	'IS',
	'IT',
	'LA',
	'LE',
	'ME',
	'MY',
	'NE',
	'NO',
	'NR',
	'OF',
	'OK',
	'ON',
	'OR',
	'SO',
	'TO',
	'UN',
	'UP',
	'US',
	'WE',
	'ZU',
	'CH',
	'CR',
	'DN',
	'IP',
	'KW',
	'LR',
	'MP',
	'PC',
	'PM',
	'PN',
	'SR'
]);
const TWO_PART = /^([A-Za-z]{1,2})([0-9]{1,2})([A-Za-z]{1,2})([0-9]{1,2})$/;

/**
 * The key of a two-part code (letters and digits only): two letter-prefix +
 * digits parts (prefixes of 1–2 letters, numbers of 1–2 digits, different
 * prefixes, neither a listed word), each without leading zeros.
 */
function twoPartKey(alnum: string): string | null {
	const m = TWO_PART.exec(alnum);
	if (!m) return null;
	const [p1, d1, p2, d2] = [m[1].toUpperCase(), m[2], m[3].toUpperCase(), m[4]];
	if (p1 === p2 || LISTED_PREFIXES.has(p1) || LISTED_PREFIXES.has(p2)) return null;
	if (alnum.toUpperCase() === 'H2O2') return null;
	const trim = (d: string) => d.replace(/^0+/, '') || '0';
	return p1 + trim(d1) + p2 + trim(d2);
}

/**
 * Whether a search word is written like a short display code (`dE`, `UE`,
 * `4C`, `L`): one or two letters and digits with a letter (a digit, if any,
 * first), every letter a capital or a lowercase letter followed by a
 * capital; not `A` or `I`. As the
 * server's `query_display_code_key` (minus words that are codes anyway).
 */
export function looksLikeDisplayCode(word: string): boolean {
	if (!/^[A-Za-z0-9]{1,2}$/.test(word) || !/[A-Za-z]/.test(word)) return false;
	if (/[0-9]/.test(word) && !/^[0-9]/.test(word)) return false; // `E5`: an ordinary code
	if (word === 'A' || word === 'I') return false;
	const letters = word.replace(/[^A-Za-z]/g, '');
	const caps = letters === letters.toUpperCase();
	const lowThenCaps =
		letters.length >= 2 &&
		/[a-z]/.test(letters[0]) &&
		letters.slice(1) === letters.slice(1).toUpperCase();
	return caps || lowThenCaps;
}

const FOLD: Record<string, string> = {
	O: '0',
	o: '0',
	S: '5',
	s: '5',
	I: '1',
	i: '1',
	l: '1',
	B: '8',
	b: '8',
	Z: '2',
	z: '2'
};
const ERR_WORDS = ['FEHLER', 'ERROR', 'ERR'];

function isConfusable(c: string): boolean {
	return c in FOLD;
}

function splitCode(alnum: string): { prefix: string; digits: string } | null {
	if (!/^[A-Za-z]/.test(alnum)) return null;
	const upper = alnum.toUpperCase();
	let prefix: string;
	let num: string;
	const word = ERR_WORDS.find((w) => upper.startsWith(w) && alnum.length > w.length);
	if (word) {
		prefix = 'ERR';
		num = alnum.slice(word.length);
	} else {
		let split = alnum.length;
		for (let i = 1; i < alnum.length; i++) {
			const c = alnum[i];
			if (!/[A-Za-z]/.test(c) || isConfusable(c)) {
				split = i;
				break;
			}
		}
		prefix = upper.slice(0, split);
		num = alnum.slice(split);
	}
	if (prefix.length > 3 || num.length === 0 || num.length > 4) return null;
	let folded = '';
	for (const c of num) {
		if (/[0-9]/.test(c)) folded += c;
		else if (isConfusable(c)) folded += FOLD[c];
		else return null;
	}
	const trimmed = folded.replace(/^0+/, '');
	return { prefix, digits: trimmed || '0' };
}

/**
 * Whether a search query looks like one error code (`E24`, `F-05`, `Err 5`,
 * `e 24`, `F.28`, `F5 E1`, `F5E1`) or a display code written like one
 * (`dE`, `UE`, `4C`, `L`), so the cross-device code panel is worth asking
 * for. The server decides for good (`/api/codes/{code}` answers `key: null`
 * otherwise).
 */
export function looksLikeCode(query: string): boolean {
	let q = query.trim().replace(/^[("'[]+|[)"'\].,;:!?]+$/g, '');
	if (looksLikeDisplayCode(q)) return true;
	// `F.28`: a dot right after the letters.
	q = q.replace(/^([A-Za-z]{1,3})\.(?=[0-9])/, '$1');
	if (q.length < 2 || q.length > 12) return false;
	if (!/^[A-Za-z]/.test(q) || !/[0-9]/.test(q)) return false;
	if (!/^[A-Za-z0-9 :\-–]+$/.test(q)) return false;
	const separators = (q.match(/[\s:\-–]/g) ?? []).length;
	const words = q.split(/[\s:\-–]/).filter(Boolean);
	const alnum = q.replace(/[^A-Za-z0-9]/g, '');
	if (q.split(/\s+/).length <= 2 && splitCode(alnum) !== null) return true;
	// A two-part code, with at most one separator, between its parts.
	const m = TWO_PART.exec(alnum);
	return (
		twoPartKey(alnum) !== null &&
		m !== null &&
		(separators === 0 || (separators === 1 && words[0].length === m[1].length + m[2].length))
	);
}

export type CardFilter = 'all' | 'exact' | 'prefix' | 'none';

/**
 * The cards matching what was typed on the keypad (hidden cards left out):
 * nothing typed → all; else exact key matches (`E2` shows E2, never E24 or
 * E20; `E02` shows E2); else, while typing, cards whose code starts with
 * what was typed (`E` → every E code, `E0` → E01).
 */
export function filterCards(
	cards: CodeCard[],
	typed: string
): { mode: CardFilter; cards: CodeCard[] } {
	const visible = cards.filter((c) => c.status !== 'hidden');
	const t = typed.replace(/[^A-Za-z0-9]/g, '').toUpperCase();
	if (!t) return { mode: 'all', cards: visible };
	const key = normalizeCode(t);
	const exact = visible.filter((c) => c.code_key === key);
	if (exact.length) return { mode: 'exact', cards: exact };
	const prefix = visible.filter(
		(c) =>
			c.code_key.startsWith(key) ||
			c.code_key.startsWith(t) ||
			c.code
				.replace(/[^A-Za-z0-9]/g, '')
				.toUpperCase()
				.startsWith(t)
	);
	return prefix.length ? { mode: 'prefix', cards: prefix } : { mode: 'none', cards: [] };
}
