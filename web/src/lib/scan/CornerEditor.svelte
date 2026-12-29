<script lang="ts">
	import { fmt, t } from '#lib/i18n/index.ts';
	import { CORNERS, type Quad } from './geometry';
	import { nudge, setCorner } from './pages';

	/**
	 * Four draggable corner handles over the photo. Corners are normalised
	 * (0..1). Handles are buttons: drag with a pointer, or focus one and use
	 * the arrow keys (Shift for bigger steps).
	 */
	let {
		src,
		aspect,
		quad = $bindable()
	}: {
		src: string;
		aspect: number;
		quad: Quad;
	} = $props();

	let frame = $state<HTMLDivElement>();
	let dragging = $state<number | null>(null);

	const names = $derived([
		t.scan.cornerTopLeft,
		t.scan.cornerTopRight,
		t.scan.cornerBottomRight,
		t.scan.cornerBottomLeft
	]);
	const points = $derived(quad.map((p) => `${p.x * 1000},${p.y * 1000}`).join(' '));

	function pointerPos(e: PointerEvent) {
		const r = frame!.getBoundingClientRect();
		return { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height };
	}

	function down(e: PointerEvent, i: number) {
		if (!frame) return;
		e.preventDefault();
		(e.currentTarget as HTMLElement).focus();
		(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		dragging = i;
	}

	function moveTo(e: PointerEvent, i: number) {
		if (dragging !== i || !frame) return;
		quad = setCorner(quad, i, pointerPos(e));
	}

	function up(e: PointerEvent) {
		const el = e.currentTarget as HTMLElement;
		if (el.hasPointerCapture(e.pointerId)) el.releasePointerCapture(e.pointerId);
		dragging = null;
	}

	function key(e: KeyboardEvent, i: number) {
		const next = nudge(quad, i, e.key, e.shiftKey);
		if (!next) return;
		e.preventDefault();
		quad = next;
	}

	const pct = (v: number) => Math.round(v * 100);
</script>

<div class="editor">
	<p class="muted help" id="corner-help">{t.scan.cornerHelp}</p>
	<div class="pad">
		<div
			class="frame"
			bind:this={frame}
			style:aspect-ratio={String(aspect)}
			style:width="min(100%, {(70 * aspect).toFixed(2)}vh, 640px)"
			data-testid="corner-frame"
		>
			<img {src} alt={t.scan.photoAlt} draggable="false" />
			<svg viewBox="0 0 1000 1000" preserveAspectRatio="none" aria-hidden="true" focusable="false">
				<polygon class="shade" {points} />
			</svg>
			{#each CORNERS as corner, i (corner)}
				<button
					type="button"
					class="handle"
					class:active={dragging === i}
					style:left="{quad[i].x * 100}%"
					style:top="{quad[i].y * 100}%"
					aria-label={fmt(t.scan.cornerLabel, {
						corner: names[i],
						x: pct(quad[i].x),
						y: pct(quad[i].y)
					})}
					aria-describedby="corner-help"
					data-testid="corner-{corner}"
					data-x={quad[i].x.toFixed(4)}
					data-y={quad[i].y.toFixed(4)}
					onpointerdown={(e) => down(e, i)}
					onpointermove={(e) => moveTo(e, i)}
					onpointerup={up}
					onpointercancel={up}
					onkeydown={(e) => key(e, i)}
				>
					<span class="dot" aria-hidden="true"></span>
				</button>
			{/each}
		</div>
	</div>
</div>

<style>
	.editor {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.help {
		margin: 0;
		font-size: 14px;
	}

	/* Room for the handles of corners at the very edge of the photo. */
	.pad {
		padding: 22px;
	}

	.frame {
		position: relative;
		margin: 0 auto;
		touch-action: none;
		user-select: none;
		background: var(--mh-canvas);
		border-radius: var(--mh-radius-sm);
	}

	.frame img {
		display: block;
		width: 100%;
		height: 100%;
		object-fit: fill;
		border-radius: var(--mh-radius-sm);
		pointer-events: none;
	}

	svg {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
		pointer-events: none;
	}

	.shade {
		fill: rgb(240 160 15 / 18%);
		stroke: var(--mh-honey);
		stroke-width: 4;
		vector-effect: non-scaling-stroke;
	}

	.handle {
		position: absolute;
		width: 44px;
		height: 44px;
		margin: -22px 0 0 -22px;
		padding: 0;
		border: 0;
		background: transparent;
		cursor: grab;
		touch-action: none;
		display: grid;
		place-items: center;
	}

	.handle.active {
		cursor: grabbing;
	}

	.dot {
		width: 22px;
		height: 22px;
		border-radius: 50%;
		background: var(--mh-surface);
		border: 3px solid var(--mh-honey-deep);
		box-shadow: 0 1px 3px rgb(0 0 0 / 35%);
	}

	.handle:focus-visible {
		outline: none;
	}

	.handle:focus-visible .dot,
	.handle.active .dot {
		outline: 3px solid var(--mh-text);
		outline-offset: 2px;
		background: var(--mh-honey);
	}
</style>
