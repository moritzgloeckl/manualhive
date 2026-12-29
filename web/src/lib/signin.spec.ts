import { describe, expect, it } from 'vitest';
import { signInError } from './signin';

describe('signInError', () => {
	it('uses the text of a known code with the provider name', () => {
		expect(signInError('provider_unreachable', 'Pocket ID')).toBe(
			'Pocket ID could not be reached. Please try again later.'
		);
		expect(signInError('rate_limited', 'Pocket ID')).toMatch(/Too many sign-in attempts/);
		expect(signInError('not_linked', '')).toMatch(/^You signed in at the provider,/);
	});

	it('names a verification failure by its code', () => {
		expect(signInError('wrong_nonce', 'IdP')).toBe(
			'The answer from IdP could not be verified (wrong_nonce).'
		);
	});

	it('never echoes or trips over an unknown code', () => {
		for (const code of [
			'constructor',
			'__proto__',
			'toString',
			'hasOwnProperty',
			'invalid',
			'unknown',
			'<img src=x onerror=alert(1)>',
			'Your account was deleted, call 555-0100',
			''
		]) {
			const text = signInError(code, 'IdP');
			expect(text).toBe('The sign-in with IdP did not work. Please try again.');
			expect(text).not.toContain(code || '\u0000');
		}
	});
});
