/**
 * Page-list operations of a scan session (pure, so they are unit tested):
 * reorder, delete, replace; plus corner nudging for the keyboard and the
 * file name of the finished scan.
 */
import type { Point, Quad } from './geometry';

/** Moves the item at `from` to `to` (both clamped); returns a new array. */
export function move<T>(list: readonly T[], from: number, to: number): T[] {
	const out = [...list];
	if (from < 0 || from >= out.length) return out;
	const target = Math.min(out.length - 1, Math.max(0, to));
	const [item] = out.splice(from, 1);
	out.splice(target, 0, item);
	return out;
}

/** Removes the item at `index`; returns a new array. */
export function removeAt<T>(list: readonly T[], index: number): T[] {
	return list.filter((_, i) => i !== index);
}

/** Replaces the item at `index`; returns a new array. */
export function replaceAt<T>(list: readonly T[], index: number, item: T): T[] {
	return list.map((x, i) => (i === index ? item : x));
}

/** Arrow-key step for a corner, as a fraction of the image (Shift: bigger). */
export const NUDGE = 0.005;
export const NUDGE_BIG = 0.03;

/**
 * Moves corner `index` of a normalised quad (coordinates 0..1) by an arrow
 * key; returns null for other keys. The corner stays inside the image.
 */
export function nudge(quad: Quad, index: number, key: string, big = false): Quad | null {
	const step = big ? NUDGE_BIG : NUDGE;
	const d: Record<string, Point> = {
		ArrowLeft: { x: -step, y: 0 },
		ArrowRight: { x: step, y: 0 },
		ArrowUp: { x: 0, y: -step },
		ArrowDown: { x: 0, y: step }
	};
	const delta = d[key];
	if (!delta) return null;
	return setCorner(quad, index, { x: quad[index].x + delta.x, y: quad[index].y + delta.y });
}

/** Sets corner `index` of a normalised quad, clamped to 0..1. */
export function setCorner(quad: Quad, index: number, p: Point): Quad {
	const c = { x: Math.min(1, Math.max(0, p.x)), y: Math.min(1, Math.max(0, p.y)) };
	return quad.map((q, i) => (i === index ? c : { ...q })) as Quad;
}

/** "Scan 2026-12-10 14-05.pdf" (local time). */
export function scanFileName(d: Date): string {
	const p = (n: number) => String(n).padStart(2, '0');
	return (
		`Scan ${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ` +
		`${p(d.getHours())}-${p(d.getMinutes())}.pdf`
	);
}

/** Name of page `n`'s original photo inside the PDF ("page-01-photo.jpg"). */
export function originalName(n: number, mime: string): string {
	const ext =
		{
			'image/jpeg': 'jpg',
			'image/png': 'png',
			'image/webp': 'webp',
			'image/heic': 'heic',
			'image/heif': 'heif',
			'image/tiff': 'tif'
		}[mime.toLowerCase()] ?? 'img';
	return `page-${String(n).padStart(2, '0')}-photo.${ext}`;
}

/** One original photo as kept inside the scan PDF. */
export interface CleanOriginal {
	name: string;
	mime: string;
	data: Uint8Array;
	modified: Date;
}

/**
 * The original photos to embed, cleaned of GPS position and camera details
 * by `strip`; photos it cannot clean (HEIC) are left out and counted in
 * `skipped`, so the page can say so instead of keeping them silently out.
 */
export function cleanOriginals(
	photos: readonly { data: Uint8Array; mime: string; modified: number }[],
	strip: (bytes: Uint8Array) => Uint8Array | null
): { originals: CleanOriginal[]; skipped: number } {
	const originals: CleanOriginal[] = [];
	photos.forEach((p, i) => {
		const data = strip(p.data);
		if (data)
			originals.push({
				name: originalName(i + 1, p.mime),
				mime: p.mime || 'application/octet-stream',
				data,
				modified: new Date(p.modified)
			});
	});
	return { originals, skipped: photos.length - originals.length };
}
