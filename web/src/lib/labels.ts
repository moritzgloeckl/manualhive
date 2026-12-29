import type { Brand, Device } from './api/types';

/** What a search hit needs to name its device like "Dishwasher (Bosch SMV4HCX48E)". */
export interface DeviceInfo {
	name: string;
	brand: string | null;
	model: string | null;
}

/** "Dishwasher (Bosch SMV4HCX48E)"; parts already in the name are not repeated. */
export function deviceLabel(d: DeviceInfo): string {
	const lower = d.name.toLowerCase();
	const extra = [d.brand, d.model]
		.map((s) => s?.trim())
		.filter((s): s is string => !!s && !lower.includes(s.toLowerCase()));
	return extra.length ? `${d.name} (${extra.join(' ')})` : d.name;
}

/** Brand and model, e.g. "Bosch SMV4HCX48E", or null when neither is known. */
export function brandModel(d: DeviceInfo): string | null {
	const s = [d.brand, d.model].filter((x) => x && x.trim()).join(' ');
	return s || null;
}

/** Device id → info, from the device and brand lists. */
export function deviceIndex(devices: Device[], brands: Brand[]): Map<number, DeviceInfo> {
	const brandName = new Map(brands.map((b) => [b.id, b.name]));
	return new Map(
		devices.map((d) => [
			d.id,
			{
				name: d.name,
				brand: d.brand_id === null ? null : (brandName.get(d.brand_id) ?? null),
				model: d.model
			}
		])
	);
}
