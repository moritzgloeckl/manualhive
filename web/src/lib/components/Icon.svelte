<script lang="ts" module>
	/** Line icons (24×24, stroked with currentColor). */
	const PATHS = {
		home: '<path d="M4 10.5 12 4l8 6.5V20H4z"/><path d="M10 20v-5h4v5"/>',
		hex: '<path d="M12 2.8 20 7.4v9.2L12 21.2 4 16.6V7.4z"/>',
		inbox: '<path d="M3.5 13h4.5l1.5 3h5l1.5-3h4.5"/><path d="M5.5 5h13l2 8v6h-17v-6z"/>',
		upload: '<path d="M12 15V4m-5 5 5-5 5 5M4.5 19.5h15"/>',
		sliders:
			'<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>',
		search: '<circle cx="11" cy="11" r="6.5"/><path d="m20 20-4.2-4.2"/>',
		pin: '<path d="M12 16.5V21M7 4h10l-1.5 5 3 3.5h-13l3-3.5z"/>',
		plus: '<path d="M12 5v14M5 12h14"/>',
		chev: '<path d="m9 6 6 6-6 6"/>',
		user: '<circle cx="12" cy="8.5" r="3.5"/><path d="M5 20c1-3.5 3.8-5.5 7-5.5s6 2 7 5.5"/>',
		menu: '<path d="M4 7h16M4 12h16M4 17h16"/>',
		close: '<path d="m6 6 12 12M18 6 6 18"/>',
		camera: '<path d="M4 8h3l2-2.5h6L17 8h3v11H4z"/><circle cx="12" cy="13" r="3.5"/>',
		back: '<path d="m15 6-6 6 6 6"/>',
		up: '<path d="m6 15 6-6 6 6"/>',
		down: '<path d="m6 9 6 6 6-6"/>',
		minus: '<path d="M5 12h14"/>',
		download: '<path d="M12 4v11m-5-5 5 5 5-5M4.5 19.5h15"/>',
		list: '<path d="M9 7h11M9 12h11M9 17h11M4.5 7h.01M4.5 12h.01M4.5 17h.01"/>',
		link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
		play: '<path d="M8 5.5v13l10.5-6.5z"/>',
		external: '<path d="M14 4h6v6M20 4l-9 9"/><path d="M18 14v5H5V6h5"/>',
		page: '<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v4h4M9 12h6M9 16h6"/>',
		speaker:
			'<path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z"/><path d="M15.5 9a4 4 0 0 1 0 6M18 6.5a7.5 7.5 0 0 1 0 11"/>',
		pause: '<path d="M8.5 5.5v13M15.5 5.5v13"/>',
		stop: '<path d="M6.5 6.5h11v11h-11z"/>',
		nfc: '<path d="M7 17.5a8 8 0 0 1 0-11M10 15a4.5 4.5 0 0 1 0-6"/><rect x="13.5" y="4" width="6.5" height="16" rx="1.5"/>',
		cloud:
			'<path d="M7 18.5h10.5a4 4 0 0 0 .5-8A6 6 0 0 0 6.5 9 4.75 4.75 0 0 0 7 18.5z"/><path d="m9.5 13.5 2 2 3.5-3.5"/>'
	} as const;

	export type IconName = keyof typeof PATHS;
</script>

<script lang="ts">
	let { name, size = 20 }: { name: IconName; size?: number } = $props();
</script>

<svg
	class="icon"
	width={size}
	height={size}
	viewBox="0 0 24 24"
	fill="none"
	stroke="currentColor"
	stroke-width="1.8"
	stroke-linecap="round"
	stroke-linejoin="round"
	aria-hidden="true"
	focusable="false"
>
	<!-- Static markup from PATHS above, never user data. -->
	<!-- eslint-disable-next-line svelte/no-at-html-tags -->
	{@html PATHS[name]}
</svg>

<style>
	.icon {
		flex: none;
		display: block;
	}
</style>
