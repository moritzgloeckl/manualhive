import type { Membership, SpaceContents, SpaceView } from './api/types';

/**
 * A membership choice per space: not a member, read only (`reader`), or a
 * member who follows their own role (`editor`).
 */
export type SpaceChoice = '' | 'reader' | 'editor';

/** The per-space choices for a membership editor, in space order. */
export function choicesFrom(
	spaces: Pick<SpaceView, 'id'>[],
	memberships: Membership[]
): Record<number, SpaceChoice> {
	const out: Record<number, SpaceChoice> = {};
	for (const s of spaces) {
		out[s.id] = memberships.find((m) => m.space_id === s.id)?.role ?? '';
	}
	return out;
}

/** The memberships a set of choices stands for (spaces left out: not a member). */
export function membershipsFrom(
	spaces: Pick<SpaceView, 'id'>[],
	choices: Record<number, SpaceChoice>
): Membership[] {
	const out: Membership[] = [];
	for (const s of spaces) {
		const c = choices[s.id];
		if (c === 'reader' || c === 'editor') out.push({ space_id: s.id, role: c });
	}
	return out;
}

/**
 * What a new person gets by default: the first space, as a member who
 * follows their role (`editor` is capped by the person's own role, so a
 * reader still only reads there, and writes once promoted).
 */
export function defaultChoices(spaces: Pick<SpaceView, 'id'>[]): Record<number, SpaceChoice> {
	const out: Record<number, SpaceChoice> = {};
	spaces.forEach((s, i) => {
		out[s.id] = i === 0 ? 'editor' : '';
	});
	return out;
}

/** Whether a space holds nothing (and so can be deleted). */
export function isEmpty(c: SpaceContents | undefined): boolean {
	return (
		!!c &&
		c.devices === 0 &&
		c.locations === 0 &&
		c.documents === 0 &&
		c.essentials === 0 &&
		c.labels === 0 &&
		c.nameplates === 0
	);
}

/** `ids` with the entry at `index` moved by `delta` (-1 up, +1 down). */
export function moved<T>(ids: T[], index: number, delta: number): T[] {
	const to = index + delta;
	if (index < 0 || index >= ids.length || to < 0 || to >= ids.length) return ids.slice();
	const out = ids.slice();
	const [x] = out.splice(index, 1);
	out.splice(to, 0, x);
	return out;
}
