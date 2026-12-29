<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api } from '#lib/api/index.ts';
	import type { Location } from '#lib/api/types.ts';
	import { groupByLocation, type Group } from '#lib/browse.ts';
	import { devicePhoto } from '#lib/badge.ts';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import WarrantyChip from '#lib/components/WarrantyChip.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { subtreeIds } from '#lib/home.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { deviceIndex, type DeviceInfo } from '#lib/labels.ts';

	let all = $state<Group[] | null>(null);
	let locations = $state<Location[]>([]);
	let info = $state<Map<number, DeviceInfo> | null>(null);
	let error = $state('');

	async function load() {
		error = '';
		try {
			const a = api();
			const [locs, devices, brands] = await Promise.all([a.locations(), a.devices(), a.brands()]);
			locations = locs;
			info = deviceIndex(devices, brands);
			all = groupByLocation(locs, devices);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			error = errorMessage(e, t.browse.error);
		}
	}

	onMount(() => {
		void load();
	});

	/** `?location=ID`: only that room and the rooms inside it (sidebar "Rooms"). */
	const roomId = $derived(Number(page.url.searchParams.get('location')) || null);
	const room = $derived(locations.find((l) => l.id === roomId) ?? null);
	const groups = $derived.by(() => {
		if (!all) return null;
		if (!room) return all;
		const ids = subtreeIds(locations, room.id);
		const top = all.find((g) => g.location?.id === room.id)?.depth ?? 0;
		return all
			.filter((g) => g.location !== null && ids.has(g.location.id))
			.map((g) => ({ ...g, depth: g.depth - top }));
	});
	const total = $derived(groups ? groups.reduce((n, g) => n + g.devices.length, 0) : 0);
</script>

<svelte:head>
	<title>{room ? `${room.name} · ` : ''}{t.browse.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.browse.title}</h1>
	{#if room}
		<p class="muted">
			{fmt(t.browse.inRoom, { name: room.name })}
			<a href={resolve('/browse')}>{t.browse.allRooms}</a>
		</p>
	{:else}
		<p class="muted">{t.browse.intro}</p>
	{/if}

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !groups}
		<StateMessage kind="loading" />
	{:else if total === 0}
		<StateMessage kind="empty" title={t.browse.empty} />
	{:else}
		{#each groups as g (g.location?.id ?? 'rest')}
			{#if g.devices.length || g.location}
				<section class="group" style:margin-left="{Math.min(g.depth, 3) * 1}rem">
					<h2>
						{g.location?.name ?? t.browse.unplaced}
						<span class="count">
							{plural(g.devices.length, t.browse.devicesOne, t.browse.devices)}
						</span>
					</h2>
					{#if g.devices.length}
						<ul class="rows">
							{#each g.devices as d (d.id)}
								{@const di = info?.get(d.id)}
								<li>
									<a class="row-link dev" href={resolve('/device/[id]', { id: String(d.id) })}>
										<HexBadge name={d.name} size={32} emoji={d.icon_emoji} photo={devicePhoto(d)} />
										<span>
											<span class="row-title">{d.name}</span>
											{#if di?.brand || di?.model}
												<span class="row-sub">
													{#if di.brand}{di.brand}{/if}
													{#if di.model}<span class="mono">{di.model}</span>{/if}
												</span>
											{/if}
											<WarrantyChip device={d} />
										</span>
									</a>
								</li>
							{/each}
						</ul>
					{/if}
				</section>
			{/if}
		{/each}
	{/if}
</div>

<style>
	.group {
		margin-top: 24px;
	}

	.count {
		font-size: 13px;
		font-weight: 500;
		color: var(--mh-muted);
		margin-left: 6px;
	}

	.dev {
		display: flex;
		align-items: center;
		gap: 12px;
	}

	.mono {
		font-size: 12.5px;
	}

	.dev > span {
		display: flex;
		flex-direction: column;
	}
</style>
