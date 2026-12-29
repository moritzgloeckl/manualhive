import { describe, expect, it } from 'vitest';
import {
	boxStyle,
	clampPage,
	clampZoom,
	matchNav,
	keyAction,
	parseFigure,
	parseViewerHash,
	renderSize,
	sameTarget,
	viewerHash,
	zoomIn,
	zoomOut
} from './viewer';

describe('viewer hash', () => {
	it('round-trips page and search', () => {
		expect(viewerHash(2, 'E24')).toBe('#page=2&search=E24');
		expect(viewerHash(3)).toBe('#page=3');
		expect(parseViewerHash(viewerHash(7, 'drain pump'))).toEqual({ page: 7, search: 'drain pump' });
	});

	it('falls back to page 1 for missing or invalid pages', () => {
		expect(parseViewerHash('')).toEqual({ page: 1, search: '' });
		expect(parseViewerHash('#page=0')).toEqual({ page: 1, search: '' });
		expect(parseViewerHash('#page=-3&search=x')).toEqual({ page: 1, search: 'x' });
		expect(parseViewerHash('#page=2abc')).toEqual({ page: 1, search: '' });
		expect(parseViewerHash('#page=99999999999999999999')).toEqual({ page: 1, search: '' });
		expect(parseViewerHash('#search=%20E24%20&page=4')).toEqual({ page: 4, search: 'E24' });
	});

	it('clamps pages to the document', () => {
		expect(clampPage(5, 3)).toBe(3);
		expect(clampPage(0, 3)).toBe(1);
		expect(clampPage(9, null)).toBe(9);
		expect(clampPage(Number.NaN, 4)).toBe(1);
	});
});

describe('figure in the viewer hash', () => {
	it('carries the box of the figure a hit was found in', () => {
		const hash = viewerHash(2, 'snowflake', { x: 0.12101, y: 0.25, w: 0.3, h: 0.04 });
		expect(hash).toBe('#page=2&search=snowflake&fig=0.121%2C0.25%2C0.3%2C0.04');
		expect(parseViewerHash(hash)).toEqual({
			page: 2,
			search: 'snowflake',
			figure: { x: 0.121, y: 0.25, w: 0.3, h: 0.04 }
		});
	});

	it('ignores boxes outside the page or malformed', () => {
		expect(viewerHash(1, '', { x: 0.9, y: 0, w: 0.5, h: 0.1 })).toBe('#page=1');
		expect(viewerHash(1, '', null)).toBe('#page=1');
		for (const fig of ['1,2', 'a,b,c,d', '-0.1,0,0.5,0.5', '0,0,0,0.5', '0.5,0.5,0.6,0.1']) {
			expect(parseFigure(fig)).toBeNull();
		}
		expect(parseViewerHash('#page=3&fig=x').figure).toBeUndefined();
	});

	it('compares targets with their figure', () => {
		const a = { page: 2, search: 'q', figure: { x: 0.1, y: 0.2, w: 0.3, h: 0.1 } };
		expect(sameTarget(a, { ...a, figure: { ...a.figure } })).toBe(true);
		expect(sameTarget(a, { page: 2, search: 'q' })).toBe(false);
		expect(sameTarget({ page: 2, search: 'q' }, { page: 2, search: 'q', figure: null })).toBe(true);
	});
});

describe('zoom', () => {
	it('steps between fixed levels and clamps', () => {
		expect(zoomIn(1)).toBe(1.25);
		expect(zoomOut(1)).toBe(0.75);
		expect(zoomIn(4)).toBe(4);
		expect(zoomOut(0.5)).toBe(0.5);
		// From a pinch level in between, to the neighbouring step.
		expect(zoomIn(1.1)).toBe(1.25);
		expect(zoomOut(1.1)).toBe(1);
		expect(clampZoom(10)).toBe(4);
		expect(clampZoom(0.1)).toBe(0.5);
		expect(clampZoom(Number.NaN)).toBe(1);
	});

	it('sizes the canvas for the screen within a pixel budget', () => {
		const a4 = renderSize(400, 1, 595, 842, 2);
		expect(a4.cssWidth).toBe(400);
		expect(a4.cssHeight).toBe(566);
		expect(a4.pixelWidth).toBe(800);
		expect(a4.pixelHeight).toBe(1132);
		const big = renderSize(900, 4, 595, 842, 3, 16_000_000);
		expect(big.cssWidth).toBe(3600);
		expect(big.pixelWidth * big.pixelHeight).toBeLessThanOrEqual(16_000_000);
		expect(renderSize(0, 1, 0, 0).cssWidth).toBe(100);
	});
});

describe('boxStyle', () => {
	it('places a padded box in percent and clamps it to the page', () => {
		expect(boxStyle({ x: 0.1, y: 0.2, w: 0.05, h: 0.02 }, 0)).toBe(
			'left:10%;top:20%;width:5%;height:2%'
		);
		expect(boxStyle({ x: 0, y: 0.99, w: 0.1, h: 0.05 }, 0.01)).toBe(
			'left:0%;top:98%;width:12%;height:2%'
		);
	});
});

describe('keyAction', () => {
	it('maps keys to viewer actions', () => {
		expect(keyAction('ArrowRight')).toBe('next');
		expect(keyAction('PageUp')).toBe('prev');
		expect(keyAction('End')).toBe('last');
		expect(keyAction('+')).toBe('zoomIn');
		expect(keyAction('-')).toBe('zoomOut');
		expect(keyAction('0')).toBe('zoomReset');
		expect(keyAction('a')).toBeNull();
	});
});

describe('matchNav', () => {
	it('places the current page among the match pages', () => {
		expect(matchNav([2, 5, 9], 5)).toEqual({ index: 2, count: 3, prev: 2, next: 9 });
		expect(matchNav([2, 5, 9], 2)).toEqual({ index: 1, count: 3, prev: null, next: 5 });
	});

	it('has no position on a page without a match, but still neighbours', () => {
		expect(matchNav([2, 5, 9], 6)).toEqual({ index: 0, count: 3, prev: 5, next: 9 });
		expect(matchNav([], 1)).toEqual({ index: 0, count: 0, prev: null, next: null });
	});
});
