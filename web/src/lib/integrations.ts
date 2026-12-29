import { ApiError } from './api/client';
import { errorMessage } from './errors';

/** What went wrong talking to Paperless-ngx or Homebox, for the Import page. */
export interface IntegrationProblem {
	/** The switch is off (`off`) or the server is not set up (`unset`): a notice, not an error. */
	blocked: 'off' | 'unset' | null;
	message: string;
}

/**
 * Sorts an error from the integration routes: the two "not available"
 * cases become notices; an answer from the other server (502/504) keeps
 * its message, which names the server and never contains a key.
 */
export function integrationError(e: unknown): IntegrationProblem {
	if (e instanceof ApiError) {
		if (e.code === 'feature_disabled') return { blocked: 'off', message: e.message };
		if (e.code === 'not_configured') return { blocked: 'unset', message: e.message };
		if ((e.status === 502 || e.status === 504) && e.message) {
			return { blocked: null, message: e.message };
		}
	}
	return { blocked: null, message: errorMessage(e) };
}

/** Cents as a plain amount with its currency, e.g. "1299.00 EUR". */
export function formatPrice(cents: number | null, currency: string | null): string {
	if (cents === null) return '';
	const amount = (cents / 100).toFixed(2);
	return currency ? `${amount} ${currency}` : amount;
}
