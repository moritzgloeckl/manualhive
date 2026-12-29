import { Script } from 'node:vm';
import { describe, expect, it } from 'vitest';
import {
	bookmarklet,
	formatTimestamp,
	looksLikeVideo,
	parseTimestamp,
	parseTimestampLine,
	parseTimestampLines,
	timestampLines
} from './links';

describe('timestamps', () => {
	it('parses the usual spellings', () => {
		expect(parseTimestamp('3:12')).toBe(192);
		expect(parseTimestamp('03:12')).toBe(192);
		expect(parseTimestamp('1:02:03')).toBe(3723);
		expect(parseTimestamp('75')).toBe(75);
		for (const bad of ['', '3:60', '1:60:00', 'a:12', '1:2:3:4', '3:', ':12', '100:00:00'])
			expect(parseTimestamp(bad), bad).toBeNull();
	});

	it('formats like the server', () => {
		expect(formatTimestamp(192)).toBe('3:12');
		expect(formatTimestamp(5)).toBe('0:05');
		expect(formatTimestamp(3723)).toBe('1:02:03');
	});

	it('splits lines into label and time', () => {
		expect(parseTimestampLine('Descaling — 03:12')).toEqual({ label: 'Descaling', seconds: 192 });
		expect(parseTimestampLine('03:12 Descaling')).toEqual({ label: 'Descaling', seconds: 192 });
		expect(parseTimestampLine('• Filter (1:02:03)')).toEqual({ label: 'Filter', seconds: 3723 });
		expect(parseTimestampLine('no time here')).toBeNull();
		const parsed = parseTimestampLines('Descaling - 3:12\n\nnothing\n0:30 Intro');
		expect(parsed.timestamps).toEqual([
			{ label: 'Descaling', seconds: 192 },
			{ label: 'Intro', seconds: 30 }
		]);
		expect(parsed.bad).toEqual([3]);
		expect(timestampLines([{ label: 'Descaling', seconds: 192, time: '3:12', url: 'x' }])).toBe(
			'Descaling — 3:12'
		);
	});
});

describe('links', () => {
	it('recognises videos', () => {
		expect(looksLikeVideo('https://www.youtube.com/watch?v=abc')).toBe(true);
		expect(looksLikeVideo('https://youtu.be/abc')).toBe(true);
		expect(looksLikeVideo('https://vimeo.com/123')).toBe(true);
		expect(looksLikeVideo('https://example.com/clip.MP4')).toBe(true);
		expect(looksLikeVideo('https://notyoutube.com/watch')).toBe(false);
		expect(looksLikeVideo('https://example.com/manual')).toBe(false);
		expect(looksLikeVideo('not a url')).toBe(false);
	});

	it('builds a bookmarklet for this instance', () => {
		const href = bookmarklet('https://ha.local/api/hassio_ingress/abc/import');
		expect(href.startsWith('javascript:')).toBe(true);
		const code = decodeURI(href.slice('javascript:'.length));
		expect(code).toContain('"https://ha.local/api/hassio_ingress/abc/import"');
		expect(code).toContain('encodeURIComponent(location.href)');
		// It is valid JavaScript (compiled, not run).
		expect(() => new Script(code)).not.toThrow();
	});
});
