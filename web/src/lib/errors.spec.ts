import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const goto = vi.fn(() => Promise.resolve());
vi.mock('$app/navigation', () => ({ goto }));
vi.mock('$app/paths', () => ({ resolve: (p: string) => p }));

const { ApiError } = await import('./api/client');
const { handleUnauthorized } = await import('./errors');
const { session } = await import('./session.svelte');

const user = { id: 1, username: 'a', display_name: null, role: 'admin' } as never;

describe('handleUnauthorized', () => {
	beforeEach(() => {
		goto.mockClear();
		vi.stubGlobal('location', { pathname: '/', search: '', hash: '' });
		session.signedIn(user);
	});
	afterEach(() => {
		vi.unstubAllGlobals();
		session.leaving = false;
	});

	it('sends a 401 to the login page and back here afterwards', () => {
		expect(handleUnauthorized(new ApiError(401, 'unauthorized', 'no'))).toBe(true);
		expect(session.user).toBeNull();
		expect(goto).toHaveBeenCalledWith('/login?next=%2F', { replace: true });
	});

	it('leaves other errors alone', () => {
		expect(handleUnauthorized(new ApiError(403, 'forbidden', 'no'))).toBe(false);
		expect(goto).not.toHaveBeenCalled();
	});

	it('does not race a deliberate sign-out to the login page', () => {
		session.leaving = true;
		expect(handleUnauthorized(new ApiError(401, 'unauthorized', 'no'))).toBe(true);
		expect(goto).not.toHaveBeenCalled();
	});

	it('stays on the login page instead of nesting next=/login', () => {
		vi.stubGlobal('location', { pathname: '/login', search: '?next=%2F', hash: '' });
		expect(handleUnauthorized(new ApiError(401, 'unauthorized', 'no'))).toBe(true);
		expect(session.user).toBeNull();
		expect(goto).not.toHaveBeenCalled();
	});

	it('signing in again ends the sign-out', () => {
		session.leaving = true;
		session.signedIn(user);
		expect(session.leaving).toBe(false);
	});
});
