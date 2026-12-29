// Verifies that build/index.html only references assets with relative paths, so the
// SPA works under a path prefix such as Home Assistant Ingress.
import { existsSync, readdirSync, readFileSync } from 'node:fs';

const html = readFileSync(new URL('../build/index.html', import.meta.url), 'utf8');
const absolute = html.match(/(?:href|src)="\/[^"]*"|import\("\/[^"]*"\)/g);
if (absolute) {
	console.error('build/index.html contains absolute asset paths:', absolute);
	process.exit(1);
}
if (!html.includes('"./_app/')) {
	console.error('build/index.html does not reference ./_app/ assets');
	process.exit(1);
}
console.log('build/index.html uses relative asset paths');

// The service worker and the web app manifest must stay inside a path prefix
// too: relative URLs only.
const build = new URL('../build/', import.meta.url);
/** @type {unknown} */
const raw = JSON.parse(readFileSync(new URL('manifest.webmanifest', build), 'utf8'));
const manifest =
	/** @type {{ start_url: string; scope: string; id: string; icons: { src: string }[]; share_target?: { action: string; method: string; enctype: string } }} */ (
		raw
	);
const urls = [manifest.start_url, manifest.scope, manifest.id, ...manifest.icons.map((i) => i.src)];
// The share target posts files to the server-side `share` route.
const share = manifest.share_target;
if (!share || share.method !== 'POST' || share.enctype !== 'multipart/form-data') {
	console.error('manifest.webmanifest needs a multipart POST share_target:', share);
	process.exit(1);
}
urls.push(share.action);
const notRelative = urls.filter((u) => typeof u !== 'string' || /^(\/|[a-z]+:)/i.test(u));
if (notRelative.length) {
	console.error('manifest.webmanifest has non-relative URLs:', notRelative);
	process.exit(1);
}
if (!existsSync(new URL('sw.js', build))) {
	console.error('build/sw.js is missing (scripts/build-sw.js)');
	process.exit(1);
}
// No Liberation fonts (GPL with font exception) in the build.
const fonts = readdirSync(new URL('pdfjs/standard_fonts/', build));
if (fonts.some((f) => /liberation/i.test(f)) || !fonts.includes('FoxitSymbol.pfb')) {
	console.error('pdfjs/standard_fonts must hold the Foxit fonts and no Liberation fonts:', fonts);
	process.exit(1);
}
const licences = readFileSync(new URL('THIRD_PARTY_LICENSES.txt', build), 'utf8');
const named = [...licences.matchAll(/^(\S+) \S+ \(.+\)$/gm)].map((m) => m[1]);
for (const name of ['svelte', '@sveltejs/kit', 'pdfjs-dist']) {
	if (!named.includes(name)) {
		console.error(`THIRD_PARTY_LICENSES.txt has no entry for ${name}:`, named);
		process.exit(1);
	}
}
console.log('licence texts:', named.join(', '));
console.log('manifest, service worker and pdf.js data files are in place');
