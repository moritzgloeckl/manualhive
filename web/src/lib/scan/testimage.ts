/** Synthetic photos for the scanner's unit tests. */
import type { Raster } from './detect';
import type { Point, Quad } from './geometry';

function inside(poly: readonly Point[], x: number, y: number): boolean {
	let hit = false;
	for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
		const a = poly[i];
		const b = poly[j];
		if (a.y > y !== b.y > y && x < ((b.x - a.x) * (y - a.y)) / (b.y - a.y) + a.x) hit = !hit;
	}
	return hit;
}

/** Deterministic pseudo-random numbers (mulberry32). */
export function rng(seed: number): () => number {
	let s = seed >>> 0;
	return () => {
		s = (s + 0x6d2b79f5) >>> 0;
		let t = s;
		t = Math.imul(t ^ (t >>> 15), t | 1);
		t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}

/**
 * A `width`×`height` photo: a light quadrilateral (the page, with a few dark
 * "text" bars) on a dark background, with a little noise.
 */
export function photo(
	width: number,
	height: number,
	quad: Quad,
	opts: { paper?: number; table?: number; noise?: number; seed?: number; text?: boolean } = {}
): Raster {
	const paper = opts.paper ?? 235;
	const table = opts.table ?? 45;
	const noise = opts.noise ?? 12;
	const rand = rng(opts.seed ?? 1);
	const data = new Uint8ClampedArray(width * height * 4);
	// Text bars: horizontal strips inside the page's own frame (u, v in 0..1).
	const cx = (quad[0].x + quad[1].x + quad[2].x + quad[3].x) / 4;
	const cy = (quad[0].y + quad[1].y + quad[2].y + quad[3].y) / 4;
	// Text stays inside the page's margins (within the circle its shorter side spans).
	const pw = Math.min(
		Math.hypot(quad[1].x - quad[0].x, quad[1].y - quad[0].y),
		Math.hypot(quad[2].x - quad[3].x, quad[2].y - quad[3].y)
	);
	const ph = Math.min(
		Math.hypot(quad[3].x - quad[0].x, quad[3].y - quad[0].y),
		Math.hypot(quad[2].x - quad[1].x, quad[2].y - quad[1].y)
	);
	for (let y = 0; y < height; y++) {
		for (let x = 0; x < width; x++) {
			const o = (y * width + x) * 4;
			let v = table;
			if (inside(quad, x + 0.5, y + 0.5)) {
				v = paper;
				if (opts.text !== false) {
					// Dark bars around the centre, every 18 px.
					const dy = y - cy;
					const dx = x - cx;
					if (Math.abs(dx) < 0.3 * pw && Math.abs(dy) < 0.3 * ph && (dy + 1000) % 18 < 5) v = 40;
				}
			}
			v += (rand() - 0.5) * 2 * noise;
			data[o] = v;
			data[o + 1] = v * 0.98;
			data[o + 2] = v * 0.95;
			data[o + 3] = 255;
		}
	}
	return { width, height, data };
}

/** The quad of a w×h rectangle centred at (cx, cy), rotated by `deg` degrees. */
export function rotatedRect(cx: number, cy: number, w: number, h: number, deg: number): Quad {
	const a = (deg * Math.PI) / 180;
	const c = Math.cos(a);
	const s = Math.sin(a);
	const corners = [
		[-w / 2, -h / 2],
		[w / 2, -h / 2],
		[w / 2, h / 2],
		[-w / 2, h / 2]
	];
	return corners.map(([x, y]) => ({ x: cx + x * c - y * s, y: cy + x * s + y * c })) as Quad;
}
