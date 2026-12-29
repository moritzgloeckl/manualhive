<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { SpaceView } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { shell } from '#lib/shell.svelte.ts';
	import { isEmpty, moved } from '#lib/spaces.ts';

	let spaces = $state<SpaceView[] | null>(null);
	let error = $state('');
	let actionError = $state('');
	let notice = $state('');
	let busy = $state(false);

	let newName = $state('');
	let addSubmitted = $state(false);
	const addError = $derived(addSubmitted && !newName.trim() ? t.spaces.nameRequired : '');

	let editing = $state<number | null>(null);
	let editName = $state('');
	let editSubmitted = $state(false);
	const editError = $derived(editSubmitted && !editName.trim() ? t.spaces.nameRequired : '');

	async function load() {
		error = '';
		try {
			spaces = await api().spaces();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.spaces.error);
		}
	}

	/** The switcher follows: a second space makes it appear. */
	async function refreshSession() {
		try {
			session.setSpaces((await api().me()).spaces ?? []);
			void shell.refresh();
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	onMount(() => {
		void load();
	});

	async function run(f: () => Promise<void>, ok?: string) {
		busy = true;
		actionError = '';
		notice = '';
		try {
			await f();
			if (ok) notice = ok;
			await load();
			await refreshSession();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			actionError = errorMessage(e);
			await load();
		} finally {
			busy = false;
		}
	}

	async function create(e: SubmitEvent) {
		e.preventDefault();
		addSubmitted = true;
		if (addError) {
			document.getElementById('space-name')?.focus();
			return;
		}
		const name = newName.trim();
		await run(
			async () => {
				await api().createSpace(name);
				newName = '';
				addSubmitted = false;
			},
			fmt(t.spaces.created, { name })
		);
	}

	async function startEdit(s: SpaceView) {
		editing = s.id;
		editName = s.name;
		editSubmitted = false;
		await tick();
		document.getElementById(`space-edit-${s.id}`)?.focus();
	}

	async function saveEdit(e: SubmitEvent, s: SpaceView) {
		e.preventDefault();
		editSubmitted = true;
		if (editError) {
			document.getElementById(`space-edit-${s.id}`)?.focus();
			return;
		}
		await run(async () => {
			await api().renameSpace(s.id, editName.trim());
			editing = null;
		}, t.spaces.renamed);
	}

	async function move(index: number, delta: number) {
		if (!spaces) return;
		const ids = moved(
			spaces.map((s) => s.id),
			index,
			delta
		);
		await run(async () => {
			await api().reorderSpaces(ids);
		}, t.app.saved);
		// Keep the keyboard on the row that moved.
		await tick();
		const id = ids[index + delta];
		if (id !== undefined)
			document.getElementById(`space-${delta < 0 ? 'up' : 'down'}-${id}`)?.focus();
	}

	async function remove(s: SpaceView) {
		const ok = await confirmDestructive(
			fmt(t.spaces.deleteConfirm, { name: s.name }),
			t.spaces.delete
		);
		if (!ok) return;
		// 409 space_not_empty / last_space: the server's message says why.
		await run(() => api().deleteSpace(s.id), t.spaces.deleted);
	}
</script>

<svelte:head>
	<title>{t.spaces.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.spaces.title}</h1>
	<p class="muted">{t.spaces.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !spaces}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert" data-testid="space-error">{actionError}</p>{/if}
		{#if notice}<p class="notice" role="status">{notice}</p>{/if}
		<ul class="rows" data-testid="spaces">
			{#each spaces as s, i (s.id)}
				<li class="space card" data-testid="space">
					<div class="who">
						<span class="row-title">{s.name}</span>
						<span class="row-sub">
							{isEmpty(s.contents)
								? t.spaces.empty
								: fmt(t.spaces.notEmpty, {
										devices: s.contents?.devices ?? 0,
										locations: s.contents?.locations ?? 0,
										documents: s.contents?.documents ?? 0
									})}
							· {fmt(t.spaces.members, { count: s.members ?? 0 })}
						</span>
					</div>
					<div class="controls">
						<button
							type="button"
							class="btn small"
							id="space-up-{s.id}"
							disabled={busy || i === 0}
							aria-label={fmt(t.spaces.upLabel, { name: s.name })}
							onclick={() => move(i, -1)}
						>
							{t.spaces.up}
						</button>
						<button
							type="button"
							class="btn small"
							id="space-down-{s.id}"
							disabled={busy || i === spaces.length - 1}
							aria-label={fmt(t.spaces.downLabel, { name: s.name })}
							onclick={() => move(i, 1)}
						>
							{t.spaces.down}
						</button>
						<button
							type="button"
							class="btn small"
							disabled={busy}
							aria-label={fmt(t.spaces.renameLabel, { name: s.name })}
							onclick={() => startEdit(s)}
						>
							{t.spaces.rename}
						</button>
						{#if spaces.length > 1}
							<button
								type="button"
								class="btn small danger"
								disabled={busy}
								aria-label={fmt(t.spaces.deleteLabel, { name: s.name })}
								onclick={() => remove(s)}
							>
								{t.spaces.delete}
							</button>
						{/if}
					</div>
					{#if editing === s.id}
						<form class="edit" onsubmit={(e) => saveEdit(e, s)} novalidate>
							<TextField
								id="space-edit-{s.id}"
								label={fmt(t.spaces.newName, { name: s.name })}
								bind:value={editName}
								error={editError}
								autocomplete="off"
							/>
							<div class="form-actions">
								<button type="submit" class="btn btn-primary" disabled={busy}>{t.app.save}</button>
								<button type="button" class="btn" onclick={() => (editing = null)}>
									{t.app.cancel}
								</button>
							</div>
						</form>
					{/if}
				</li>
			{/each}
		</ul>

		<section class="section" aria-labelledby="add-space-h">
			<h2 id="add-space-h">{t.spaces.addTitle}</h2>
			<form class="card" onsubmit={create} novalidate data-testid="add-space">
				<TextField
					id="space-name"
					label={t.spaces.name}
					bind:value={newName}
					error={addError}
					autocomplete="off"
				/>
				<button type="submit" class="btn btn-primary" disabled={busy}>{t.spaces.create}</button>
			</form>
		</section>
	{/if}
</div>

<style>
	.space {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.6rem 1rem;
		padding: 0.85rem 1rem;
	}

	.controls {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
	}

	.edit {
		flex-basis: 100%;
		border-top: 1px solid var(--mh-line);
		padding-top: 0.75rem;
	}
</style>
