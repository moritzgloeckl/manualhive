import { describe, expect, it } from 'vitest';
import {
	defaultQuad,
	homography,
	invert,
	isConvex,
	orderCorners,
	outputSize,
	polygonArea,
	project,
	type Mat3,
	type Quad
} from './geometry';
import { enhance, warpPerspective } from './warp';
import type { Raster } from './detect';

const SQUARE: Quad = [
	{ x: 0, y: 0 },
	{ x: 1, y: 0 },
	{ x: 1, y: 1 },
	{ x: 0, y: 1 }
];

describe('perspective transform', () => {
	const src: Quad = [
		{ x: 12, y: 30 },
		{ x: 410, y: 8 },
		{ x: 470, y: 380 },
		{ x: 40, y: 300 }
	];
	const dst: Quad = [
		{ x: 0, y: 0 },
		{ x: 300, y: 0 },
		{ x: 300, y: 400 },
		{ x: 0, y: 400 }
	];

	it('maps each source corner onto its target corner', () => {
		const h = homography(src, dst)!;
		expect(h).not.toBeNull();
		for (let i = 0; i < 4; i++) {
			const p = project(h, src[i]);
			expect(p.x).toBeCloseTo(dst[i].x, 6);
			expect(p.y).toBeCloseTo(dst[i].y, 6);
		}
	});

	it('keeps straight lines straight (the midpoint of a side stays on that side)', () => {
		const h = homography(src, dst)!;
		const mid = { x: (src[0].x + src[1].x) / 2, y: (src[0].y + src[1].y) / 2 };
		const p = project(h, mid);
		expect(p.y).toBeCloseTo(0, 6);
		expect(p.x).toBeGreaterThan(0);
		expect(p.x).toBeLessThan(300);
	});

	it('is a projective map, not an affine one (equal steps are not kept)', () => {
		const h = homography(src, dst)!;
		expect(Math.abs(h[6]) + Math.abs(h[7])).toBeGreaterThan(1e-6);
	});

	it('the inverse maps back', () => {
		const h = homography(src, dst)!;
		const inv = invert(h)!;
		const back = homography(dst, src)!;
		const p = { x: 123, y: 210 };
		const q = project(inv, project(h, p));
		expect(q.x).toBeCloseTo(p.x, 6);
		expect(q.y).toBeCloseTo(p.y, 6);
		// invert(H) equals the homography solved the other way round (up to scale).
		const norm = (m: Mat3) => m.map((v) => v / m[8]);
		norm(inv).forEach((v, i) => expect(v).toBeCloseTo(norm(back)[i], 6));
	});

	it('the identity for equal quads', () => {
		const h = homography(SQUARE, SQUARE)!;
		[1, 0, 0, 0, 1, 0, 0, 0, 1].forEach((v, i) => expect(h[i]).toBeCloseTo(v, 9));
	});

	it('refuses degenerate corners (three on a line)', () => {
		const bad: Quad = [
			{ x: 0, y: 0 },
			{ x: 1, y: 0 },
			{ x: 2, y: 0 },
			{ x: 0, y: 1 }
		];
		expect(homography(bad, SQUARE)).toBeNull();
		expect(invert([1, 2, 3, 2, 4, 6, 0, 0, 1])).toBeNull();
	});
});

describe('quad helpers', () => {
	it('orders corners clockwise from the top left', () => {
		const q = orderCorners([
			{ x: 10, y: 90 },
			{ x: 95, y: 5 },
			{ x: 0, y: 2 },
			{ x: 100, y: 99 }
		]);
		expect(q).toEqual([
			{ x: 0, y: 2 },
			{ x: 95, y: 5 },
			{ x: 100, y: 99 },
			{ x: 10, y: 90 }
		]);
		expect(isConvex(q)).toBe(true);
	});

	it('detects a twisted (self-crossing) quad', () => {
		const twisted: Quad = [SQUARE[0], SQUARE[2], SQUARE[1], SQUARE[3]];
		expect(isConvex(twisted)).toBe(false);
	});

	it('area, default frame and output size', () => {
		expect(polygonArea(SQUARE)).toBe(1);
		const d = defaultQuad(200, 100, 0.1);
		expect(d[0]).toEqual({ x: 20, y: 10 });
		expect(d[2]).toEqual({ x: 180, y: 90 });
		const q: Quad = [
			{ x: 0, y: 0 },
			{ x: 1000, y: 50 },
			{ x: 980, y: 1400 },
			{ x: 20, y: 1414 }
		];
		const s = outputSize(q, 700);
		expect(Math.max(s.width, s.height)).toBe(700);
		expect(s.width / s.height).toBeCloseTo(1001.25 / 1414, 2);
	});
});

function solid(w: number, h: number, f: (x: number, y: number) => number): Raster {
	const data = new Uint8ClampedArray(w * h * 4);
	for (let y = 0; y < h; y++)
		for (let x = 0; x < w; x++) {
			const v = f(x, y);
			data.set([v, v, v, 255], (y * w + x) * 4);
		}
	return { width: w, height: h, data };
}

describe('warpPerspective', () => {
	it('flattens a tilted quadrilateral into an upright rectangle', () => {
		// Left half of the quad dark, right half light, split along the line
		// through the midpoints of its top and bottom sides.
		const quad: Quad = [
			{ x: 30, y: 20 },
			{ x: 170, y: 40 },
			{ x: 160, y: 180 },
			{ x: 50, y: 170 }
		];
		const midTop = { x: 100, y: 30 };
		const midBottom = { x: 105, y: 175 };
		const src = solid(200, 200, (x, y) => {
			const side =
				(midBottom.x - midTop.x) * (y - midTop.y) - (midBottom.y - midTop.y) * (x - midTop.x);
			return side > 0 ? 20 : 230;
		});
		const out = warpPerspective(src, quad, 80, 100);
		expect(out.width).toBe(80);
		expect(out.height).toBe(100);
		const at = (x: number, y: number) => out.data[(y * 80 + x) * 4];
		// The dividing line maps to a straight line near the middle (projective
		// maps keep lines, not midpoints), so check well away from it.
		for (const y of [5, 50, 95]) {
			expect(at(5, y)).toBeLessThan(40);
			expect(at(75, y)).toBeGreaterThan(210);
		}
	});

	it('maps the corners of the output onto the corners of the quad', () => {
		const quad: Quad = [
			{ x: 10.5, y: 10.5 },
			{ x: 90.5, y: 20.5 },
			{ x: 80.5, y: 90.5 },
			{ x: 20.5, y: 80.5 }
		];
		// Brightness encodes x, so the sampled value tells where it came from.
		const src = solid(100, 100, (x) => x * 2);
		const out = warpPerspective(src, quad, 50, 50);
		expect(out.data[0]).toBeCloseTo(2 * 10.6, -1);
		expect(out.data[(49 * 50 + 49) * 4]).toBeCloseTo(2 * 80, -1.5);
		expect(out.data[3]).toBe(255);
	});
});

describe('enhance', () => {
	// Grey paper with a shadow across it, and dark print.
	const page = () =>
		solid(200, 150, (x, y) => {
			const paper = 170 - x * 0.35; // 170 on the left, ~100 on the right (shadow)
			const print = y % 30 < 4 && x > 20 && x < 180;
			return print ? paper * 0.3 : paper;
		});
	const lum = (r: Raster, x: number, y: number) => r.data[(y * r.width + x) * 4];

	it('whitens paper evenly and keeps print dark', () => {
		const r = enhance(page(), 'gray');
		expect(lum(r, 10, 15)).toBeGreaterThan(245);
		expect(lum(r, 190, 15)).toBeGreaterThan(245);
		expect(lum(r, 50, 1)).toBeLessThan(60);
		expect(lum(r, 170, 1)).toBeLessThan(60);
	});

	it('gray mode drops colour, colour mode changes nothing', () => {
		const r = page();
		r.data[0] = 200;
		r.data[1] = 100;
		r.data[2] = 50;
		const before = r.data.slice();
		enhance(r, 'color');
		expect(r.data).toEqual(before);
		enhance(r, 'gray');
		expect(r.data[0]).toBe(r.data[1]);
		expect(r.data[1]).toBe(r.data[2]);
	});
});
