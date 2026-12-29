<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { LogEntry, LogKind } from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { formatDay, formatPrice, isoToday, parseAmount } from '#lib/device.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { isDateOrEmpty, orNull } from '#lib/validate.ts';
	import StateMessage from './StateMessage.svelte';
	import TextField from './TextField.svelte';

	let {
		deviceId,
		canEdit,
		currency = null
	}: { deviceId: number; canEdit: boolean; currency?: string | null } = $props();

	let entries = $state<LogEntry[] | null>(null);
	let loadError = $state('');
	let error = $state('');
	let adding = $state(false);
	let busy = $state(false);
	let submitted = $state(false);
	let kind = $state<LogKind>('fault');
	let date = $state('');
	let description = $state('');
	let cost = $state('');
	let who = $state('');
	const headingId = $props.id();

	const errors = $derived({
		date: date.trim() && isDateOrEmpty(date) ? '' : t.devices.dateInvalid,
		description: description.trim() ? '' : t.log.descriptionRequired,
		cost: !cost.trim() || parseAmount(cost) !== null ? '' : t.log.costInvalid
	});
	const shown = (k: keyof typeof errors) => (submitted ? errors[k] : '');

	async function load(id: number) {
		loadError = '';
		try {
			entries = await api().deviceLog(id);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.log.error);
		}
	}

	$effect(() => {
		void load(deviceId);
	});

	function open() {
		adding = true;
		submitted = false;
		kind = 'fault';
		date = isoToday();
		description = '';
		cost = '';
		who = '';
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		const first = (['date', 'description', 'cost'] as const).find((k) => errors[k]);
		if (first) {
			document.getElementById(`log-${first}`)?.focus();
			return;
		}
		busy = true;
		error = '';
		try {
			const entry = await api().createLog(deviceId, {
				kind,
				date: date.trim(),
				description: description.trim(),
				cost_cents: cost.trim() ? parseAmount(cost) : null,
				currency: cost.trim() ? currency : null,
				who: orNull(who)
			});
			entries = [entry, ...(entries ?? [])].sort(
				(a, b) => b.date.localeCompare(a.date) || b.id - a.id
			);
			adding = false;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function remove(entry: LogEntry) {
		if (!(await confirmDestructive(t.log.removeConfirm, t.app.delete))) return;
		try {
			await api().deleteLog(entry.id);
			entries = (entries ?? []).filter((x) => x.id !== entry.id);
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		}
	}
</script>

<section class="card" aria-labelledby={headingId} data-testid="device-log">
	<div class="card-head">
		<h2 id={headingId}>{t.log.title}</h2>
		{#if canEdit && !adding && entries}
			<button type="button" class="btn btn-ghost small" onclick={open}>{t.log.add}</button>
		{/if}
	</div>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={() => load(deviceId)} />
	{:else if entries === null}
		<StateMessage kind="loading" />
	{:else}
		{#if adding}
			<form class="add" onsubmit={save} novalidate>
				<fieldset class="kinds">
					<legend>{t.log.kind}</legend>
					{#each [{ v: 'fault' as const, l: t.log.fault }, { v: 'repair' as const, l: t.log.repair }, { v: 'maintenance' as const, l: t.log.maintenance }] as k (k.v)}
						<label class="check">
							<input type="radio" name="log-kind" value={k.v} bind:group={kind} />
							{k.l}
						</label>
					{/each}
				</fieldset>
				<TextField
					id="log-date"
					type="date"
					label={t.log.date}
					bind:value={date}
					error={shown('date')}
				/>
				<TextField
					id="log-description"
					label={t.log.description}
					bind:value={description}
					error={shown('description')}
					maxlength={4000}
				/>
				<div class="pair">
					<TextField
						id="log-cost"
						label={t.log.cost}
						bind:value={cost}
						error={shown('cost')}
						inputmode="decimal"
						autocomplete="off"
					/>
					<TextField id="log-who" label={t.log.who} help={t.log.whoHelp} bind:value={who} />
				</div>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary small" disabled={busy}>
						{busy ? t.app.saving : t.log.save}
					</button>
					<button type="button" class="btn small" onclick={() => (adding = false)} disabled={busy}>
						{t.log.cancel}
					</button>
				</div>
			</form>
		{/if}
		{#if entries.length}
			<ol class="entries">
				{#each entries as e (e.id)}
					<li data-testid="log-entry" data-kind={e.kind}>
						<div class="entry-head">
							<span class="tag" class:repair={e.kind !== 'fault'}>
								{e.kind === 'fault'
									? t.log.fault
									: e.kind === 'repair'
										? t.log.repair
										: t.log.maintenance}
							</span>
							<span class="muted">{formatDay(e.date)}</span>
							{#if e.cost_cents !== null}
								<span class="muted">· {formatPrice(e.cost_cents, e.currency)}</span>
							{/if}
							{#if canEdit}
								<button
									type="button"
									class="btn btn-ghost small del"
									onclick={() => remove(e)}
									aria-label={fmt(t.log.remove, { date: formatDay(e.date) })}
								>
									×
								</button>
							{/if}
						</div>
						<p class="desc">{e.description}</p>
						{#if e.who}<p class="muted who">{e.who}</p>{/if}
					</li>
				{/each}
			</ol>
		{:else if !adding}
			<p class="muted">{t.log.empty}</p>
		{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{/if}
</section>

<style>
	.card-head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
	}

	.card-head h2 {
		margin: 0;
	}

	.add {
		margin: 10px 0 14px;
	}

	.kinds {
		display: flex;
		gap: 16px;
		border: 0;
		padding: 0;
		margin: 0 0 8px;
	}

	.kinds legend {
		font-weight: 600;
		font-size: 14px;
		padding: 0;
		float: left;
		margin-right: 8px;
		line-height: var(--mh-tap);
	}

	.pair {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 10rem), 1fr));
		column-gap: 12px;
	}

	.entries {
		list-style: none;
		margin: 8px 0 0;
		padding: 0;
	}

	.entries li {
		padding: 8px 0;
	}

	.entries li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.entry-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px;
		font-size: 13px;
	}

	.tag {
		padding: 1px 7px;
		border-radius: var(--mh-radius-chip);
		border: 1px solid var(--mh-danger);
		color: var(--mh-danger);
		font-weight: 600;
		font-size: 12px;
	}

	.tag.repair {
		border-color: var(--mh-ok);
		color: var(--mh-ok);
	}

	.del {
		margin-left: auto;
	}

	.desc {
		margin: 4px 0 0;
		overflow-wrap: anywhere;
	}

	.who {
		margin: 2px 0 0;
		font-size: 13px;
	}

	.alert {
		margin-top: 10px;
	}
</style>
