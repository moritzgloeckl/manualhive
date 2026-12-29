<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { Accepted, Brand, Device, InboxItem, Location } from '#lib/api/types.ts';
	import InboxCard from '#lib/components/InboxCard.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';

	const PAGE = 20;

	let items = $state<InboxItem[] | null>(null);
	let total = $state(0);
	let nextBefore = $state<number | null>(null);
	let devices = $state<Device[]>([]);
	let locations = $state<Location[]>([]);
	let brands = $state<Brand[]>([]);
	let error = $state('');
	let moreBusy = $state(false);
	let moreError = $state('');
	let done = $state<{ doc: string; device: Device; created: boolean } | null>(null);
	let deletedName = $state('');
	let noticeEl = $state<HTMLElement>();

	async function load() {
		error = '';
		items = null;
		const a = api();
		try {
			const [page, devs, locs, brs] = await Promise.all([
				a.inbox({ limit: PAGE }),
				a.devices(),
				a.locations(),
				a.brands()
			]);
			items = page.items;
			total = page.total;
			nextBefore = page.next_before;
			devices = devs;
			locations = locs;
			brands = brs;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.inbox.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function more() {
		if (nextBefore === null || !items) return;
		moreBusy = true;
		moreError = '';
		try {
			const page = await api().inbox({ limit: PAGE, before: nextBefore });
			const known = new Set(items.map((i) => i.id));
			items = [...items, ...page.items.filter((i) => !known.has(i.id))];
			total = page.total;
			nextBefore = page.next_before;
		} catch (e) {
			if (!handleUnauthorized(e)) moreError = errorMessage(e, t.inbox.error);
		} finally {
			moreBusy = false;
		}
	}

	async function removed() {
		total = Math.max(0, total - 1);
		await tick();
		noticeEl?.focus();
	}

	function accepted(item: InboxItem, result: Accepted) {
		items = (items ?? []).filter((i) => i.id !== item.id);
		deletedName = '';
		done = {
			doc: titleOf(result.document, result.device.name),
			device: result.device,
			created: result.device_created
		};
		if (result.device_created) devices = [...devices, result.device];
		void removed();
	}

	function deleted(item: InboxItem) {
		items = (items ?? []).filter((i) => i.id !== item.id);
		done = null;
		deletedName = titleOf(item);
		void removed();
	}
</script>

<svelte:head>
	<title>{t.inbox.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<div class="page-head">
		<h1>{t.inbox.title}</h1>
		{#if items && total}
			<span class="badge" data-testid="inbox-total">
				{plural(total, t.inbox.countOne, t.inbox.count)}
			</span>
		{/if}
	</div>
	<p class="muted">{t.inbox.intro}</p>

	<div tabindex="-1" bind:this={noticeEl} class="notice-slot">
		{#if done}
			<p class="notice" role="status" data-testid="inbox-done">
				{fmt(t.inbox.added, { doc: done.doc })}
				<a href={resolve('/device/[id]', { id: String(done.device.id) })}>{done.device.name}</a>
				{#if done.created}<span class="muted">{t.inbox.created}</span>{/if}
			</p>
		{:else if deletedName}
			<p class="notice" role="status">{fmt(t.inbox.deleted, { name: deletedName })}</p>
		{/if}
	</div>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !items}
		<StateMessage kind="loading" />
	{:else if !items.length}
		<StateMessage kind="empty" title={t.inbox.empty} message={t.inbox.emptyHint} />
		<a class="btn btn-primary" href={resolve('/import')}>{t.inbox.importMore}</a>
	{:else}
		<ul class="items">
			{#each items as item (item.id)}
				<li>
					<InboxCard
						{item}
						{devices}
						{locations}
						{brands}
						onaccepted={accepted}
						ondeleted={deleted}
					/>
				</li>
			{/each}
		</ul>
		{#if moreError}<p class="alert" role="alert">{moreError}</p>{/if}
		{#if nextBefore !== null}
			<p class="more">
				<button type="button" class="btn" onclick={more} disabled={moreBusy}>
					{moreBusy ? t.app.loading : t.app.loadMore}
				</button>
				<span class="muted">{fmt(t.inbox.more, { count: total - items.length })}</span>
			</p>
		{/if}
	{/if}
</div>

<style>
	.notice-slot:focus {
		outline: none;
	}

	.notice-slot :global(.notice) {
		margin-top: 0.5rem;
	}

	.items {
		list-style: none;
		margin: 1rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.more {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
		margin-top: 1rem;
	}
</style>
