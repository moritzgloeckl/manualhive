import { describe, expect, it } from 'vitest';
import { dataUrl } from './pdf-data';

describe('pdf.js data files', () => {
	it('are served from pdfjs/ under the app root', () => {
		expect(dataUrl('/api/hassio_ingress/t/', 'standardFontDataUrl', 'FoxitSymbol.pfb')).toBe(
			'/api/hassio_ingress/t/pdfjs/standard_fonts/FoxitSymbol.pfb'
		);
		expect(dataUrl('/', 'cMapUrl', 'UniJIS-UCS2-H.bcmap')).toBe('/pdfjs/cmaps/UniJIS-UCS2-H.bcmap');
	});

	it('never ask for files that are not shipped', () => {
		expect(dataUrl('/', 'standardFontDataUrl', 'LiberationSans-Regular.ttf')).toBeUndefined();
		expect(dataUrl('/', 'standardFontDataUrl', '../../api/me')).toBeUndefined();
		expect(dataUrl('/', 'iccUrl', 'x.icc')).toBeUndefined();
	});
});
