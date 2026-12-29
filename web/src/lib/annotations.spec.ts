import { describe, expect, it } from 'vitest';
import {
	excerpt,
	hasFormatControl,
	linkPage,
	lineRects,
	pointIn,
	quoteOf,
	spanRange,
	wordRange,
	wordText
} from './annotations';
import type { WordBox } from './api/types';

function line(y: number, text: string): WordBox[] {
	let x = 0.05;
	return text.split(' ').map((t) => {
		const w = 0.012 * t.length;
		const b = { t, x, y, w, h: 0.02 };
		x += w + 0.01;
		return b;
	});
}

const words = [...line(0.1, 'Error E24 means'), ...line(0.15, 'Clean the filter.')];

describe('annotations', () => {
	it('lays the words out as text with line breaks', () => {
		const t = wordText(words);
		expect(t.text).toBe('Error E24 means\nClean the filter.');
		expect(t.starts).toEqual([0, 6, 10, 16, 22, 26]);
		expect(t.ends[5]).toBe(t.text.length);
	});

	it('maps a selection to the words it touches', () => {
		const t = wordText(words);
		const at = (s: string) => t.text.indexOf(s);
		expect(wordRange(t, at('the'), at('the') + 3)).toEqual([4, 5]);
		// Partly selected words count; reversed selections too.
		expect(wordRange(t, at('rror'), at('E24') + 1)).toEqual([0, 2]);
		expect(wordRange(t, at('filter') + 2, at('means'))).toEqual([2, 6]);
		// Only a space, or nothing: no words.
		expect(wordRange(t, 5, 6)).toBeNull();
		expect(wordRange(t, 3, 3)).toBeNull();
		expect(quoteOf(words, 3, 6)).toBe('Clean the filter.');
		expect(spanRange(5, 3)).toEqual([3, 6]);
	});

	it('joins boxes per line', () => {
		const r = lineRects(words, 1, 5);
		expect(r).toHaveLength(2);
		expect(r[0].x).toBeCloseTo(words[1].x);
		expect(r[0].x + r[0].w).toBeCloseTo(words[2].x + words[2].w);
		expect(r[1].y).toBeCloseTo(0.15);
	});

	it('turns a click into a page point', () => {
		const box = { left: 100, top: 50, width: 400, height: 600 };
		expect(pointIn(box, 300, 350)).toEqual({ x: 0.5, y: 0.5 });
		expect(pointIn(box, 99, 350)).toBeNull();
		expect(pointIn({ ...box, width: 0 }, 100, 50)).toBeNull();
	});

	it('shortens labels and finds hidden direction marks', () => {
		expect(excerpt('a  b\nc')).toBe('a b c');
		expect(excerpt('x'.repeat(70), 10)).toBe('xxxxxxxxx…');
		expect(hasFormatControl('pay ‮gnp.exe')).toBe(true);
		expect(hasFormatControl('zero​width')).toBe(true);
		expect(hasFormatControl('👨‍🔧 Grüße')).toBe(false);
	});
});

describe('linkPage', () => {
	it('opens the last page when the annotated page was removed', () => {
		expect(linkPage(3, 10)).toBe(3);
		expect(linkPage(12, 10)).toBe(10);
		expect(linkPage(4, null)).toBe(4);
		expect(linkPage(4, 0)).toBe(4);
	});
});
