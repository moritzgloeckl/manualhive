/**
 * Browser side of the scanner: decodes photos, runs detection, flattening
 * and clean-up on canvas pixels, and encodes the result as JPEG. Only the
 * scan route imports this (it stays out of the main bundle).
 */
import { detectQuad } from './detect';
import { displaySize } from './exif';
import { outputSize, scaleQuad, type Quad } from './geometry';
import { enhance, warpPerspective, type ScanMode } from './warp';

/** Longer side of the pixels worked on (phone photos are larger; 2400 px ≈ 200 dpi on A4). */
export const WORK_SIZE = 2400;
/** Longer side of the image shown in the corner editor. */
export const PREVIEW_SIZE = 1200;
/** JPEG quality of the pages in the PDF. */
export const PAGE_QUALITY = 0.85;

/** The photo could not be decoded by this browser (e.g. HEIC outside Safari). */
export class DecodeError extends Error {}

/** Longest prefix of a photo read to find its size (EXIF blocks come first in JPEGs). */
const HEAD_BYTES = 256 * 1024;

/**
 * Decodes a photo upright. When the size is known from the file header the
 * browser decodes straight to at most `max` px (no full 12 MP bitmap
 * on phones that scale while decoding). Only the width is given, so the
 * aspect ratio is kept even if a browser applies it before the EXIF
 * rotation; `draw` scales whatever is left over.
 */
async function bitmap(blob: Blob, max: number): Promise<ImageBitmap> {
	const size = await blob
		.slice(0, HEAD_BYTES)
		.arrayBuffer()
		.then((b) => displaySize(new Uint8Array(b)))
		.catch(() => null);
	if (size && size.width > 0 && size.height > 0) {
		const s = max / Math.max(size.width, size.height);
		if (s < 1) {
			try {
				return await createImageBitmap(blob, {
					imageOrientation: 'from-image',
					resizeWidth: Math.max(1, Math.round(size.width * s)),
					resizeQuality: 'high'
				});
			} catch {
				// Fall back to a plain decode below.
			}
		}
	}
	try {
		return await createImageBitmap(blob, { imageOrientation: 'from-image' });
	} catch {
		throw new DecodeError('cannot decode');
	}
}

function canvas(w: number, h: number): HTMLCanvasElement {
	const c = document.createElement('canvas');
	c.width = w;
	c.height = h;
	return c;
}

/** Frees a canvas's pixels now instead of at garbage collection (Safari keeps them long). */
function release(c: HTMLCanvasElement) {
	c.width = 0;
	c.height = 0;
}

function context(c: HTMLCanvasElement): CanvasRenderingContext2D {
	const ctx = c.getContext('2d', { willReadFrequently: true });
	if (!ctx) throw new Error('canvas 2D is not available');
	return ctx;
}

/** Draws `img` scaled so its longer side is at most `max`. */
function draw(
	img: CanvasImageSource & { width: number; height: number },
	max: number
): HTMLCanvasElement {
	const s = Math.min(1, max / Math.max(img.width, img.height));
	const c = canvas(Math.max(1, Math.round(img.width * s)), Math.max(1, Math.round(img.height * s)));
	const ctx = context(c);
	ctx.imageSmoothingQuality = 'high';
	ctx.drawImage(img, 0, 0, c.width, c.height);
	return c;
}

/**
 * The scaled pixels of the photo worked on last, so adjusting corners or the
 * clean-up mode does not decode the photo again. One entry only: a scan of
 * many pages would otherwise keep ~17 MB per page.
 */
let cached: { photo: Blob; pixels: ImageData } | null = null;

/** Forgets the cached pixels of `photo` (page removed or retaken). */
export function forget(photo: Blob) {
	if (cached?.photo === photo) cached = null;
}

/** The photo's pixels at WORK_SIZE (from the cache when it is the last photo). */
async function workPixels(photo: Blob): Promise<ImageData> {
	if (cached?.photo === photo) return cached.pixels;
	const img = await bitmap(photo, WORK_SIZE);
	let work: HTMLCanvasElement;
	try {
		work = draw(img, WORK_SIZE);
	} finally {
		img.close();
	}
	try {
		const pixels = context(work).getImageData(0, 0, work.width, work.height);
		cached = { photo, pixels };
		return pixels;
	} finally {
		release(work);
	}
}

/** ImageData on a canvas (for drawing it scaled or encoding it). */
function toCanvas(pixels: ImageData): HTMLCanvasElement {
	const c = canvas(pixels.width, pixels.height);
	context(c).putImageData(pixels, 0, 0);
	return c;
}

export function toBlob(c: HTMLCanvasElement, type: string, quality?: number): Promise<Blob> {
	return new Promise((resolve, reject) =>
		c.toBlob((b) => (b ? resolve(b) : reject(new Error('encoding failed'))), type, quality)
	);
}

export interface Prepared {
	/** JPEG for the corner editor. */
	preview: Blob;
	/** Aspect ratio (width / height) of the photo. */
	aspect: number;
	/** Detected corners, normalised to 0..1. */
	quad: Quad;
	found: boolean;
}

/** Decodes a photo, finds the page and makes the editor preview. */
export async function prepare(photo: Blob): Promise<Prepared> {
	forget(photo);
	const pixels = await workPixels(photo);
	const det = detectQuad(pixels);
	const full = toCanvas(pixels);
	let small: HTMLCanvasElement | null = null;
	let preview: Blob;
	try {
		small = draw(full, PREVIEW_SIZE);
		preview = await toBlob(small, 'image/jpeg', 0.8);
	} finally {
		release(full);
		if (small) release(small);
	}
	return {
		preview,
		aspect: pixels.width / pixels.height,
		quad: scaleQuad(det.quad, 1 / pixels.width, 1 / pixels.height),
		found: det.found
	};
}

export interface Flattened {
	jpeg: Blob;
	width: number;
	height: number;
}

/** Flattens the page inside `quad` (normalised) and cleans it up. */
export async function flatten(photo: Blob, quad: Quad, mode: ScanMode): Promise<Flattened> {
	const pixels = await workPixels(photo);
	const q = scaleQuad(quad, pixels.width, pixels.height);
	const size = outputSize(q, WORK_SIZE);
	const page = enhance(warpPerspective(pixels, q, size.width, size.height), mode);
	const out = canvas(size.width, size.height);
	try {
		const ctx = context(out);
		const data = ctx.createImageData(size.width, size.height);
		data.data.set(page.data);
		ctx.putImageData(data, 0, 0);
		return { jpeg: await toBlob(out, 'image/jpeg', PAGE_QUALITY), ...size };
	} finally {
		release(out);
	}
}

/** Grabs the current video frame as a JPEG (live camera). */
export async function grabFrame(video: HTMLVideoElement): Promise<Blob> {
	const c = canvas(video.videoWidth, video.videoHeight);
	try {
		context(c).drawImage(video, 0, 0);
		return await toBlob(c, 'image/jpeg', 0.92);
	} finally {
		release(c);
	}
}
