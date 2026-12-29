import { describe, expect, it } from 'vitest';
import type { Brand, Device } from './api/types';
import { groupByLocation } from './browse';
import { fmt, plural } from './i18n';
import { brandModel, deviceIndex, deviceLabel } from './labels';
import { parseViewerHash, viewerHash } from './viewer';

describe('deviceLabel', () => {
	it('reads like "Dishwasher (Bosch SMV4HCX48E)"', () => {
		expect(deviceLabel({ name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' })).toBe(
			'Dishwasher (Bosch SMV4HCX48E)'
		);
		expect(
			deviceLabel({ name: 'Bosch SMV4HCX48E Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' })
		).toBe('Bosch SMV4HCX48E Dishwasher');
		expect(deviceLabel({ name: 'Fridge', brand: null, model: null })).toBe('Fridge');
		expect(brandModel({ name: 'Fridge', brand: 'Miele', model: null })).toBe('Miele');
		expect(brandModel({ name: 'Fridge', brand: null, model: ' ' })).toBeNull();
	});
});

function device(id: number, name: string, extra: Partial<Device> = {}): Device {
	return {
		id,
		space_id: 1,
		location_id: null,
		brand_id: null,
		name,
		category: null,
		device_type: null,
		model: null,
		model_normalized: null,
		serial: null,
		purchase_date: null,
		price_cents: null,
		currency: null,
		seller: null,
		warranty_end: null,
		custom_fields: {},
		created_at: 0,
		updated_at: 0,
		...extra
	};
}

describe('deviceIndex', () => {
	it('joins brand names', () => {
		const brands: Brand[] = [{ id: 9, name: 'Bosch', normalized: 'bosch' }];
		const idx = deviceIndex(
			[device(1, 'Dishwasher', { brand_id: 9, model: 'SMV4HCX48E' }), device(2, 'Lamp')],
			brands
		);
		expect(idx.get(1)).toEqual({ name: 'Dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' });
		expect(idx.get(2)).toEqual({ name: 'Lamp', brand: null, model: null });
	});
});

describe('groupByLocation', () => {
	it('nests locations and collects unplaced devices last', () => {
		const loc = (id: number, name: string, parent_id: number | null = null, sort = 0) => ({
			id,
			space_id: 1,
			parent_id,
			name,
			sort
		});
		const groups = groupByLocation(
			[loc(2, 'Basement'), loc(1, 'Kitchen', null, -1), loc(3, 'Boiler room', 2)],
			[
				device(10, 'Washer', { location_id: 3 }),
				device(11, 'Dishwasher', { location_id: 1 }),
				device(12, 'Drill'),
				device(13, 'Lost', { location_id: 99 })
			]
		);
		expect(
			groups.map((g) => [g.location?.name ?? null, g.depth, g.devices.map((d) => d.name)])
		).toEqual([
			['Kitchen', 0, ['Dishwasher']],
			['Basement', 0, []],
			['Boiler room', 1, ['Washer']],
			[null, 0, ['Drill', 'Lost']]
		]);
	});
});

describe('viewer hash', () => {
	it('round-trips page and search', () => {
		expect(viewerHash(212, 'E24 drain')).toBe('#page=212&search=E24+drain');
		expect(viewerHash(1)).toBe('#page=1');
		expect(parseViewerHash('#page=212&search=E24+drain')).toEqual({
			page: 212,
			search: 'E24 drain'
		});
		expect(parseViewerHash('#page=0')).toEqual({ page: 1, search: '' });
		expect(parseViewerHash('')).toEqual({ page: 1, search: '' });
	});
});

describe('strings', () => {
	it('formats placeholders and plurals', () => {
		expect(fmt('p. {page}', { page: 2 })).toBe('p. 2');
		expect(fmt('{a} {missing}', { a: 'x' })).toBe('x {missing}');
		expect(plural(1, '1 page', '{count} pages')).toBe('1 page');
		expect(plural(3, '1 page', '{count} pages')).toBe('3 pages');
	});
});
