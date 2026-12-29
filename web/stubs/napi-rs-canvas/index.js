// Manual Hive runs pdf.js in the browser only; pdfjs-dist's Node.js canvas
// (native Skia binaries) is replaced by this stub, see package.json "overrides".
'use strict';
module.exports = {
	createCanvas() {
		throw new Error('pdf.js canvas rendering is not available in Node.js in Manual Hive');
	}
};
