import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import path from 'node:path';
import { REPO_DIR } from './support/paths';

// The Lovelace card (integrations/home-assistant/card/manualhive-card.js,
// plain JS) rendered in a page against a fake Home Assistant `hass` object:
// pinned pages and next reminder from the integration's warranty sensor,
// opened through Ingress when the Manual Hive app is there, else at
// Manual Hive's own address; data is text, never HTML.

const CARD = readFileSync(
	path.join(REPO_DIR, 'integrations/home-assistant/card/manualhive-card.js'),
	'utf8'
);

let server: http.Server;
let origin = '';
const hits: string[] = [];

const PAGE = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Manual Hive card</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<script>customElements.define('ha-card', class extends HTMLElement {
  connectedCallback() { this.style.display = 'block'; }
});</script>
<script src="/manualhive-card.js"></script></head>
<body><main><h1>Dashboard</h1><div id="slot"></div></main></body></html>`;

test.beforeAll(async () => {
	server = http.createServer((req, res) => {
		hits.push(req.url ?? '');
		if (req.url === '/manualhive-card.js') {
			res.writeHead(200, { 'content-type': 'text/javascript' });
			res.end(CARD);
		} else if (req.url === '/' || req.url === '/lovelace') {
			res.writeHead(200, { 'content-type': 'text/html' });
			res.end(PAGE);
		} else {
			res.writeHead(200, { 'content-type': 'text/html' });
			res.end(`<!doctype html><title>target</title><p id="where">${req.url}</p>`);
		}
	});
	await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
	origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
	await new Promise<void>((r) => server.close(() => r()));
});

type FakeOptions = { app?: boolean; language?: string; title?: string };

/** Mounts the card with a fake `hass`; records the WebSocket calls. */
async function mount(page: Page, opts: FakeOptions = {}) {
	await page.goto(`${origin}/lovelace`);
	await page.evaluate(
		({ origin, opts }) => {
			const calls: unknown[] = [];
			(window as unknown as { wsCalls: unknown[] }).wsCalls = calls;
			const hass = {
				language: opts.language ?? 'en',
				locale: { language: opts.language ?? 'en' },
				panels: opts.app
					? {
							a1b2_manualhive: {
								component_name: 'app',
								url_path: 'a1b2_manualhive',
								config: { addon: 'a1b2_manualhive' }
							},
							energy: { component_name: 'energy', config: null }
						}
					: { energy: { component_name: 'energy', config: null } },
				states: {
					'sensor.dishwasher_warranty_end': {
						entity_id: 'sensor.dishwasher_warranty_end',
						state: '2099-03-01',
						attributes: {
							friendly_name: 'Dishwasher Warranty end',
							device_class: 'date',
							device_name: opts.title ?? 'Dishwasher',
							manual: `${origin}/device/12`,
							manualhive_id: 12,
							manualhive_path: '/device/12',
							location: 'House › Kitchen',
							pinned_pages: [
								{
									title: 'Error codes',
									page: 14,
									path: '/view/3#page=14',
									url: `${origin}/view/3#page=14`
								},
								{
									title: '<img src=x onerror="window.pwned=1">Descaling',
									page: 22,
									path: '/view/3#page=22',
									url: `${origin}/view/3#page=22`
								}
							],
							next_reminder: {
								id: 7,
								title: 'Clean the filter',
								due: '2026-12-01',
								days_left: -14
							}
						}
					},
					'sensor.other': { entity_id: 'sensor.other', state: '1', attributes: {} }
				},
				callWS: (msg: { type: string }) => {
					calls.push(msg);
					if (msg.type === 'supervisor/ingress/info') {
						return Promise.resolve({
							slug: 'a1b2_manualhive',
							ingress_url: '/api/hassio_ingress/tok123/'
						});
					}
					if (msg.type === 'supervisor/ingress/session') {
						return Promise.resolve({ session: 'sess456' });
					}
					return Promise.reject(new Error('unknown command'));
				}
			};
			const card = document.createElement('manualhive-card') as HTMLElement & {
				setConfig(c: unknown): void;
				hass: unknown;
			};
			card.setConfig({ entity: 'sensor.dishwasher_warranty_end' });
			card.hass = hass;
			document.getElementById('slot')!.append(card);
		},
		{ origin, opts }
	);
	return page.locator('manualhive-card');
}

test('the card shows pinned pages and the next reminder as text', async ({ page }) => {
	const card = await mount(page);
	await expect(card.getByRole('heading', { name: 'Dishwasher' })).toBeVisible();
	await expect(card.getByText('House › Kitchen · Warranty until Mar 1, 2099')).toBeVisible();
	const pins = card.getByRole('list', { name: 'Pinned pages' }).getByRole('button');
	await expect(pins).toHaveCount(2);
	await expect(pins.first()).toContainText('Error codes');
	await expect(pins.first()).toContainText('p. 14');
	// Text from Manual Hive is never HTML.
	await expect(pins.nth(1)).toContainText('<img src=x onerror="window.pwned=1">Descaling');
	expect(
		await page.evaluate(() => (window as unknown as { pwned?: number }).pwned)
	).toBeUndefined();
	await expect(card.getByText('Clean the filter · Dec 1, 2026')).toBeVisible();
	await expect(card.getByText('overdue')).toBeVisible();
	await expect(card.getByRole('button', { name: 'Open in Manual Hive' })).toBeVisible();
	// No horizontal scrolling at either viewport.
	const overflow = await page.evaluate(
		() => document.documentElement.scrollWidth > document.documentElement.clientWidth
	);
	expect(overflow).toBe(false);
	const axe = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
		.analyze();
	const serious = axe.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical');
	expect(serious.map((v) => v.id)).toEqual([]);
});

test('the card speaks German and reports a missing entity', async ({ page }) => {
	const card = await mount(page, { language: 'de' });
	await expect(card.getByRole('list', { name: 'Angeheftete Seiten' })).toBeVisible();
	await expect(card.getByText('überfällig')).toBeVisible();
	await page.evaluate(() => {
		const el = document.querySelector('manualhive-card') as HTMLElement & {
			setConfig(c: unknown): void;
		};
		el.setConfig({ entity: 'sensor.gone' });
	});
	await expect(card.getByText('Entität nicht gefunden: sensor.gone')).toBeVisible();
	await page.evaluate(() => {
		const el = document.querySelector('manualhive-card') as HTMLElement & {
			setConfig(c: unknown): void;
		};
		el.setConfig({ entity: 'sensor.other' });
	});
	await expect(card.getByText('Das ist kein Garantie-Sensor von Manual Hive.')).toBeVisible();
	// A config without an entity is refused.
	const error = await page.evaluate(() => {
		const el = document.createElement('manualhive-card') as HTMLElement & {
			setConfig(c: unknown): void;
		};
		try {
			el.setConfig({});
			return '';
		} catch (e) {
			return String(e);
		}
	});
	expect(error).toContain('entity');
});

test('a pinned page opens through Ingress when the app is there', async ({ page, context }) => {
	const card = await mount(page, { app: true });
	const popup = page.waitForEvent('popup');
	await card.getByRole('button', { name: /Error codes/ }).click();
	const win = await popup;
	await win.waitForURL(`${origin}/api/hassio_ingress/tok123/view/3#page=14`);
	const calls = await page.evaluate(() => (window as unknown as { wsCalls: unknown[] }).wsCalls);
	expect(calls).toEqual([
		{ type: 'supervisor/ingress/info', slug: 'a1b2_manualhive' },
		{ type: 'supervisor/ingress/session', slug: 'a1b2_manualhive' }
	]);
	const cookies = await context.cookies(`${origin}/api/hassio_ingress/`);
	expect(cookies.find((c) => c.name === 'ingress_session')?.value).toBe('sess456');
	await win.close();
});

test('without the app a page opens at Manual Hive’s address', async ({ page }) => {
	const card = await mount(page);
	const popup = page.waitForEvent('popup');
	await card.getByRole('button', { name: 'Open in Manual Hive' }).click();
	const win = await popup;
	await win.waitForURL(`${origin}/device/12`);
	const calls = await page.evaluate(() => (window as unknown as { wsCalls: unknown[] }).wsCalls);
	expect(calls).toEqual([]);
	await win.close();
});
