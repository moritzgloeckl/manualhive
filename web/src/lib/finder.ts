/**
 * Manual finder helpers, pure so they are unit tested: what to show
 * for a candidate, what the smart drawer purge concludes, the import
 * request for a candidate, and reading codes with the browser's
 * BarcodeDetector where it exists (no extra library; without it the code
 * is typed in).
 */
import type { FinderCandidate, FinderFound, FinderQuery, UrlImportInput } from './api/types';
import { t } from './i18n';
import { formatSize } from './upload';

/** "PDF · 1.2 MB · en, de" for a candidate. */
export function candidateMeta(c: FinderCandidate): string {
	const parts: string[] = [];
	const type = (c.content_type ?? '').split(';')[0].trim().toLowerCase();
	if (type === 'application/pdf' || (!type && /\.pdf($|\?)/i.test(c.url))) parts.push(t.finder.pdf);
	else if (type === 'text/html') parts.push(t.finder.webPage);
	else if (type) parts.push(type);
	if (c.size !== null && c.size > 0) parts.push(formatSize(c.size));
	if (c.languages.length) parts.push(c.languages.join(', '));
	return parts.join(' · ');
}

/** The host name of a candidate's URL (shown so users see where it comes from). */
export function candidateHost(c: FinderCandidate): string {
	try {
		return new URL(c.url).host;
	} catch {
		return '';
	}
}

/** Whether a candidate is (announced as) a PDF rather than a web page. */
export function isPdf(c: FinderCandidate): boolean {
	if (c.link_only) return false;
	const type = (c.content_type ?? '').toLowerCase();
	if (type.startsWith('application/pdf')) return true;
	if (type) return false;
	// Manual Beagle only proposes files (pages come as link-only finds).
	return c.source === 'manual_beagle' || /\.pdf($|\?)/i.test(c.url);
}

/** The label of who stands behind a candidate. */
export function candidateTrust(c: FinderCandidate): string {
	if (c.official) return t.finder.official;
	return c.source === 'gs1' ? t.finder.brandProvided : t.finder.thirdParty;
}

export type PurgeOutcome = 'official' | 'other' | 'none';

/**
 * The drawer purge verdict: an official PDF exists (import it, recycle the
 * paper), only third-party copies or web pages exist (check them or scan),
 * or nothing (scan it).
 */
export function purgeOutcome(found: FinderFound | null): PurgeOutcome {
	if (!found || found.candidates.length === 0) return 'none';
	if (found.candidates.some((c) => c.official && isPdf(c))) return 'official';
	return 'other';
}

/** The candidate the drawer purge proposes first: the first official PDF. */
export function bestCandidate(found: FinderFound | null): FinderCandidate | null {
	return (
		found?.candidates.find((c) => c.official && isPdf(c)) ??
		found?.candidates.find((c) => !c.link_only) ??
		null
	);
}

/** The URL import request for a candidate (provenance: which backend found it). */
export function importRequest(c: FinderCandidate, deviceId: number | null): UrlImportInput {
	const req: UrlImportInput = {
		url: c.url,
		official: c.official,
		doc_type: c.doc_type,
		link_type: c.link_type,
		found_by: c.source
	};
	if (deviceId !== null) req.device_id = deviceId;
	return req;
}

/** The search request from the form fields (empty fields left out); null without a code or model. */
export function searchQuery(code: string, brand: string, model: string): FinderQuery | null {
	const q: FinderQuery = {};
	if (code.trim()) q.code = code.trim();
	if (brand.trim()) q.brand = brand.trim();
	if (model.trim()) q.model = model.trim();
	return q.code || q.model ? q : null;
}

/** Barcode formats worth asking for (GS1 QR / DataMatrix, EAN/UPC, GS1-128). */
export const CODE_FORMATS = [
	'qr_code',
	'data_matrix',
	'ean_13',
	'ean_8',
	'upc_a',
	'upc_e',
	'code_128'
] as const;

interface DetectedBarcode {
	rawValue: string;
}
interface BarcodeDetectorLike {
	detect(source: ImageBitmapSource): Promise<DetectedBarcode[]>;
}
interface BarcodeDetectorCtor {
	new (opts?: { formats?: string[] }): BarcodeDetectorLike;
	getSupportedFormats?: () => Promise<string[]>;
}

/** The browser's BarcodeDetector, if it has one. */
function detectorClass(scope: unknown = globalThis): BarcodeDetectorCtor | null {
	const ctor = (scope as { BarcodeDetector?: BarcodeDetectorCtor }).BarcodeDetector;
	return typeof ctor === 'function' ? ctor : null;
}

/** A detector for the useful formats the browser supports, or null. */
export async function createDetector(
	scope: unknown = globalThis
): Promise<BarcodeDetectorLike | null> {
	const Ctor = detectorClass(scope);
	if (!Ctor) return null;
	let formats: string[] = [...CODE_FORMATS];
	try {
		const supported = (await Ctor.getSupportedFormats?.()) ?? formats;
		formats = formats.filter((f) => supported.includes(f));
	} catch {
		// Keep the full list; the constructor drops what it cannot read.
	}
	if (formats.length === 0) return null;
	try {
		return new Ctor({ formats });
	} catch {
		return null;
	}
}

/** The first non-empty code a detector finds in `source`, or null. */
export async function readCode(
	detector: BarcodeDetectorLike,
	source: ImageBitmapSource
): Promise<string | null> {
	try {
		const found = await detector.detect(source);
		return found.map((b) => b.rawValue.trim()).find((v) => v.length > 0) ?? null;
	} catch {
		return null;
	}
}
