<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type { SynonymGroup } from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { parseTerms } from '#lib/manage.ts';

	let groups = $state<SynonymGroup[] | null>(null);
	let error = $state('');
	let actionError = $state('');
	let busy = $state(false);

	let newTerms = $state('');
	let addSubmitted = $state(false);

	let editing = $state<number | null>(null);
	let editTerms = $state('');
	let editSubmitted = $state(false);

	const addError = $derived(
		addSubmitted && parseTerms(newTerms).length < 2 ? t.synonyms.termsRequired : ''
	);
	const editError = $derived(
		editSubmitted && parseTerms(editTerms).length < 2 ? t.synonyms.termsRequired : ''
	);
	const label = (g: SynonymGroup) => g.terms.join(', ');

	async function load() {
		error = '';
		try {
			groups = await api().synonyms();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.synonyms.error);
		}
	}

	onMount(() => {
		void load();
	});

	async function run(f: () => Promise<void>): Promise<boolean> {
		busy = true;
		actionError = '';
		try {
			await f();
			await load();
			return true;
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
			return false;
		} finally {
			busy = false;
		}
	}

	async function add(e: SubmitEvent) {
		e.preventDefault();
		addSubmitted = true;
		if (addError) {
			document.getElementById('syn-new')?.focus();
			return;
		}
		const ok = await run(() =>
			api()
				.createSynonyms(parseTerms(newTerms))
				.then(() => {})
		);
		if (ok) {
			newTerms = '';
			addSubmitted = false;
		}
	}

	async function startEdit(g: SynonymGroup) {
		editing = g.id;
		editTerms = label(g);
		editSubmitted = false;
		await tick();
		document.getElementById('syn-edit')?.focus();
	}

	async function saveEdit(e: SubmitEvent, g: SynonymGroup) {
		e.preventDefault();
		editSubmitted = true;
		if (editError) {
			document.getElementById('syn-edit')?.focus();
			return;
		}
		const ok = await run(() =>
			api()
				.updateSynonyms(g.id, parseTerms(editTerms))
				.then(() => {})
		);
		if (ok) editing = null;
	}

	async function remove(g: SynonymGroup) {
		const ok = await confirmDestructive(
			fmt(t.synonyms.deleteConfirm, { terms: label(g) }),
			t.synonyms.delete
		);
		if (ok) await run(() => api().deleteSynonyms(g.id));
	}
</script>

<svelte:head>
	<title>{t.synonyms.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.synonyms.title}</h1>
	<p class="muted">{t.synonyms.intro}</p>

	{#if error}
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !groups}
		<StateMessage kind="loading" />
	{:else}
		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		{#if !groups.length}
			<StateMessage kind="empty" message={t.synonyms.empty} />
		{:else}
			<ul class="groups" aria-label={t.synonyms.list} data-testid="synonyms">
				{#each groups as g (g.id)}
					<li>
						{#if editing === g.id}
							<form class="card edit" onsubmit={(e) => saveEdit(e, g)} novalidate>
								<h2 class="sub-h">{t.synonyms.editTitle}</h2>
								<TextField
									id="syn-edit"
									label={t.synonyms.terms}
									help={t.synonyms.termsHelp}
									bind:value={editTerms}
									error={editError}
									autocomplete="off"
								/>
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
								<p class="terms">
									{#each g.terms as term (term)}
										<span class="chip">{term}</span>
									{/each}
									{#if g.builtin}<span class="builtin">{t.synonyms.builtin}</span>{/if}
								</p>
								<div class="tools">
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label={fmt(t.synonyms.editLabel, { terms: label(g) })}
										onclick={() => startEdit(g)}
									>
										{t.synonyms.edit}
									</button>
									<button
										type="button"
										class="btn small danger"
										disabled={busy}
										aria-label={fmt(t.synonyms.deleteLabel, { terms: label(g) })}
										onclick={() => remove(g)}
									>
										{t.synonyms.delete}
									</button>
								</div>
							</div>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}

		<section class="section" aria-labelledby="add-h">
			<h2 id="add-h">{t.synonyms.addTitle}</h2>
			<form class="card" onsubmit={add} novalidate>
				<TextField
					id="syn-new"
					label={t.synonyms.terms}
					help={t.synonyms.termsHelp}
					bind:value={newTerms}
					error={addError}
					autocomplete="off"
				/>
				<button type="submit" class="btn btn-primary" disabled={busy}>{t.synonyms.add}</button>
			</form>
		</section>
	{/if}
</div>

<style>
	.groups {
		list-style: none;
		margin: 1rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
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

	.terms {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px;
		margin: 0;
	}

	.builtin {
		font-size: 12.5px;
		color: var(--mh-faint);
	}

	.tools {
		display: flex;
		gap: 0.4rem;
	}

	.sub-h {
		font-size: 1.1rem;
	}
</style>
