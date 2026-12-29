import { describe, expect, it } from 'vitest';
import { highlight, mentions, safeUrl } from './recall';

describe('recall highlighting', () => {
	it('marks every matched token, case-insensitively', () => {
		expect(highlight('DEWALT DWA11060 and dwa11060 blades', ['DWA11060'])).toEqual([
			{ text: 'DEWALT ', mark: false },
			{ text: 'DWA11060', mark: true },
			{ text: ' and ', mark: false },
			{ text: 'dwa11060', mark: true },
			{ text: ' blades', mark: false }
		]);
	});

	it('prefers the longer token and escapes regex characters', () => {
		expect(highlight('WDT 750 (WDT)', ['WDT', 'WDT 750'])).toEqual([
			{ text: 'WDT 750', mark: true },
			{ text: ' (', mark: false },
			{ text: 'WDT', mark: true },
			{ text: ')', mark: false }
		]);
		expect(highlight('a+b (x)', ['a+b'])[0]).toEqual({ text: 'a+b', mark: true });
	});

	it('leaves text alone without tokens', () => {
		expect(highlight('plain', [])).toEqual([{ text: 'plain', mark: false }]);
		expect(highlight('', ['x'])).toEqual([]);
		expect(mentions('Model 207089', ['207089'])).toBe(true);
		expect(mentions('Model 207089', ['X1'])).toBe(false);
	});

	it('links only to http(s) addresses', () => {
		expect(safeUrl('https://www.cpsc.gov/Recalls/x')).toBe('https://www.cpsc.gov/Recalls/x');
		expect(safeUrl('javascript:alert(1)')).toBeNull();
		expect(safeUrl('not a url')).toBeNull();
		expect(safeUrl(null)).toBeNull();
	});
});
