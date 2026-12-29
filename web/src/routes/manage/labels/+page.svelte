<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { Device, Label } from '#lib/api/types.ts';
	import LabelTargetPicker from '#lib/components/LabelTargetPicker.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { labelPath, unprintableChars } from '#lib/stickers.ts';

	let labels = $state<Label[] | null>(null);
	let devices = $state<Device[]>([]);
	let error = $state('');
	let actionError = $state('');
	let notice = $state('');
	let busy = $state(false);

	// Inline re-point form of one label.
	let editing = $state<string | null>(null);
	let editDevice = $state('');
	let editTarget = $state('device');
	let editCaption = $state('');
	let editSubmitted = $state(false);

	async function load() {
		error = '';
		try {
			const [l, d] = await Promise.all([api().labels(), api().devices()]);
			labels = l;
			devices = d;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.labels.error);
		}
	}

	onMount(() => {
		void load();
	});

	/** "Dishwasher" or "Dishwasher · Error codes (p. 2)"; null when unassigned. */
	function describe(l: Label): string | null {
		if (l.target === 'device') return l.device_name;
		if (l.target === 'page')
			return fmt(t.labels.pageTarget, {
				device: l.device_name ?? '',
				title: l.pin_title ?? '',
				page: l.page_no ?? ''
			});
		return null;
	}

	async function run(f: () => Promise<void>) {
		busy = true;
		actionError = '';
		notice = '';
		try {
			await f();
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function startEdit(l: Label) {
		editing = l.id;
		editDevice = l.device_id === null ? '' : String(l.device_id);
		editTarget = l.target === 'page' && l.pin_id !== null ? `pin:${l.pin_id}` : 'device';
		editCaption = l.caption ?? '';
		editSubmitted = false;
		await tick();
		document.getElementById('relabel-device')?.focus();
	}

	const editBadChars = $derived(unprintableChars(editCaption));
	const editError = $derived(editSubmitted && !editDevice ? t.picker.deviceRequired : '');

	async function save(e: SubmitEvent, l: Label) {
		e.preventDefault();
		editSubmitted = true;
		if (editError) {
			document.getElementById('relabel-device')?.focus();
			return;
		}
		const target = editTarget.startsWith('pin:')
			? { pin_id: Number(editTarget.slice(4)) }
			: { device_id: Number(editDevice) };
		await run(async () => {
			const updated = await api().updateLabel(l.id, {
				...target,
				caption: editCaption.trim() || null
			});
			editing = null;
			notice = fmt(t.labels.saved, { code: l.id, target: describe(updated) ?? '' });
		});
	}

	function unassign(l: Label) {
		void run(async () => {
			await api().updateLabel(l.id, { caption: l.caption });
			notice = fmt(t.labels.unassignedDone, { code: l.id });
		});
	}

	async function remove(l: Label) {
		const ok = await confirmDestructive(
			fmt(t.labels.deleteConfirm, { code: l.id }),
			t.labels.deleteAction
		);
		if (ok) await run(() => api().deleteLabel(l.id));
	}
</script>

<svelte:head>
	<title>{t.labels.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.labels.title}</h1>
	<p class="muted">{t.labels.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !labels}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if notice}<p class="notice" role="status">{notice}</p>{/if}
		{#if !labels.length}
			<StateMessage kind="empty" message={t.labels.empty} />
		{:else}
			<ul class="labels" data-testid="labels">
				{#each labels as l (l.id)}
					{@const what = describe(l)}
					{@const path = labelPath(l)}
					<li class="card" data-testid="label-row" data-code={l.id}>
						<div class="row">
							<span class="code">{l.id}</span>
							<div class="what">
								<span class="visually-hidden">{t.labels.opens}:</span>
								{#if what && path}
									<a href={resolve('/') + path.slice(1)}>{what}</a>
								{:else}
									<span class="muted">{t.labels.unassigned}</span>
								{/if}
								{#if l.caption}<span class="muted caption">“{l.caption}”</span>{/if}
							</div>
						</div>
						{#if editing === l.id}
							<form class="edit" onsubmit={(e) => save(e, l)} novalidate>
								<h2 class="sub-h">{fmt(t.labels.repointTitle, { code: l.id })}</h2>
								<LabelTargetPicker
									id="relabel"
									{devices}
									bind:deviceId={editDevice}
									bind:target={editTarget}
									error={editError}
								/>
								<TextField
									id="relabel-caption"
									label={t.labels.caption}
									help={t.labels.captionHelp}
									bind:value={editCaption}
									maxlength={80}
									autocomplete="off"
								/>
								{#if editBadChars.length}
									<p class="warning" data-testid="caption-unprintable">
										{fmt(t.labels.unprintable, { chars: editBadChars.join(' ') })}
									</p>
								{/if}
								<div class="form-actions">
									<button type="submit" class="btn btn-primary" disabled={busy}>
										{t.app.save}
									</button>
									<button type="button" class="btn" onclick={() => (editing = null)}>
										{t.app.cancel}
									</button>
								</div>
							</form>
						{:else}
							<div class="actions">
								<button
									type="button"
									class="btn small"
									disabled={busy}
									onclick={() => startEdit(l)}
								>
									{fmt(t.labels.repoint, { code: l.id })}
								</button>
								{#if l.target}
									<button
										type="button"
										class="btn small"
										disabled={busy}
										onclick={() => unassign(l)}
									>
										{fmt(t.labels.unassign, { code: l.id })}
									</button>
								{/if}
								<button type="button" class="btn small" disabled={busy} onclick={() => remove(l)}>
									{fmt(t.labels.remove, { code: l.id })}
								</button>
							</div>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	{/if}
</div>

<style>
	.labels {
		list-style: none;
		margin: 1rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.row {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.5rem 1rem;
	}

	.code {
		font-family: ui-monospace, monospace;
		font-size: 1.5rem;
		font-weight: 650;
		letter-spacing: 0.08em;
	}

	.what {
		display: flex;
		flex-direction: column;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.what a {
		font-weight: 600;
	}

	.caption {
		font-size: 0.9rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin-top: 0.75rem;
	}

	.edit {
		margin-top: 1rem;
	}

	.sub-h {
		font-size: 1.1rem;
	}

	.warning {
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
		margin: 0 0 1rem;
		border: 1px solid var(--mh-honey-line);
		border-left-width: 4px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.small {
		min-height: 2.75rem;
		padding: 0.3rem 0.9rem;
	}
</style>
