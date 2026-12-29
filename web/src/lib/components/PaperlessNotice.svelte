<script lang="ts">
	/**
	 * Above a document linked from Paperless-ngx: the file is fetched
	 * from Paperless when opened; editors can keep a copy instead.
	 */
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Document } from '#lib/api/types.ts';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { t } from '#lib/i18n/index.ts';
	import { integrationError } from '#lib/integrations.ts';
	import { session } from '#lib/session.svelte.ts';

	let { doc, onconverted }: { doc: Document; onconverted: () => void } = $props();

	let busy = $state(false);
	let error = $state('');
	let existing = $state<number | null>(null);

	async function keep() {
		if (busy) return;
		busy = true;
		error = '';
		existing = null;
		try {
			await api().paperlessKeepCopy(doc.id);
			onconverted();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.status === 409 && e.documentId) existing = e.documentId;
			else error = integrationError(e).message;
		} finally {
			busy = false;
		}
	}
</script>

<div class="src" role="status" data-testid="paperless-linked">
	<p>{t.integrations.linkedFrom}</p>
	{#if session.canEdit}
		<button
			type="button"
			class="btn small"
			disabled={busy}
			onclick={keep}
			data-testid="paperless-keep"
		>
			{busy ? t.integrations.keepingCopy : t.integrations.keepCopy}
		</button>
	{/if}
</div>
{#if error}<p class="bad" role="alert">{error}</p>{/if}
{#if existing}
	<p class="src" role="status">
		{t.integrations.alreadyInLibrary}
		<a href={resolve('/view/[doc]', { doc: String(existing) })}>{t.integrations.openExisting}</a>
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
		background: var(--mh-surface);
		color: var(--mh-text);
	}

	.src p {
		margin: 0;
	}

	.bad {
		color: var(--mh-danger);
		font-weight: 600;
		margin: 0 0 0.75rem;
	}
</style>
