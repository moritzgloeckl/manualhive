/**
 * Page-edge detection for the scanner (own small implementation, no
 * dependency): the photo is shrunk to about 320 px, smoothed and split into
 * light and dark with Otsu's threshold; the largest light region is taken as
 * the sheet of paper (holes such as print filled), its outline reduced to a convex hull and the hull to
 * the four corners that keep the most area. A region that is too small, too
 * large or not quadrilateral enough counts as "not found" and the caller
 * falls back to a default frame the user adjusts by hand.
 */
import {
	defaultQuad,
	isConvex,
	orderCorners,
	polygonArea,
	type Point,
	type Quad
} from './geometry';

/** RGBA pixels, like `ImageData` (which satisfies this interface). */
export interface Raster {
	width: number;
	height: number;
	data: Uint8ClampedArray;
}

export interface Detection {
	/** Corners in the raster's pixel coordinates. */
	quad: Quad;
	/** False when no page was recognised and `quad` is the default frame. */
	found: boolean;
}

/** Longer side of the working image for detection. */
export const DETECT_SIZE = 320;

/** Luma (BT.601) of an RGBA raster, shrunk by box averaging so the longer side is ≤ `max`. */
export function grayscale(
	r: Raster,
	max = DETECT_SIZE
): { w: number; h: number; px: Float32Array } {
	const step = Math.max(1, Math.ceil(Math.max(r.width, r.height) / max));
	const w = Math.max(1, Math.floor(r.width / step));
	const h = Math.max(1, Math.floor(r.height / step));
	const px = new Float32Array(w * h);
	for (let y = 0; y < h; y++) {
		for (let x = 0; x < w; x++) {
			let sum = 0;
			for (let dy = 0; dy < step; dy++) {
				let i = ((y * step + dy) * r.width + x * step) * 4;
				for (let dx = 0; dx < step; dx++, i += 4) {
					sum += 0.299 * r.data[i] + 0.587 * r.data[i + 1] + 0.114 * r.data[i + 2];
				}
			}
			px[y * w + x] = sum / (step * step);
		}
	}
	return { w, h, px };
}

/** 3×3 box blur (edges clamp). */
export function blur(px: Float32Array, w: number, h: number): Float32Array {
	const out = new Float32Array(px.length);
	for (let y = 0; y < h; y++) {
		for (let x = 0; x < w; x++) {
			let s = 0;
			for (let dy = -1; dy <= 1; dy++) {
				const yy = Math.min(h - 1, Math.max(0, y + dy));
				for (let dx = -1; dx <= 1; dx++) {
					const xx = Math.min(w - 1, Math.max(0, x + dx));
					s += px[yy * w + xx];
				}
			}
			out[y * w + x] = s / 9;
		}
	}
	return out;
}

/** Otsu's threshold of 0..255 values (the level that best separates two classes). */
export function otsu(px: Float32Array): number {
	const hist = new Float64Array(256);
	for (const v of px) hist[Math.min(255, Math.max(0, Math.round(v)))]++;
	const total = px.length;
	let sumAll = 0;
	for (let i = 0; i < 256; i++) sumAll += i * hist[i];
	let sumB = 0;
	let wB = 0;
	let best = 0;
	let level = 127;
	for (let t = 0; t < 256; t++) {
		wB += hist[t];
		if (wB === 0) continue;
		const wF = total - wB;
		if (wF === 0) break;
		sumB += t * hist[t];
		const mB = sumB / wB;
		const mF = (sumAll - sumB) / wF;
		const between = wB * wF * (mB - mF) * (mB - mF);
		if (between > best) {
			best = between;
			level = t;
		}
	}
	return level + 0.5;
}

/**
 * The largest 4-connected region of `mask` (1 = set): its pixel count and,
 * its outline: the outermost pixels of every row and column.
 */
function largestRegion(mask: Uint8Array, w: number, h: number): { size: number; edge: Point[] } {
	const label = new Int32Array(w * h);
	const stack = new Int32Array(w * h);
	let bestLabel = 0;
	let bestSize = 0;
	let next = 0;
	for (let start = 0; start < w * h; start++) {
		if (!mask[start] || label[start]) continue;
		next++;
		let top = 0;
		stack[top++] = start;
		label[start] = next;
		let size = 0;
		while (top > 0) {
			const i = stack[--top];
			size++;
			const x = i % w;
			const y = (i - x) / w;
			if (x > 0 && mask[i - 1] && !label[i - 1]) {
				label[i - 1] = next;
				stack[top++] = i - 1;
			}
			if (x < w - 1 && mask[i + 1] && !label[i + 1]) {
				label[i + 1] = next;
				stack[top++] = i + 1;
			}
			if (y > 0 && mask[i - w] && !label[i - w]) {
				label[i - w] = next;
				stack[top++] = i - w;
			}
			if (y < h - 1 && mask[i + w] && !label[i + w]) {
				label[i + w] = next;
				stack[top++] = i + w;
			}
		}
		if (size > bestSize) {
			bestSize = size;
			bestLabel = next;
		}
	}
	const edge: Point[] = [];
	if (!bestLabel) return { size: 0, edge };
	for (let y = 0; y < h; y++) {
		let lo = -1;
		let hi = -1;
		for (let x = 0; x < w; x++) {
			if (label[y * w + x] === bestLabel) {
				if (lo < 0) lo = x;
				hi = x;
			}
		}
		if (lo >= 0) {
			// Pixel edges, not centres: the region covers [lo, hi + 1) × [y, y + 1).
			edge.push({ x: lo, y }, { x: hi + 1, y }, { x: lo, y: y + 1 }, { x: hi + 1, y: y + 1 });
		}
	}
	// Topmost and bottommost per column too, so near-horizontal sides get points.
	for (let x = 0; x < w; x++) {
		let lo = -1;
		let hi = -1;
		for (let y = 0; y < h; y++) {
			if (label[y * w + x] === bestLabel) {
				if (lo < 0) lo = y;
				hi = y;
			}
		}
		if (lo >= 0) {
			edge.push({ x, y: lo }, { x: x + 1, y: lo }, { x, y: hi + 1 }, { x: x + 1, y: hi + 1 });
		}
	}
	return { size: bestSize, edge };
}

/**
 * The light mask with its holes filled: every dark pixel that is not
 * connected to the image border becomes light, so print on the page (text,
 * full-width rules, pictures) does not cut the sheet into pieces.
 */
export function fillHoles(light: Uint8Array, w: number, h: number): Uint8Array {
	const outside = new Uint8Array(w * h);
	const stack = new Int32Array(w * h);
	let top = 0;
	const seed = (i: number) => {
		if (!light[i] && !outside[i]) {
			outside[i] = 1;
			stack[top++] = i;
		}
	};
	for (let x = 0; x < w; x++) {
		seed(x);
		seed((h - 1) * w + x);
	}
	for (let y = 0; y < h; y++) {
		seed(y * w);
		seed(y * w + w - 1);
	}
	while (top > 0) {
		const i = stack[--top];
		const x = i % w;
		if (x > 0) seed(i - 1);
		if (x < w - 1) seed(i + 1);
		if (i >= w) seed(i - w);
		if (i < (h - 1) * w) seed(i + w);
	}
	const out = new Uint8Array(w * h);
	for (let i = 0; i < out.length; i++) out[i] = outside[i] ? 0 : 1;
	return out;
}

/** Convex hull (Andrew's monotone chain), clockwise in screen coordinates. */
export function convexHull(points: readonly Point[]): Point[] {
	const pts = [...points].sort((a, b) => a.x - b.x || a.y - b.y);
	if (pts.length < 3) return pts;
	const cross = (o: Point, a: Point, b: Point) =>
		(a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
	const lower: Point[] = [];
	for (const p of pts) {
		while (lower.length >= 2 && cross(lower[lower.length - 2], lower[lower.length - 1], p) <= 0)
			lower.pop();
		lower.push(p);
	}
	const upper: Point[] = [];
	for (let i = pts.length - 1; i >= 0; i--) {
		const p = pts[i];
		while (upper.length >= 2 && cross(upper[upper.length - 2], upper[upper.length - 1], p) <= 0)
			upper.pop();
		upper.push(p);
	}
	upper.pop();
	lower.pop();
	return lower.concat(upper);
}

/**
 * Reduces a convex polygon to four of its vertices by repeatedly dropping
 * the vertex whose removal loses the least area.
 */
export function reduceToQuad(hull: readonly Point[]): Point[] {
	const pts = [...hull];
	while (pts.length > 4) {
		let drop = 0;
		let least = Infinity;
		for (let i = 0; i < pts.length; i++) {
			const a = pts[(i + pts.length - 1) % pts.length];
			const b = pts[i];
			const c = pts[(i + 1) % pts.length];
			const loss = Math.abs((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x));
			if (loss < least) {
				least = loss;
				drop = i;
			}
		}
		pts.splice(drop, 1);
	}
	return pts;
}

interface Line {
	/** A point on the line and its unit direction. */
	px: number;
	py: number;
	dx: number;
	dy: number;
}

/** Total-least-squares line through points (principal axis), or null for < 3 points. */
function fitLine(pts: readonly Point[]): Line | null {
	if (pts.length < 3) return null;
	let mx = 0;
	let my = 0;
	for (const p of pts) {
		mx += p.x;
		my += p.y;
	}
	mx /= pts.length;
	my /= pts.length;
	let sxx = 0;
	let sxy = 0;
	let syy = 0;
	for (const p of pts) {
		const x = p.x - mx;
		const y = p.y - my;
		sxx += x * x;
		sxy += x * y;
		syy += y * y;
	}
	const angle = 0.5 * Math.atan2(2 * sxy, sxx - syy);
	return { px: mx, py: my, dx: Math.cos(angle), dy: Math.sin(angle) };
}

function intersect(a: Line, b: Line): Point | null {
	const den = a.dx * b.dy - a.dy * b.dx;
	if (Math.abs(den) < 1e-6) return null;
	const t = ((b.px - a.px) * b.dy - (b.py - a.py) * b.dx) / den;
	return { x: a.px + t * a.dx, y: a.py + t * a.dy };
}

/**
 * Sharpens corners found from the hull: blurring rounds the tips of the
 * sheet, so a line is fitted to the outline points along the middle 70 % of
 * each side and neighbouring lines are intersected. Keeps the rough corners
 * when a side has too few points or a corner would move far.
 */
export function refineCorners(rough: Quad, outline: readonly Point[]): Quad {
	const lines: Line[] = [];
	for (let i = 0; i < 4; i++) {
		const a = rough[i];
		const b = rough[(i + 1) % 4];
		const len = Math.hypot(b.x - a.x, b.y - a.y);
		if (len < 4) return rough;
		const ux = (b.x - a.x) / len;
		const uy = (b.y - a.y) / len;
		const near = Math.max(2, 0.05 * len);
		const pts = outline.filter((p) => {
			const t = (p.x - a.x) * ux + (p.y - a.y) * uy;
			const d = Math.abs((p.x - a.x) * uy - (p.y - a.y) * ux);
			return t > 0.15 * len && t < 0.85 * len && d <= near;
		});
		const line = fitLine(pts);
		if (!line) return rough;
		lines.push(line);
	}
	const out: Point[] = [];
	for (let i = 0; i < 4; i++) {
		const p = intersect(lines[(i + 3) % 4], lines[i]);
		if (!p) return rough;
		const side = Math.hypot(rough[(i + 1) % 4].x - rough[i].x, rough[(i + 1) % 4].y - rough[i].y);
		if (Math.hypot(p.x - rough[i].x, p.y - rough[i].y) > 0.2 * side) return rough;
		out.push(p);
	}
	return out as Quad;
}

/**
 * Finds the page in a photo. The page must be lighter than its background
 * (paper on a table, a counter, a floor); otherwise `found` is false.
 */
export function detectQuad(r: Raster): Detection {
	const fallback: Detection = { quad: defaultQuad(r.width, r.height), found: false };
	if (r.width < 8 || r.height < 8) return fallback;
	const g = grayscale(r);
	const smooth = blur(blur(g.px, g.w, g.h), g.w, g.h);
	const level = otsu(smooth);
	const light = new Uint8Array(g.w * g.h);
	let count = 0;
	for (let i = 0; i < light.length; i++) {
		if (smooth[i] > level) {
			light[i] = 1;
			count++;
		}
	}
	// A flat image (all one class) has nothing to separate.
	if (count === 0 || count === light.length) return fallback;
	const region = largestRegion(fillHoles(light, g.w, g.h), g.w, g.h);
	const area = g.w * g.h;
	if (region.size < 0.08 * area || region.size > 0.98 * area) return fallback;
	const hull = convexHull(region.edge);
	if (hull.length < 4) return fallback;
	const quad = refineCorners(orderCorners(reduceToQuad(hull)), region.edge);
	const quadArea = polygonArea(quad);
	// The region and its quadrilateral must match (a sheet, not a disc or a blob).
	if (!isConvex(quad) || quadArea <= 0 || Math.abs(region.size / quadArea - 1) > 0.12)
		return fallback;
	const sx = r.width / g.w;
	const sy = r.height / g.h;
	const scaled = quad.map((p) => ({
		x: Math.min(r.width, Math.max(0, p.x * sx)),
		y: Math.min(r.height, Math.max(0, p.y * sy))
	})) as Quad;
	return { quad: scaled, found: true };
}
