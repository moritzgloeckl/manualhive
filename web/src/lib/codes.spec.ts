import { describe, expect, it } from 'vitest';
import type { CodeCard } from './api/types';
import { filterCards, looksLikeCode, normalizeCode } from './codes';

function card(id: number, code: string, status: CodeCard['status'] = 'suggested'): CodeCard {
	return {
		id,
		device_id: null,
		document_id: 1,
		page_no: 3,
		code,
		code_key: normalizeCode(code),
		meaning: '',
		remedy: '',
		status,
		origin: 'extracted',
		user_edited: false,
		lang: 'en',
		created_at: 0,
		updated_at: 0
	};
}

describe('normalizeCode (same keys as the server)', () => {
	it('folds look-alikes in the number part and drops leading zeros', () => {
		for (const c of ['F05', 'F-05', 'FOS', 'FO5', 'F0S', 'f-o5', 'F5', 'F 05']) {
			expect(normalizeCode(c), c).toBe('F5');
		}
		expect(normalizeCode('E05')).toBe('E5');
		expect(normalizeCode('E0')).toBe('E0');
		expect(normalizeCode('E00')).toBe('E0');
		expect(normalizeCode('E24')).toBe('E24');
		expect(normalizeCode('e-24')).toBe('E24');
	});
	it('keys error words as ERR', () => {
		for (const c of ['Err 5', 'ERR-5', 'Error 5', 'error5', 'Fehler 5', 'ERR05']) {
			expect(normalizeCode(c), c).toBe('ERR5');
		}
	});
	it('keeps prefixes with look-alike letters as the server does', () => {
		expect(normalizeCode('ECO 2')).toBe('EC2');
		expect(normalizeCode('SB 12')).toBe('S812');
	});
	it('keys dotted and two-part codes with or without their separator', () => {
		for (const c of ['F.28', 'F28', 'f 28', 'F-28']) expect(normalizeCode(c), c).toBe('F28');
		for (const c of ['F5 E1', 'F5E1', 'f5e1', 'F05-E01', 'F05E01']) {
			expect(normalizeCode(c), c).toBe('F5E1');
		}
		// Not two-part: the same prefix twice, listed words, long parts.
		expect(normalizeCode('E01E02')).toBe('E01E02');
		expect(normalizeCode('DE05F2')).toBe('DE05F2');
		expect(normalizeCode('WM14T391')).toBe('WM14T391');
		expect(normalizeCode('H2O2')).toBe('H202'); // as the server: H + look-alikes
	});
	it('keys display codes by their letters and digits', () => {
		expect(normalizeCode('dE')).toBe('DE');
		expect(normalizeCode('UE')).toBe('UE');
		expect(normalizeCode('4C')).toBe('4C');
		expect(normalizeCode('L')).toBe('L');
	});
	it('leaves inputs that are not code-shaped uppercased', () => {
		expect(normalizeCode('E')).toBe('E');
		expect(normalizeCode('ER')).toBe('ER');
		expect(normalizeCode('descale')).toBe('DESCALE');
		expect(normalizeCode('WM-10000')).toBe('WM10000');
	});
});

describe('filterCards', () => {
	const cards = [
		card(1, 'E2'),
		card(2, 'E20'),
		card(3, 'E24'),
		card(4, 'E01'),
		card(5, 'Err 5', 'confirmed'),
		card(6, 'F-03'),
		card(7, 'E15', 'hidden')
	];
	const ids = (typed: string) => filterCards(cards, typed).cards.map((c) => c.id);

	it('shows all visible cards when nothing is typed', () => {
		expect(filterCards(cards, '')).toMatchObject({ mode: 'all' });
		expect(ids('')).toEqual([1, 2, 3, 4, 5, 6]);
	});
	it('matches exactly: E2 is not E24 or E20', () => {
		expect(filterCards(cards, 'E2').mode).toBe('exact');
		expect(ids('E2')).toEqual([1]);
		expect(ids('E02')).toEqual([1]);
		expect(ids('E24')).toEqual([3]);
		expect(ids('ERR5')).toEqual([5]);
		expect(ids('F03')).toEqual([6]);
		expect(ids('FO3')).toEqual([6]);
	});
	it('narrows by prefix while typing', () => {
		expect(filterCards(cards, 'E').mode).toBe('prefix');
		expect(ids('E')).toEqual([1, 2, 3, 4, 5]);
		expect(ids('E0')).toEqual([4]);
		expect(ids('ER')).toEqual([5]);
	});
	it('finds display, dotted and two-part codes typed either way', () => {
		const more = [
			card(10, 'dE'),
			card(11, '4C'),
			card(12, 'F5 E1'),
			card(13, 'F.28'),
			card(14, 'L')
		];
		const got = (typed: string) => filterCards(more, typed).cards.map((c) => c.id);
		expect(got('dE')).toEqual([10]);
		expect(got('de')).toEqual([10]);
		expect(got('4c')).toEqual([11]);
		expect(got('F5E1')).toEqual([12]);
		expect(got('F5 E1')).toEqual([12]);
		expect(got('F05E01')).toEqual([12]);
		expect(got('F28')).toEqual([13]);
		expect(got('L')).toEqual([14]);
	});
	it('says when nothing matches and never shows hidden cards', () => {
		expect(filterCards(cards, 'H9')).toEqual({ mode: 'none', cards: [] });
		expect(ids('E15')).toEqual([]);
	});
});

describe('looksLikeCode', () => {
	it('accepts single codes', () => {
		for (const q of ['E24', 'e24', 'F-05', 'Err 5', 'E 24', ' E2 ', '(E24)', 'Fehler 7']) {
			expect(looksLikeCode(q), q).toBe(true);
		}
	});
	it('accepts dotted and two-part codes with or without their separator', () => {
		for (const q of ['F.28', 'F28', 'S.42', 'F5 E1', 'F5E1', 'f5e1', 'F5-E1', 'F05 E01']) {
			expect(looksLikeCode(q), q).toBe(true);
		}
	});
	it('accepts display codes written like one', () => {
		for (const q of ['dE', 'UE', 'LE', '4C', '5E', 'L', 'tE', 'OE']) {
			expect(looksLikeCode(q), q).toBe(true);
		}
	});
	it('rejects words, phrases and numbers', () => {
		for (const q of [
			'descale',
			'WMA',
			'USB',
			'de',
			'le',
			'Le',
			'An',
			'A',
			'I',
			'24',
			'drain pump E24',
			'WM-10000',
			'E2.4',
			'V1.2',
			'F5  E1',
			'E1E2',
			'WM14T391',
			''
		]) {
			expect(looksLikeCode(q), q).toBe(false);
		}
	});
});
