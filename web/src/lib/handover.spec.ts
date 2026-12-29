import { describe, expect, it } from 'vitest';
import type { Device, HandoverJob, Location } from './api/types';
import { bundleRequest, bundleTargets, jobChanged, jobPercent, jobSettled } from './handover';

const job = (over: Partial<HandoverJob> = {}): HandoverJob => ({
	id: 'a'.repeat(32),
	kind: 'binder',
	state: 'running',
	done: 0,
	total: 0,
	created_at: 0,
	filename: null,
	bytes: null,
	error: null,
	...over
});

describe('jobPercent', () => {
	it('is unknown until the total is known', () => {
		expect(jobPercent(job())).toBeNull();
	});
	it('rounds and clamps', () => {
		expect(jobPercent(job({ done: 1, total: 3 }))).toBe(33);
		expect(jobPercent(job({ done: 5, total: 3 }))).toBe(100);
	});
	it('is complete when done, whatever the counters say', () => {
		expect(jobPercent(job({ state: 'done' }))).toBe(100);
	});
});

describe('job polling helpers', () => {
	it('settles on done or failed', () => {
		expect(jobSettled(job())).toBe(false);
		expect(jobSettled(job({ state: 'done' }))).toBe(true);
		expect(jobSettled(job({ state: 'failed' }))).toBe(true);
	});
	it('sees progress', () => {
		expect(jobChanged(job(), job())).toBe(false);
		expect(jobChanged(job(), job({ done: 1 }))).toBe(true);
	});
});

describe('bundleRequest', () => {
	it('builds a location or device bundle', () => {
		expect(bundleRequest('loc:3', { redact: false, includeReceipts: true })).toEqual({
			kind: 'bundle',
			location_id: 3,
			redact: false,
			include_receipts: true
		});
		expect(
			bundleRequest('dev:7', { redact: false, includeReceipts: false, baseUrl: 'https://x' })
		).toEqual({
			kind: 'bundle',
			device_id: 7,
			redact: false,
			include_receipts: false,
			base_url: 'https://x'
		});
	});
	it('never asks for receipts in a redacted bundle', () => {
		expect(bundleRequest('dev:7', { redact: true, includeReceipts: true })?.include_receipts).toBe(
			false
		);
	});
	it('rejects anything else', () => {
		expect(bundleRequest('', { redact: false, includeReceipts: false })).toBeNull();
		expect(bundleRequest('loc:x', { redact: false, includeReceipts: false })).toBeNull();
	});
});

describe('bundleTargets', () => {
	const loc = (id: number, name: string, parent_id: number | null = null): Location => ({
		id,
		space_id: 1,
		parent_id,
		name,
		sort: id
	});
	const dev = (id: number, name: string, location_id: number | null) =>
		({ id, name, location_id }) as Device;

	it('lists locations holding devices (with their ancestors), then devices by name', () => {
		const locations = [loc(1, 'House'), loc(2, 'Kitchen', 1), loc(3, 'Garage')];
		const devices = [dev(10, 'Oven', 2), dev(11, 'Dishwasher', 2), dev(12, 'Radio', null)];
		expect(bundleTargets(locations, devices)).toEqual([
			{ group: 'locations', value: 'loc:1', label: 'House' },
			{ group: 'locations', value: 'loc:2', label: 'House › Kitchen' },
			{ group: 'devices', value: 'dev:11', label: 'Dishwasher' },
			{ group: 'devices', value: 'dev:10', label: 'Oven' },
			{ group: 'devices', value: 'dev:12', label: 'Radio' }
		]);
	});
});
