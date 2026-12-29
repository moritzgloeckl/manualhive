/* Manual Hive offline export: search over window.MH_INDEX (assets/index.js).
 * Plain script, no modules, no fetch: works from file://. Only textContent
 * is used to show library text, never innerHTML. */
(function () {
	'use strict';
	var data = window.MH_INDEX;
	var form = document.getElementById('search-form');
	var input = document.getElementById('q');
	var status = document.getElementById('search-status');
	var list = document.getElementById('results');
	if (!data || !form || !input || !status || !list) return;

	var MAX_RESULTS = 50;
	var SNIPPET = 180;
	var folded = null; // lazily: folded page texts
	var foldedAi = null; // lazily: folded AI text of the pages

	function fold(s) {
		return s.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase();
	}

	// Folded text plus, per folded character, its offset in the original.
	function foldMap(text) {
		var out = '';
		var map = [];
		for (var i = 0; i < text.length; ) {
			var cp = text.codePointAt(i);
			var ch = String.fromCodePoint(cp);
			var f = fold(ch);
			for (var k = 0; k < f.length; k++) map.push(i);
			out += f;
			i += ch.length;
		}
		map.push(text.length);
		return { s: out, map: map };
	}

	// "E-024" → "E24" (the server's code keys drop separators and leading zeros).
	function codeKey(term) {
		var t = term.toUpperCase().replace(/[\s\-_.]/g, '');
		var m = /^([A-Z]{1,4})0*(\d{1,5})$/.exec(t);
		return m ? m[1] + m[2] : null;
	}

	function count(hay, needle) {
		var n = 0;
		var i = hay.indexOf(needle);
		while (i !== -1 && n < 20) {
			n++;
			i = hay.indexOf(needle, i + needle.length);
		}
		return n;
	}

	function el(tag, cls, text) {
		var e = document.createElement(tag);
		if (cls) e.className = cls;
		if (text !== undefined) e.textContent = text;
		return e;
	}

	function snippet(text, terms) {
		var fm = foldMap(text);
		var ranges = [];
		terms.forEach(function (t) {
			var i = fm.s.indexOf(t);
			while (i !== -1 && ranges.length < 50) {
				ranges.push([i, i + t.length]);
				i = fm.s.indexOf(t, i + t.length);
			}
		});
		ranges.sort(function (a, b) {
			return a[0] - b[0];
		});
		var first = ranges.length ? fm.map[ranges[0][0]] : 0;
		var start = Math.max(0, first - 60);
		var end = Math.min(text.length, start + SNIPPET);
		var p = el('p', 'snippet');
		var pos = start;
		if (start > 0) p.appendChild(document.createTextNode('…'));
		ranges.forEach(function (r) {
			var a = fm.map[r[0]];
			var b = fm.map[r[1]];
			if (a < pos || b > end) return;
			p.appendChild(document.createTextNode(text.slice(pos, a)));
			p.appendChild(el('mark', '', text.slice(a, b)));
			pos = b;
		});
		p.appendChild(document.createTextNode(text.slice(pos, end)));
		if (end < text.length) p.appendChild(document.createTextNode('…'));
		return p;
	}

	function deviceLinks(indexes) {
		var p = el('p', 'devices');
		indexes.forEach(function (i, n) {
			var d = data.devices[i];
			if (!d) return;
			if (n > 0) p.appendChild(document.createTextNode(', '));
			var a = el('a', 'device-link', d.n);
			a.href = d.u;
			p.appendChild(a);
		});
		return p;
	}

	function search(q) {
		while (list.firstChild) list.removeChild(list.firstChild);
		var terms = fold(q)
			.split(/\s+/)
			.filter(function (t) {
				return t.length > 0;
			});
		if (!terms.length) {
			status.textContent = '';
			return;
		}
		var keys = terms.map(codeKey);
		var shown = 0;

		data.devices.forEach(function (d) {
			if (shown >= MAX_RESULTS) return;
			var hay = fold([d.n, d.s, d.l || ''].join(' '));
			if (
				!terms.every(function (t) {
					return hay.indexOf(t) !== -1;
				})
			)
				return;
			var li = el('li', 'result device-result');
			var a = el('a', 'title', d.n);
			a.href = d.u;
			li.appendChild(a);
			li.appendChild(el('p', 'meta', 'Device · ' + d.s + (d.l ? ' · ' + d.l : '')));
			list.appendChild(li);
			shown++;
		});

		if (!folded) {
			folded = data.pages.map(function (p) {
				return fold(p[2]);
			});
			// AI summaries and questions (page[4], may be absent): found
			// too, ranked below the page's own words, and labelled.
			foldedAi = data.pages.map(function (p) {
				return fold(p[4] || '');
			});
		}
		var hits = [];
		for (var i = 0; i < data.pages.length; i++) {
			var page = data.pages[i];
			var text = folded[i];
			var ai = foldedAi[i];
			var codes = ' ' + page[3] + ' ';
			var score = 0;
			var ok = true;
			var viaAi = false;
			for (var k = 0; k < terms.length && ok; k++) {
				var isCode = keys[k] !== null && codes.indexOf(' ' + keys[k] + ' ') !== -1;
				var n = count(text, terms[k]);
				var m = n === 0 ? count(ai, terms[k]) : 0;
				if (!isCode && n === 0 && m === 0) ok = false;
				if (!isCode && n === 0 && m > 0) viaAi = true;
				score += n + m * 0.4 + (isCode ? 10 : 0);
			}
			if (ok) hits.push({ i: i, score: score, ai: viaAi });
		}
		hits.sort(function (a, b) {
			return b.score - a.score || a.i - b.i;
		});
		var total = hits.length;
		hits.slice(0, MAX_RESULTS).forEach(function (h) {
			var page = data.pages[h.i];
			var doc = data.docs[page[0]];
			var li = el('li', 'result');
			var a = el('a', 'title', doc.t + ' — p. ' + page[1]);
			a.href = doc.u + '#page=' + page[1];
			li.appendChild(a);
			if (h.ai) {
				li.appendChild(el('p', 'meta', 'Found in the AI summary of p. ' + page[1]));
				li.appendChild(snippet(page[4], terms));
			} else {
				li.appendChild(snippet(page[2], terms));
			}
			if (doc.d.length) li.appendChild(deviceLinks(doc.d));
			list.appendChild(li);
		});
		status.textContent =
			total === 0
				? shown === 0
					? 'No results.'
					: shown + (shown === 1 ? ' device.' : ' devices.')
				: total +
					(total === 1 ? ' page' : ' pages') +
					(total > MAX_RESULTS ? ' (showing the first ' + MAX_RESULTS + ')' : '') +
					'.';
	}

	var timer = null;
	input.addEventListener('input', function () {
		clearTimeout(timer);
		timer = setTimeout(function () {
			search(input.value);
		}, 150);
	});
	form.addEventListener('submit', function (e) {
		e.preventDefault();
		clearTimeout(timer);
		search(input.value);
	});
	if (input.value) search(input.value);
})();
