import { describe, expect, it } from 'vitest';
import { pageLanguage, speechChunks, voiceFor } from './readaloud';

describe('read-aloud', () => {
	it('finds the language of a page', () => {
		const map = [
			{ lang: 'de', from: 1, to: 10 },
			{ lang: null, from: 11, to: 11 },
			{ lang: 'en', from: 12, to: 20 }
		];
		expect(pageLanguage(map, 3, 'en')).toBe('de');
		expect(pageLanguage(map, 15, null)).toBe('en');
		expect(pageLanguage(map, 11, 'fr')).toBe('fr');
		expect(pageLanguage([], 1, null)).toBe(null);
	});

	it('cuts text at sentence ends', () => {
		expect(speechChunks('  ')).toEqual([]);
		expect(speechChunks('Open the door.\n Remove the filter!', 20)).toEqual([
			'Open the door.',
			'Remove the filter!'
		]);
		expect(speechChunks('Short. Text.', 100)).toEqual(['Short. Text.']);
		const long = 'word '.repeat(100).trim();
		const parts = speechChunks(long, 50);
		expect(parts.every((p) => p.length <= 50)).toBe(true);
		expect(parts.join(' ')).toBe(long);
	});

	it('picks a voice for the language', () => {
		const voices = [
			{ lang: 'en-US', default: true },
			{ lang: 'de-DE', default: false },
			{ lang: 'de_AT', default: false }
		];
		expect(voiceFor(voices, 'de')).toBe(1);
		expect(voiceFor(voices, 'en')).toBe(0);
		expect(voiceFor(voices, 'fr')).toBe(-1);
		expect(voiceFor(voices, null)).toBe(-1);
	});
});
