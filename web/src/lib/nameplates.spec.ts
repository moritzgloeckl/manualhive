import { describe, expect, it } from 'vitest';
import type { NameplateDraft } from './api/types';
import {
	anyPending,
	batches,
	cleanFields,
	fieldsOf,
	hasFacts,
	limitSelection,
	MAX_PHOTOS,
	mergeDrafts,
	withAiFills
} from './nameplates';

function draft(id: number, over: Partial<NameplateDraft> = {}): NameplateDraft {
	return {
		id,
		space_id: 1,
		sha256: 'a'.repeat(64),
		size: 1,
		filename: `p${id}.jpg`,
		status: 'ready',
		error: null,
		ocr_text: '',
		rotation: 0,
		name: null,
		brand: null,
		model: null,
		serial: null,
		production_date: null,
		device_type: null,
		edited: false,
		created_at: id,
		updated_at: id,
		matches: [],
		...over
	};
}

describe('nameplate helpers', () => {
	it('splits uploads into batches', () => {
		expect(batches([1, 2, 3, 4, 5, 6, 7], 3)).toEqual([[1, 2, 3], [4, 5, 6], [7]]);
		expect(batches([], 5)).toEqual([]);
		expect(batches([1, 2], 0)).toEqual([[1], [2]]);
	});

	it('limits a selection to 50 photos', () => {
		const files = Array.from({ length: 53 }, (_, i) => i);
		const { take, dropped } = limitSelection(files);
		expect(take).toHaveLength(MAX_PHOTOS);
		expect(dropped).toBe(3);
		expect(limitSelection([1, 2]).dropped).toBe(0);
	});

	it('knows pending drafts and facts', () => {
		expect(anyPending([draft(1), draft(2, { status: 'pending' })])).toBe(true);
		expect(anyPending([draft(1, { status: 'failed' })])).toBe(false);
		expect(hasFacts({ name: '  ' })).toBe(false);
		expect(hasFacts({ serial: 'X1' })).toBe(true);
		expect(cleanFields({ brand: ' Bosch ', model: '' })).toEqual({
			name: null,
			brand: 'Bosch',
			model: null,
			serial: null,
			production_date: null,
			device_type: null
		});
		expect(fieldsOf(draft(1, { model: 'SMV4' })).model).toBe('SMV4');
		expect(fieldsOf(draft(1)).brand).toBe('');
	});

	it('merges fresh drafts into the shown list', () => {
		const shown = [draft(1, { status: 'pending' }), draft(2, { name: 'typed' }), draft(3)];
		const fresh = [
			draft(4),
			draft(2, { name: 'from OCR', brand: 'Bosch' }),
			draft(1, { status: 'ready', brand: 'Miele' })
		];
		const out = mergeDrafts(shown, fresh, new Set([2]));
		expect(out.map((d) => d.id)).toEqual([1, 2, 4]);
		expect(out[0].brand).toBe('Miele');
		// A draft being edited keeps what the user typed.
		expect(out[1].name).toBe('typed');
		expect(out[1].brand).toBe(null);
	});
});

describe('withAiFills', () => {
	const ai = {
		source: 'ai' as const,
		brand: { value: 'Bosch', status: 'same' as const },
		model: { value: 'XQ 4417 B', status: 'fill' as const },
		serial: { value: 'FD 1234 5678', status: 'unverified' as const },
		device_type: { value: 'Dishwasher', status: 'fill' as const },
		doc_type: null,
		model_id: '1/vision-a',
		prompt_version: 1,
		generated_at: 1
	};
	const form = {
		name: '',
		brand: 'Bosch',
		model: '',
		serial: '',
		production_date: '',
		device_type: 'Typed by me'
	};

	it('fills only empty fields the AI may fill, never unverified numbers', () => {
		expect(withAiFills(form, ai)).toEqual({ ...form, model: 'XQ 4417 B' });
	});

	it('keeps the form without an AI reading', () => {
		expect(withAiFills(form, null)).toBe(form);
	});
});
