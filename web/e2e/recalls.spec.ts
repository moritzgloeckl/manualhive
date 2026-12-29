import { expect, test, type Page } from '@playwright/test';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// Recall alerts. A fake CPSC and Safety Gate on a local port; the
// admin turns the weekly check on, checks now, and an editor confirms one
// possible recall on its device page and dismisses another.
let server: Server;
let site: http.Server;
const seen: string[] = [];

const day = (offset: number) => new Date(Date.now() + offset * 86_400_000);
const iso = (d: Date) => d.toISOString().slice(0, 10);
const eu = (d: Date, sep: string) => iso(d).split('-').reverse().join(sep);

const cpsc = () =>
	JSON.stringify([
		{
			RecallID: 11116,
			RecallDate: `${iso(day(-10))}T00:00:00`,
			Title: 'Black & Decker Recalls Certain DEWALT Circular Saw Blades Due to Injury Hazard',
			Description: 'This recall involves DEWALT circular saw blades, models DWA11060 and DWA11080.',
			URL: 'https://www.cpsc.gov/Recalls/2027/Black-Decker-Recalls-DEWALT-Saw-Blades',
			Products: [{ Name: 'DEWALT DWA11060 and DWA11080 Circular Saw Blades', Model: '' }],
			Hazards: [{ Name: 'The saw blade teeth can detach during use.' }],
			Remedies: [{ Name: 'Stop using the blades and contact DEWALT for a refund.' }]
		}
	]);

const list = () => `<?xml version="1.0" encoding="UTF-8"?><Safety-Gate>
<weeklyReport><reference>Report</reference><publicationDate>${eu(day(-3), '/')}</publicationDate>
<URL>https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/detail/xml/10000336?language=en&amp;search=WEB_REPORT%7C:%7C10000336,</URL></weeklyReport>
</Safety-Gate>`;

const detail = () => `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Safety-Gate>
<notifications><caseNumber>SR/03768/26</caseNumber><publicationDate>${eu(day(-4), '-')}</publicationDate>
<reference>https://ec.europa.eu/safety-gate-alerts/screen/webReport/alertDetail/10119015</reference>
<product>Bicycle helmet</product><brand>VERVE</brand><name>Bike Helmet</name>
<type_numberOfModel>207089</type_numberOfModel><barcode>5390946202602</barcode>
<riskType>Injuries</riskType><danger>The shock absorption capacity is insufficient.</danger>
<measures>Category of measure(s): Recall of the product from end usersDate of entry into force: 08/12/2026</measures>
</notifications></Safety-Gate>`;

async function signIn(page: Page) {
	const res = await page.request.post(`${server.url}/api/auth/login`, {
		headers: CSRF,
		data: ADMIN
	});
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

let saw = 0;
let helmet = 0;

test.beforeAll(async ({ request }) => {
	site = http.createServer((req, res) => {
		const url = req.url ?? '/';
		seen.push(url);
		const path = new URL(url, 'http://x').pathname;
		let body: string | null = null;
		let type = 'application/xml;charset=UTF-8';
		if (path === '/cpsc') {
			body = cpsc();
			type = 'application/json';
		} else if (path === '/sg/list/xml/en') body = list();
		else if (path.startsWith('/sg/detail/xml/')) body = detail();
		res.writeHead(body ? 200 : 404, { 'content-type': type });
		res.end(body ?? 'not found');
	});
	await new Promise<void>((r) => site.listen(0, '127.0.0.1', r));
	const port = (site.address() as AddressInfo).port;
	server = await startServer({
		env: {
			MANUALHIVE_RECALL_CPSC_URL: `http://127.0.0.1:${port}/cpsc`,
			MANUALHIVE_RECALL_SAFETY_GATE_URL: `http://127.0.0.1:${port}/sg`
		}
	});
	await setupAdmin(request, server.url);
	const mk = async (data: object) => {
		const r = await request.post(`${server.url}/api/devices`, { headers: CSRF, data });
		expect(r.status(), await r.text()).toBe(201);
		return ((await r.json()) as { id: number }).id;
	};
	saw = await mk({ name: 'Workshop saw', brand: 'DeWalt', model: 'DWA11060' });
	helmet = await mk({ name: 'Kids helmet', brand: 'Verve', model: '207089' });
	// The fake sources listen on 127.0.0.1: the addresses the operator set
	// (MANUALHIVE_RECALL_*) are trusted without allowing private addresses
	// for every outbound feature.
	const outbound = (await (
		await request.get(`${server.url}/api/settings/outbound`, { headers: CSRF })
	).json()) as { allow_private_network_imports: boolean };
	expect(outbound.allow_private_network_imports).toBe(false);
});

test.afterAll(async () => {
	await server?.stop();
	await new Promise((r) => site?.close(r));
});

test('recalls: switch on, check now, confirm and dismiss on the device page', async ({ page }) => {
	test.setTimeout(150_000);
	await signIn(page);

	// Off by default: nothing was asked.
	await page.goto(`${server.url}/manage/recalls`);
	await expect(page.getByRole('heading', { level: 1, name: 'Recalls' })).toBeVisible();
	await expect(page.getByTestId('recalls-off')).toBeVisible();
	await expect(page.getByTestId('recall-none')).toBeVisible();
	await expect(page.getByTestId('recall-check')).toHaveCount(0);
	expect(seen).toEqual([]);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The admin turns the weekly check on.
	await page.getByTestId('recall-switch').check();
	await page.getByRole('button', { name: 'Save' }).click();
	await expect(page.getByText('Saved.')).toBeVisible();
	await expect(page.getByTestId('recalls-off')).toHaveCount(0);
	const outbound = (await (
		await page.request.get(`${server.url}/api/settings/outbound`)
	).json()) as {
		features: Record<string, boolean>;
	};
	expect(outbound.features.recall).toBe(true);

	await page.getByTestId('recall-check').click();
	await expect(page.getByTestId('recall-check-note')).toContainText('Checking');
	await expect
		.poll(
			async () => {
				const s = (await (await page.request.get(`${server.url}/api/settings/recalls`)).json()) as {
					running: boolean;
					last_run_at: number | null;
				};
				return !s.running && s.last_run_at !== null;
			},
			{ timeout: 90_000 }
		)
		.toBe(true);
	// Only dates and the report id were sent.
	for (const s of seen) {
		for (const word of ['Workshop', 'DeWalt', 'DWA11060', 'Verve', '207089', 'helmet']) {
			expect(s, s).not.toContain(word);
		}
	}

	await page.reload();
	const cards = page.getByTestId('recall-suggestions').getByTestId('recall-card');
	await expect(cards).toHaveCount(2);
	await expect(page.getByTestId('recall-source-cpsc')).toContainText('Last success');
	await expect(page.getByTestId('recall-source-safety_gate')).toContainText('Last success');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// The saw's card on its device page: source, official link, the
	// matched model highlighted, the disclaimer.
	await page.goto(`${server.url}/device/${saw}`);
	const card = page.getByTestId('device-recalls').getByTestId('recall-card');
	await expect(card).toHaveCount(1);
	await expect(card).toHaveAttribute('data-status', 'suggested');
	await expect(card.getByTestId('recall-source')).toHaveText('Source: U.S. CPSC');
	await expect(card.getByTestId('recall-link')).toHaveAttribute(
		'href',
		'https://www.cpsc.gov/Recalls/2027/Black-Decker-Recalls-DEWALT-Saw-Blades'
	);
	await expect(card.locator('mark', { hasText: 'DWA11060' }).first()).toBeVisible();
	await expect(card).toContainText('No match does not mean a product is safe');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await card.getByTestId('recall-confirm').click();
	await expect(page.getByTestId('recall-decided')).toContainText('Confirmed');
	await expect(card).toHaveAttribute('data-status', 'confirmed');
	await expect(card).toContainText('Recalled');
	await expect(card.getByTestId('recall-confirm')).toHaveCount(0);
	expect(await seriousViolations(page)).toEqual([]);

	// The helmet's (Safety Gate) suggestion is not ours: dismissed for good.
	await page.goto(`${server.url}/device/${helmet}`);
	const eu = page.getByTestId('device-recalls').getByTestId('recall-card');
	await expect(eu.getByTestId('recall-source')).toHaveText(
		'Source: European Commission – Safety Gate'
	);
	await eu.getByTestId('recall-dismiss').click();
	await expect(page.getByTestId('recall-decided')).toContainText('will not be suggested again');
	await expect(page.getByTestId('device-recalls')).toHaveCount(0);

	// The list: nothing left to check, the confirmed recall listed.
	await page.goto(`${server.url}/manage/recalls`);
	await expect(page.getByTestId('recall-none')).toBeVisible();
	await expect(page.getByTestId('recall-confirmed').getByTestId('recall-card')).toHaveCount(1);
	// The admin sees the dismissal and can undo it.
	const gone = page.getByTestId('recall-dismissed').getByTestId('recall-card');
	await expect(gone).toHaveCount(1);
	await expect(gone).toHaveAttribute('data-status', 'dismissed');
	expect(await seriousViolations(page)).toEqual([]);
	await gone.getByTestId('recall-restore').click();
	await expect(page.getByTestId('recall-decided')).toContainText('Restored');
	await expect(page.getByTestId('recall-suggestions').getByTestId('recall-card')).toHaveCount(1);
	await expect(page.getByTestId('recall-dismissed')).toHaveCount(0);
	// Every request is in the ledger as `recall`.
	const ledger = (await (
		await page.request.get(`${server.url}/api/outbound?feature=recall&limit=100`)
	).json()) as { items: { feature: string; url: string }[] };
	expect(ledger.items.length).toBe(seen.length);
	expect(ledger.items.every((i) => !i.url.includes('?'))).toBe(true);
});
