import type { Device, Document, Location, SearchHit } from './api/types';
import { locationTree } from './browse';
import { locale } from './i18n';

/**
 * The two-letter monogram on a device's hex badge: the initials of the first
 * two words ("Washing machine" → "Wm"), or the first two letters of a single
 * word ("Dishwasher" → "Di"). Letters and digits only; "?" when there are none.
 */
export type GridMode = 'favorites' | 'recent' | 'all';

/**
 * Which devices fill Home's grid: favorites first; with none, the devices
 * opened lately; with neither (a fresh or shared library), the most recently
 * changed devices so Home never looks empty while devices exist.
 * `favoriteDocs` counts favorite documents, which also keep the grid in
 * favorites mode. At most `max` devices.
 */
export function homeGrid(
	favorites: Device[],
	favoriteDocs: number,
	recent: Device[],
	all: Iterable<Device>,
	max: number
): { mode: GridMode; devices: Device[] } {
	if (favorites.length || favoriteDocs)
		return { mode: 'favorites', devices: favorites.slice(0, max) };
	if (recent.length) return { mode: 'recent', devices: recent.slice(0, max) };
	const devices = [...all]
		.sort((a, b) => b.updated_at - a.updated_at || a.name.localeCompare(b.name))
		.slice(0, max);
	return { mode: 'all', devices };
}

export function monogram(name: string): string {
	const words = name
		.split(/[^\p{L}\p{N}]+/u)
		.map((w) => w.trim())
		.filter(Boolean);
	if (!words.length) return '?';
	const chars =
		words.length === 1 ? Array.from(words[0]).slice(0, 2) : [words[0][0], words[1][0] ?? ''];
	const [first, second = ''] = chars.map((c) => String(c));
	return first.toLocaleUpperCase() + second.toLocaleLowerCase();
}

/** A room in the sidebar: a top-level location, with its direct sub-rooms. */
export interface Room {
	location: Location;
	/** Devices in this room and all rooms below it. */
	count: number;
	children: Room[];
}

/** Ids of `root` and every location below it (cycle-safe). */
export function subtreeIds(locations: Location[], root: number): Set<number> {
	const children = new Map<number, number[]>();
	for (const l of locations) {
		if (l.parent_id === null) continue;
		children.set(l.parent_id, [...(children.get(l.parent_id) ?? []), l.id]);
	}
	const out = new Set<number>();
	const stack = [root];
	while (stack.length) {
		const id = stack.pop()!;
		if (out.has(id)) continue;
		out.add(id);
		stack.push(...(children.get(id) ?? []));
	}
	return out;
}

/**
 * Top-level rooms in tree order with device counts (including nested rooms),
 * each with its direct children (one level of disclosure in the sidebar).
 */
export function roomList(locations: Location[], devices: Device[]): Room[] {
	const tree = locationTree(locations);
	const count = (id: number) => {
		const ids = subtreeIds(locations, id);
		return devices.filter((d) => d.location_id !== null && ids.has(d.location_id)).length;
	};
	const rooms: Room[] = [];
	for (const { location, depth } of tree) {
		const room: Room = { location, count: count(location.id), children: [] };
		if (depth === 0) rooms.push(room);
		else if (depth === 1) rooms[rooms.length - 1]?.children.push(room);
	}
	return rooms;
}

/** "Basement › Boiler room": the names from the top-level room down to `id`. */
export function locationPath(locations: Location[], id: number | null): string[] {
	return locationChain(locations, id).map((l) => l.name);
}

/** The rooms from the top down to room `id` (cycles are cut). */
export function locationChain(locations: Location[], id: number | null): Location[] {
	const byId = new Map(locations.map((l) => [l.id, l]));
	const out: Location[] = [];
	const seen = new Set<number>();
	let cur = id === null ? undefined : byId.get(id);
	while (cur && !seen.has(cur.id)) {
		seen.add(cur.id);
		out.unshift(cur);
		cur = cur.parent_id === null ? undefined : byId.get(cur.parent_id);
	}
	return out;
}

/** Pages and documents that search can find (ready documents only). */
export function libraryStats(documents: Document[]): { pages: number; documents: number } {
	const ready = documents.filter((d) => d.status === 'ready');
	return {
		pages: ready.reduce((n, d) => n + (d.page_count ?? 0), 0),
		documents: ready.length
	};
}

/** The hit shown as "Best match": the best-ranked error-code hit, if any. */
export function bestMatch(hits: SearchHit[]): SearchHit | null {
	return hits.find((h) => h.source === 'code') ?? null;
}

export interface DeviceChip {
	id: number;
	name: string;
	count: number;
}

/** Devices among the hits with their hit counts, most hits first. */
export function deviceChips(hits: SearchHit[]): DeviceChip[] {
	const by = new Map<number, DeviceChip>();
	for (const h of hits) {
		for (const d of h.devices) {
			const chip = by.get(d.id) ?? { id: d.id, name: d.name, count: 0 };
			chip.count++;
			by.set(d.id, chip);
		}
	}
	return [...by.values()].sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
}

/**
 * Other spellings to suggest when nothing matched: for codes like "E24",
 * "E 24" and "E-24" (and back); for several words, the first word alone.
 */
export function queryVariants(q: string): string[] {
	const s = q.trim();
	const code = /^([A-Za-z]{1,3})[\s-]?(\d{1,4})$/.exec(s);
	if (code) {
		const [, a, b] = code;
		return [`${a}${b}`, `${a} ${b}`, `${a}-${b}`].filter((v) => v !== s);
	}
	const words = s.split(/\s+/).filter(Boolean);
	if (words.length > 1) return [words.slice(0, -1).join(' ')];
	return [];
}

/** "2 hr. ago", "yesterday", "3 days ago" for a unix time in milliseconds. */
export function relativeTime(ms: number, now = Date.now()): string {
	const diff = Math.round((ms - now) / 1000);
	const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style: 'short' });
	const abs = Math.abs(diff);
	if (abs < 60) return rtf.format(0, 'second');
	if (abs < 3600) return rtf.format(Math.round(diff / 60), 'minute');
	if (abs < 86400) return rtf.format(Math.round(diff / 3600), 'hour');
	if (abs < 86400 * 30) return rtf.format(Math.round(diff / 86400), 'day');
	return new Date(ms).toLocaleDateString(locale, { day: 'numeric', month: 'short' });
}

const RECENT_KEY = 'manualhive.recentSearches';
const RECENT_MAX = 5;

/** The minimal Storage surface (a fake in tests). */
export type SearchStore = Pick<Storage, 'getItem' | 'setItem'>;

function store(): SearchStore | null {
	try {
		return typeof localStorage === 'undefined' ? null : localStorage;
	} catch {
		return null;
	}
}

/** Recent searches on this device, newest first (at most 5). */
export function recentSearches(s: SearchStore | null = store()): string[] {
	try {
		const raw = JSON.parse(s?.getItem(RECENT_KEY) ?? '[]') as unknown;
		return Array.isArray(raw)
			? raw.filter((x): x is string => typeof x === 'string').slice(0, RECENT_MAX)
			: [];
	} catch {
		return [];
	}
}

/** Remembers `q` as the newest recent search (case-insensitive de-duplication). */
export function rememberSearch(q: string, s: SearchStore | null = store()): string[] {
	const term = q.trim().slice(0, 100);
	if (!term) return recentSearches(s);
	const list = [
		term,
		...recentSearches(s).filter((x) => x.toLowerCase() !== term.toLowerCase())
	].slice(0, RECENT_MAX);
	try {
		s?.setItem(RECENT_KEY, JSON.stringify(list));
	} catch {
		// Storage full or disabled: recent searches are a convenience only.
	}
	return list;
}
