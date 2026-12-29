import { describe, expect, it } from 'vitest';
import { formatLanguageMap, isOtherLanguage, languageName, otherLanguagePages } from './languages';

const runs = [
	{ lang: 'de', from: 1, to: 42 },
	{ lang: null, from: 43, to: 43 },
	{ lang: 'en', from: 44, to: 84 },
	{ lang: 'fr', from: 85, to: 85 }
];

describe('languages', () => {
	it('names languages', () => {
		expect(languageName('de')).toBe('German');
		expect(languageName('nb')).toBe('Norwegian');
		expect(languageName('xx')).toBe('XX');
	});

	it('formats the language map', () => {
		expect(formatLanguageMap(runs)).toBe('DE p. 1–42 · EN p. 44–84 · FR p. 85');
		expect(formatLanguageMap([{ lang: null, from: 1, to: 3 }])).toBe('');
		expect(formatLanguageMap([])).toBe('');
	});

	it('tells other-language pages', () => {
		expect(isOtherLanguage('de', 'en')).toBe(true);
		expect(isOtherLanguage('en', 'en')).toBe(false);
		expect(isOtherLanguage(null, 'en')).toBe(false);
		expect(isOtherLanguage('de', null)).toBe(false);
		expect(isOtherLanguage('nb', 'no')).toBe(false);
		const other = otherLanguagePages(runs, 'en');
		expect(other.size).toBe(43);
		expect(other.has(1) && other.has(42) && other.has(85)).toBe(true);
		expect(other.has(43) || other.has(44)).toBe(false);
		expect(otherLanguagePages(runs, null).size).toBe(0);
	});
});
