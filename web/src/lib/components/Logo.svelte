<script lang="ts">
	/** The bee in a honey hexagon. Decorative: the name is always next to it. */
	let { size = 28 }: { size?: number } = $props();
</script>

<svg
	width={size}
	height={Math.round((size * 40) / 36)}
	viewBox="0 0 36 40"
	aria-hidden="true"
	focusable="false"
>
	<path d="M18 1 35 10.5v19L18 39 1 29.5v-19z" fill="#f0a00f" />
	<ellipse
		cx="12.6"
		cy="15.6"
		rx="4.6"
		ry="3"
		transform="rotate(-30 12.6 15.6)"
		fill="#ffffff"
		fill-opacity="0.85"
	/>
	<ellipse
		cx="23.4"
		cy="15.6"
		rx="4.6"
		ry="3"
		transform="rotate(30 23.4 15.6)"
		fill="#ffffff"
		fill-opacity="0.85"
	/>
	<rect x="14" y="15.5" width="8" height="14" rx="4" fill="#23201a" />
	<path d="M14 21h8M14 25h8" stroke="#f0a00f" stroke-width="1.6" />
	<circle cx="18" cy="12.8" r="2.4" fill="#23201a" />
</svg>
