import { describe, expect, it } from 'vitest';
import type { SlimJob, SlimResult } from './api/types';
import { languageChoices, slimChanged, slimRequest, slimSettled, slimSummary } from './slim';

describe('languageChoices', () => {
	it('offers the household languages once, English when none', () => {
		expect(languageChoices(['de', ' EN ', 'de'])).toEqual(['de', 'en']);
		expect(languageChoices([])).toEqual(['en']);
	});
});

describe('slimRequest', () => {
	it('leaves the languages to the server when all are chosen', () => {
		expect(slimRequest(['en', 'de'], ['de', 'en'], true)).toEqual({ leave_out_safety: true });
	});
	it('sends a narrower choice', () => {
		expect(slimRequest(['de'], ['de', 'en'], false)).toEqual({
			languages: ['de'],
			leave_out_safety: false
		});
	});
	it('needs at least one language', () => {
		expect(slimRequest([], ['en'], false)).toBeNull();
	});
});

const job = (over: Partial<SlimJob> = {}): SlimJob => ({
	id: 'a'.repeat(32),
	kind: 'slim',
	state: 'running',
	done: 0,
	total: 0,
	created_at: 0,
	filename: null,
	bytes: null,
	error: null,
	...over
});

describe('polling', () => {
	it('stops when the job is settled and follows progress', () => {
		expect(slimSettled(job())).toBe(false);
		expect(slimSettled(job({ state: 'failed' }))).toBe(true);
		expect(slimChanged(job(), job({ done: 1 }))).toBe(true);
		expect(slimChanged(job(), job())).toBe(false);
	});
});

describe('slimSummary', () => {
	it('says what is in and what was left out', () => {
		const r: SlimResult = {
			device_id: 1,
			languages: ['en'],
			leave_out_safety: true,
			front_pages: 1,
			total_pages: 5,
			pages: [
				{ slim_page: 2, document_id: 3, page_no: 9, pinned: true },
				{ slim_page: 3, document_id: 3, page_no: 1, pinned: false }
			],
			documents: [
				{
					document_id: 3,
					title: 'Manual',
					pages: 10,
					kept: 4,
					ranges: '1–3',
					left_out_language: 5,
					other_languages: ['fr'],
					left_out_safety: 1
				}
			],
			left_out: [{ document_id: 4, title: 'Spec sheet', reason: 'not_a_manual' }],
			receipts_left_out: 2
		};
		expect(slimSummary(r)).toEqual([
			'1 pinned page first',
			'Manual: 4 of 10 pages',
			'5 pages in other languages left out',
			'1 safety page left out',
			'Spec sheet: not a manual',
			'2 receipts and warranty papers not included'
		]);
	});

	it('names documents over the size cap with their size and pinned pages', () => {
		const r: SlimResult = {
			device_id: 1,
			languages: ['en'],
			leave_out_safety: false,
			front_pages: 1,
			total_pages: 1,
			pages: [],
			documents: [],
			left_out: [
				{
					document_id: 7,
					title: 'Big scan',
					reason: 'too_large',
					bytes: 90 * 1024 * 1024,
					pinned_pages: 2
				},
				{ document_id: 8, title: 'Other scan', reason: 'too_large' }
			],
			receipts_left_out: 0
		};
		expect(slimSummary(r)).toEqual([
			'Big scan: too large for a slim edition (90 MB; at most 32 MB of manuals go into one)',
			'2 of its pinned pages are left out with it',
			'Other scan: too large for a slim edition (at most 32 MB of manuals go into one)'
		]);
	});
});
