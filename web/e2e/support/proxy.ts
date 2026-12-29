import http from 'node:http';
import type { AddressInfo } from 'node:net';

export interface Proxy {
	/** Origin of the proxy, e.g. `http://127.0.0.1:40000`. */
	origin: string;
	/** Full URL of the app under the prefix (ends with `/`). */
	appUrl: string;
	/** Requests that arrived outside the prefix (should stay empty). */
	escaped: string[];
	close(): Promise<void>;
}

/**
 * A tiny reverse proxy that serves `target` under `prefix` and strips the
 * prefix before forwarding, like Home Assistant Ingress.
 */
export async function startPrefixProxy(target: string, prefix: string): Promise<Proxy> {
	const upstream = new URL(target);
	const escaped: string[] = [];
	const server = http.createServer((req, res) => {
		const url = req.url ?? '/';
		if (!url.startsWith(prefix)) {
			escaped.push(`${req.method} ${url}`);
			res.writeHead(404, { 'content-type': 'text/plain' });
			res.end('outside the ingress prefix');
			return;
		}
		const path = '/' + url.slice(prefix.length);
		const fwd = http.request(
			{
				hostname: upstream.hostname,
				port: upstream.port,
				method: req.method,
				path,
				headers: { ...req.headers, host: upstream.host }
			},
			(up) => {
				res.writeHead(up.statusCode ?? 502, up.headers);
				up.pipe(res);
			}
		);
		fwd.on('error', (e) => {
			res.writeHead(502, { 'content-type': 'text/plain' });
			res.end(String(e));
		});
		req.pipe(fwd);
	});
	await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
	const { port } = server.address() as AddressInfo;
	const origin = `http://127.0.0.1:${port}`;
	return {
		origin,
		appUrl: origin + prefix,
		escaped,
		close: () =>
			new Promise<void>((r) => {
				server.closeAllConnections();
				server.close(() => r());
			})
	};
}
