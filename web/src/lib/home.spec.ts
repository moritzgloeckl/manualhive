import { describe, expect, it } from 'vitest';
import type { Device, Location, SearchHit } from './api/types';
import {
	bestMatch,
	deviceChips,
	homeGrid,
	libraryStats,
	locationPath,
	monogram,
	queryVariants,
	recentSearches,
	relativeTime,
	rememberSearch,
	roomList,
	subtreeIds,
	type SearchStore
} from './home';

function loc(id: number, name: string, parent_id: number | null = null, sort = 0): Location {
	return { id, space_id: 1, parent_id, name, sort };
}

function dev(id: number, location_id: number | null): Device {
	return {
		id,
		space_id: 1,
		location_id,
		brand_id: null,
		name: `Device ${id}`,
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
	};
}

function hit(page: number, source: SearchHit['source'], devices: [number, string][]): SearchHit {
	return {
		document: { id: page, title: `Doc ${page}` },
		devices: devices.map(([id, name]) => ({ id, name })),
		page,
		lang: 'en',
		score: 1,
		snippet: { text: 'x', highlights: [] },
		codes: [],
		source
	};
}

describe('monogram', () => {
	it('takes two initials or the first two letters', () => {
		expect(monogram('Washing machine')).toBe('Wm');
		expect(monogram('espresso machine')).toBe('Em');
		expect(monogram('Dishwasher')).toBe('Di');
		expect(monogram('TV')).toBe('Tv');
		expect(monogram('Ölheizung')).toBe('Öl');
		expect(monogram('  -- ')).toBe('?');
		expect(monogram('X')).toBe('X');
	});
});

describe('rooms', () => {
	const locations = [
		loc(1, 'Kitchen', null, 1),
		loc(2, 'Basement', null, 2),
		loc(3, 'Boiler room', 2),
		loc(4, 'Shelf', 3),
		// A corrupt cycle must not hang.
		loc(5, 'Loop A', 6),
		loc(6, 'Loop B', 5)
	];
	const devices = [dev(1, 1), dev(2, 1), dev(3, 3), dev(4, 4), dev(5, null)];

	it('counts devices in nested rooms and keeps one level of children', () => {
		const rooms = roomList(locations, devices);
		expect(rooms.map((r) => [r.location.name, r.count])).toEqual([
			['Kitchen', 2],
			['Basement', 2],
			['Loop A', 0]
		]);
		expect(rooms[1].children.map((r) => [r.location.name, r.count])).toEqual([['Boiler room', 2]]);
		expect(rooms[2].children.map((r) => r.location.name)).toEqual(['Loop B']);
	});

	it('finds every location below a room, cycle-safe', () => {
		expect([...subtreeIds(locations, 2)].sort()).toEqual([2, 3, 4]);
		expect([...subtreeIds(locations, 5)].sort()).toEqual([5, 6]);
	});

	it('names the path from the top room', () => {
		expect(locationPath(locations, 4)).toEqual(['Basement', 'Boiler room', 'Shelf']);
		expect(locationPath(locations, null)).toEqual([]);
		expect(locationPath(locations, 5)).toEqual(['Loop B', 'Loop A']);
	});
});

describe('search helpers', () => {
	it('picks the best-ranked code hit as the best match', () => {
		const hits = [hit(1, 'text', []), hit(2, 'code', [[1, 'Dishwasher']]), hit(3, 'code', [])];
		expect(bestMatch(hits)?.page).toBe(2);
		expect(bestMatch([hit(1, 'text', [])])).toBeNull();
	});

	it('counts hits per device for the filter chips', () => {
		const chips = deviceChips([
			hit(1, 'text', [[2, 'Washer']]),
			hit(2, 'text', [
				[1, 'Dishwasher'],
				[2, 'Washer']
			]),
			hit(3, 'text', [])
		]);
		expect(chips).toEqual([
			{ id: 2, name: 'Washer', count: 2 },
			{ id: 1, name: 'Dishwasher', count: 1 }
		]);
	});

	it('suggests other spellings of codes, and fewer words', () => {
		expect(queryVariants('E24')).toEqual(['E 24', 'E-24']);
		expect(queryVariants('e-24')).toEqual(['e24', 'e 24']);
		expect(queryVariants('drain pump filter')).toEqual(['drain pump']);
		expect(queryVariants('descale')).toEqual([]);
	});

	it('sums pages of ready documents', () => {
		const d = (status: 'ready' | 'failed', page_count: number | null) =>
			({ status, page_count }) as unknown as import('./api/types').Document;
		expect(libraryStats([d('ready', 4), d('ready', null), d('failed', 9)])).toEqual({
			pages: 4,
			documents: 2
		});
	});

	it('formats times relative to now', () => {
		const now = Date.UTC(2026, 0, 10, 12);
		const s = now;
		expect(relativeTime(s - 30_000, now)).toBe('now');
		expect(relativeTime(s - 2 * 3_600_000, now)).toBe('2 hr. ago');
		expect(relativeTime(s - 86_400_000, now)).toBe('yesterday');
		expect(relativeTime(s - 3 * 86_400_000, now)).toBe('3 days ago');
	});
});

describe('recent searches', () => {
	function fake(): SearchStore & { data: Map<string, string> } {
		const data = new Map<string, string>();
		return {
			data,
			getItem: (k) => data.get(k) ?? null,
			setItem: (k, v) => void data.set(k, v)
		};
	}

	it('keeps the newest five, without duplicates', () => {
		const s = fake();
		for (const q of ['a', 'b', 'c', 'd', 'e', 'f']) rememberSearch(q, s);
		expect(recentSearches(s)).toEqual(['f', 'e', 'd', 'c', 'b']);
		rememberSearch(' C ', s);
		expect(recentSearches(s)).toEqual(['C', 'f', 'e', 'd', 'b']);
		rememberSearch('   ', s);
		expect(recentSearches(s)).toHaveLength(5);
	});

	it('survives broken or missing storage', () => {
		const s = fake();
		s.data.set('manualhive.recentSearches', '{not json');
		expect(recentSearches(s)).toEqual([]);
		expect(recentSearches(null)).toEqual([]);
		expect(rememberSearch('E24', null)).toEqual(['E24']);
	});
});

describe('homeGrid', () => {
	const at = (id: number, updated_at: number): Device => ({ ...dev(id, null), updated_at });
	const all = [at(1, 10), at(2, 30), at(3, 20)];

	it('prefers favorites, capped', () => {
		const g = homeGrid([at(2, 0), at(3, 0)], 0, [at(1, 0)], all, 1);
		expect(g.mode).toBe('favorites');
		expect(g.devices.map((d) => d.id)).toEqual([2]);
	});

	it('stays in favorites mode with only favorite documents', () => {
		expect(homeGrid([], 1, [at(1, 0)], all, 6)).toEqual({ mode: 'favorites', devices: [] });
	});

	it('falls back to recently opened devices', () => {
		const g = homeGrid([], 0, [at(3, 0)], all, 6);
		expect(g.mode).toBe('recent');
		expect(g.devices.map((d) => d.id)).toEqual([3]);
	});

	it('falls back to the most recently changed devices when nothing was opened', () => {
		const g = homeGrid([], 0, [], all, 2);
		expect(g.mode).toBe('all');
		expect(g.devices.map((d) => d.id)).toEqual([2, 3]);
	});

	it('is empty only when there are no devices', () => {
		expect(homeGrid([], 0, [], [], 6)).toEqual({ mode: 'all', devices: [] });
	});
});
