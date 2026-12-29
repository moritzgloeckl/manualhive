import { describe, expect, it } from 'vitest';
import type { Quad } from './geometry';
import {
	cleanOriginals,
	move,
	nudge,
	NUDGE,
	NUDGE_BIG,
	originalName,
	removeAt,
	replaceAt,
	scanFileName,
	setCorner
} from './pages';

const Q: Quad = [
	{ x: 0.1, y: 0.1 },
	{ x: 0.9, y: 0.1 },
	{ x: 0.9, y: 0.9 },
	{ x: 0.1, y: 0.9 }
];

describe('page list', () => {
	it('moves, removes and replaces pages', () => {
		expect(move(['a', 'b', 'c'], 0, 2)).toEqual(['b', 'c', 'a']);
		expect(move(['a', 'b', 'c'], 2, 1)).toEqual(['a', 'c', 'b']);
		expect(move(['a', 'b', 'c'], 0, -1)).toEqual(['a', 'b', 'c']);
		expect(move(['a', 'b', 'c'], 5, 0)).toEqual(['a', 'b', 'c']);
		expect(removeAt(['a', 'b', 'c'], 1)).toEqual(['a', 'c']);
		expect(replaceAt(['a', 'b', 'c'], 1, 'x')).toEqual(['a', 'x', 'c']);
	});
});

describe('corner keyboard adjustment', () => {
	it('arrow keys move the focused corner, Shift moves further', () => {
		const right = nudge(Q, 0, 'ArrowRight')!;
		expect(right[0].x).toBeCloseTo(0.1 + NUDGE);
		expect(right[1]).toEqual(Q[1]);
		const up = nudge(Q, 2, 'ArrowUp', true)!;
		expect(up[2].y).toBeCloseTo(0.9 - NUDGE_BIG);
		expect(nudge(Q, 0, 'Enter')).toBeNull();
	});

	it('corners stay inside the image', () => {
		let q = Q;
		for (let i = 0; i < 20; i++) q = nudge(q, 0, 'ArrowLeft', true)!;
		expect(q[0].x).toBe(0);
		expect(setCorner(Q, 3, { x: 1.4, y: -2 })[3]).toEqual({ x: 1, y: 0 });
	});
});

describe('names', () => {
	it('scan and original photo names', () => {
		expect(scanFileName(new Date(2026, 11, 10, 9, 5))).toBe('Scan 2026-12-10 09-05.pdf');
		expect(originalName(3, 'image/jpeg')).toBe('page-03-photo.jpg');
		expect(originalName(12, 'image/HEIC')).toBe('page-12-photo.heic');
		expect(originalName(1, '')).toBe('page-01-photo.img');
	});
});

describe('cleanOriginals', () => {
	it('keeps cleanable photos and counts the ones left out', () => {
		const jpeg = new Uint8Array([0xff, 0xd8, 1]);
		const heic = new Uint8Array([0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70]);
		const strip = (b: Uint8Array) => (b[0] === 0xff ? b.slice(0, 2) : null);
		const { originals, skipped } = cleanOriginals(
			[
				{ data: jpeg, mime: 'image/jpeg', modified: 0 },
				{ data: heic, mime: 'image/heic', modified: 0 },
				{ data: jpeg, mime: '', modified: 1000 }
			],
			strip
		);
		expect(skipped).toBe(1);
		expect(originals.map((o) => o.name)).toEqual(['page-01-photo.jpg', 'page-03-photo.img']);
		expect(originals[1].mime).toBe('application/octet-stream');
		expect(originals[1].modified.getTime()).toBe(1000);
		expect(originals[0].data).toEqual(new Uint8Array([0xff, 0xd8]));
		expect(cleanOriginals([], strip)).toEqual({ originals: [], skipped: 0 });
	});
});
