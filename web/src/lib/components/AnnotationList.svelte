<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { Annotation } from '#lib/api/types.ts';
	import { hasFormatControl, MAX_NOTE_CHARS } from '#lib/annotations.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';

	// Highlights and sticky notes of one page: the list with edit and
	// delete, and the buttons that start a new one. Texts are plain text
	// (Svelte escapes them; never rendered as HTML).
	let {
		marks,
		canCreate,
		loadError = '',
		onstart,
		onchange
	}: {
		marks: Annotation[];
		canCreate: boolean;
		loadError?: string;
		/** Starts adding a highlight or a sticky note. */
		onstart: (kind: 'highlight' | 'note') => void;
		/** One was changed (`mark`) or deleted (`removed`). */
		onchange: (change: { mark?: Annotation; removed?: number }) => void;
	} = $props();

	let editing = $state<number | null>(null);
	let editText = $state('');
	let editPrivate = $state(false);
	let busy = $state(false);
	let error = $state('');

	const date = (ms: number) =>
		new Date(ms).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });

	function startEdit(m: Annotation) {
		editing = m.id;
		editText = m.body;
		editPrivate = m.private;
		error = '';
	}

	async function save(e: SubmitEvent, m: Annotation) {
		e.preventDefault();
		const text = editText.trim();
		if (m.kind === 'note' && !text) {
			error = t.annotations.noteRequired;
			return;
		}
		if (hasFormatControl(text)) {
			error = t.annotations.hiddenChars;
			return;
		}
		busy = true;
		error = '';
		try {
			const change: { body: string; private?: boolean } = { body: text };
			if (m.mine && editPrivate !== m.private) change.private = editPrivate;
			const mark = await api().updateAnnotation(m.id, change);
			onchange({ mark });
			editing = null;
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function remove(m: Annotation) {
		if (!(await confirmDestructive(t.annotations.deleteConfirm, t.annotations.deleteAction)))
			return;
		busy = true;
		error = '';
		try {
			await api().deleteAnnotation(m.id);
			onchange({ removed: m.id });
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="marks" aria-labelledby="marks-h" data-testid="annotations">
	<h2 id="marks-h">{t.annotations.title}</h2>
	{#if loadError}<p class="alert" role="alert">{loadError}</p>{/if}
	{#if error}<p class="alert" role="alert">{error}</p>{/if}
	{#if marks.length}
		<ul class="list">
			{#each marks as m (m.id)}
				<li class="mark" class:note={m.kind === 'note'} data-testid="annotation" data-id={m.id}>
					<p class="kind">
						<span>{m.kind === 'note' ? t.annotations.noteKind : t.annotations.highlightKind}</span>
						{#if m.private}<span class="tag own">{t.annotations.onlyYou}</span>{/if}
						{#if m.approximate}
							<span class="tag approx" title={t.annotations.approximateHelp}>
								{t.annotations.approximate}
							</span>
						{/if}
					</p>
					{#if m.kind === 'highlight' && m.quote}
						<blockquote class="quote">“{m.quote}”</blockquote>
					{/if}
					{#if editing === m.id}
						<form onsubmit={(e) => save(e, m)}>
							<label for="mark-edit-{m.id}">
								{m.kind === 'note' ? t.annotations.noteText : t.annotations.comment}
							</label>
							<textarea
								id="mark-edit-{m.id}"
								bind:value={editText}
								rows="3"
								maxlength={MAX_NOTE_CHARS}></textarea>
							{#if m.mine}
								<label class="check">
									<input type="checkbox" bind:checked={editPrivate} />
									{t.annotations.private}
								</label>
							{/if}
							<div class="actions">
								<button type="submit" class="btn btn-primary small" disabled={busy}>
									{t.annotations.save}
								</button>
								<button type="button" class="btn small" onclick={() => (editing = null)}>
									{t.annotations.cancel}
								</button>
							</div>
						</form>
					{:else}
						{#if m.body}<p class="body">{m.body}</p>{/if}
						<p class="meta">
							{fmt(t.annotations.by, {
								author: m.author ?? t.annotations.unknownAuthor,
								date: date(m.updated_at)
							})}{#if m.edited_by}
								· <span data-testid="annotation-edited-by">
									{fmt(t.annotations.editedBy, { name: m.edited_by })}
								</span>{/if}
						</p>
						{#if m.can_edit}
							<div class="actions">
								<button type="button" class="btn small" onclick={() => startEdit(m)}>
									{t.annotations.edit}
								</button>
								<button type="button" class="btn small" disabled={busy} onclick={() => remove(m)}>
									{t.annotations.delete}
								</button>
							</div>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
	{:else if !loadError}
		<p class="muted">{t.annotations.none}</p>
	{/if}
	{#if canCreate}
		<div class="actions">
			<button
				type="button"
				class="btn"
				data-testid="start-highlight"
				onclick={() => onstart('highlight')}
			>
				{t.annotations.highlight}
			</button>
			<button type="button" class="btn" data-testid="start-note" onclick={() => onstart('note')}>
				{t.annotations.addSticky}
			</button>
		</div>
	{:else if marks.length}
		<p class="muted small-text">{t.annotations.readOnly}</p>
	{/if}
</section>

<style>
	h2 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}

	.list {
		list-style: none;
		margin: 0 0 0.75rem;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.mark {
		border: 1px solid var(--mh-line);
		border-left: 4px solid #1d7a3e;
		border-radius: var(--mh-radius-sm);
		padding: 0.6rem 0.8rem;
		background: var(--mh-surface);
	}

	.mark.note {
		border-left-color: #c79100;
	}

	.kind {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
		margin: 0 0 0.3rem;
		font-size: 0.9rem;
		font-weight: 600;
	}

	.tag {
		font-weight: 500;
		padding: 0 0.4rem;
		border-radius: 999px;
		border: 1px solid var(--mh-line);
		color: var(--mh-text-2);
	}

	.quote {
		margin: 0 0 0.3rem;
		padding: 0;
		font-style: italic;
		overflow-wrap: anywhere;
	}

	.body {
		white-space: pre-wrap;
		margin: 0 0 0.3rem;
		overflow-wrap: anywhere;
	}

	.meta {
		margin: 0;
		color: var(--mh-text-2);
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

	.check {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-height: 2.75rem;
	}

	.check input {
		width: 1.25rem;
		height: 1.25rem;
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
