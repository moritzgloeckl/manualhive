/**
 * Perspective correction and clean-up of a scanned page. Pure functions on
 * RGBA rasters (no DOM), so they run the same in tests and in the browser.
 */
import type { Raster } from './detect';
import { homography, project, type Quad } from './geometry';

/**
 * Flattens the quadrilateral `quad` of `src` into a `width`×`height`
 * rectangle (inverse mapping with bilinear sampling; outside the source is
 * white).
 */
export function warpPerspective(src: Raster, quad: Quad, width: number, height: number): Raster {
	const rect: Quad = [
		{ x: 0, y: 0 },
		{ x: width, y: 0 },
		{ x: width, y: height },
		{ x: 0, y: height }
	];
	const h = homography(rect, quad);
	if (!h) throw new Error('the page corners are degenerate');
	const out = new Uint8ClampedArray(width * height * 4);
	const sw = src.width;
	const sh = src.height;
	const d = src.data;
	for (let y = 0; y < height; y++) {
		for (let x = 0; x < width; x++) {
			// Sample at the pixel centre; source pixel centres are at +0.5.
			const p = project(h, { x: x + 0.5, y: y + 0.5 });
			const fx = p.x - 0.5;
			const fy = p.y - 0.5;
			const o = (y * width + x) * 4;
			if (!(fx > -1 && fy > -1 && fx < sw && fy < sh)) {
				out[o] = out[o + 1] = out[o + 2] = out[o + 3] = 255;
				continue;
			}
			const x0 = Math.floor(fx);
			const y0 = Math.floor(fy);
			const ax = fx - x0;
			const ay = fy - y0;
			const xa = Math.max(0, x0);
			const xb = Math.min(sw - 1, x0 + 1);
			const ya = Math.max(0, y0);
			const yb = Math.min(sh - 1, y0 + 1);
			const i00 = (ya * sw + xa) * 4;
			const i10 = (ya * sw + xb) * 4;
			const i01 = (yb * sw + xa) * 4;
			const i11 = (yb * sw + xb) * 4;
			for (let c = 0; c < 3; c++) {
				const top = d[i00 + c] * (1 - ax) + d[i10 + c] * ax;
				const bottom = d[i01 + c] * (1 - ax) + d[i11 + c] * ax;
				out[o + c] = top * (1 - ay) + bottom * ay;
			}
			out[o + 3] = 255;
		}
	}
	return { width, height, data: out };
}

/**
 * How a page is cleaned up: `enhanced` evens out shadows and whitens the
 * paper, `gray` does the same in grayscale, `color` keeps the photo's
 * colours as they are (only flattened).
 */
export type ScanMode = 'enhanced' | 'gray' | 'color';

export const SCAN_MODES: readonly ScanMode[] = ['enhanced', 'gray', 'color'];

/** Cell size (px) of the background estimate. */
const CELL = 24;

/**
 * Estimates the paper brightness around every pixel: the brightest values of
 * coarse cells (text is dark, so the maximum is the paper), smoothed across
 * neighbouring cells and interpolated bilinearly.
 */
function background(lum: Float32Array, w: number, h: number): Float32Array {
	const cw = Math.max(1, Math.ceil(w / CELL));
	const ch = Math.max(1, Math.ceil(h / CELL));
	const cells = new Float32Array(cw * ch);
	for (let cy = 0; cy < ch; cy++) {
		for (let cx = 0; cx < cw; cx++) {
			// A high percentile (not the max) so one glare pixel does not dominate.
			const vals: number[] = [];
			for (let y = cy * CELL; y < Math.min(h, (cy + 1) * CELL); y += 2) {
				for (let x = cx * CELL; x < Math.min(w, (cx + 1) * CELL); x += 2) {
					vals.push(lum[y * w + x]);
				}
			}
			vals.sort((a, b) => a - b);
			cells[cy * cw + cx] = vals[Math.floor(vals.length * 0.9)] ?? 255;
		}
	}
	// Spread the brightest neighbour (a cell full of text borrows the paper next to it).
	const spread = new Float32Array(cells.length);
	for (let cy = 0; cy < ch; cy++) {
		for (let cx = 0; cx < cw; cx++) {
			let m = 0;
			for (let dy = -1; dy <= 1; dy++) {
				for (let dx = -1; dx <= 1; dx++) {
					const y = cy + dy;
					const x = cx + dx;
					if (x >= 0 && y >= 0 && x < cw && y < ch) m = Math.max(m, cells[y * cw + x]);
				}
			}
			spread[cy * cw + cx] = Math.max(32, m);
		}
	}
	const out = new Float32Array(w * h);
	for (let y = 0; y < h; y++) {
		const gy = Math.min(ch - 1, Math.max(0, (y + 0.5) / CELL - 0.5));
		const y0 = Math.floor(gy);
		const y1 = Math.min(ch - 1, y0 + 1);
		const ay = gy - y0;
		for (let x = 0; x < w; x++) {
			const gx = Math.min(cw - 1, Math.max(0, (x + 0.5) / CELL - 0.5));
			const x0 = Math.floor(gx);
			const x1 = Math.min(cw - 1, x0 + 1);
			const ax = gx - x0;
			const top = spread[y0 * cw + x0] * (1 - ax) + spread[y0 * cw + x1] * ax;
			const bottom = spread[y1 * cw + x0] * (1 - ax) + spread[y1 * cw + x1] * ax;
			out[y * w + x] = top * (1 - ay) + bottom * ay;
		}
	}
	return out;
}

/**
 * Cleans up a flattened page in place: divides by the estimated paper
 * brightness (removes shading), then stretches levels so paper becomes
 * white and print stays dark. `gray` also drops colour.
 */
export function enhance(r: Raster, mode: ScanMode): Raster {
	if (mode === 'color') return r;
	const { width: w, height: h, data: d } = r;
	const lum = new Float32Array(w * h);
	for (let i = 0, p = 0; p < lum.length; i += 4, p++) {
		lum[p] = 0.299 * d[i] + 0.587 * d[i + 1] + 0.114 * d[i + 2];
	}
	const bg = background(lum, w, h);
	// Normalised value v (paper ≈ 1); white from WHITE up, black at BLACK and below.
	const WHITE = 0.9;
	const BLACK = 0.25;
	const level = (v: number) => ((v - BLACK) / (WHITE - BLACK)) * 255;
	for (let i = 0, p = 0; p < lum.length; i += 4, p++) {
		const k = 1 / bg[p];
		if (mode === 'gray') {
			const v = level(lum[p] * k);
			d[i] = d[i + 1] = d[i + 2] = v;
		} else {
			d[i] = level(d[i] * k);
			d[i + 1] = level(d[i + 1] * k);
			d[i + 2] = level(d[i + 2] * k);
		}
	}
	return r;
}
