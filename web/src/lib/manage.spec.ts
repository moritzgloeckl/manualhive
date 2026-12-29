import { describe, expect, it } from 'vitest';
import type { Location } from './api/types';
import { groupByLocation, locationTree } from './browse';
import { DOC_TYPES, locationOptions, parseTerms } from './manage';
import { canOpen, requiredRole } from './session.svelte';
import { isDateOrEmpty, isWebUrl, orNull, passwordLength } from './validate';

const loc = (id: number, name: string, parent_id: number | null = null, sort = 0): Location => ({
	id,
	space_id: 1,
	parent_id,
	name,
	sort
});

describe('locationTree', () => {
	it('keeps locations of a parent cycle as roots instead of dropping them', () => {
		// 2 → 3 → 2 is a cycle (corrupt data); 1 is a normal root.
		const tree = locationTree([loc(1, 'Kitchen'), loc(2, 'Attic', 3), loc(3, 'Loft', 2)]);
		expect(tree.map((e) => [e.location.name, e.depth])).toEqual([
			['Kitchen', 0],
			['Attic', 0],
			['Loft', 1]
		]);
		// A self-parented location also shows up.
		expect(locationTree([loc(5, 'Shed', 5)]).map((e) => e.location.name)).toEqual(['Shed']);
	});

	it('shows devices of locations in a cycle when browsing', () => {
		const groups = groupByLocation(
			[loc(2, 'Attic', 3), loc(3, 'Loft', 2)],
			[
				{
					id: 9,
					space_id: 1,
					location_id: 3,
					brand_id: null,
					name: 'Heater',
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
					updated_at: 0
				}
			]
		);
		expect(groups.flatMap((g) => g.devices.map((d) => d.name))).toEqual(['Heater']);
	});
});

describe('locationOptions', () => {
	const locs = [loc(1, 'House'), loc(2, 'Kitchen', 1), loc(3, 'Sink', 2), loc(4, 'Garage')];

	it('labels nested locations with their path, in tree order', () => {
		expect(locationOptions(locs).map((o) => o.label)).toEqual([
			'Garage',
			'House',
			'House › Kitchen',
			'House › Kitchen › Sink'
		]);
	});

	it('leaves out a location and its descendants (no cycles when moving)', () => {
		expect(locationOptions(locs, 2).map((o) => o.id)).toEqual([4, 1]);
	});
});

describe('route roles', () => {
	it('protects management routes', () => {
		expect(requiredRole('/')).toBeNull();
		expect(requiredRole('/browse')).toBeNull();
		expect(requiredRole('/device/[id]')).toBeNull();
		expect(requiredRole('/label/[id]')).toBeNull();
		expect(requiredRole('/device/[id]/sticker')).toBe('editor');
		expect(requiredRole('/manage/labels')).toBe('editor');
		expect(requiredRole('/account')).toBeNull();
		expect(requiredRole('/view/[doc]')).toBeNull();
		expect(requiredRole('/view/[doc]/ai')).toBe('editor');
		expect(requiredRole('/import')).toBe('editor');
		expect(requiredRole('/inbox')).toBe('editor');
		expect(requiredRole('/scan')).toBe('editor');
		expect(requiredRole('/nameplates')).toBe('editor');
		expect(requiredRole('/find')).toBe('editor');
		expect(requiredRole('/manage/finder')).toBe('admin');
		expect(requiredRole('/manage/source-watch')).toBe('editor');
		expect(requiredRole('/manage')).toBe('editor');
		expect(requiredRole('/manage/devices/[id]')).toBe('editor');
		expect(requiredRole('/manage/users')).toBe('admin');
		expect(requiredRole('/manage/settings')).toBe('admin');
		expect(requiredRole('/manage/ledger')).toBe('admin');
		expect(requiredRole('/manage/notifications')).toBe('admin');
		// Prefixes match whole segments only.
		expect(requiredRole('/importer')).toBeNull();
	});

	it('lets each role open what it may', () => {
		expect(canOpen('/import', 'reader')).toBe(false);
		expect(canOpen('/manage/users', 'reader')).toBe(false);
		expect(canOpen('/import', 'editor')).toBe(true);
		expect(canOpen('/manage/users', 'editor')).toBe(false);
		expect(canOpen('/manage/users', 'admin')).toBe(true);
		expect(canOpen('/browse', 'reader')).toBe(true);
	});
});

describe('form checks', () => {
	it('accepts only http(s) URLs with a host', () => {
		expect(isWebUrl('https://media3.bosch-home.com/Documents/manual.pdf')).toBe(true);
		expect(isWebUrl('  http://example.com/a.pdf ')).toBe(true);
		for (const bad of [
			'',
			'not a url',
			'ftp://x/y.pdf',
			'example.com/a.pdf',
			'https://',
			'javascript:alert(1)'
		])
			expect(isWebUrl(bad), bad).toBe(false);
	});

	it('checks calendar dates', () => {
		expect(isDateOrEmpty('')).toBe(true);
		expect(isDateOrEmpty('2024-02-29')).toBe(true);
		expect(isDateOrEmpty('2023-02-29')).toBe(false);
		expect(isDateOrEmpty('2024-13-01')).toBe(false);
		expect(isDateOrEmpty('31.03.2024')).toBe(false);
	});

	it('trims optional fields and counts password characters', () => {
		expect(orNull('  ')).toBeNull();
		expect(orNull(' Bosch ')).toBe('Bosch');
		expect(passwordLength('äöü😀')).toBe(4);
	});

	it('lists every document type once', () => {
		expect(new Set(DOC_TYPES).size).toBe(DOC_TYPES.length);
		expect(DOC_TYPES).toContain('manual');
	});
});

describe('parseTerms', () => {
	it('splits, trims and dedupes synonym words', () => {
		expect(parseTerms(' descale, Entkalken ;détartrer,\n descale , ,drain   pump')).toEqual([
			'descale',
			'Entkalken',
			'détartrer',
			'drain pump'
		]);
		expect(parseTerms('')).toEqual([]);
		expect(parseTerms('Kalk, kalk')).toEqual(['Kalk']);
	});
});
