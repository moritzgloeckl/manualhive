<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { Device, Location } from '#lib/api/types.ts';
	import { locationTree } from '#lib/browse.ts';
	import ShareLinks from '#lib/components/ShareLinks.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { locationOptions } from '#lib/manage.ts';
	import { session } from '#lib/session.svelte.ts';

	let locations = $state<Location[] | null>(null);
	let devices = $state<Device[]>([]);
	let error = $state('');
	let actionError = $state('');
	let busy = $state(false);

	// Add form.
	let newName = $state('');
	let newParent = $state('');
	let addSubmitted = $state(false);

	// The location whose share links are open.
	let sharing = $state<number | null>(null);

	// Inline edit of one location.
	let editing = $state<number | null>(null);
	let editName = $state('');
	let editParent = $state('');
	let editSubmitted = $state(false);

	const tree = $derived(locations ? locationTree(locations) : []);
	const addError = $derived(addSubmitted && !newName.trim() ? t.locations.nameRequired : '');
	const editError = $derived(editSubmitted && !editName.trim() ? t.locations.nameRequired : '');

	async function load() {
		error = '';
		try {
			const [locs, devs] = await Promise.all([api().locations(), api().devices()]);
			locations = locs;
			devices = devs;
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.locations.error);
		}
	}

	onMount(() => {
		void load();
	});

	const deviceCount = (id: number) => devices.filter((d) => d.location_id === id).length;

	async function run(f: () => Promise<void>) {
		busy = true;
		actionError = '';
		try {
			await f();
			await load();
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function add(e: SubmitEvent) {
		e.preventDefault();
		addSubmitted = true;
		if (addError) {
			document.getElementById('loc-new-name')?.focus();
			return;
		}
		await run(async () => {
			await api().createLocation({
				name: newName.trim(),
				parent_id: newParent ? Number(newParent) : null,
				sort: 0
			});
			newName = '';
			addSubmitted = false;
		});
	}

	async function startEdit(l: Location) {
		editing = l.id;
		editName = l.name;
		editParent = l.parent_id === null ? '' : String(l.parent_id);
		editSubmitted = false;
		await tick();
		document.getElementById('loc-edit-name')?.focus();
	}

	async function saveEdit(e: SubmitEvent, l: Location) {
		e.preventDefault();
		editSubmitted = true;
		if (editError) {
			document.getElementById('loc-edit-name')?.focus();
			return;
		}
		await run(async () => {
			await api().updateLocation(l.id, {
				name: editName.trim(),
				parent_id: editParent ? Number(editParent) : null,
				sort: l.sort
			});
			editing = null;
		});
	}

	async function remove(l: Location) {
		const ok = await confirmDestructive(
			fmt(t.locations.deleteConfirm, { name: l.name }),
			t.locations.delete
		);
		if (ok) await run(() => api().deleteLocation(l.id));
	}
</script>

<svelte:head>
	<title>{t.locations.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.locations.title}</h1>
	<p class="muted">{t.locations.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !locations}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if !tree.length}
			<StateMessage kind="empty" message={t.locations.empty} />
		{:else}
			<ul class="locs" data-testid="locations">
				{#each tree as { location: l, depth } (l.id)}
					<li style:--depth={depth}>
						{#if editing === l.id}
							<form class="card edit" onsubmit={(e) => saveEdit(e, l)} novalidate>
								<h2 class="sub-h">{fmt(t.locations.editTitle, { name: l.name })}</h2>
								<TextField
									id="loc-edit-name"
									label={t.locations.name}
									bind:value={editName}
									error={editError}
									autocomplete="off"
								/>
								<div class="field">
									<label for="loc-edit-parent">{t.locations.parent}</label>
									<select id="loc-edit-parent" bind:value={editParent}>
										<option value="">{t.locations.topLevel}</option>
										{#each locationOptions(locations, l.id) as o (o.id)}
											<option value={String(o.id)}>{o.label}</option>
										{/each}
									</select>
								</div>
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
							<div class="row">
								<div>
									<span class="row-title">{l.name}</span>
									<span class="row-sub">
										{plural(deviceCount(l.id), t.locations.devicesOne, t.locations.devices)}
									</span>
								</div>
								<div class="tools">
									{#if session.canEdit && !session.lan}
										<button
											type="button"
											class="btn small"
											aria-expanded={sharing === l.id}
											aria-label={fmt(t.locations.shareLabel, { name: l.name })}
											onclick={() => (sharing = sharing === l.id ? null : l.id)}
										>
											{t.locations.share}
										</button>
									{/if}
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label={fmt(t.locations.editLabel, { name: l.name })}
										onclick={() => startEdit(l)}
									>
										{t.locations.rename}
									</button>
									<button
										type="button"
										class="btn small danger"
										disabled={busy}
										aria-label={fmt(t.locations.deleteLabel, { name: l.name })}
										onclick={() => remove(l)}
									>
										{t.locations.delete}
									</button>
								</div>
							</div>
							{#if sharing === l.id}
								<ShareLinks target={{ location: l.id }} intro={t.shareLinks.introLocation} />
							{/if}
						{/if}
					</li>
				{/each}
			</ul>
		{/if}

		<section class="section" aria-labelledby="add-h">
			<h2 id="add-h">{t.locations.addTitle}</h2>
			<form class="card" onsubmit={add} novalidate>
				<TextField
					id="loc-new-name"
					label={t.locations.name}
					bind:value={newName}
					error={addError}
					autocomplete="off"
				/>
				<div class="field">
					<label for="loc-new-parent">{t.locations.parent}</label>
					<select id="loc-new-parent" bind:value={newParent}>
						<option value="">{t.locations.topLevel}</option>
						{#each locationOptions(locations) as o (o.id)}
							<option value={String(o.id)}>{o.label}</option>
						{/each}
					</select>
				</div>
				<button type="submit" class="btn btn-primary" disabled={busy}>{t.locations.add}</button>
			</form>
		</section>
	{/if}
</div>

<style>
	.locs {
		list-style: none;
		margin: 1rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.locs li {
		margin-left: min(calc(var(--depth) * 1.25rem), 3.75rem);
	}

	.row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		padding: 0.6rem 0.6rem 0.6rem 1rem;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
	}

	.tools {
		display: flex;
		gap: 0.4rem;
	}

	.sub-h {
		font-size: 1.1rem;
	}
</style>
