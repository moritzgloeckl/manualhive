import { resolve } from '$app/paths';
import { Client } from './client';
import { endpoints, type Api } from './endpoints';

let instance: Api | null = null;

/** The API bound to the app base (works under a path prefix). Browser only. */
export function api(): Api {
	instance ??= endpoints(new Client(resolve('/')));
	return instance;
}

export { ApiError, isAbort } from './client';
export type * from './types';
