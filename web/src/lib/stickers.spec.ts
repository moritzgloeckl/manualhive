import { describe, expect, it } from 'vitest';
import type { Label } from './api/types';
import {
	appRoot,
	baseUrlProblem,
	existingLabel,
	initialBaseUrl,
	isIngressPath,
	labelPath,
	normalizeCode,
	positionCell,
	printCaption,
	printable,
	stickerUrl,
	unprintableChars
} from './stickers';

const label = (over: Partial<Label>): Label => ({
	id: '7K2Q',
	target: null,
	device_id: null,
	device_name: null,
	pin_id: null,
	pin_title: null,
	document_id: null,
	page_no: null,
	caption: null,
	created_at: 0,
	updated_at: 0,
	...over
});

describe('normalizeCode', () => {
	it('accepts any spelling of a code', () => {
		expect(normalizeCode('7k2q')).toBe('7K2Q');
		expect(normalizeCode(' 7K-2Q ')).toBe('7K2Q');
		expect(normalizeCode('oil1')).toBe('0111');
		expect(normalizeCode('ABCDEF')).toBe('ABCDEF');
	});
	it('rejects what cannot be a code', () => {
		for (const bad of ['', '7K2', 'ABCDEFG', '7K2U', '7K2Q!', 'ÄBCD']) {
			expect(normalizeCode(bad), bad).toBeNull();
		}
	});
});

describe('public address', () => {
	it('detects Home Assistant Ingress', () => {
		expect(isIngressPath('/api/hassio_ingress/abc/')).toBe(true);
		expect(isIngressPath('/manuals/')).toBe(false);
		expect(isIngressPath('/api/hassio_ingress')).toBe(true);
		expect(isIngressPath('/proxy/API/Hassio_Ingress/x')).toBe(true);
		expect(isIngressPath('/api/hassio_ingress_docs')).toBe(false);
		expect(baseUrlProblem('http://ha:8123/api/hassio_ingress')).toBe('ingress');
	});
	it('computes the app root as the browser sees it', () => {
		expect(appRoot('https://h.example/device/5', '../')).toBe('https://h.example');
		expect(appRoot('http://nas:8080/manuals/device/5/sticker', '../../')).toBe(
			'http://nas:8080/manuals'
		);
	});
	it('prefers the saved address, never prefills an Ingress one', () => {
		const base = { saved: null, suggested: 'http://s:1', ingress: false, browserRoot: 'http://b' };
		expect(initialBaseUrl({ ...base, saved: 'https://m.example' })).toBe('https://m.example');
		expect(initialBaseUrl(base)).toBe('http://b');
		expect(initialBaseUrl({ ...base, browserRoot: '' })).toBe('http://s:1');
		expect(initialBaseUrl({ ...base, ingress: true })).toBe('');
		expect(initialBaseUrl({ ...base, browserRoot: 'http://ha:8123/api/hassio_ingress/x' })).toBe(
			''
		);
	});
	it('checks addresses', () => {
		expect(baseUrlProblem('https://m.example/manuals')).toBeNull();
		expect(baseUrlProblem('  ')).toBe('empty');
		expect(baseUrlProblem('m.example')).toBe('invalid');
		expect(baseUrlProblem('ftp://m.example')).toBe('invalid');
		expect(baseUrlProblem('https://m.example/?a')).toBe('invalid');
		expect(baseUrlProblem('https://u:p@m.example')).toBe('invalid');
		expect(baseUrlProblem('http://ha:8123/api/hassio_ingress/x/')).toBe('ingress');
		expect(stickerUrl('https://m.example/', '7K2Q')).toBe('https://m.example/go/7K2Q');
	});
});

describe('labels', () => {
	it('links to the target', () => {
		expect(labelPath(label({ target: 'device', device_id: 5 }))).toBe('/device/5');
		expect(labelPath(label({ target: 'page', document_id: 3, page_no: 12 }))).toBe(
			'/view/3#page=12'
		);
		expect(labelPath(label({}))).toBeNull();
	});
	it('finds the label already printed for a target', () => {
		const labels = [
			label({ id: 'AAAA', target: 'page', device_id: 5, pin_id: 9 }),
			label({ id: 'BBBB', target: 'device', device_id: 5 })
		];
		expect(existingLabel(labels, { device_id: 5 })?.id).toBe('BBBB');
		expect(existingLabel(labels, { pin_id: 9 })?.id).toBe('AAAA');
		expect(existingLabel(labels, { pin_id: 1 })).toBeNull();
	});
	it('maps sheet positions to cells', () => {
		expect(positionCell(1, 3)).toEqual({ row: 1, col: 1 });
		expect(positionCell(6, 3)).toEqual({ row: 2, col: 3 });
		expect(positionCell(21, 3)).toEqual({ row: 7, col: 3 });
	});
});

describe('sticker text', () => {
	it('knows which characters the label font can print', () => {
		for (const ch of ['A', 'ß', 'ü', '·', '€', '…', '–', '„', '“'])
			expect(printable(ch)).toBe(true);
		for (const ch of ['Ω', 'Ж', '中', '🙂', '\n']) expect(printable(ch)).toBe(false);
		expect(unprintableChars('Küche · Плита Ж 洗')).toEqual(['П', 'л', 'и', 'т', 'а', 'Ж', '洗']);
		expect(unprintableChars('Spülmaschine – Fehlercodes „E15“')).toEqual([]);
		expect(unprintableChars('Basement › Boiler room → Ž Ÿ ‰')).toEqual([]);
	});
	it('prints the caption or the device name and page title', () => {
		expect(printCaption('Fuse box', 'Oven', 'Codes')).toBe('Fuse box');
		expect(printCaption(null, 'Oven', 'Codes')).toBe('Oven · Codes');
		expect(printCaption('', 'Oven')).toBe('Oven');
		expect(printCaption(null, null)).toBe('');
	});
});
