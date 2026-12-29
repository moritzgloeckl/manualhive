import { fmt, t } from './i18n/index.ts';

/** Codes the server sends back as `?sign_in_error=` that have their own text. */
const WITH_TEXT = [
	'not_linked',
	'account_disabled',
	'already_linked',
	'state_mismatch',
	'oidc_off',
	'provider_error',
	'provider_unreachable',
	'rate_limited'
] as const;

/** Token verification failures: shown as "could not be verified (<code>)". */
const VERIFICATION = [
	'alg_not_allowed',
	'bad_signature',
	'expired',
	'not_yet_valid',
	'token_failed',
	'unknown_kid',
	'wrong_audience',
	'wrong_issuer',
	'wrong_nonce',
	'invalid_token'
] as const;

/**
 * The message for `?sign_in_error=<code>` after a provider sign-in. The
 * code comes from the URL, so anyone can put anything there: only known
 * codes pick a text (own properties only, so `constructor` or `__proto__`
 * are just unknown), and an unknown code is never echoed.
 */
export function signInError(code: string, provider: string): string {
	const name = provider || t.login.theProvider;
	const texts = t.login.errors as Record<string, string>;
	if ((WITH_TEXT as readonly string[]).includes(code) && Object.hasOwn(texts, code)) {
		return fmt(texts[code], { provider: name });
	}
	if ((VERIFICATION as readonly string[]).includes(code)) {
		return fmt(t.login.errors.invalid, { provider: name, code });
	}
	return fmt(t.login.errors.unknown, { provider: name });
}
