import { describe, expect, it } from 'vitest';
import type { Document } from './api/types';
import {
	customFields,
	formatDay,
	formatPrice,
	isoToday,
	mainDocument,
	nextDue,
	parseAmount,
	warranty,
	warrantyChip,
	daysUntil
} from './device';

const today = new Date(2026, 11, 8);

describe('warranty', () => {
	it('is active with months left and the share of the period left', () => {
		const w = warranty('2027-12-08', '2025-12-08', today)!;
		expect(w.state).toBe('active');
		expect(w.date).toBe('Dec 8, 2027');
		expect(w.months).toBe(11);
		expect(w.left).toBeCloseTo(0.5, 2);
	});

	it('is expiring within 60 days and expired after the end', () => {
		expect(warranty('2027-02-06', null, today)!.state).toBe('expiring');
		expect(warranty('2027-02-07', null, today)!.state).toBe('active');
		expect(warranty('2026-12-08', null, today)!).toMatchObject({ state: 'expiring', days: 0 });
		const gone = warranty('2026-12-07', null, today)!;
		expect(gone).toMatchObject({ state: 'expired', days: -1, months: 0, left: 0 });
	});

	it('needs a date', () => {
		expect(warranty(null, null, today)).toBeNull();
		expect(warranty('soon', null, today)).toBeNull();
	});
});

describe('device details', () => {
	it('formats dates and prices', () => {
		expect(formatDay('2025-03-14')).toBe('Mar 14, 2025');
		expect(formatDay('March')).toBe('March');
		expect(formatPrice(64900, 'EUR')).toBe('€649.00');
		expect(formatPrice(1999, null)).toBe('19.99');
		expect(formatPrice(null, 'EUR')).toBeNull();
	});

	it('lists custom fields with a value (a field named "Note" too)', () => {
		const f = { Filter: 'DW-7', Note: 'Descale monthly', empty: ' ', n: 3, nil: null };
		expect(customFields(f)).toEqual([
			['Filter', 'DW-7'],
			['Note', 'Descale monthly'],
			['n', '3']
		]);
	});

	it('opens a ready manual first', () => {
		const d = (id: number, status: Document['status'], doc_type: string) =>
			({ id, status, doc_type }) as Document;
		expect(mainDocument([d(1, 'ready', 'receipt'), d(2, 'ready', 'manual')])?.id).toBe(2);
		expect(mainDocument([d(1, 'processing', 'manual'), d(3, 'ready', 'receipt')])?.id).toBe(3);
		expect(mainDocument([d(1, 'failed', 'manual')])).toBeNull();
		expect(mainDocument([{ ...d(1, 'ready', 'manual'), kind: 'link' }])).toBeNull();
	});
});

describe('consumables and costs', () => {
	it('computes when a consumable is due', () => {
		expect(nextDue('2026-11-08', 60, today)).toEqual({ day: '2027-01-07', days: 30 });
		expect(nextDue('2026-10-01', 30, today)).toEqual({ day: '2026-10-31', days: -38 });
		expect(nextDue(null, 30, today)).toBeNull();
		expect(nextDue('2026-10-01', null, today)).toBeNull();
	});

	it('formats today and parses amounts', () => {
		expect(isoToday(today)).toBe('2026-12-08');
		expect(parseAmount('12,90')).toBe(1290);
		expect(parseAmount(' 129 ')).toBe(12900);
		expect(parseAmount('0.5')).toBe(50);
		expect(parseAmount('')).toBeNull();
		expect(parseAmount('-3')).toBeNull();
		expect(parseAmount('1.234')).toBeNull();
	});
});

describe('warrantyChip', () => {
	const dev = (end: string | null) => ({ warranty_end: end, purchase_date: '2025-01-01' });
	it('shows only for warranties ending soon or expired', () => {
		expect(warrantyChip(dev('2027-12-08'), today)).toBeNull();
		expect(warrantyChip(dev(null), today)).toBeNull();
		expect(warrantyChip(dev('2026-12-20'), today)).toEqual({ state: 'expiring', days: 12 });
		expect(warrantyChip(dev('2026-12-08'), today)).toEqual({ state: 'expiring', days: 0 });
		expect(warrantyChip(dev('2026-12-01'), today)).toEqual({ state: 'expired', days: -7 });
	});
});

describe('daysUntil', () => {
	it('counts whole days from today', () => {
		expect(daysUntil('2026-12-08', today)).toBe(0);
		expect(daysUntil('2027-03-08', today)).toBe(90);
		expect(daysUntil('2026-12-01', today)).toBe(-7);
		expect(daysUntil('nope', today)).toBeNull();
	});
});
