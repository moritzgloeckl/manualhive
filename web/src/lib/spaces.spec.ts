import { describe, expect, it } from 'vitest';
import { choicesFrom, defaultChoices, isEmpty, membershipsFrom, moved } from './spaces';
import { pickSpace } from './session.svelte';

const spaces = [{ id: 1 }, { id: 7 }, { id: 3 }];
const view = (id: number) => ({
	id,
	name: `S${id}`,
	slug: `s${id}`,
	sort: id,
	role: 'editor' as const
});

describe('space memberships', () => {
	it('round-trips choices and memberships in space order', () => {
		const choices = choicesFrom(spaces, [
			{ space_id: 3, role: 'reader' },
			{ space_id: 1, role: 'editor' }
		]);
		expect(choices).toEqual({ 1: 'editor', 7: '', 3: 'reader' });
		expect(membershipsFrom(spaces, choices)).toEqual([
			{ space_id: 1, role: 'editor' },
			{ space_id: 3, role: 'reader' }
		]);
	});

	it('gives a new person the first space, following their role', () => {
		// `editor` is capped by the person's own role: a reader reads, and
		// writes once promoted (never frozen at today's role).
		expect(defaultChoices(spaces)).toEqual({ 1: 'editor', 7: '', 3: '' });
		expect(defaultChoices([])).toEqual({});
	});

	it('knows an empty space', () => {
		const none = {
			devices: 0,
			locations: 0,
			documents: 0,
			essentials: 0,
			labels: 0,
			nameplates: 0
		};
		expect(isEmpty(none)).toBe(true);
		expect(isEmpty({ ...none, labels: 1 })).toBe(false);
		expect(isEmpty(undefined)).toBe(false);
	});

	it('moves entries up and down, never out of range', () => {
		expect(moved([1, 2, 3], 1, -1)).toEqual([2, 1, 3]);
		expect(moved([1, 2, 3], 1, 1)).toEqual([1, 3, 2]);
		expect(moved([1, 2, 3], 0, -1)).toEqual([1, 2, 3]);
		expect(moved([1, 2, 3], 2, 1)).toEqual([1, 2, 3]);
	});
});

describe('pickSpace', () => {
	it('shows all spaces for single-space users and unknown choices', () => {
		expect(pickSpace([view(1)], 1)).toBeNull();
		expect(pickSpace([view(1), view(2)], null)).toBeNull();
		expect(pickSpace([view(1), view(2)], 9)).toBeNull();
	});

	it('keeps a valid stored choice', () => {
		expect(pickSpace([view(1), view(2)], 2)).toBe(2);
	});
});
