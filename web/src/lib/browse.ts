import type { Device, Location } from './api/types';

export interface Group {
	/** null: devices without a (known) location. */
	location: Location | null;
	depth: number;
	devices: Device[];
}

/** A location in tree order with its depth. */
export interface TreeEntry {
	location: Location;
	depth: number;
}

/**
 * Locations depth-first, children under their parent, siblings by sort then
 * name. Locations whose parent is unknown are roots; so is the first
 * location reached of a parent cycle (corrupt data must not hide rooms).
 */
export function locationTree(locations: Location[]): TreeEntry[] {
	const ids = new Set(locations.map((l) => l.id));
	const byParent = new Map<number | null, Location[]>();
	for (const l of locations) {
		const parent = l.parent_id !== null && ids.has(l.parent_id) ? l.parent_id : null;
		byParent.set(parent, [...(byParent.get(parent) ?? []), l]);
	}
	const order = (a: Location, b: Location) => a.sort - b.sort || a.name.localeCompare(b.name);
	for (const list of byParent.values()) list.sort(order);
	const out: TreeEntry[] = [];
	const seen = new Set<number>();
	const walk = (parent: number | null, depth: number) => {
		for (const l of byParent.get(parent) ?? []) {
			if (seen.has(l.id)) continue;
			seen.add(l.id);
			out.push({ location: l, depth });
			walk(l.id, depth + 1);
		}
	};
	walk(null, 0);
	// Whatever is left sits in a cycle: start a root at each unvisited one.
	for (const l of [...locations].sort(order)) {
		if (seen.has(l.id)) continue;
		seen.add(l.id);
		out.push({ location: l, depth: 0 });
		walk(l.id, 1);
	}
	return out;
}

/** Locations depth-first (children under their parent), each with its devices. */
export function groupByLocation(locations: Location[], devices: Device[]): Group[] {
	const ids = new Set(locations.map((l) => l.id));
	const devicesAt = (id: number | null) =>
		devices
			.filter((d) =>
				id === null ? d.location_id === null || !ids.has(d.location_id) : d.location_id === id
			)
			.sort((a, b) => a.name.localeCompare(b.name));
	const out: Group[] = locationTree(locations).map(({ location, depth }) => ({
		location,
		depth,
		devices: devicesAt(location.id)
	}));
	const rest = devicesAt(null);
	if (rest.length) out.push({ location: null, depth: 0, devices: rest });
	return out;
}
