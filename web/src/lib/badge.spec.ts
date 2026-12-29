import { describe, expect, it } from 'vitest';
import { badgeKind, ICON_EMOJIS, isIconEmoji } from './badge';

describe('badgeKind', () => {
	it('prefers the photo, then the emoji, then the monogram', () => {
		expect(badgeKind({ photo: '/p', emoji: '☕' })).toBe('photo');
		expect(badgeKind({ photo: null, emoji: '☕' })).toBe('emoji');
		expect(badgeKind({ emoji: '  ' })).toBe('monogram');
		expect(badgeKind({})).toBe('monogram');
	});

	it('offers about forty distinct emojis that fit the server limit', () => {
		expect(ICON_EMOJIS.length).toBeGreaterThanOrEqual(40);
		expect(new Set(ICON_EMOJIS).size).toBe(ICON_EMOJIS.length);
		for (const e of ICON_EMOJIS) expect(new TextEncoder().encode(e).length).toBeLessThanOrEqual(16);
	});
});

describe('isIconEmoji', () => {
	it('accepts emojis and nothing, rejects words', () => {
		for (const e of ICON_EMOJIS) expect(isIconEmoji(e)).toBe(true);
		expect(isIconEmoji('')).toBe(true);
		expect(isIconEmoji('Ab')).toBe(false);
		expect(isIconEmoji('☕ x')).toBe(false);
		expect(isIconEmoji('Ä')).toBe(false);
		expect(isIconEmoji('☕☕☕☕☕☕')).toBe(false);
	});
});
