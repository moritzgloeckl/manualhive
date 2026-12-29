import { describe, expect, it } from 'vitest';
import { segments } from './highlight';

const marked = (text: string, ranges: [number, number][]) =>
	segments(text, ranges)
		.map((s) => (s.mark ? `[${s.text}]` : s.text))
		.join('');

describe('segments', () => {
	it('marks ranges', () => {
		expect(marked('E24 Drain blocked', [[0, 3]])).toBe('[E24] Drain blocked');
		expect(marked('Descale the appliance', [[0, 7]])).toBe('[Descale] the appliance');
	});

	it('uses code-point offsets, not UTF-16 units', () => {
		// "🔧" is two UTF-16 units but one code point.
		expect(
			marked('🔧 Entkalkung: Gerät entkalken', [
				[2, 12],
				[20, 29]
			])
		).toBe('🔧 [Entkalkung]: Gerät [entkalken]');
		expect(marked('détartrer 𝔸 détartrage', [[12, 22]])).toBe('détartrer 𝔸 [détartrage]');
	});

	it('merges overlaps, sorts and clamps', () => {
		expect(
			marked('abcdefgh', [
				[5, 20],
				[1, 3],
				[2, 4],
				[-2, 0]
			])
		).toBe('a[bcd]e[fgh]');
	});

	it('handles no ranges and empty text', () => {
		expect(segments('plain', [])).toEqual([{ text: 'plain', mark: false }]);
		expect(segments('', [[0, 2]])).toEqual([{ text: '', mark: false }]);
	});
});
