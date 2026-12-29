<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { DocType, Document } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { lookupAiText, warnAiTextLost } from '#lib/retype.ts';
	import { docTitle } from '#lib/titles.ts';
	import TextField from './TextField.svelte';

	/**
	 * Rename a document and set its type and whether it is the
	 * manufacturer's official file (`PUT /api/documents/{id}`). A modal
	 * dialog: focus stays inside, Esc closes.
	 */
	let {
		doc,
		deviceName = null,
		onsaved,
		onclose
	}: {
		doc: Document;
		deviceName?: string | null;
		onsaved: (doc: Document) => void;
		onclose: () => void;
	} = $props();

	let dialog = $state<HTMLDialogElement>();
	// Edits start from the document as it was when the dialog opened.
	// svelte-ignore state_referenced_locally
	let title = $state(doc.title ?? '');
	// svelte-ignore state_referenced_locally
	let docType = $state<DocType>(doc.doc_type as DocType);
	// svelte-ignore state_referenced_locally
	let official = $state(doc.official);
	let busy = $state(false);
	let error = $state('');
	const id = $props.id();
	const placeholder = $derived(docTitle({ ...doc, title: null }, deviceName));

	// AI never reads receipts or warranty papers: retyping a document
	// to one deletes its AI text for good, approved and edited text too.
	// The warning shows as soon as such a type is chosen; whether the
	// document has AI text is looked up once then, and only a lookup that
	// finds none hides it (a failed one keeps it).
	let aiText = $state<boolean | null>(null);
	let lookedUp = false;
	const warnAi = $derived(warnAiTextLost(doc.doc_type, docType, aiText));
	$effect(() => {
		if (!warnAi || lookedUp) return;
		lookedUp = true;
		void lookupAiText(() => api().documentAi(doc.id)).then((has) => (aiText = has));
	});

	$effect(() => {
		if (dialog && !dialog.open) dialog.showModal();
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			const saved = await api().updateDocument(doc.id, {
				title: title.trim() || null,
				doc_type: docType,
				source_url: doc.source_url,
				retrieved_at: doc.retrieved_at,
				official,
				link_type: doc.link_type
			});
			onsaved(saved);
			dialog?.close();
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<dialog
	bind:this={dialog}
	class="doc-edit card"
	aria-labelledby="{id}-title"
	{onclose}
	data-testid="doc-edit"
>
	<form onsubmit={save}>
		<h2 id="{id}-title">{fmt(t.docEdit.title, { name: docTitle(doc, deviceName) })}</h2>
		<TextField id="{id}-name" label={t.docEdit.name} bind:value={title} {placeholder} />
		<div class="field">
			<label for="{id}-type">{t.docEdit.type}</label>
			<select
				id="{id}-type"
				bind:value={docType}
				aria-describedby={warnAi ? `${id}-ai-lost` : undefined}
			>
				{#each Object.entries(t.docTypes) as [value, label] (value)}
					<option {value}>{label}</option>
				{/each}
			</select>
		</div>
		{#if warnAi}
			<p class="warn" id="{id}-ai-lost" role="status" data-testid="doc-edit-ai-lost">
				{t.docEdit.aiTextLost}
			</p>
		{/if}
		<label class="check">
			<input type="checkbox" bind:checked={official} aria-describedby="{id}-official-hint" />
			<span>{t.provenance.official}</span>
		</label>
		<p class="hint" id="{id}-official-hint">{t.provenance.officialHint}</p>
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
		<div class="actions">
			<button type="button" class="btn" onclick={() => dialog?.close()}>{t.docEdit.cancel}</button>
			<button type="submit" class="btn btn-primary" disabled={busy}>{t.docEdit.save}</button>
		</div>
	</form>
</dialog>

<style>
	.doc-edit {
		width: min(30rem, calc(100vw - 2rem));
		color: var(--mh-text);
	}

	.doc-edit::backdrop {
		background: rgb(0 0 0 / 45%);
	}

	h2 {
		margin: 0 0 12px;
		font: var(--mh-h2);
		overflow-wrap: anywhere;
	}

	form {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}

	.field label {
		font-weight: 600;
		font-size: 14px;
	}

	.check {
		display: flex;
		gap: 8px;
		align-items: flex-start;
		font-weight: 600;
	}

	.check input {
		width: auto;
		margin-top: 3px;
	}

	.warn {
		margin: -6px 0 0;
		padding: 8px 10px;
		font-size: 13px;
		color: var(--mh-text);
		background: var(--mh-note-bg);
		border: 1px solid var(--mh-note-line);
		border-radius: var(--mh-radius-sm);
	}

	.hint {
		margin: -6px 0 0;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.actions {
		display: flex;
		justify-content: flex-end;
		gap: 10px;
	}
</style>
