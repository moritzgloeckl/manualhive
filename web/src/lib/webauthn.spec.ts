import { describe, expect, it } from 'vitest';
import {
	assertionJson,
	b64urlDecode,
	b64urlEncode,
	creationOptions,
	passkeysUsableHere,
	requestOptions
} from './webauthn';

describe('base64url', () => {
	it('round-trips every byte value without padding', () => {
		const all = new Uint8Array(256).map((_, i) => i);
		const text = b64urlEncode(all);
		expect(text).not.toMatch(/[+/=]/);
		expect(Array.from(b64urlDecode(text))).toEqual(Array.from(all));
	});

	it('handles every length and optional padding', () => {
		for (let n = 0; n < 8; n++) {
			const bytes = new Uint8Array(n).fill(0xfb);
			const text = b64urlEncode(bytes);
			expect(Array.from(b64urlDecode(text))).toEqual(Array.from(bytes));
			expect(Array.from(b64urlDecode(text + '='.repeat((4 - (text.length % 4)) % 4)))).toEqual(
				Array.from(bytes)
			);
		}
		expect(b64urlEncode(new Uint8Array([0xfb, 0xff]))).toBe('-_8');
	});

	it('refuses text that is not base64url', () => {
		expect(() => b64urlDecode('ab+/')).toThrow();
		expect(() => b64urlDecode('a')).toThrow();
		expect(() => b64urlDecode('a b')).toThrow();
	});
});

describe('WebAuthn options', () => {
	it('decodes the binary fields of creation options and keeps the rest', () => {
		const o = creationOptions({
			challenge: 'AQID',
			rp: { id: 'manuals.example', name: 'Manual Hive' },
			user: { id: 'BAUG', name: 'alice', displayName: 'Alice' },
			pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
			excludeCredentials: [{ type: 'public-key', id: 'BwgJ' }],
			authenticatorSelection: { residentKey: 'preferred', userVerification: 'required' }
		});
		expect(Array.from(new Uint8Array(o.challenge as ArrayBuffer))).toEqual([1, 2, 3]);
		expect(Array.from(new Uint8Array(o.user.id as ArrayBuffer))).toEqual([4, 5, 6]);
		expect(o.user.name).toBe('alice');
		expect(o.rp.id).toBe('manuals.example');
		expect(Array.from(new Uint8Array(o.excludeCredentials![0].id as ArrayBuffer))).toEqual([
			7, 8, 9
		]);
		expect(o.authenticatorSelection?.residentKey).toBe('preferred');
	});

	it('drops an empty allow list so any passkey may answer', () => {
		const any = requestOptions({
			challenge: 'AQID',
			rpId: 'manuals.example',
			allowCredentials: []
		});
		expect(any.allowCredentials).toBeUndefined();
		expect(any.rpId).toBe('manuals.example');
		const some = requestOptions({
			challenge: 'AQID',
			allowCredentials: [{ type: 'public-key', id: 'BwgJ' }]
		});
		expect(some.allowCredentials).toHaveLength(1);
	});

	it('encodes an assertion for the server', () => {
		const buf = (b: number[]) => new Uint8Array(b).buffer;
		const cred = {
			id: 'BwgJ',
			rawId: buf([7, 8, 9]),
			type: 'public-key',
			response: {
				authenticatorData: buf([1]),
				clientDataJSON: buf([2]),
				signature: buf([3]),
				userHandle: null
			},
			getClientExtensionResults: () => ({})
		} as unknown as PublicKeyCredential;
		expect(assertionJson(cred)).toEqual({
			id: 'BwgJ',
			rawId: 'BwgJ',
			type: 'public-key',
			response: {
				authenticatorData: 'AQ',
				clientDataJSON: 'Ag',
				signature: 'Aw',
				userHandle: null
			},
			clientExtensionResults: {}
		});
	});

	it('offers passkeys only on the registered origin', () => {
		expect(passkeysUsableHere(null, 'https://manuals.example')).toBe(false);
		expect(passkeysUsableHere('https://manuals.example', 'http://192.168.1.2:8080')).toBe(false);
	});
});
