import { expect, test, type Page } from '@playwright/test';
import { createHash } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo, Socket } from 'node:net';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin } from './support/seed';
import { startServer, type Server } from './support/server';

// An admin connects Manual Hive to a (fake, local) Home Assistant;
// the coverage list shows which HA devices have no manual, and one click
// creates a device from an HA device. Manual Hive only reads from HA.
let server: Server;
let ha: http.Server;
let haUrl = '';
const TOKEN = 'ha-e2e-long-lived-4b7d1e';
const received: string[] = [];
const sockets = new Set<Socket>();

const AREAS = [
	{ area_id: 'kitchen', name: 'Kitchen' },
	{ area_id: 'utility', name: 'Utility room' }
];
const DEVICES = [
	{
		id: 'ha-dish-1',
		name: 'Dishwasher',
		name_by_user: null,
		manufacturer: 'Bosch',
		model: 'Serie 6',
		model_id: 'SMV4HCX48E',
		area_id: 'kitchen',
		entry_type: null,
		disabled_by: null
	},
	{
		id: 'ha-wash-2',
		name: 'WWV 980',
		name_by_user: 'Washing machine',
		manufacturer: 'Miele',
		model: 'WWV 980 WPS',
		model_id: null,
		area_id: 'utility',
		entry_type: null,
		disabled_by: null
	},
	{
		id: 'ha-sun',
		name: 'Sun',
		manufacturer: 'Home Assistant',
		model: null,
		entry_type: 'service',
		disabled_by: null
	}
];

/** Encodes one unmasked server→client text frame. */
function frame(text: string): Buffer {
	const body = Buffer.from(text);
	let head: Buffer;
	if (body.length < 126) {
		head = Buffer.from([0x81, body.length]);
	} else if (body.length < 65536) {
		head = Buffer.alloc(4);
		head[0] = 0x81;
		head[1] = 126;
		head.writeUInt16BE(body.length, 2);
	} else {
		head = Buffer.alloc(10);
		head[0] = 0x81;
		head[1] = 127;
		head.writeBigUInt64BE(BigInt(body.length), 2);
	}
	return Buffer.concat([head, body]);
}

/** Splits masked client frames off `buf`; returns the text messages and the rest. */
function unframe(buf: Buffer): { messages: { op: number; text: string }[]; rest: Buffer } {
	const messages: { op: number; text: string }[] = [];
	let at = 0;
	while (buf.length - at >= 2) {
		const op = buf[at] & 0x0f;
		const masked = (buf[at + 1] & 0x80) !== 0;
		let len = buf[at + 1] & 0x7f;
		let off = at + 2;
		if (len === 126) {
			if (buf.length < off + 2) break;
			len = buf.readUInt16BE(off);
			off += 2;
		} else if (len === 127) {
			if (buf.length < off + 8) break;
			len = Number(buf.readBigUInt64BE(off));
			off += 8;
		}
		const mask = masked ? buf.subarray(off, off + 4) : null;
		if (masked) off += 4;
		if (buf.length < off + len) break;
		const data = Buffer.from(buf.subarray(off, off + len));
		if (mask) for (let i = 0; i < data.length; i++) data[i] ^= mask[i % 4];
		messages.push({ op, text: data.toString('utf8') });
		at = off + len;
	}
	return { messages, rest: buf.subarray(at) };
}

function fakeHomeAssistant(): http.Server {
	const s = http.createServer((_req, res) => {
		res.writeHead(404);
		res.end();
	});
	s.on('upgrade', (req, socket: Socket) => {
		sockets.add(socket);
		socket.on('close', () => sockets.delete(socket));
		const key = req.headers['sec-websocket-key'];
		if (req.url !== '/api/websocket' || typeof key !== 'string') {
			socket.end('HTTP/1.1 404 Not Found\r\n\r\n');
			return;
		}
		const accept = createHash('sha1')
			.update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11')
			.digest('base64');
		socket.write(
			'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n' +
				`Sec-WebSocket-Accept: ${accept}\r\n\r\n`
		);
		const send = (v: unknown) => socket.write(frame(JSON.stringify(v)));
		send({ type: 'auth_required', ha_version: '2026.12.1' });
		let buf: Buffer = Buffer.alloc(0);
		socket.on('data', (chunk: Buffer) => {
			const { messages, rest } = unframe(Buffer.concat([buf, chunk]));
			buf = rest;
			for (const m of messages) {
				if (m.op === 0x8) {
					socket.end(Buffer.from([0x88, 0]));
					return;
				}
				if (m.op !== 0x1) continue;
				const msg = JSON.parse(m.text) as { id?: number; type: string; access_token?: string };
				received.push(msg.type);
				if (msg.type === 'auth') {
					if (msg.access_token === TOKEN) send({ type: 'auth_ok', ha_version: '2026.12.1' });
					else send({ type: 'auth_invalid', message: 'Invalid access token or password' });
				} else if (msg.type === 'config/device_registry/list') {
					send({ id: msg.id, type: 'result', success: true, result: DEVICES });
				} else if (msg.type === 'config/area_registry/list') {
					send({ id: msg.id, type: 'result', success: true, result: AREAS });
				} else {
					send({
						id: msg.id,
						type: 'result',
						success: false,
						error: { code: 'unknown_command', message: 'Unknown command.' }
					});
				}
			}
		});
		socket.on('error', () => socket.destroy());
	});
	return s;
}

async function signIn(p: Page) {
	const res = await p.request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	expect(res.ok(), await res.text()).toBe(true);
}

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
	received.length = 0;
	server = await startServer();
	await setupAdmin(request, server.url);
	await request.post(`${server.url}/api/auth/login`, { headers: CSRF, data: ADMIN });
	// A device the library already has: HA's model_id matches its model.
	const dev = await request.post(`${server.url}/api/devices`, {
		headers: CSRF,
		data: { name: 'Kitchen dishwasher', brand: 'Bosch', model: 'SMV4HCX48E' }
	});
	expect(dev.ok(), await dev.text()).toBe(true);
	ha = fakeHomeAssistant();
	await new Promise<void>((r) => ha.listen(0, '127.0.0.1', r));
	haUrl = `http://127.0.0.1:${(ha.address() as AddressInfo).port}`;
});

test.afterAll(async () => {
	await server?.stop();
	for (const s of sockets) s.destroy();
	await new Promise((r) => ha?.close(r));
});

test('admin connects Home Assistant; the token is write-only', async ({ page: p }) => {
	await signIn(p);
	await p.goto(`${server.url}/manage`);
	await p.getByRole('link', { name: /Home Assistant/ }).click();
	await expect(p.getByRole('heading', { name: 'Home Assistant', level: 1 })).toBeVisible();
	// The integrations switch is still off: a notice, nothing sent.
	await expect(p.getByTestId('ha-off')).toBeVisible();
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	const form = p.getByTestId('ha-settings');
	await form.getByLabel('Address').fill(haUrl);
	await form.getByLabel('Long-lived access token').fill(TOKEN);
	await form.getByRole('button', { name: 'Save' }).click();
	await expect(form.getByText('Saved.', { exact: true })).toBeVisible();
	await expect(form.getByLabel('Long-lived access token')).toHaveValue('');
	await expect(form.getByText(/^A token is saved./)).toBeVisible();
	const view = await (await p.request.get(`${server.url}/api/settings/home-assistant`)).text();
	expect(view).not.toContain(TOKEN);
	expect(JSON.parse(view)).toMatchObject({ url: haUrl, token_set: true });
	// The server id is shown, with a way to give the server a new one.
	await expect(p.getByTestId('ha-instance-id')).toHaveText(/^[0-9a-f]{32}$/);
	expect(received).toEqual([]);

	const on = await p.request.put(`${server.url}/api/settings/outbound`, {
		headers: CSRF,
		data: { features: { integrations: true } }
	});
	expect(on.ok(), await on.text()).toBe(true);
});

test('Manage → Home Assistant → coverage list → create a device from an HA device', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/manage/home-assistant`);

	await expect(p.getByTestId('ha-summary')).toHaveText(
		'2 of 2 Home Assistant devices have no manual.'
	);
	await expect(p.getByText('Home Assistant 2026.12.1')).toBeVisible();
	const rows = p.getByTestId('ha-missing').getByTestId('ha-device');
	await expect(rows).toHaveCount(2);
	const dish = rows.filter({ has: p.getByText('Dishwasher', { exact: true }) });
	await expect(dish.getByTestId('ha-match')).toContainText('Found by model');
	await expect(dish.getByTestId('ha-match')).toContainText('Kitchen dishwasher');
	const wash = rows.filter({ has: p.getByText('Washing machine', { exact: true }) });
	await expect(wash).toContainText('Area: Utility room');
	await expect(wash.getByTestId('ha-match')).toContainText('Not in the library');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	await wash.getByTestId('ha-create').click();
	await expect(wash.getByTestId('ha-note')).toContainText('“Washing machine” was created.');
	await expect(wash.getByTestId('ha-note')).toContainText('New location: Utility room.');
	await expect(wash.getByTestId('ha-match')).toContainText('Linked');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// The new device remembers its HA device; brand, model and location came along.
	await wash.getByRole('link', { name: 'Washing machine' }).click();
	await expect(p.getByRole('heading', { name: 'Washing machine', level: 1 })).toBeVisible();
	type Dev = { name: string; model: string | null; ha_device_id: string | null };
	const devices = (await (await p.request.get(`${server.url}/api/devices`)).json()) as Dev[];
	const created = devices.find((d) => d.name === 'Washing machine');
	expect(created?.ha_device_id).toBe('ha-wash-2');
	expect(created?.model).toBe('WWV 980 WPS');

	// Only reads went to Home Assistant; the token is not in the ledger.
	expect(new Set(received)).toEqual(
		new Set(['auth', 'config/device_registry/list', 'config/area_registry/list'])
	);
	const ledger = await (
		await p.request.get(`${server.url}/api/outbound?feature=integrations`)
	).text();
	expect(ledger).toContain('/api/websocket');
	expect(ledger).not.toContain(TOKEN);
});

test('admin creates a token for the Home Assistant integration; it reads only the summary', async ({
	page: p
}) => {
	await signIn(p);
	await p.goto(`${server.url}/manage/home-assistant`);
	const box = p.getByTestId('ha-integration');
	await expect(box.getByRole('heading', { name: 'Manual Hive in Home Assistant' })).toBeVisible();
	await expect(box.getByText('No tokens for Home Assistant yet.')).toBeVisible();
	await box.getByRole('button', { name: 'Create token' }).click();
	await expect(p.locator('#ha-integration-token-name-error')).toHaveText('Give the token a name.');
	await box.getByLabel('Token name').fill('Home Assistant');
	await box.getByRole('button', { name: 'Create token' }).click();
	const secret = (await box.getByTestId('ha-integration-secret').textContent())?.trim() ?? '';
	expect(secret).toMatch(/^mht_/);
	await expect(box.getByTestId('ha-integration-tokens')).toContainText('Home Assistant');
	expect(await seriousViolations(p)).toEqual([]);
	await noHorizontalScroll(p);

	// What the integration does with it: the summary (with ETag), nothing else.
	const auth = { Authorization: `Bearer ${secret}` };
	const summary = await p.request.get(`${server.url}/api/ha/summary`, { headers: auth });
	expect(summary.status(), await summary.text()).toBe(200);
	const body = (await summary.json()) as { schema: number; counts: { devices: number } };
	expect(body.schema).toBe(1);
	expect(body.counts.devices).toBeGreaterThan(0);
	const etag = summary.headers()['etag'];
	const again = await p.request.get(`${server.url}/api/ha/summary`, {
		headers: { ...auth, 'If-None-Match': etag }
	});
	expect(again.status()).toBe(304);
	const devices = await p.request.get(`${server.url}/api/devices`, { headers: auth });
	expect(devices.status()).toBe(403);

	// Revoked: refused at once.
	await box.getByRole('button', { name: 'Revoke: Home Assistant' }).click();
	await p
		.getByRole('dialog', { name: 'Are you sure?' })
		.getByRole('button', { name: 'Revoke' })
		.click();
	await expect(box.getByText('No tokens for Home Assistant yet.')).toBeVisible();
	const after = await p.request.get(`${server.url}/api/ha/summary`, { headers: auth });
	expect(after.status()).toBe(401);
});
