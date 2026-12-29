<script lang="ts">
	/**
	 * What the source watch knows about a document, shown above the
	 * page in the viewer: a newer version in the library, the file removed
	 * at its source ("Good thing you have a copy") or a new revision there
	 * (import it as a new version; the old one is kept).
	 */
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { DocumentDetail } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let { doc }: { doc: DocumentDetail } = $props();

	let busy = $state(false);
	let error = $state('');
	let note = $state('');
	/** The existing document that already has the source's file. */
	let existing = $state<number | null>(null);
	let hidden = $state(false);

	const check = $derived(doc.source_watch ?? null);
	const finding = $derived(
		!hidden && check && !check.dismissed && !doc.newer_version_id ? check.finding : null
	);

	async function importRevision() {
		if (busy) return;
		busy = true;
		error = '';
		try {
			const r = await api().importRevision(doc.id);
			if (r.same_content) {
				note = t.sourceWatch.sameContent;
				hidden = true;
			} else {
				void goto(resolve('/view/[doc]', { doc: String(r.document.id) }));
			}
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.code === 'same_content' && e.documentId) {
				existing = e.documentId;
			} else {
				error = errorMessage(e);
			}
		} finally {
			busy = false;
		}
	}

	async function dismiss() {
		if (busy) return;
		busy = true;
		error = '';
		try {
			await api().dismissSource(doc.id);
			hidden = true;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if doc.newer_version_id}
	<p class="src info-line" role="status" data-testid="newer-version">
		{t.sourceWatch.newerVersion}
		<a href={resolve('/view/[doc]', { doc: String(doc.newer_version_id) })}>
			{t.sourceWatch.openNewer}
		</a>
	</p>
{:else if finding === 'removed'}
	<div class="src removed" role="status" data-testid="source-removed">
		<p><strong>{t.sourceWatch.removedTitle}.</strong> {t.sourceWatch.removedHelp}</p>
		{#if session.canEdit}
			<button type="button" class="btn btn-ghost small" disabled={busy} onclick={dismiss}>
				{t.sourceWatch.dismiss}
			</button>
		{/if}
	</div>
{:else if finding === 'new_revision'}
	<div class="src revision" role="status" data-testid="source-revision">
		<p><strong>{t.sourceWatch.newRevisionTitle}.</strong> {t.sourceWatch.newRevisionHelp}</p>
		{#if session.canEdit}
			<div class="acts">
				<button
					type="button"
					class="btn btn-primary small"
					disabled={busy}
					onclick={importRevision}
					data-testid="source-import"
				>
					{busy ? t.sourceWatch.importing : t.sourceWatch.importRevision}
				</button>
				<button type="button" class="btn btn-ghost small" disabled={busy} onclick={dismiss}>
					{t.sourceWatch.dismiss}
				</button>
			</div>
		{/if}
	</div>
{/if}
{#if doc.previous_version_id && !doc.newer_version_id}
	<p class="src info-line" data-testid="older-version">
		{t.sourceWatch.olderVersion}
		<a href={resolve('/view/[doc]', { doc: String(doc.previous_version_id) })}>
			{t.sourceWatch.openOlder}
		</a>
	</p>
{/if}
{#if error}<p class="bad" role="alert">{error}</p>{/if}
{#if note}<p class="ok" role="status">{note}</p>{/if}
{#if existing}
	<p class="src info-line" role="status" data-testid="source-existing">
		{t.sourceWatch.alreadyInLibrary}
		<a href={resolve('/view/[doc]', { doc: String(existing) })}>{t.sourceWatch.openExisting}</a>
	</p>
{/if}

<style>
	.src {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		margin: 0 0 0.75rem;
		padding: 0.6rem 0.85rem;
		border: 1px solid var(--mh-line);
		border-left: 4px solid var(--mh-honey-deep);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.src p {
		margin: 0;
	}

	.src.removed {
		border-left-color: var(--mh-danger);
		background: var(--mh-danger-soft);
	}

	.info-line {
		background: var(--mh-surface);
		justify-content: flex-start;
	}

	.acts {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
		margin: 0 0 0.75rem;
	}

	.ok {
		color: var(--mh-ok);
		font-weight: 600;
		margin: 0 0 0.75rem;
	}
</style>
