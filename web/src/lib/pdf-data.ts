// Where pdf.js' standard fonts and CMaps are served (copied to `pdfjs/` at
// the app root by the build, see vite.config.ts).

/** Directories (relative to the app root) of pdf.js' data files by kind. */
const DATA_DIRS: Record<string, string> = {
	standardFontDataUrl: 'pdfjs/standard_fonts/',
	cMapUrl: 'pdfjs/cmaps/'
};

/**
 * URL of pdf.js' data file `filename` of `kind` under the app root `root`
 * (a path ending in `/`); `undefined` when it is not shipped (the Liberation
 * fonts, unknown kinds, odd names).
 */
export function dataUrl(root: string, kind: string, filename: string): string | undefined {
	const dir = DATA_DIRS[kind];
	if (!dir || !/^[\w.+-]+$/.test(filename) || /liberation/i.test(filename)) return undefined;
	return `${root}${dir}${filename}`;
}
