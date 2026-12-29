import { describe, expect, it } from 'vitest';
import type { FinderCandidate, FinderFound } from './api/types';
import {
	bestCandidate,
	candidateHost,
	candidateMeta,
	candidateTrust,
	createDetector,
	importRequest,
	isPdf,
	purgeOutcome,
	readCode,
	searchQuery
} from './finder';

function cand(over: Partial<FinderCandidate> = {}): FinderCandidate {
	return {
		source: 'gs1',
		source_detail: 'GS1 resolver id.gs1.org',
		title: 'Instructions',
		url: 'https://brand.example/manual.pdf',
		link_kind: 'gs1:instructions',
		content_type: 'application/pdf',
		size: 1_258_291,
		languages: ['en', 'de'],
		official: true,
		link_only: false,
		page_url: null,
		link_type: 'manual',
		doc_type: 'manual',
		...over
	};
}

function found(candidates: FinderCandidate[]): FinderFound {
	return { candidates, sources: [], gs1: null, code_error: null };
}

describe('candidate display', () => {
	it('shows type, size and languages', () => {
		expect(candidateMeta(cand())).toBe('PDF · 1.2 MB · en, de');
		expect(candidateMeta(cand({ content_type: 'text/html', size: null, languages: [] }))).toBe(
			'Web page'
		);
		expect(candidateMeta(cand({ content_type: null, size: null, languages: [] }))).toBe('PDF');
		expect(
			candidateMeta(
				cand({ content_type: null, url: 'https://x.example/p', size: 0, languages: [] })
			)
		).toBe('');
		expect(candidateHost(cand())).toBe('brand.example');
		expect(candidateHost(cand({ url: 'not a url' }))).toBe('');
	});

	it('knows PDFs from type or file name', () => {
		expect(isPdf(cand())).toBe(true);
		expect(isPdf(cand({ content_type: 'application/pdf; charset=binary' }))).toBe(true);
		expect(isPdf(cand({ content_type: 'text/html' }))).toBe(false);
		expect(isPdf(cand({ content_type: null, url: 'https://x.example/a.PDF?x=1' }))).toBe(true);
		expect(isPdf(cand({ content_type: null, url: 'https://x.example/page' }))).toBe(false);
		// Manual Beagle proposes files; its link-only finds are pages.
		const beagle = { source: 'manual_beagle' as const, content_type: null, url: 'https://b/f/1' };
		expect(isPdf(cand(beagle))).toBe(true);
		expect(isPdf(cand({ ...beagle, link_only: true, page_url: 'https://b/p' }))).toBe(false);
	});

	it('says who stands behind a candidate', () => {
		expect(candidateTrust(cand())).toBe('Official');
		expect(candidateTrust(cand({ official: false }))).toBe('Brand-provided link');
		expect(candidateTrust(cand({ source: 'manual_beagle', official: false }))).toBe('Third party');
	});
});

describe('drawer purge verdict', () => {
	it('official PDF → import and recycle; third party only → check; nothing → scan', () => {
		expect(purgeOutcome(null)).toBe('none');
		expect(purgeOutcome(found([]))).toBe('none');
		const page = cand({ content_type: 'text/html', link_kind: 'gs1:pip' });
		const beagle = cand({ source: 'manual_beagle', official: false });
		const pdf = cand({ source: 'manufacturer' });
		expect(purgeOutcome(found([page, beagle]))).toBe('other');
		expect(purgeOutcome(found([page, beagle, pdf]))).toBe('official');
		expect(bestCandidate(found([page, beagle, pdf]))).toBe(pdf);
		expect(bestCandidate(found([page, beagle]))).toBe(page);
		expect(bestCandidate(null)).toBe(null);
		// A QR code's own host is a brand-provided link, not an official PDF.
		const brandLink = cand({ official: false, source_detail: 'Brand-provided link from x' });
		expect(purgeOutcome(found([brandLink]))).toBe('other');
		// A link-only official find is no PDF to import.
		const pageOnly = cand({
			source: 'manual_beagle',
			link_only: true,
			page_url: 'https://b/p',
			content_type: null
		});
		expect(purgeOutcome(found([pageOnly]))).toBe('other');
		expect(bestCandidate(found([pageOnly]))).toBe(null);
	});
});

describe('requests', () => {
	it('imports with provenance and the device', () => {
		expect(importRequest(cand({ source: 'eprel', doc_type: 'spec_sheet' }), 7)).toEqual({
			url: 'https://brand.example/manual.pdf',
			official: true,
			doc_type: 'spec_sheet',
			link_type: 'manual',
			found_by: 'eprel',
			device_id: 7
		});
		expect(importRequest(cand(), null)).not.toHaveProperty('device_id');
	});

	it('needs a code or a model', () => {
		expect(searchQuery(' ', 'Bosch', '')).toBe(null);
		expect(searchQuery('', ' Bosch ', ' SMV4 ')).toEqual({ brand: 'Bosch', model: 'SMV4' });
		expect(searchQuery('4006381333931', '', '')).toEqual({ code: '4006381333931' });
	});
});

describe('barcode detection', () => {
	it('is absent without BarcodeDetector', async () => {
		expect(await createDetector({})).toBe(null);
	});

	it('asks for the supported useful formats and returns the first code', async () => {
		let asked: string[] = [];
		class FakeDetector {
			static getSupportedFormats() {
				return Promise.resolve(['qr_code', 'ean_13', 'aztec']);
			}
			constructor(opts: { formats: string[] }) {
				asked = opts.formats;
			}
			detect() {
				return Promise.resolve([{ rawValue: '  ' }, { rawValue: ' 4006381333931 ' }]);
			}
		}
		const d = await createDetector({ BarcodeDetector: FakeDetector });
		expect(asked).toEqual(['qr_code', 'ean_13']);
		expect(await readCode(d!, {} as ImageBitmap)).toBe('4006381333931');

		class NoUseful {
			static getSupportedFormats() {
				return Promise.resolve(['aztec']);
			}
		}
		expect(await createDetector({ BarcodeDetector: NoUseful })).toBe(null);
		const failing = {
			detect: () => Promise.reject(new Error('decode failed'))
		};
		expect(await readCode(failing, {} as ImageBitmap)).toBe(null);
	});
});
