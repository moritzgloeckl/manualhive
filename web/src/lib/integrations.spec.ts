import { describe, expect, it } from 'vitest';
import { ApiError } from './api/client';
import { formatPrice, integrationError } from './integrations';

describe('integrationError', () => {
	it('turns the switch and the missing setup into notices', () => {
		expect(integrationError(new ApiError(403, 'feature_disabled', 'off')).blocked).toBe('off');
		expect(integrationError(new ApiError(409, 'not_configured', 'unset')).blocked).toBe('unset');
	});

	it('keeps the message of an upstream failure', () => {
		const r = integrationError(new ApiError(502, 'upstream_error', 'Paperless-ngx answered 500'));
		expect(r).toEqual({ blocked: null, message: 'Paperless-ngx answered 500' });
	});

	it('falls back to the generic text for other server errors', () => {
		const r = integrationError(new ApiError(500, 'internal', 'boom'));
		expect(r.blocked).toBeNull();
		expect(r.message).not.toBe('boom');
	});
});

describe('formatPrice', () => {
	it('shows cents with the currency', () => {
		expect(formatPrice(129900, 'EUR')).toBe('1299.00 EUR');
		expect(formatPrice(5, null)).toBe('0.05');
		expect(formatPrice(null, 'EUR')).toBe('');
	});
});
