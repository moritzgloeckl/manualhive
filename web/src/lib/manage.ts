import type { DocType, Location } from './api/types';
import { locationTree } from './browse';

/** Document types in the order the pickers list them. */
export const DOC_TYPES: DocType[] = [
	'manual',
	'quick_guide',
	'service_manual',
	'installation',
	'spec_sheet',
	'parts_diagram',
	'safety',
	'warranty',
	'receipt',
	'web_manual',
	'video',
	'other'
];

/** `<option>`s for a location picker: tree order, nested names as paths ("House › Kitchen"). */
export function locationOptions(
	locations: Location[],
	exclude?: number
): { id: number; label: string }[] {
	const byId = new Map(locations.map((l) => [l.id, l]));
	const path = (l: Location): string => {
		const names = [l.name];
		const seen = new Set([l.id]);
		let p = l.parent_id;
		while (p !== null && byId.has(p) && !seen.has(p)) {
			seen.add(p);
			const parent = byId.get(p)!;
			names.unshift(parent.name);
			p = parent.parent_id;
		}
		return names.join(' › ');
	};
	// Moving a location under itself or its descendants would make a cycle.
	const banned = new Set<number>();
	if (exclude !== undefined) {
		banned.add(exclude);
		let grew = true;
		while (grew) {
			grew = false;
			for (const l of locations) {
				if (l.parent_id !== null && banned.has(l.parent_id) && !banned.has(l.id)) {
					banned.add(l.id);
					grew = true;
				}
			}
		}
	}
	return locationTree(locations)
		.filter(({ location }) => !banned.has(location.id))
		.map(({ location }) => ({ id: location.id, label: path(location) }));
}

/** The words of a synonym group typed as "descale, decalcify, entkalken":
 * split at commas (or semicolons/new lines), trimmed, duplicates (ignoring
 * case) and empty entries dropped. */
export function parseTerms(input: string): string[] {
	const out: string[] = [];
	for (const raw of input.split(/[,;\n]/)) {
		const term = raw.trim().replace(/\s+/g, ' ');
		if (term && !out.some((o) => o.toLowerCase() === term.toLowerCase())) out.push(term);
	}
	return out;
}
