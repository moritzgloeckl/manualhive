import type { Preset } from './api/types';

const key = (s: string) => s.trim().split(/\s+/).join(' ').toLowerCase();

/** The preset a category text picks: its id, name or an alias (case and spacing ignored). */
export function findPreset(presets: Preset[], category: string): Preset | null {
	const k = key(category);
	if (!k) return null;
	return (
		presets.find((p) => p.id === k || key(p.name) === k || p.aliases.some((a) => key(a) === k)) ??
		null
	);
}
