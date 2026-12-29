<script lang="ts">
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { Consumable } from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { formatDay, nextDue } from '#lib/device.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { isDateOrEmpty, isWebUrl, orNull } from '#lib/validate.ts';
	import StateMessage from './StateMessage.svelte';
	import TextField from './TextField.svelte';

	let { deviceId, canEdit }: { deviceId: number; canEdit: boolean } = $props();

	let items = $state<Consumable[] | null>(null);
	let loadError = $state('');
	let error = $state('');
	let adding = $state(false);
	let busy = $state(false);
	let toggling = $state<number | null>(null);
	let submitted = $state(false);
	let name = $state('');
	let part = $state('');
	let quantity = $state('1');
	let url = $state('');
	let last = $state('');
	let interval = $state('');
	const headingId = $props.id();

	const wholeNumber = (v: string, max: number) => {
		const n = Number(v.trim());
		return /^\d+$/.test(v.trim()) && n >= 1 && n <= max;
	};
	const errors = $derived({
		name: name.trim() ? '' : t.consumables.nameRequired,
		quantity: wholeNumber(quantity, 9999) ? '' : t.consumables.intervalInvalid,
		url: !url.trim() || isWebUrl(url) ? '' : t.consumables.shopUrlInvalid,
		last: isDateOrEmpty(last) ? '' : t.devices.dateInvalid,
		interval: !interval.trim() || wholeNumber(interval, 36500) ? '' : t.consumables.intervalInvalid
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');

	async function load(id: number) {
		loadError = '';
		try {
			items = await api().consumables(id);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.consumables.error);
		}
	}

	$effect(() => {
		void load(deviceId);
	});

	function open() {
		adding = true;
		submitted = false;
		name = part = url = last = interval = '';
		quantity = '1';
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		const first = (['name', 'quantity', 'url', 'last', 'interval'] as const).find((k) => errors[k]);
		if (first) {
			document.getElementById(`cons-${first}`)?.focus();
			return;
		}
		busy = true;
		error = '';
		try {
			const c = await api().createConsumable(deviceId, {
				name: name.trim(),
				part_number: orNull(part),
				quantity: Number(quantity.trim()),
				shop_url: orNull(url),
				last_replaced: orNull(last),
				interval_days: interval.trim() ? Number(interval.trim()) : null
			});
			items = [...(items ?? []), c].sort((a, b) =>
				a.name.localeCompare(b.name, undefined, { sensitivity: 'base' })
			);
			adding = false;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	/** "Need it" on/off: puts the item on the shopping list or takes it off. */
	async function toggleNeed(c: Consumable) {
		toggling = c.id;
		error = '';
		try {
			const updated = await api().setShopping(c.id, c.shopping === 'needed' ? null : 'needed');
			items = (items ?? []).map((x) => (x.id === c.id ? updated : x));
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			toggling = null;
		}
	}

	async function remove(c: Consumable) {
		if (
			!(await confirmDestructive(fmt(t.consumables.removeConfirm, { name: c.name }), t.app.delete))
		)
			return;
		try {
			await api().deleteConsumable(c.id);
			items = (items ?? []).filter((x) => x.id !== c.id);
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		}
	}
</script>

<section class="card" aria-labelledby={headingId} data-testid="consumables">
	<div class="card-head">
		<h2 id={headingId}>{t.consumables.title}</h2>
		<a href={resolve('/shopping')}>{t.consumables.shoppingList}</a>
	</div>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={() => load(deviceId)} />
	{:else if items === null}
		<StateMessage kind="loading" />
	{:else}
		{#if items.length}
			<ul class="items">
				{#each items as c (c.id)}
					{@const due = nextDue(c.last_replaced, c.interval_days)}
					<li data-testid="consumable" data-shopping={c.shopping ?? 'none'}>
						<div class="item-main">
							<span class="item-name">{c.name}</span>
							{#if c.quantity > 1}<span class="muted">× {c.quantity}</span>{/if}
							{#if c.part_number}<span class="mono part">{c.part_number}</span>{/if}
						</div>
						{#if c.last_replaced || due}
							<p class="muted meta">
								{#if c.last_replaced}
									{fmt(t.consumables.replaced, { date: formatDay(c.last_replaced) })}
								{/if}
								{#if due}
									<span class:overdue={due.days < 0}>
										· {fmt(due.days < 0 ? t.consumables.overdue : t.consumables.due, {
											date: formatDay(due.day)
										})}
									</span>
								{/if}
							</p>
						{/if}
						<div class="item-tools">
							{#if canEdit}
								<button
									type="button"
									class="btn small need"
									aria-pressed={c.shopping === 'needed'}
									disabled={toggling === c.id}
									onclick={() => toggleNeed(c)}
								>
									{t.consumables.need}<span class="visually-hidden">
										{fmt(t.consumables.needHidden, { name: c.name })}
									</span>
								</button>
							{:else if c.shopping === 'needed'}
								<span class="badge">{t.consumables.onList}</span>
							{/if}
							{#if c.shop_url}
								<a
									class="btn btn-ghost small"
									href={c.shop_url}
									target="_blank"
									rel="noopener noreferrer external"
									aria-label={fmt(t.consumables.shopLabel, { name: c.name })}
								>
									{t.consumables.shop}
								</a>
							{/if}
							{#if canEdit}
								<button
									type="button"
									class="btn btn-ghost small"
									onclick={() => remove(c)}
									aria-label={fmt(t.consumables.remove, { name: c.name })}
								>
									×
								</button>
							{/if}
						</div>
					</li>
				{/each}
			</ul>
		{:else if !adding}
			<p class="muted">{canEdit ? t.consumables.emptyEditor : t.consumables.empty}</p>
		{/if}
		{#if adding}
			<form class="add" onsubmit={save} novalidate>
				<TextField
					id="cons-name"
					label={t.consumables.name}
					bind:value={name}
					error={shown('name')}
					maxlength={200}
				/>
				<div class="pair">
					<TextField
						id="cons-part"
						label={t.consumables.partNumber}
						bind:value={part}
						spellcheck="false"
						autocomplete="off"
						maxlength={100}
					/>
					<TextField
						id="cons-quantity"
						label={t.consumables.quantity}
						bind:value={quantity}
						error={shown('quantity')}
						inputmode="numeric"
					/>
					<TextField
						id="cons-last"
						type="date"
						label={t.consumables.lastReplaced}
						bind:value={last}
						error={shown('last')}
					/>
					<TextField
						id="cons-interval"
						label={t.consumables.interval}
						bind:value={interval}
						error={shown('interval')}
						inputmode="numeric"
					/>
				</div>
				<TextField
					id="cons-url"
					type="url"
					label={t.consumables.shopUrl}
					bind:value={url}
					error={shown('url')}
					autocomplete="off"
				/>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary small" disabled={busy}>
						{busy ? t.app.saving : t.consumables.save}
					</button>
					<button type="button" class="btn small" onclick={() => (adding = false)} disabled={busy}>
						{t.consumables.cancel}
					</button>
				</div>
			</form>
		{:else if canEdit}
			<button type="button" class="btn small add-btn" onclick={open}>{t.consumables.add}</button>
		{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{/if}
</section>

<style>
	.card-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		flex-wrap: wrap;
		gap: 8px;
	}

	.card-head h2 {
		margin: 0;
	}

	.card-head a {
		font-size: 13.5px;
	}

	.items {
		list-style: none;
		margin: 8px 0 0;
		padding: 0;
	}

	.items li {
		padding: 8px 0;
	}

	.items li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.item-main {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 6px;
	}

	.item-name {
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.part {
		font-size: 12.5px;
		color: var(--mh-text-2);
	}

	.meta {
		margin: 2px 0 0;
		font-size: 13px;
	}

	.overdue {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.item-tools {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px;
		margin-top: 6px;
	}

	/* Pressed: honey-soft fill + honey-deep outline and bold text (not colour alone). */
	.need[aria-pressed='true'] {
		background: var(--mh-honey-soft);
		border-color: var(--mh-honey-deep);
		outline: 1px solid var(--mh-honey-deep);
		font-weight: 700;
	}

	.need[aria-pressed='true']::before {
		content: '✓ ';
	}

	.pair {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 9rem), 1fr));
		column-gap: 12px;
	}

	.add {
		margin-top: 12px;
	}

	.add-btn {
		margin-top: 10px;
	}

	.alert {
		margin-top: 10px;
	}
</style>
