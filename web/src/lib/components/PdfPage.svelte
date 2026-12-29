<script lang="ts">
	import type { Annotation, MatchBox, NormRect, WordBox } from '#lib/api/types.ts';
	import { excerpt, pointIn } from '#lib/annotations.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import type { PDFDocumentProxy, RenderTask } from '#lib/pdf.ts';
	import { boxStyle, renderSize, type Box } from '#lib/viewer.ts';

	// One page of a PDF: the server-rendered thumbnail first (fast on phones),
	// then the pdf.js canvas on top, plus highlight boxes positioned from the
	// stored word boxes (normalized, so they fit any zoom and also work on
	// OCR'd scans, which have no text layer).
	let {
		pdf,
		pageNo,
		zoom,
		available,
		thumbUrl,
		highlights,
		figure = null,
		figureLabel = '',
		label,
		scrollKey,
		onscrolled,
		onerror,
		marks = [],
		selectWords = null,
		preview = [],
		onselectwords,
		placing = false,
		pending = null,
		onplace
	}: {
		pdf: PDFDocumentProxy | null;
		pageNo: number;
		zoom: number;
		/** Width available for the page at zoom 1 (CSS px). */
		available: number;
		thumbUrl: string;
		highlights: MatchBox[];
		/** A figure to highlight (the picture a search hit was found in). */
		figure?: Box | null;
		/** Said after the page's name while a figure is highlighted. */
		figureLabel?: string;
		/** Accessible name of the page image. */
		label: string;
		/** When this changes and there are highlights, the first one is scrolled into view. */
		scrollKey: string;
		/** Called once the first highlight for `scrollKey` is in view. */
		onscrolled?: (key: string) => void;
		onerror?: (e: unknown) => void;
		/** Highlights and sticky notes of this page. */
		marks?: Annotation[];
		/** Highlight mode: the page's words, laid over it for selecting. */
		selectWords?: WordBox[] | null;
		/** The boxes of the words chosen for a new highlight. */
		preview?: NormRect[];
		/** The words chosen on the page (`[from, to)`), or null. */
		onselectwords?: (range: [number, number] | null) => void;
		/** Sticky-note mode: a click on the page places the note. */
		placing?: boolean;
		/** Where the new sticky note goes. */
		pending?: { x: number; y: number } | null;
		onplace?: (p: { x: number; y: number }) => void;
	} = $props();

	let openNote = $state<number | null>(null);
	let wordLayer = $state<HTMLElement | null>(null);

	$effect(() => {
		// Another page: close an open note.
		void pageNo;
		openNote = null;
	});

	// Highlight mode: the browser's own text selection over the word layer
	// (mouse drag, long press on touch screens) chooses the words.
	$effect(() => {
		const layer = wordLayer;
		if (!layer || !onselectwords) return;
		const report = onselectwords;
		const onChange = () => {
			const sel = document.getSelection();
			if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return;
			const range = sel.getRangeAt(0);
			if (!layer.contains(range.commonAncestorContainer)) return;
			let from = -1;
			let to = -1;
			for (const span of layer.querySelectorAll<HTMLElement>('[data-i]')) {
				if (!range.intersectsNode(span)) continue;
				const i = Number(span.dataset.i);
				if (from < 0 || i < from) from = i;
				if (i + 1 > to) to = i + 1;
			}
			report(from < 0 ? null : [from, to]);
		};
		document.addEventListener('selectionchange', onChange);
		return () => document.removeEventListener('selectionchange', onChange);
	});

	function place(e: MouseEvent) {
		// A keyboard "click" has no position: the note stays where it is.
		if (e.detail === 0 || !pageEl) return;
		const p = pointIn(pageEl.getBoundingClientRect(), e.clientX, e.clientY);
		if (p) onplace?.(p);
	}

	/** A word of the selection layer, its text sized to its box. */
	const wordStyle = (w: WordBox) =>
		`${boxStyle(w, 0)};font-size:${Math.max(4, w.h * size.cssHeight * 0.85).toFixed(1)}px`;

	/** A 44 px marker at `(x, y)` that never sticks out of the page. */
	const markStyle = (x: number, y: number) =>
		`left:calc(${(x * 100).toFixed(3)}% - ${(x * 44).toFixed(1)}px);` +
		`top:calc(${(y * 100).toFixed(3)}% - ${(y * 44).toFixed(1)}px)`;
	/** Its bubble, shifted so it stays over the page too. */
	const bubbleStyle = (x: number) => `left:calc(${(-x).toFixed(3)} * min(16rem, 70vw) + 22px)`;

	let canvas = $state<HTMLCanvasElement | null>(null);
	let ratio = $state(Math.SQRT2);
	let rendered = $state(false);
	let thumbFailed = $state(false);
	let pageEl = $state<HTMLElement | null>(null);
	let scrolledFor = '';

	const size = $derived(
		renderSize(
			available,
			zoom,
			1,
			ratio,
			typeof window === 'undefined' ? 1 : window.devicePixelRatio
		)
	);

	$effect(() => {
		// A new page: show its thumbnail until the canvas is drawn.
		void pageNo;
		rendered = false;
		thumbFailed = false;
	});

	$effect(() => {
		const doc = pdf;
		const n = pageNo;
		const el = canvas;
		const { pixelWidth, pixelHeight } = size;
		if (!doc || !el || available <= 0) return;
		let cancelled = false;
		let task: RenderTask | null = null;
		const draw = async () => {
			try {
				const page = await doc.getPage(n);
				if (cancelled) return;
				const base = page.getViewport({ scale: 1 });
				const r = base.height / base.width;
				if (Math.abs(r - ratio) > 0.001) {
					ratio = r; // re-runs this effect with the right height
					return;
				}
				const viewport = page.getViewport({ scale: pixelWidth / base.width });
				const off = document.createElement('canvas');
				off.width = pixelWidth;
				off.height = pixelHeight;
				const ctx = off.getContext('2d');
				if (!ctx) return;
				task = page.render({ canvasContext: ctx, canvas: off, viewport });
				await task.promise;
				if (cancelled) return;
				// Swap in the finished drawing at once (no blank frame while zooming).
				el.width = pixelWidth;
				el.height = pixelHeight;
				el.getContext('2d')?.drawImage(off, 0, 0);
				rendered = true;
			} catch (e) {
				if (!cancelled && !(e instanceof Error && e.name === 'RenderingCancelledException')) {
					onerror?.(e);
				}
			}
		};
		const timer = setTimeout(() => void draw(), 30);
		return () => {
			cancelled = true;
			clearTimeout(timer);
			task?.cancel();
		};
	});

	$effect(() => {
		const key = scrollKey;
		const el =
			(highlights.length || figure) && rendered ? pageEl?.querySelector('.hl, .fig') : null;
		if (!el || !key || key === scrolledFor) return;
		scrolledFor = key;
		// Vertically only: at fit-width the whole line is already in view, and
		// a zoomed-in page keeps its horizontal position unless the match is
		// out of sight.
		el.scrollIntoView({ block: 'center', inline: 'nearest' });
		onscrolled?.(key);
	});
</script>

<div
	bind:this={pageEl}
	class="page"
	data-testid="pdf-page"
	data-page={pageNo}
	data-rendered={rendered}
	style:width="{size.cssWidth}px"
	style:height="{size.cssHeight}px"
>
	<div
		class="layer"
		role="img"
		aria-label={figure && figureLabel ? `${label}. ${figureLabel}` : label}
	>
		{#if !thumbFailed && !rendered}
			<img
				class="layer"
				src={thumbUrl}
				alt=""
				onerror={() => (thumbFailed = true)}
				onload={(e) => {
					const img = e.currentTarget as HTMLImageElement;
					if (!pdf && img.naturalWidth > 0) ratio = img.naturalHeight / img.naturalWidth;
				}}
			/>
		{/if}
		<canvas class="layer" bind:this={canvas} aria-hidden="true" class:hidden={!rendered}></canvas>
		{#if figure}
			<div class="fig" style={boxStyle(figure, 0.006)} data-testid="figure-highlight"></div>
		{/if}
		{#each marks as m (m.id)}
			{#if m.kind === 'highlight'}
				{#each m.rects as r, i (i)}
					<div
						class="ann"
						class:approx={m.approximate}
						class:own={m.private}
						style={boxStyle(r, 0.002)}
						data-testid="annotation-highlight"
						data-id={m.id}
					></div>
				{/each}
			{/if}
		{/each}
		{#each preview as r, i (i)}
			<div class="ann pending" style={boxStyle(r, 0.002)} data-testid="selection-preview"></div>
		{/each}
		{#each highlights as m, i (i)}
			<div
				class="hl"
				class:code={m.kind === 'code'}
				style={boxStyle(m)}
				data-testid="highlight"
				data-word={m.t}
			></div>
		{/each}
	</div>

	{#if selectWords}
		<!-- The page's words as invisible text, for the browser's own
		     selection (screen readers use the page text field instead). -->
		<div
			class="words"
			bind:this={wordLayer}
			aria-hidden="true"
			data-testid="word-layer"
			style:font-size="{Math.max(6, size.cssHeight * 0.016)}px"
		>
			{#each selectWords as w, i (i)}
				<span data-i={i} style={wordStyle(w)}>{w.t}</span>
			{/each}
		</div>
	{/if}

	{#if placing}
		<button
			type="button"
			class="placer"
			aria-label={t.annotations.placeHere}
			data-testid="note-placer"
			onclick={place}
		></button>
	{/if}

	{#each marks as m (m.id)}
		{#if m.kind === 'note' && m.x !== null && m.y !== null}
			{@const text = excerpt(m.body, 80)}
			{@const author = m.author ?? t.annotations.unknownAuthor}
			<div class="sticky-wrap" style={markStyle(m.x, m.y)}>
				<button
					type="button"
					class="sticky"
					class:approx={m.approximate}
					class:own={m.private}
					aria-expanded={openNote === m.id}
					aria-label={fmt(
						m.approximate ? t.annotations.stickyLabelApprox : t.annotations.stickyLabel,
						{ author, text }
					)}
					data-testid="sticky-note"
					data-id={m.id}
					onclick={() => (openNote = openNote === m.id ? null : m.id)}
				>
					<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
						<path d="M4 4h16v11l-5 5H4z" />
						<path d="M15 20v-5h5" />
					</svg>
				</button>
				{#if openNote === m.id}
					<div class="bubble" style={bubbleStyle(m.x)} data-testid="sticky-bubble">
						<p class="bubble-text">{m.body}</p>
						<p class="bubble-meta">
							{author}{#if m.edited_by}
								· {fmt(t.annotations.editedBy, { name: m.edited_by })}{/if}{#if m.private}
								· {t.annotations.onlyYou}{/if}{#if m.approximate}
								· {t.annotations.approximate}{/if}
						</p>
					</div>
				{/if}
			</div>
		{/if}
	{/each}

	{#if pending}
		<div class="sticky-wrap" style={markStyle(pending.x, pending.y)} aria-hidden="true">
			<span class="sticky pendingmark" data-testid="pending-note">
				<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
					<path d="M4 4h16v11l-5 5H4z" />
					<path d="M15 20v-5h5" />
				</svg>
			</span>
		</div>
	{/if}
</div>

<style>
	.page {
		position: relative;
		margin: 0 auto;
		background: var(--mh-paper);
		box-shadow:
			0 1px 3px rgb(0 0 0 / 25%),
			0 6px 20px rgb(0 0 0 / 12%);
		flex: none;
	}

	.layer {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
	}

	.hidden {
		visibility: hidden;
	}

	.hl {
		position: absolute;
		background: rgb(255 196 0 / 45%);
		outline: 2px solid #b26a00;
		border-radius: 2px;
		pointer-events: none;
		mix-blend-mode: multiply;
	}

	.fig {
		position: absolute;
		outline: 3px dashed #0b57d0;
		outline-offset: 2px;
		background: rgb(11 87 208 / 10%);
		border-radius: 4px;
		pointer-events: none;
	}

	.ann {
		position: absolute;
		background: rgb(80 200 120 / 38%);
		border-bottom: 2px solid #1d7a3e;
		border-radius: 2px;
		pointer-events: none;
		mix-blend-mode: multiply;
	}

	.ann.own {
		background: rgb(120 140 255 / 32%);
		border-bottom-color: #3a46b8;
	}

	.ann.approx {
		background: rgb(80 200 120 / 18%);
		border: 2px dashed #1d7a3e;
	}

	.ann.pending {
		background: rgb(11 87 208 / 28%);
		border-bottom: 2px solid #0b57d0;
	}

	.words {
		position: absolute;
		inset: 0;
		user-select: text;
		-webkit-user-select: text;
		touch-action: pan-x pan-y;
		cursor: text;
		z-index: 1;
	}

	.words span {
		position: absolute;
		color: transparent;
		line-height: 1;
		white-space: nowrap;
		overflow: hidden;
	}

	.words span::selection {
		background: rgb(11 87 208 / 30%);
		color: transparent;
	}

	.placer {
		position: absolute;
		inset: 0;
		z-index: 2;
		border: 2px dashed #0b57d0;
		background: rgb(11 87 208 / 4%);
		cursor: crosshair;
		padding: 0;
		margin: 0;
	}

	.sticky-wrap {
		position: absolute;
		z-index: 3;
		width: 0;
		height: 0;
	}

	.sticky {
		position: absolute;
		left: 0;
		top: 0;
		width: 44px;
		height: 44px;
		display: grid;
		place-items: center;
		padding: 0;
		border: 2px solid #8a5a00;
		border-radius: 8px;
		background: #ffd84d;
		color: #4a3000;
		box-shadow: 0 2px 6px rgb(0 0 0 / 30%);
		cursor: pointer;
	}

	.sticky svg {
		width: 24px;
		height: 24px;
		fill: none;
		stroke: currentColor;
		stroke-width: 1.8;
		stroke-linejoin: round;
	}

	.sticky.own {
		background: #c9d0ff;
		border-color: #3a46b8;
		color: #1b2370;
	}

	.sticky.approx {
		border-style: dashed;
	}

	.sticky.pendingmark {
		background: #fff;
		border-color: #0b57d0;
		color: #0b57d0;
		pointer-events: none;
	}

	.bubble {
		position: absolute;
		top: 48px;
		width: min(16rem, 70vw);
		padding: 0.6rem 0.8rem;
		background: var(--mh-surface);
		color: var(--mh-text);
		border: 1px solid var(--mh-line);
		border-radius: 8px;
		box-shadow: 0 6px 20px rgb(0 0 0 / 25%);
	}

	.bubble-text {
		margin: 0 0 0.3rem;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}

	.bubble-meta {
		margin: 0;
		font-size: 0.85rem;
		color: var(--mh-text-2);
	}

	.hl.code {
		background: rgb(255 140 0 / 40%);
		outline-color: #8a3b00;
	}

	@media (forced-colors: active) {
		.hl,
		.fig {
			outline: 3px solid Highlight;
		}
		.ann {
			outline: 2px solid Mark;
		}
	}
</style>
