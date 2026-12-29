<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import { groupByLocation, type Group } from '#lib/browse.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';
	import { brandModel, deviceIndex } from '#lib/labels.ts';
	import type { DeviceInfo } from '#lib/labels.ts';

	let groups = $state<Group[] | null>(null);
	let info = $state(new Map<number, DeviceInfo>());
	let error = $state('');

	async function load() {
		error = '';
		groups = null;
		try {
			const a = api();
			const [locations, devices, brands] = await Promise.all([
				a.locations(),
				a.devices(),
				a.brands()
			]);
			info = deviceIndex(devices, brands);
			groups = groupByLocation(locations, devices).filter((g) => g.devices.length);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.devices.error);
		}
	}

	onMount(() => {
		void load();
	});
</script>

<svelte:head>
	<title>{t.devices.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<div class="page-head">
		<h1>{t.devices.title}</h1>
		<a class="btn btn-primary" href={resolve('/manage/devices/new')}>{t.devices.new}</a>
	</div>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !groups}
		<StateMessage kind="loading" />
	{:else if !groups.length}
		<StateMessage kind="empty" title={t.devices.empty} />
	{:else}
		{#each groups as g (g.location?.id ?? 'none')}
			<section class="section" aria-labelledby="loc-{g.location?.id ?? 'none'}">
				<h2 id="loc-{g.location?.id ?? 'none'}">{g.location?.name ?? t.browse.unplaced}</h2>
				<ul class="rows">
					{#each g.devices as d (d.id)}
						{@const bm = brandModel(
							info.get(d.id) ?? { name: d.name, brand: null, model: d.model }
						)}
						<li>
							<a class="row-link" href={resolve('/manage/devices/[id]', { id: String(d.id) })}>
								<span class="row-title">{d.name}</span>
								{#if bm}<span class="row-sub">{bm}</span>{/if}
							</a>
						</li>
					{/each}
				</ul>
			</section>
		{/each}
	{/if}
</div>
