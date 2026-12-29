<script lang="ts">
	import { badgeKind } from '#lib/badge.ts';
	import { monogram } from '#lib/home.ts';

	/**
	 * The one badge: a soft honey hexagon for devices, essentials and
	 * people. Shows a photo (cropped to the hexagon), else an emoji, else a
	 * two-letter monogram. Decorative (the name is next to it).
	 */
	let {
		name,
		size = 38,
		emoji = null,
		photo = null
	}: { name: string; size?: number; emoji?: string | null; photo?: string | null } = $props();
	const height = $derived(Math.round(size * 1.1));
	let failed = $state<string | null>(null);
	const kind = $derived(badgeKind({ photo: photo && photo !== failed ? photo : null, emoji }));
</script>

<span
	class="hexbadge"
	data-kind={kind}
	style:width="{size}px"
	style:height="{height}px"
	aria-hidden="true"
>
	<svg width={size} {height} viewBox="0 0 40 44" focusable="false">
		<path d="M20 1.5 38.5 12v20L20 42.5 1.5 32V12z" />
	</svg>
	{#if kind === 'photo'}
		<img src={photo} alt="" loading="lazy" onerror={() => (failed = photo)} />
	{:else if kind === 'emoji'}
		<span class="emoji" style:font-size="{Math.max(12, Math.round(size * 0.5))}px">{emoji}</span>
	{:else}
		<span class="mono" style:font-size="{Math.max(11, Math.round(size * 0.34))}px">
			{monogram(name)}
		</span>
	{/if}
</span>

<style>
	.hexbadge {
		position: relative;
		display: inline-grid;
		place-items: center;
		flex: none;
	}

	svg {
		position: absolute;
		inset: 0;
	}

	path {
		fill: var(--mh-honey-soft);
		stroke: var(--mh-honey-line);
		stroke-width: 1.5;
	}

	img {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
		object-fit: cover;
		/* The hexagon of the SVG path, in percent of the box. */
		clip-path: polygon(50% 3.4%, 96.25% 27.3%, 96.25% 72.7%, 50% 96.6%, 3.75% 72.7%, 3.75% 27.3%);
	}

	.emoji {
		position: relative;
		line-height: 1;
	}

	.mono {
		position: relative;
		font-family: var(--mh-font);
		font-weight: 700;
		color: var(--mh-honey-deep);
		line-height: 1;
	}
</style>
