<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { Note } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	// Notes of one document page, or of a device. Bodies are Markdown source
	// and are shown as plain text (Svelte escapes interpolated text; never
	// rendered as HTML).
	let {
		docId,
		pageNo,
		deviceId,
		title = t.viewer.notes,
		empty = t.viewer.noNotes,
		notes,
		canEdit,
		onchange
	}: {
		/** Page notes: the document and page. */
		docId?: number;
		pageNo?: number;
		/** Device notes: the device. */
		deviceId?: number;
		/** The section heading. */
		title?: string;
		/** Shown when there are no notes. */
		empty?: string;
		/** The notes, oldest first. */
		notes: Note[];
		canEdit: boolean;
		/** A note was added (`note`), changed (`note`) or deleted (`removed` id). */
		onchange: (change: { note?: Note; removed?: number }) => void;
	} = $props();

	let draft = $state('');
	let adding = $state(false);
	let busy = $state(false);
	let error = $state('');
	let editing = $state<number | null>(null);
	let editText = $state('');

	$effect(() => {
		// Another page: close the editors.
		void pageNo;
		adding = false;
		editing = null;
		error = '';
	});

	const date = (ms: number) =>
		new Date(ms).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });

	async function run(f: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await f();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function add(e: SubmitEvent) {
		e.preventDefault();
		if (!draft.trim()) {
			error = t.viewer.noteRequired;
			return;
		}
		void run(async () => {
			const note =
				deviceId !== undefined
					? await api().createDeviceNote(deviceId, draft)
					: await api().createNote(docId!, pageNo!, draft);
			onchange({ note });
			draft = '';
			adding = false;
		});
	}

	function save(e: SubmitEvent, id: number) {
		e.preventDefault();
		if (!editText.trim()) {
			error = t.viewer.noteRequired;
			return;
		}
		void run(async () => {
			const note = await api().updateNote(id, editText);
			onchange({ note });
			editing = null;
		});
	}

	function remove(id: number) {
		if (!confirm(t.viewer.deleteNoteConfirm)) return;
		void run(async () => {
			await api().deleteNote(id);
			onchange({ removed: id });
		});
	}
</script>

<section class="notes" aria-labelledby="notes-h" data-testid="page-notes">
	<h2 id="notes-h">{title}</h2>
	{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{#if notes.length}
		<ul class="list">
			{#each notes as n (n.id)}
				<li class="note" data-testid="note">
					{#if editing === n.id}
						<form onsubmit={(e) => save(e, n.id)}>
							<label class="visually-hidden" for="note-edit-{n.id}">{t.viewer.noteLabel}</label>
							<textarea id="note-edit-{n.id}" bind:value={editText} rows="4" maxlength="10000"
							></textarea>
							<div class="actions">
								<button type="submit" class="btn btn-primary" disabled={busy}>
									{t.viewer.saveNote}
								</button>
								<button type="button" class="btn" onclick={() => (editing = null)}>
									{t.viewer.cancel}
								</button>
							</div>
						</form>
					{:else}
						<p class="body">{n.body}</p>
						<p class="meta">
							{fmt(t.viewer.noteBy, { author: n.author ?? '—', date: date(n.updated_at) })}
						</p>
						{#if canEdit}
							<div class="actions">
								<button
									type="button"
									class="btn small"
									onclick={() => {
										editing = n.id;
										editText = n.body;
									}}
								>
									{t.viewer.editNote}
								</button>
								<button
									type="button"
									class="btn small"
									disabled={busy}
									onclick={() => remove(n.id)}
								>
									{t.viewer.deleteNote}
								</button>
							</div>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
	{:else}
		<p class="muted">{empty}</p>
	{/if}

	{#if canEdit}
		{#if adding}
			<form class="add" onsubmit={add}>
				<div class="field">
					<label for="note-new">{t.viewer.noteLabel}</label>
					<textarea
						id="note-new"
						bind:value={draft}
						rows="4"
						maxlength="10000"
						aria-describedby="note-help"></textarea>
					<span class="help" id="note-help">{t.viewer.noteHelp}</span>
				</div>
				<div class="actions">
					<button type="submit" class="btn btn-primary" disabled={busy}>{t.viewer.saveNote}</button>
					<button type="button" class="btn" onclick={() => (adding = false)}>
						{t.viewer.cancel}
					</button>
				</div>
			</form>
		{:else}
			<button type="button" class="btn" onclick={() => (adding = true)}>{t.viewer.addNote}</button>
		{/if}
	{/if}
</section>

<style>
	.list {
		list-style: none;
		margin: 0 0 1rem;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.note {
		background: var(--mh-note-bg);
		border: 1px solid var(--mh-note-line);
		border-left: 4px solid var(--mh-honey);
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
	}

	.body {
		white-space: pre-wrap;
		margin: 0 0 0.3rem;
		font-size: 1.05rem;
	}

	.meta {
		margin: 0;
		color: var(--mh-muted);
		font-size: 0.9rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin-top: 0.5rem;
	}

	.small {
		min-height: 2.75rem;
		padding: 0.3rem 0.9rem;
	}

	textarea {
		font: inherit;
		width: 100%;
		padding: 0.55rem 0.8rem;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-surface);
		color: var(--mh-text);
	}
</style>
