<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { Consumable, ShoppingGroup } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let groups = $state<ShoppingGroup[] | null>(null);
	let error = $state('');
	let actionError = $state('');
	let busy = $state<number | null>(null);
	let clearing = $state(false);

	const anyBought = $derived(
		(groups ?? []).some((g) => g.items.some((i) => i.shopping === 'bought'))
	);

	async function load() {
		error = '';
		try {
			groups = (await api().shoppingList()).groups;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.shopping.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function toggle(item: Consumable, bought: boolean) {
		busy = item.id;
		actionError = '';
		try {
			const updated = await api().setShopping(item.id, bought ? 'bought' : 'needed');
			groups = (groups ?? []).map((g) => ({
				...g,
				items: g.items.map((i) => (i.id === item.id ? updated : i))
			}));
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = null;
		}
	}

	async function clear() {
		clearing = true;
		actionError = '';
		try {
			await api().clearShopping();
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			clearing = false;
		}
	}
</script>

<svelte:head>
	<title>{t.shopping.title} · {t.app.name}</title>
</svelte:head>

<div class="container shopping">
	<div class="page-head">
		<h1>{t.shopping.title}</h1>
		{#if groups?.length}
			<div class="form-actions no-print">
				{#if session.canEdit && anyBought}
					<button type="button" class="btn" onclick={clear} disabled={clearing}>
						{t.shopping.clear}
					</button>
				{/if}
				<button type="button" class="btn" onclick={() => window.print()}>{t.shopping.print}</button>
			</div>
		{/if}
	</div>
	<p class="muted no-print">{t.shopping.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if groups === null}
		<StateMessage kind="loading" />
	{:else if !groups.length}
		<StateMessage kind="empty" title={t.shopping.empty} message={t.shopping.emptyHelp} />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#each groups as g (g.device_id)}
			<section class="card group" aria-labelledby="shop-{g.device_id}" data-testid="shopping-group">
				<h2 id="shop-{g.device_id}">
					<a href={resolve('/device/[id]', { id: String(g.device_id) })}>{g.device_name}</a>
				</h2>
				<ul class="items">
					{#each g.items as item (item.id)}
						<li data-testid="shopping-item" data-state={item.shopping}>
							<label class="check" class:bought={item.shopping === 'bought'}>
								<input
									type="checkbox"
									checked={item.shopping === 'bought'}
									disabled={!session.canEdit || busy === item.id}
									onchange={(e) => toggle(item, e.currentTarget.checked)}
									aria-label={fmt(t.shopping.check, { name: item.name })}
								/>
								<span class="text">
									<span class="name">{item.name}</span>
									{#if item.quantity > 1}
										<span class="muted">{fmt(t.shopping.quantity, { count: item.quantity })}</span>
									{/if}
									{#if item.part_number}
										<span class="mono part">
											{fmt(t.shopping.part, { part: item.part_number })}
										</span>
									{/if}
								</span>
							</label>
							{#if item.shop_url}
								<a
									class="shop no-print"
									href={item.shop_url}
									target="_blank"
									rel="noopener noreferrer external"
									aria-label={fmt(t.consumables.shopLabel, { name: item.name })}
								>
									{t.consumables.shop}
								</a>
							{/if}
						</li>
					{/each}
				</ul>
			</section>
		{/each}
	{/if}
</div>

<style>
	.group {
		margin-top: 16px;
	}

	.group h2 {
		margin: 0 0 6px;
	}

	.group h2 a {
		color: var(--mh-text);
		text-decoration: none;
	}

	.group h2 a:hover {
		text-decoration: underline;
	}

	.items {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.items li {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 2px 0;
	}

	.items li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.check {
		flex: 1;
		min-height: 44px;
	}

	.check input {
		width: 20px;
		height: 20px;
		flex: none;
	}

	.text {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 2px 8px;
	}

	.name {
		font-weight: 600;
	}

	/* Checked off: struck through and dimmed (the checkbox says it too). */
	.bought .name {
		text-decoration: line-through;
		font-weight: 400;
		color: var(--mh-muted);
	}

	.part {
		font-size: 12.5px;
		color: var(--mh-text-2);
	}

	.shop {
		flex: none;
		font-size: 13.5px;
		padding: 8px 4px;
	}

	@media print {
		:global(.sidebar),
		:global(.topbar),
		:global(.plain-head),
		:global(.tabs),
		.no-print {
			display: none !important;
		}

		.shopping {
			max-width: none;
			padding: 0;
		}

		.group {
			break-inside: avoid;
			border: 0;
			box-shadow: none;
			padding: 0;
		}
	}
</style>
