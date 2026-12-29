import type { Device, HandoverJob, HandoverJobRequest, Location } from './api/types';
import { locationOptions } from './manage';

/** How far a job is, 0–100; null while the total is not known yet. */
export function jobPercent(job: Pick<HandoverJob, 'done' | 'total' | 'state'>): number | null {
	if (job.state === 'done') return 100;
	if (job.total <= 0) return null;
	return Math.min(100, Math.max(0, Math.round((job.done / job.total) * 100)));
}

/** Whether polling can stop. */
export const jobSettled = (job: HandoverJob): boolean => job.state !== 'running';

/** Progress resets the polling backoff. */
export const jobChanged = (a: HandoverJob, b: HandoverJob): boolean =>
	a.done !== b.done || a.total !== b.total || a.state !== b.state;

/**
 * The choices of the bundle picker: locations (with their sub-locations) in
 * tree order, then devices by name. Values are `loc:<id>` and `dev:<id>`.
 */
export function bundleTargets(
	locations: Location[],
	devices: Device[]
): { group: 'locations' | 'devices'; value: string; label: string }[] {
	// A location with no devices anywhere below it would only fail, so it
	// is left out: collect every location that holds a device, with its
	// ancestors.
	const byId = new Map(locations.map((l) => [l.id, l]));
	const withDevices = new Set<number>();
	for (const d of devices) {
		let cur = d.location_id;
		while (cur !== null && !withDevices.has(cur)) {
			withDevices.add(cur);
			cur = byId.get(cur)?.parent_id ?? null;
		}
	}
	const locs = locationOptions(locations)
		.filter((o) => withDevices.has(o.id))
		.map((o) => ({ group: 'locations' as const, value: `loc:${o.id}`, label: o.label }));
	const devs = [...devices]
		.sort((a, b) => a.name.localeCompare(b.name))
		.map((d) => ({ group: 'devices' as const, value: `dev:${d.id}`, label: d.name }));
	return [...locs, ...devs];
}

/** The job request for a bundle picked as `loc:<id>` or `dev:<id>`; null when invalid. */
export function bundleRequest(
	target: string,
	opts: { redact: boolean; includeReceipts: boolean; baseUrl?: string }
): HandoverJobRequest | null {
	const m = /^(loc|dev):(\d+)$/.exec(target);
	if (!m) return null;
	const id = Number(m[2]);
	return {
		kind: 'bundle',
		...(m[1] === 'loc' ? { location_id: id } : { device_id: id }),
		redact: opts.redact,
		// Redaction removes every receipt, so never ask for both.
		include_receipts: opts.includeReceipts && !opts.redact,
		...(opts.baseUrl ? { base_url: opts.baseUrl } : {})
	};
}
