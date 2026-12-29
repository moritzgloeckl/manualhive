// Passkeys in the browser: the server speaks WebAuthn JSON with
// base64url-encoded binary fields; `navigator.credentials` wants and
// returns ArrayBuffers. These helpers convert between the two.

/** base64url (no padding) of bytes. */
export function b64urlEncode(data: ArrayBuffer | Uint8Array): string {
	const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
	let bin = '';
	for (const b of bytes) bin += String.fromCharCode(b);
	return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Bytes of base64url text (padding optional); throws on invalid input. */
export function b64urlDecode(text: string): Uint8Array<ArrayBuffer> {
	const clean = text.replace(/=+$/, '');
	if (!/^[A-Za-z0-9_-]*$/.test(clean) || clean.length % 4 === 1) {
		throw new Error('invalid base64url');
	}
	const b64 = clean.replace(/-/g, '+').replace(/_/g, '/');
	const bin = atob(b64 + '='.repeat((4 - (b64.length % 4)) % 4));
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
	return out;
}

type Json = Record<string, unknown>;

function descriptors(list: unknown): PublicKeyCredentialDescriptor[] | undefined {
	if (!Array.isArray(list)) return undefined;
	return list.map((d: Json) => ({
		...(d as object),
		type: 'public-key',
		id: b64urlDecode(String(d.id))
	}));
}

/** `publicKey` options for `navigator.credentials.create()` from the server's JSON. */
export function creationOptions(json: Json): PublicKeyCredentialCreationOptions {
	const user = json.user as Json;
	return {
		...(json as object),
		challenge: b64urlDecode(String(json.challenge)),
		user: { ...(user as object), id: b64urlDecode(String(user.id)) },
		excludeCredentials: descriptors(json.excludeCredentials)
	} as unknown as PublicKeyCredentialCreationOptions;
}

/** `publicKey` options for `navigator.credentials.get()` from the server's JSON. */
export function requestOptions(json: Json): PublicKeyCredentialRequestOptions {
	const allow = descriptors(json.allowCredentials);
	return {
		...(json as object),
		challenge: b64urlDecode(String(json.challenge)),
		allowCredentials: allow && allow.length ? allow : undefined
	};
}

/** The JSON form of a new credential, as the server expects it. */
export function registrationJson(cred: PublicKeyCredential): Json {
	const r = cred.response as AuthenticatorAttestationResponse;
	return {
		id: cred.id,
		rawId: b64urlEncode(cred.rawId),
		type: cred.type,
		response: {
			attestationObject: b64urlEncode(r.attestationObject),
			clientDataJSON: b64urlEncode(r.clientDataJSON),
			transports: typeof r.getTransports === 'function' ? r.getTransports() : undefined
		},
		clientExtensionResults: cred.getClientExtensionResults?.() ?? {}
	};
}

/** The JSON form of a sign-in assertion, as the server expects it. */
export function assertionJson(cred: PublicKeyCredential): Json {
	const r = cred.response as AuthenticatorAssertionResponse;
	return {
		id: cred.id,
		rawId: b64urlEncode(cred.rawId),
		type: cred.type,
		response: {
			authenticatorData: b64urlEncode(r.authenticatorData),
			clientDataJSON: b64urlEncode(r.clientDataJSON),
			signature: b64urlEncode(r.signature),
			userHandle: r.userHandle ? b64urlEncode(r.userHandle) : null
		},
		clientExtensionResults: cred.getClientExtensionResults?.() ?? {}
	};
}

/** Whether this browser can use passkeys at all. */
export function passkeysSupported(): boolean {
	return (
		typeof window !== 'undefined' &&
		typeof window.PublicKeyCredential === 'function' &&
		typeof navigator.credentials?.create === 'function'
	);
}

/** Whether passkeys work on this page: the browser supports them and the page
 * is on the one origin they are registered for (the public address). */
export function passkeysUsableHere(passkeyOrigin: string | null, here: string): boolean {
	return passkeyOrigin !== null && passkeyOrigin === here && passkeysSupported();
}

/** True when the user dismissed the browser's passkey dialog (or it timed out). */
export function isCancelled(e: unknown): boolean {
	return e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError');
}
