import http from 'node:http';
import type { AddressInfo } from 'node:net';

/** A manual the fake Manual Beagle server knows. */
export interface BeagleManual {
	/** Model number it answers for (compared without spaces, any case). */
	model: string;
	title: string;
	/** Path of the PDF on the fake server, e.g. `/files/wwd320.pdf`. */
	file: string;
	pdf: Buffer;
	/** Also answer with a link-only support page at this address (listed first). */
	pageUrl?: string;
}

export interface Beagle {
	url: string;
	/** Every search as `model=…&brand=…`, in order. */
	searches: string[];
	close(): Promise<void>;
}

const key = (s: string) => s.replace(/\s+/g, '').toUpperCase();

/**
 * A local stand-in for a Manual Beagle server: `POST /api/find`
 * with a JSON `{brand, model}` query answers with the matching manuals as
 * finder candidates, and serves their PDFs. Nothing leaves the machine.
 */
export async function startBeagle(manuals: BeagleManual[]): Promise<Beagle> {
	const searches: string[] = [];
	const server = http.createServer((req, res) => {
		const url = new URL(req.url ?? '/', 'http://localhost');
		const file = manuals.find((m) => m.file === url.pathname);
		if (url.pathname === '/api/find' && req.method === 'POST') {
			let raw = '';
			req.on('data', (c: Buffer) => (raw += c.toString()));
			req.on('end', () => {
				if (req.headers['content-type'] !== 'application/json') {
					res.writeHead(415);
					res.end();
					return;
				}
				const q = JSON.parse(raw) as { brand?: string; model?: string };
				searches.push(`model=${q.model ?? ''}&brand=${q.brand ?? ''}`);
				const hits = manuals.filter((m) => q.model && key(m.model) === key(q.model));
				const candidates = hits.flatMap((m) => [
					...(m.pageUrl
						? [
								{
									url: m.pageUrl,
									title: `${m.title.split(' ')[0]} support page`,
									kind: 'owners_manual',
									source: 'web',
									link_only: true,
									page_url: m.pageUrl,
									score: 0.6
								}
							]
						: []),
					{
						url: m.file,
						title: m.title,
						kind: 'owners_manual',
						language: 'en',
						source: `adapter:${m.title.split(' ')[0].toLowerCase()}`,
						link_only: false,
						page_url: null,
						size_bytes: m.pdf.length,
						score: 0.9
					}
				]);
				res.writeHead(200, { 'content-type': 'application/json' });
				res.end(
					JSON.stringify({
						query: q,
						candidates,
						adapters: [],
						searched: true,
						search_error: null,
						in_library: []
					})
				);
			});
		} else if (file) {
			res.writeHead(200, { 'content-type': 'application/pdf' });
			res.end(file.pdf);
		} else {
			res.writeHead(404);
			res.end();
		}
	});
	await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
	return {
		url: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
		searches,
		close: () => new Promise<void>((r) => server.close(() => r()))
	};
}
