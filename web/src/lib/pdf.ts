// pdf.js (pdfjs-dist) for the viewer, loaded on demand. The worker and the
// image-decoder wasm files are bundled by Vite (`?url`), so their URLs are
// relative to the app and work under a path prefix (Home Assistant Ingress).
// Standard fonts and CMaps are copied to `pdfjs/` at the app root by the
// build (vite.config.ts) and fetched from there, under the same prefix.
// The legacy build is used for older phone browsers.
import { resolve } from '$app/paths';
import { dataUrl } from './pdf-data';
import * as pdfjs from 'pdfjs-dist/legacy/build/pdf.mjs';
import type { PDFDocumentProxy } from 'pdfjs-dist/legacy/build/pdf.mjs';
import workerUrl from 'pdfjs-dist/legacy/build/pdf.worker.min.mjs?url';
import jbig2Url from 'pdfjs-dist/wasm/jbig2.wasm?url';
import openjpegUrl from 'pdfjs-dist/wasm/openjpeg.wasm?url';

export type { PDFDocumentProxy, PDFPageProxy, RenderTask } from 'pdfjs-dist/legacy/build/pdf.mjs';

pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;

/** Bundled binary files pdf.js may ask for (JBIG2 and JPEG 2000 decoders for scans). */
const FILES: Record<string, string> = {
	'jbig2.wasm': jbig2Url,
	'openjpeg.wasm': openjpegUrl
};

/**
 * Serves pdf.js' requests for binary data (`BinaryDataFactory` option): the
 * decoders from the bundled files (Vite's hashed names have no common
 * directory URL), fonts and CMaps from `pdfjs/` under the app root.
 */
class BundledDataFactory {
	async fetch({ kind, filename }: { kind: string; filename: string }): Promise<Uint8Array> {
		const url = kind === 'wasmUrl' ? FILES[filename] : dataUrl(resolve('/'), kind, filename);
		if (!url) throw new Error(`${filename} is not bundled`);
		const res = await fetch(url);
		if (!res.ok) throw new Error(`cannot load ${filename}: HTTP ${res.status}`);
		return new Uint8Array(await res.arrayBuffer());
	}
}

export interface OpenOptions {
	/**
	 * Phones: only fetch the byte ranges the shown pages need
	 * (`disableAutoFetch`, `disableStream`).
	 */
	lowData: boolean;
}

/** Opens `url` (served with byte ranges) as a PDF. */
export function openPdf(
	url: string,
	opts: OpenOptions
): { promise: Promise<PDFDocumentProxy>; destroy(): void } {
	const task = pdfjs.getDocument({
		url,
		withCredentials: true,
		disableAutoFetch: opts.lowData,
		disableStream: opts.lowData,
		rangeChunkSize: 65536 * 2,
		enableXfa: false,
		// Packed CMaps (.bcmap) from pdfjs/cmaps/.
		cMapPacked: true,
		BinaryDataFactory: BundledDataFactory
	});
	return {
		promise: task.promise,
		destroy: () => void task.destroy()
	};
}
