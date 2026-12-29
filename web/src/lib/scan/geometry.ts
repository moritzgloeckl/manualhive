/**
 * Geometry for the page scanner: corner ordering, quadrilateral helpers and
 * the 3×3 perspective transform (homography) between two quadrilaterals.
 * Pure functions, no DOM.
 */

export interface Point {
	x: number;
	y: number;
}

/** Corners in order: top-left, top-right, bottom-right, bottom-left. */
export type Quad = [Point, Point, Point, Point];

/** A 3×3 matrix, row-major. */
export type Mat3 = [number, number, number, number, number, number, number, number, number];

/** Corner names in `Quad` order (for labels and test ids). */
export const CORNERS = ['top-left', 'top-right', 'bottom-right', 'bottom-left'] as const;

/** Twice the signed area of a polygon (positive when clockwise in screen coordinates). */
function signedArea2(pts: readonly Point[]): number {
	let s = 0;
	for (let i = 0; i < pts.length; i++) {
		const a = pts[i];
		const b = pts[(i + 1) % pts.length];
		s += a.x * b.y - b.x * a.y;
	}
	return s;
}

/** Area of a polygon. */
export function polygonArea(pts: readonly Point[]): number {
	return Math.abs(signedArea2(pts)) / 2;
}

/**
 * Orders four points as top-left, top-right, bottom-right, bottom-left:
 * clockwise around their centre, starting with the corner nearest the top
 * left (smallest x + y).
 */
export function orderCorners(pts: readonly Point[]): Quad {
	if (pts.length !== 4) throw new Error('orderCorners needs 4 points');
	const cx = pts.reduce((s, p) => s + p.x, 0) / 4;
	const cy = pts.reduce((s, p) => s + p.y, 0) / 4;
	// Screen coordinates (y down): increasing atan2 runs clockwise.
	const sorted = [...pts].sort(
		(a, b) => Math.atan2(a.y - cy, a.x - cx) - Math.atan2(b.y - cy, b.x - cx)
	);
	let start = 0;
	for (let i = 1; i < 4; i++) {
		if (sorted[i].x + sorted[i].y < sorted[start].x + sorted[start].y) start = i;
	}
	const out = [0, 1, 2, 3].map((i) => ({ ...sorted[(start + i) % 4] }));
	return out as Quad;
}

/** True when the quadrilateral is convex and not degenerate (corners in clockwise order). */
export function isConvex(q: Quad): boolean {
	let sign = 0;
	for (let i = 0; i < 4; i++) {
		const a = q[i];
		const b = q[(i + 1) % 4];
		const c = q[(i + 2) % 4];
		const cross = (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x);
		if (Math.abs(cross) < 1e-9) return false;
		const s = Math.sign(cross);
		if (sign === 0) sign = s;
		else if (s !== sign) return false;
	}
	return true;
}

/** A rectangle inset from the image edges by `inset` (a fraction of each side). */
export function defaultQuad(width: number, height: number, inset = 0.06): Quad {
	const x0 = width * inset;
	const y0 = height * inset;
	const x1 = width * (1 - inset);
	const y1 = height * (1 - inset);
	return [
		{ x: x0, y: y0 },
		{ x: x1, y: y0 },
		{ x: x1, y: y1 },
		{ x: x0, y: y1 }
	];
}

/** The whole image as a quadrilateral. */
export function fullQuad(width: number, height: number): Quad {
	return defaultQuad(width, height, 0);
}

/** Scales every corner by (sx, sy). */
export function scaleQuad(q: Quad, sx: number, sy: number): Quad {
	return q.map((p) => ({ x: p.x * sx, y: p.y * sy })) as Quad;
}

function dist(a: Point, b: Point): number {
	return Math.hypot(a.x - b.x, a.y - b.y);
}

/**
 * Pixel size of the flattened page: the longer of each pair of opposite
 * edges, scaled down so the longer side is at most `maxSide`.
 */
export function outputSize(q: Quad, maxSide: number): { width: number; height: number } {
	let w = Math.max(dist(q[0], q[1]), dist(q[3], q[2]));
	let h = Math.max(dist(q[0], q[3]), dist(q[1], q[2]));
	const scale = Math.min(1, maxSide / Math.max(w, h, 1));
	w = Math.max(1, Math.round(w * scale));
	h = Math.max(1, Math.round(h * scale));
	return { width: w, height: h };
}

/**
 * Solves the n×n system `a·x = b` by Gaussian elimination with partial
 * pivoting (`a` is n rows of n+1 numbers: coefficients, then b). Returns
 * null for a singular system.
 */
function solve(a: number[][]): number[] | null {
	const n = a.length;
	for (let col = 0; col < n; col++) {
		let pivot = col;
		for (let r = col + 1; r < n; r++) {
			if (Math.abs(a[r][col]) > Math.abs(a[pivot][col])) pivot = r;
		}
		if (Math.abs(a[pivot][col]) < 1e-12) return null;
		[a[col], a[pivot]] = [a[pivot], a[col]];
		for (let r = 0; r < n; r++) {
			if (r === col) continue;
			const f = a[r][col] / a[col][col];
			if (f === 0) continue;
			for (let c = col; c <= n; c++) a[r][c] -= f * a[col][c];
		}
	}
	return a.map((row, i) => row[n] / row[i]);
}

/**
 * The homography H with H·src[i] ∝ dst[i] for the four corner pairs
 * (h33 = 1). Returns null when the points are degenerate (three in a line).
 */
export function homography(src: Quad, dst: Quad): Mat3 | null {
	const rows: number[][] = [];
	for (let i = 0; i < 4; i++) {
		const { x, y } = src[i];
		const { x: u, y: v } = dst[i];
		rows.push([x, y, 1, 0, 0, 0, -u * x, -u * y, u]);
		rows.push([0, 0, 0, x, y, 1, -v * x, -v * y, v]);
	}
	const h = solve(rows);
	if (!h || h.some((n) => !Number.isFinite(n))) return null;
	return [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1];
}

/** Applies a homography to a point. */
export function project(h: Mat3, p: Point): Point {
	const w = h[6] * p.x + h[7] * p.y + h[8];
	return {
		x: (h[0] * p.x + h[1] * p.y + h[2]) / w,
		y: (h[3] * p.x + h[4] * p.y + h[5]) / w
	};
}

/** The inverse of a 3×3 matrix, or null when it is singular. */
export function invert(m: Mat3): Mat3 | null {
	const [a, b, c, d, e, f, g, h, i] = m;
	const A = e * i - f * h;
	const B = -(d * i - f * g);
	const C = d * h - e * g;
	const det = a * A + b * B + c * C;
	if (Math.abs(det) < 1e-15) return null;
	const k = 1 / det;
	return [
		A * k,
		-(b * i - c * h) * k,
		(b * f - c * e) * k,
		B * k,
		(a * i - c * g) * k,
		-(a * f - c * d) * k,
		C * k,
		-(a * h - b * g) * k,
		(a * e - b * d) * k
	];
}

/** Clamps a point into [0, w] × [0, h]. */
export function clampPoint(p: Point, w: number, h: number): Point {
	return { x: Math.min(w, Math.max(0, p.x)), y: Math.min(h, Math.max(0, p.y)) };
}
