import { describe, expect, it } from 'vitest';
import { cleanText, docTitle, meaningfulMetaTitle, suggestTitle } from './titles';

const doc = (over: Partial<Parameters<typeof docTitle>[0]> = {}) => ({
	title: null,
	original_filename: '9001322947_A.pdf',
	doc_type: 'manual',
	pdf_metadata: null,
	...over
});

describe('docTitle', () => {
	it('prefers the title, then device and type, then metadata, then the file name', () => {
		expect(docTitle(doc({ title: ' Washer manual ' }), 'Washer')).toBe('Washer manual');
		expect(docTitle(doc(), 'Washing machine')).toBe('Washing machine – Manual');
		expect(docTitle(doc({ doc_type: 'other' }), 'Washer')).toBe('Washer – Document');
		expect(docTitle(doc({ pdf_metadata: { Title: 'Gebrauchsanleitung WM14' } }))).toBe(
			'Gebrauchsanleitung WM14'
		);
		expect(docTitle(doc({ pdf_metadata: { Title: 'untitled' } }))).toBe('9001322947_A');
	});

	it('treats placeholder metadata titles as junk', () => {
		for (const junk of [
			'',
			'Untitled',
			'Microsoft Word - BA.doc',
			'Dokument1',
			'manual.pdf',
			'123'
		]) {
			expect(meaningfulMetaTitle(junk, 'x.pdf'), junk).toBeNull();
		}
		expect(meaningfulMetaTitle('KM5260_manual', 'KM5260_manual.pdf')).toBeNull();
		expect(meaningfulMetaTitle(42, 'x.pdf')).toBeNull();
	});
});

describe('suggestTitle', () => {
	it('uses the server suggestion, else brand, model and type, never the file name', () => {
		expect(suggestTitle({ suggested: 'Yamaha XJ6N Bedienungsanleitung', filename: 'a.pdf' })).toBe(
			'Yamaha XJ6N Bedienungsanleitung'
		);
		expect(
			suggestTitle({ brand: 'Bosch', model: 'SMV4', docType: 'manual', filename: 'a.pdf' })
		).toBe('Bosch SMV4 Manual');
		expect(suggestTitle({ deviceName: 'Dishwasher', filename: 'a.pdf' })).toBe('Dishwasher manual');
		expect(suggestTitle({ suggested: 'scan 1', filename: 'scan_1.pdf' })).toBe('');
	});
});

describe('cleanText', () => {
	it('drops control characters and soft hyphens but keeps newlines', () => {
		expect(cleanText('Kupplungshe\u0002bel Brems­flüssigkeit\na\tb\u0007')).toBe(
			'Kupplungshebel Bremsflüssigkeit\na\tb'
		);
	});

	it('turns symbol-font bullets into bullets and drops other private-use characters', () => {
		expect(cleanText('\uF06C Es \uF0B7 a \uF0A7 b \uF0D8 c \uF0FC d')).toBe('• Es • a • b • c • d');
		expect(cleanText('x\uE000y\uF8FFz\u{F0000}\u{10FFFD}!')).toBe('xyz!');
		expect(cleanText('\uD7FB\uFB01')).toBe('\uD7FB\uFB01');
	});
});
