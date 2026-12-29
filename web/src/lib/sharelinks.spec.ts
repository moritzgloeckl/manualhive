import { describe, expect, it } from 'vitest';
import type { ShareLink, ShareLinkCreated } from './api/types';
import {
	EXPIRY_DAYS,
	TECHNICIAN_DAYS,
	expiryChoices,
	restoreNotice,
	shareInput,
	shareUrl,
	sortLinks
} from './sharelinks';

const form = { recipient: '  Anna ', days: 7, includeFiles: false, allowDownload: true };

describe('share links', () => {
	it('builds the request for each target', () => {
		expect(shareInput({ device: 4 }, form)).toEqual({
			device_id: 4,
			recipient: 'Anna',
			expires_in_days: 7,
			include_files: false,
			allow_download: false
		});
		expect(shareInput({ location: 2 }, { ...form, includeFiles: true })).toMatchObject({
			location_id: 2,
			include_files: true,
			allow_download: true
		});
		expect(shareInput({ space: 1 }, form)).toMatchObject({ space_id: 1 });
	});

	it('builds a technician pass for a device only', () => {
		const pass = { ...form, kind: 'technician' as const, note: '  after the power cut ' };
		expect(shareInput({ device: 4 }, pass)).toEqual({
			device_id: 4,
			kind: 'technician',
			note: 'after the power cut',
			recipient: 'Anna',
			expires_in_days: 7,
			include_files: false,
			allow_download: false
		});
		expect(shareInput({ device: 4 }, { ...pass, note: '  ' })).not.toHaveProperty('note');
		const loc = shareInput({ location: 2 }, pass);
		expect(loc).not.toHaveProperty('kind');
		expect(loc).not.toHaveProperty('note');
	});

	it('never offers a technician pass longer than 14 days', () => {
		expect(Math.max(...TECHNICIAN_DAYS)).toBe(14);
		expect(expiryChoices('technician')).toBe(TECHNICIAN_DAYS);
		expect(expiryChoices('share')).toBe(EXPIRY_DAYS);
	});

	it('never offers more than 90 days', () => {
		expect(Math.max(...EXPIRY_DAYS)).toBe(90);
		expect(Math.min(...EXPIRY_DAYS)).toBe(1);
	});

	it('picks the address to share', () => {
		const created = { path: '/s/abc', url: null } as ShareLinkCreated;
		expect(shareUrl({ ...created, url: 'https://h.example/s/abc' }, null)).toBe(
			'https://h.example/s/abc'
		);
		expect(shareUrl(created, 'https://nas.local:8080/')).toBe('https://nas.local:8080/s/abc');
		expect(shareUrl(created, 'https://ha.local/api/hassio_ingress/tok')).toBeNull();
		expect(shareUrl(created, null)).toBeNull();
	});

	it('lists active links first', () => {
		const l = (id: number, status: ShareLink['status']) => ({ id, status }) as ShareLink;
		expect(sortLinks([l(1, 'active'), l(2, 'revoked'), l(3, 'active')]).map((x) => x.id)).toEqual([
			3, 1, 2
		]);
	});
});

describe('restore notice', () => {
	it('says when the restore ran and what it revoked', () => {
		const text = restoreNotice({
			at: '2026-12-16T09:30:00Z',
			share_links: 2,
			technician_passes: 1,
			expired: 4
		});
		expect(text).toContain('Dec 16, 2026');
		expect(text).toContain('9:30');
		expect(text).toContain('UTC');
		expect(text).toContain('2 share links and 1 technician pass were');
		expect(text).not.toContain('{');
	});
	it('shows an unreadable time as sent', () => {
		const text = restoreNotice({
			at: 'yesterday',
			share_links: 0,
			technician_passes: 0,
			expired: 0
		});
		expect(text).toContain('restored on yesterday');
	});
});
