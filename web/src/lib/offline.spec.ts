import { describe, expect, it } from 'vitest';
import type { DeviceDetail } from './api/types';
import { Client } from './api/client';
import {
	budgetFor,
	bytesInUse,
	DEFAULT_BUDGET,
	favoriteDevices,
	offlinePlan,
	splitLines,
	syncPlan,
	urlsInUse,
	type OfflineManifest
} from './offline';

const device = {
	id: 5,
	name: 'Dishwasher',
	photo_sha256: 'abcdef0123456789',
	documents: [
		{ id: 7, kind: 'file', status: 'ready' },
		{ id: 8, kind: 'link', status: 'ready' },
		{ id: 9, kind: 'file', status: 'pending' }
	],
	pins: [
		{ id: 1, document_id: 7, page_no: 3 },
		{ id: 2, document_id: 7, page_no: 12 }
	]
} as unknown as DeviceDetail;

describe('offline favorites', () => {
	it('plans the device page, its pinned pages and their PDFs', () => {
		const plan = offlinePlan(device, new Client('/hive/'), '/hive/');
		expect(plan.pages).toEqual(['/hive/device/5', '/hive/view/7']);
		expect(plan.pdfs).toEqual(['/hive/api/documents/7/pdf']);
		for (const u of [
			'/hive/api/me',
			'/hive/api/setup',
			'/hive/api/favorites',
			'/hive/api/devices/5',
			'/hive/api/labels?device=5',
			'/hive/api/devices/5/photo?v=abcdef012345',
			'/hive/api/documents/7/chapters',
			'/hive/api/documents/7',
			'/hive/api/documents/7/pages/3',
			'/hive/api/documents/7/pages/12/thumb'
		]) {
			expect(plan.json, u).toContain(u);
		}
		// No link documents, nothing unprocessed, no duplicates.
		expect(plan.json.some((u) => u.includes('/documents/8/'))).toBe(false);
		expect(plan.json.some((u) => u.includes('/documents/9/'))).toBe(false);
		expect(new Set(plan.json).size).toBe(plan.json.length);
	});

	it('keeps what other favorites still use and respects the budget', () => {
		const m: OfflineManifest = {
			userId: 1,
			devices: {
				'1': { deviceId: 1, urls: ['a', 'shared'], bytes: 10, updatedAt: 0, complete: true },
				'2': { deviceId: 2, urls: ['b', 'shared'], bytes: 5, updatedAt: 0, complete: true }
			}
		};
		expect([...urlsInUse(m, 1)].sort()).toEqual(['b', 'shared']);
		expect(bytesInUse(m)).toBe(15);
		expect(bytesInUse(m, 2)).toBe(10);
		expect(budgetFor(undefined)).toBe(DEFAULT_BUDGET);
		expect(budgetFor(100 * 1024 * 1024)).toBe(50 * 1024 * 1024);
		expect(budgetFor(1e13)).toBe(DEFAULT_BUDGET);
	});

	it('splits settings lines and finds favorite devices', () => {
		expect(splitLines(' 192.168.1.0/24\n\n fd00::/8 , 10.0.0.0/8')).toEqual([
			'192.168.1.0/24',
			'fd00::/8',
			'10.0.0.0/8'
		]);
		expect(
			favoriteDevices([
				{ device_id: 3, document_id: null },
				{ device_id: null, document_id: 4 }
			] as never)
		).toEqual([3]);
	});

	it('syncs copies with the favorites list', () => {
		const m: OfflineManifest = {
			userId: 1,
			devices: {
				'1': { deviceId: 1, urls: [], bytes: 0, updatedAt: 0, complete: true },
				'2': { deviceId: 2, urls: [], bytes: 0, updatedAt: 0, complete: true }
			}
		};
		expect(syncPlan(m, [2, 3])).toEqual({ save: [3], evict: [1] });
		expect(syncPlan(null, [4])).toEqual({ save: [4], evict: [] });
		expect(syncPlan(m, [])).toEqual({ save: [], evict: [1, 2] });
	});
});
