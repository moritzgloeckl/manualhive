import { createHash, generateKeyPairSync, randomBytes, sign, type KeyObject } from 'node:crypto';
import { createServer, type IncomingMessage, type Server as HttpServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test, type Page } from '@playwright/test';
import { seriousViolations } from './support/axe';
import { ADMIN, CSRF, noHorizontalScroll, setupAdmin, signOut } from './support/seed';
import { startServer, type Server } from './support/server';

// "Sign in with <provider>" against a fake OpenID Connect provider,
// and passkeys registered from Your account and used on the login page
// with a CDP virtual authenticator, at 390 px and 1440 px.
//
// WebAuthn needs a secure context and a domain RP ID, so the app is used
// at http://localhost:<port> and that is its public address.

const CLIENT_ID = 'manual-hive';
const CLIENT_SECRET = 'e2e-client-secret';
const PROVIDER = 'Pocket ID';
const EMAIL = 'admin@home.example';

let server: Server;
let app: string;

// ----------------------------------------------------------- fake IdP --

interface Pending {
	nonce: string;
	challenge: string;
	redirectUri: string;
}

class FakeIdp {
	readonly http: HttpServer;
	base = '';
	private readonly key: KeyObject;
	private readonly jwk: Record<string, unknown>;
	private readonly codes = new Map<string, Pending>();

	constructor() {
		const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
		this.key = privateKey;
		this.jwk = { ...publicKey.export({ format: 'jwk' }), kid: 'e2e', use: 'sig', alg: 'RS256' };
		this.http = createServer((req, res) => {
			void this.handle(req).then(
				({ status, headers, body }) => {
					res.writeHead(status, headers);
					res.end(body);
				},
				(e: unknown) => {
					res.writeHead(500);
					res.end(String(e));
				}
			);
		});
	}

	async start() {
		await new Promise<void>((r) => this.http.listen(0, '127.0.0.1', r));
		this.base = `http://127.0.0.1:${(this.http.address() as AddressInfo).port}`;
	}

	stop() {
		return new Promise((r) => this.http.close(r));
	}

	private token(nonce: string): string {
		const b64 = (v: unknown) => Buffer.from(JSON.stringify(v)).toString('base64url');
		const now = Math.floor(Date.now() / 1000);
		const head = b64({ alg: 'RS256', typ: 'JWT', kid: 'e2e' });
		const claims = b64({
			iss: this.base,
			aud: CLIENT_ID,
			sub: 'admin-at-idp',
			iat: now,
			exp: now + 300,
			nonce,
			email: EMAIL,
			email_verified: true,
			preferred_username: 'admin'
		});
		const sig = sign('sha256', Buffer.from(`${head}.${claims}`), this.key).toString('base64url');
		return `${head}.${claims}.${sig}`;
	}

	private async handle(
		req: IncomingMessage
	): Promise<{ status: number; headers: Record<string, string>; body: string }> {
		const url = new URL(req.url ?? '/', this.base);
		const json = (v: unknown, status = 200) => ({
			status,
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify(v)
		});
		if (url.pathname === '/.well-known/openid-configuration') {
			return json({
				issuer: this.base,
				authorization_endpoint: `${this.base}/authorize`,
				token_endpoint: `${this.base}/token`,
				jwks_uri: `${this.base}/jwks`,
				response_types_supported: ['code'],
				subject_types_supported: ['public'],
				id_token_signing_alg_values_supported: ['RS256'],
				code_challenge_methods_supported: ['S256'],
				token_endpoint_auth_methods_supported: ['client_secret_basic']
			});
		}
		if (url.pathname === '/jwks') return json({ keys: [this.jwk] });
		if (url.pathname === '/authorize') {
			// The person is already signed in at the provider: straight back.
			const q = url.searchParams;
			if (q.get('client_id') !== CLIENT_ID || q.get('code_challenge_method') !== 'S256') {
				return json({ error: 'invalid_request' }, 400);
			}
			const code = randomBytes(16).toString('hex');
			this.codes.set(code, {
				nonce: q.get('nonce') ?? '',
				challenge: q.get('code_challenge') ?? '',
				redirectUri: q.get('redirect_uri') ?? ''
			});
			const back = new URL(q.get('redirect_uri') ?? '');
			back.searchParams.set('code', code);
			back.searchParams.set('state', q.get('state') ?? '');
			return { status: 302, headers: { location: back.toString() }, body: '' };
		}
		if (url.pathname === '/token' && req.method === 'POST') {
			let raw = '';
			for await (const chunk of req) raw += String(chunk);
			const form = new URLSearchParams(raw);
			const basic = Buffer.from(`${CLIENT_ID}:${CLIENT_SECRET}`).toString('base64');
			if (req.headers.authorization !== `Basic ${basic}`) {
				return json({ error: 'invalid_client' }, 401);
			}
			const pending = this.codes.get(form.get('code') ?? '');
			this.codes.delete(form.get('code') ?? '');
			const verifier = form.get('code_verifier') ?? '';
			const challenge = createHash('sha256').update(verifier).digest('base64url');
			if (
				!pending ||
				pending.challenge !== challenge ||
				pending.redirectUri !== form.get('redirect_uri')
			) {
				return json({ error: 'invalid_grant' }, 400);
			}
			return json({
				access_token: 'at',
				token_type: 'Bearer',
				expires_in: 300,
				id_token: this.token(pending.nonce)
			});
		}
		return json({ error: 'not_found' }, 404);
	}
}

const idp = new FakeIdp();

test.beforeAll(async ({ playwright }) => {
	await idp.start();
	server = await startServer();
	app = server.url.replace('127.0.0.1', 'localhost');
	const request = await playwright.request.newContext();
	await setupAdmin(request, server.url);
	const put = async (path: string, data: unknown) => {
		const r = await request.put(`${server.url}/api${path}`, { headers: CSRF, data });
		expect(r.status(), await r.text()).toBe(200);
	};
	await put('/settings/public-url', { public_base_url: app });
	const users = await request.get(`${server.url}/api/users`);
	const admin = ((await users.json()) as { id: number; username: string }[]).find(
		(u) => u.username === ADMIN.username
	)!;
	const patch = await request.patch(`${server.url}/api/users/${admin.id}`, {
		headers: CSRF,
		data: { email: EMAIL }
	});
	expect(patch.status(), await patch.text()).toBe(200);
	await put('/settings/sign-in', {
		oidc: {
			enabled: true,
			name: PROVIDER,
			issuer: idp.base,
			client_id: CLIENT_ID,
			link_by_email: true
		},
		client_secret: CLIENT_SECRET
	});
	await request.dispose();
});

test.afterAll(async () => {
	await server?.stop();
	await idp.stop();
});

async function signInWithPassword(page: Page) {
	await page.goto(app + '/login');
	await page.getByLabel('Username').fill(ADMIN.username);
	await page.getByLabel('Password').fill(ADMIN.password);
	await page.getByRole('button', { name: 'Sign in', exact: true }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
}

test('provider sign-in: an admin links the account first, then signs in with it', async ({
	page
}) => {
	await page.goto(app + '/login');
	const button = page.getByRole('link', { name: `Sign in with ${PROVIDER}` });
	await expect(button).toBeVisible();
	await expect(page.getByRole('button', { name: 'Use a passkey' })).toBeVisible();
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Same e-mail address, but admins are never linked by e-mail.
	await button.click();
	await expect(page.getByRole('alert')).toContainText(`You signed in at ${PROVIDER}`);

	// Linked from Your account (a signed-in POST, then off to the provider).
	await signInWithPassword(page);
	await page.goto(app + '/account');
	const linked = page.getByTestId('linked');
	await expect(linked).toContainText('Not linked yet.');
	await linked.getByRole('button', { name: `Link my ${PROVIDER} account` }).click();
	await expect(page).toHaveURL(/\/account\?linked=1/);
	await expect(page.getByTestId('linked')).toContainText(EMAIL);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	// Now the provider signs the admin in.
	await signOut(page);
	await page.goto(app + '/login');
	await page.getByRole('link', { name: `Sign in with ${PROVIDER}` }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();
	const me = await page.evaluate(
		async () => (await (await fetch('/api/me')).json()) as { user: { username: string } }
	);
	expect(me.user.username).toBe(ADMIN.username);
});

test('login page: a refused provider sign-in explains why', async ({ page }) => {
	await page.goto(app + '/login?sign_in_error=not_linked');
	await expect(page.getByRole('alert')).toContainText(`You signed in at ${PROVIDER}`);
	await noHorizontalScroll(page);
	// Whatever else is put in the address is not shown.
	await page.goto(app + '/login?sign_in_error=Call%20555-0100%20now');
	await expect(page.getByRole('alert')).toHaveText(
		`The sign-in with ${PROVIDER} did not work. Please try again.`
	);
	await page.goto(app + '/login?sign_in_error=constructor');
	await expect(page.getByRole('alert')).toHaveText(
		`The sign-in with ${PROVIDER} did not work. Please try again.`
	);
});

test('passkeys: added from Your account, then used to sign in', async ({ page }) => {
	const cdp = await page.context().newCDPSession(page);
	await cdp.send('WebAuthn.enable');
	await cdp.send('WebAuthn.addVirtualAuthenticator', {
		options: {
			protocol: 'ctap2',
			transport: 'internal',
			hasResidentKey: true,
			hasUserVerification: true,
			isUserVerified: true,
			automaticPresenceSimulation: true
		}
	});

	await signInWithPassword(page);
	await page.goto(app + '/account');
	const section = page.getByTestId('passkeys');
	await expect(section.getByRole('heading', { name: 'Passkeys' })).toBeVisible();
	await expect(section).toContainText('No passkeys yet.');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	const name = `Test key ${test.info().project.name}`;
	await section.getByLabel('Name', { exact: true }).fill(name);
	await section.getByRole('button', { name: 'Add a passkey' }).click();
	await expect(section.getByRole('status')).toHaveText('Passkey added.');
	await expect(section.getByTestId('passkey-list')).toContainText(name);
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);

	await signOut(page);
	await page.goto(app + '/login');
	await page.getByRole('button', { name: 'Use a passkey' }).click();
	await expect(page.getByRole('searchbox', { name: 'Search all manuals' })).toBeVisible();

	// The passkey was used; remove it again (the password remains).
	await page.goto(app + '/account');
	const row = section.getByTestId('passkey-list').getByRole('listitem').filter({ hasText: name });
	await expect(row).not.toContainText('not used yet');
	await row.getByRole('button', { name: `Remove ${name}` }).click();
	await page.getByRole('dialog').getByRole('button', { name: 'Remove' }).click();
	await expect(section).toContainText('No passkeys yet.');
});

test('Manage › Sign-in: provider settings, test and proxy warning', async ({ page }) => {
	await signInWithPassword(page);
	await page.goto(app + '/manage/sign-in');
	await expect(page.getByRole('heading', { name: 'Sign-in', level: 1 })).toBeVisible();
	await expect(page.getByTestId('redirect-uri')).toHaveText(`${app}/api/auth/oidc/callback`);
	await expect(page.getByTestId('secret-stored')).toBeVisible();
	await expect(page.getByLabel('Client secret')).toHaveValue('');
	await expect(page.getByTestId('no-proxies')).toBeVisible();
	await page.getByRole('button', { name: 'Test connection' }).click();
	await expect(page.getByTestId('test-result')).toHaveText('Found the provider: 1 signing keys.');
	expect(await seriousViolations(page)).toEqual([]);
	await noHorizontalScroll(page);
	await page.getByRole('button', { name: 'Save sign-in settings' }).click();
	await expect(page.getByText('Sign-in settings saved.')).toBeVisible();
});
