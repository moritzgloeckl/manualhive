import { describe, expect, it } from 'vitest';
import type { Preset } from './api/types';
import { findPreset } from './presets';

const dishwasher: Preset = {
	id: 'dishwasher',
	name: 'Dishwasher',
	aliases: ['geschirrspüler', 'lave-vaisselle'],
	icon: '🍽️',
	pinned_pages: [],
	tasks: [],
	consumables: []
};

describe('findPreset', () => {
	it('matches id, name and aliases, ignoring case and spacing', () => {
		expect(findPreset([dishwasher], ' Dishwasher ')).toBe(dishwasher);
		expect(findPreset([dishwasher], 'GESCHIRRSPÜLER')).toBe(dishwasher);
		expect(findPreset([dishwasher], 'dishwasher')).toBe(dishwasher);
		expect(findPreset([dishwasher], 'Toaster')).toBeNull();
		expect(findPreset([dishwasher], '')).toBeNull();
	});
});
