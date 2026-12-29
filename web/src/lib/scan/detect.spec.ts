import { describe, expect, it } from 'vitest';
import { convexHull, detectQuad, otsu, reduceToQuad } from './detect';
import { orderCorners, type Quad } from './geometry';
import { photo, rotatedRect } from './testimage';

/** Largest corner distance between two quads, as a fraction of the image's longer side. */
function cornerError(a: Quad, b: Quad, w: number, h: number): number {
	const size = Math.max(w, h);
	return Math.max(...a.map((p, i) => Math.hypot(p.x - b[i].x, p.y - b[i].y) / size));
}

describe('detectQuad', () => {
	const W = 640;
	const H = 480;

	for (const deg of [0, 7, -12, 25, 38]) {
		it(`finds the corners of a page rotated by ${deg}°`, () => {
			const truth = rotatedRect(W / 2, H / 2, 300, 380 * 0.9, deg);
			const det = detectQuad(photo(W, H, truth, { seed: deg + 100 }));
			expect(det.found).toBe(true);
			expect(cornerError(det.quad, orderCorners(truth), W, H)).toBeLessThan(0.03);
		});
	}

	it('is not confused by print that reaches the edge of the page', () => {
		const truth = rotatedRect(W / 2, H / 2, 320, 360, 5);
		const r = photo(W, H, truth, { seed: 11 });
		// A dark bar from the top edge into the page (a header band, a photo).
		for (let y = 0; y < H * 0.6; y++)
			for (let x = W / 2 - 4; x < W / 2 + 4; x++) {
				const o = (y * W + x) * 4;
				if (r.data[o] > 150) r.data.set([30, 30, 30], o);
			}
		const det = detectQuad(r);
		expect(det.found).toBe(true);
		expect(cornerError(det.quad, orderCorners(truth), W, H)).toBeLessThan(0.03);
	});

	it('finds a page photographed at an angle (perspective, not a rectangle)', () => {
		const truth: Quad = [
			{ x: 180, y: 70 },
			{ x: 470, y: 95 },
			{ x: 560, y: 430 },
			{ x: 90, y: 410 }
		];
		const det = detectQuad(photo(W, H, truth, { seed: 7 }));
		expect(det.found).toBe(true);
		expect(cornerError(det.quad, truth, W, H)).toBeLessThan(0.03);
	});

	it('works on a portrait photo larger than the detection size', () => {
		const truth = rotatedRect(600, 800, 820, 1150, 9);
		const det = detectQuad(photo(1200, 1600, truth, { seed: 3, noise: 20 }));
		expect(det.found).toBe(true);
		expect(cornerError(det.quad, truth, 1200, 1600)).toBeLessThan(0.03);
	});

	it('falls back to a default frame when there is no page', () => {
		const flat = photo(320, 240, rotatedRect(0, 0, 0.1, 0.1, 0), { noise: 0 });
		const det = detectQuad(flat);
		expect(det.found).toBe(false);
		expect(det.quad[0].x).toBeGreaterThan(0);
		expect(det.quad[2].x).toBeLessThan(320);
	});

	it('falls back when the light region is not a sheet (a thin ring)', () => {
		const W2 = 400;
		const H2 = 300;
		const data = new Uint8ClampedArray(W2 * H2 * 4);
		for (let y = 0; y < H2; y++)
			for (let x = 0; x < W2; x++) {
				const r = Math.hypot(x - 200, y - 150);
				const v = r > 100 && r < 120 ? 240 : 30;
				data.set([v, v, v, 255], (y * W2 + x) * 4);
			}
		expect(detectQuad({ width: W2, height: H2, data }).found).toBe(false);
	});
});

describe('detection helpers', () => {
	it('otsu splits two clusters', () => {
		const px = new Float32Array(100).map((_, i) => (i < 50 ? 40 : 220));
		const t = otsu(px);
		expect(t).toBeGreaterThan(40);
		expect(t).toBeLessThan(220);
	});

	it('hull and quad reduction keep the four corners of a noisy rectangle outline', () => {
		const pts = [];
		for (let i = 0; i <= 20; i++) {
			pts.push({ x: i * 5, y: 0 }, { x: i * 5, y: 60 }, { x: 0, y: i * 3 }, { x: 100, y: i * 3 });
		}
		pts.push({ x: 50, y: 30 });
		const hull = convexHull(pts);
		const quad = reduceToQuad(hull);
		expect(quad).toHaveLength(4);
		const keys = quad.map((p) => `${p.x},${p.y}`).sort();
		expect(keys).toEqual(['0,0', '0,60', '100,0', '100,60']);
	});
});
