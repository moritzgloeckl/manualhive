<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { api } from '#lib/api/index.ts';
	import SearchPanel from '#lib/components/SearchPanel.svelte';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { libraryStats } from '#lib/home.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { deviceIndex, type DeviceInfo } from '#lib/labels.ts';

	// The search results page (phone "Search" tab, sidebar search).
	let query = $state(page.url.searchParams.get('q') ?? '');
	let devices = $state<Map<number, DeviceInfo>>(new Map());
	let hint = $state('');
	let innerWidth = $state(1024);
	const narrow = $derived(innerWidth < 480);

	onMount(async () => {
		try {
			const a = api();
			const [list, brands, documents] = await Promise.all([a.devices(), a.brands(), a.documents()]);
			devices = deviceIndex(list, brands);
			const stats = libraryStats(documents);
			if (stats.pages)
				hint = fmt(t.home.libraryHint, {
					pages: plural(stats.pages, t.home.pagesOne, t.home.pages),
					documents: plural(stats.documents, t.home.documentsOne, t.home.documents)
				});
		} catch (e) {
			// Results still work without device names.
			handleUnauthorized(e);
		}
	});

	function syncUrl(q: string) {
		const url = new URL(page.url.href);
		if (q) url.searchParams.set('q', q);
		else url.searchParams.delete('q');
		void goto(url, { replace: true, reset: false });
	}
</script>

<svelte:head>
	<title>{t.search.title} · {t.app.name}</title>
</svelte:head>

<svelte:window bind:innerWidth />

<div class="page">
	<h1 class="visually-hidden">{t.search.title}</h1>
	<SearchPanel
		bind:query
		label={t.home.searchLabel}
		labelHidden
		placeholder={narrow ? t.home.searchPlaceholderShort : t.home.searchPlaceholder}
		{hint}
		big
		shortcut
		{devices}
		autofocus
		onquery={syncUrl}
	/>
	{#if !query.trim()}
		<p class="muted intro">{t.search.intro}</p>
	{/if}
</div>

<style>
	.page {
		max-width: 1080px;
		padding: 28px 40px 48px;
	}

	@media (max-width: 899.98px) {
		.page {
			padding: 16px 16px 32px;
		}
	}

	.intro {
		margin-top: 14px;
	}
</style>
