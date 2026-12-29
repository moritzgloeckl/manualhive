<script lang="ts">
	import { api, ApiError } from '#lib/api/index.ts';
	import type { Document, LinkCreated } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { looksLikeVideo, parseTimestampLines, timestampLines } from '#lib/links.ts';
	import { isWebUrl } from '#lib/validate.ts';
	import TextField from './TextField.svelte';

	/**
	 * Save a web manual or a video as a link document (`POST /api/links`), or
	 * edit one (`PUT /api/documents/{id}/link`). Timestamps are typed one per
	 * line ("Descaling — 03:12").
	 */
	let {
		doc = null,
		deviceId = null,
		initialUrl = '',
		initialTitle = '',
		idPrefix = 'link',
		oncreated,
		onsaved,
		oncancel
	}: {
		/** The link document to edit; null to create one. */
		doc?: Document | null;
		/** Link a new document to this device. */
		deviceId?: number | null;
		initialUrl?: string;
		initialTitle?: string;
		idPrefix?: string;
		oncreated?: (res: LinkCreated) => void;
		onsaved?: (doc: Document) => void;
		oncancel?: () => void;
	} = $props();

	// Edits start from the values as they were when the form opened.
	// svelte-ignore state_referenced_locally
	let url = $state(doc?.link?.url ?? initialUrl);
	// svelte-ignore state_referenced_locally
	let title = $state(doc?.title ?? initialTitle);
	// svelte-ignore state_referenced_locally
	let notes = $state(doc?.link?.notes ?? '');
	// svelte-ignore state_referenced_locally
	let stamps = $state(doc?.link ? timestampLines(doc.link.timestamps) : '');
	// svelte-ignore state_referenced_locally
	let kind = $state<'auto' | 'web_manual' | 'video'>(
		doc && (doc.doc_type === 'video' || doc.doc_type === 'web_manual') ? doc.doc_type : 'auto'
	);
	let snapshot = $state(false);
	let touched = $state(false);
	let busy = $state(false);
	let serverError = $state('');
	let alert = $state('');

	const effectiveKind = $derived(
		kind === 'auto' ? (looksLikeVideo(url) ? 'video' : 'web_manual') : kind
	);
	const urlError = $derived(
		serverError ||
			(touched ? (!url.trim() ? t.links.urlRequired : isWebUrl(url) ? '' : t.links.urlInvalid) : '')
	);
	const parsed = $derived(parseTimestampLines(stamps));
	const stampsError = $derived(
		touched && parsed.bad.length ? fmt(t.links.timestampsBad, { lines: parsed.bad.join(', ') }) : ''
	);

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		touched = true;
		serverError = '';
		alert = '';
		if (urlError) {
			document.getElementById(`${idPrefix}-url`)?.focus();
			return;
		}
		if (stampsError) {
			document.getElementById(`${idPrefix}-stamps`)?.focus();
			return;
		}
		busy = true;
		try {
			if (doc) {
				const saved = await api().updateLink(doc.id, {
					url: url.trim(),
					title: title.trim() || null,
					notes,
					timestamps: parsed.timestamps,
					doc_type: effectiveKind
				});
				onsaved?.(saved);
			} else {
				const res = await api().createLink({
					url: url.trim(),
					title: title.trim() || null,
					notes,
					timestamps: parsed.timestamps,
					doc_type: effectiveKind,
					device_id: deviceId ?? undefined,
					snapshot: snapshot && effectiveKind === 'web_manual'
				});
				url = '';
				title = '';
				notes = '';
				stamps = '';
				kind = 'auto';
				snapshot = false;
				touched = false;
				oncreated?.(res);
			}
		} catch (err) {
			if (handleUnauthorized(err)) return;
			if (err instanceof ApiError && err.status >= 400 && err.status < 500) {
				serverError = err.message;
				document.getElementById(`${idPrefix}-url`)?.focus();
			} else {
				alert = errorMessage(err);
			}
		} finally {
			busy = false;
		}
	}
</script>

<form class="link-form" onsubmit={submit} novalidate data-testid="link-form">
	{#if alert}<p class="alert" role="alert">{alert}</p>{/if}
	<TextField
		id="{idPrefix}-url"
		type="url"
		label={t.links.url}
		placeholder={t.links.urlPlaceholder}
		bind:value={url}
		error={urlError}
		autocomplete="off"
		autocapitalize="off"
		spellcheck="false"
		inputmode="url"
		oninput={() => (serverError = '')}
	/>
	<TextField
		id="{idPrefix}-title"
		label={t.links.title}
		help={t.links.titleHint}
		bind:value={title}
	/>
	<div class="field">
		<label for="{idPrefix}-kind">{t.links.kind}</label>
		<select id="{idPrefix}-kind" bind:value={kind}>
			<option value="auto">
				{fmt(t.links.kindAuto, {
					kind: effectiveKind === 'video' ? t.docTypes.video : t.docTypes.web_manual
				})}
			</option>
			<option value="web_manual">{t.docTypes.web_manual}</option>
			<option value="video">{t.docTypes.video}</option>
		</select>
	</div>
	<div class="field">
		<label for="{idPrefix}-stamps">{t.links.timestamps}</label>
		<textarea
			id="{idPrefix}-stamps"
			bind:value={stamps}
			rows="3"
			maxlength="20000"
			placeholder="Descaling — 03:12"
			aria-invalid={stampsError ? true : undefined}
			aria-describedby="{idPrefix}-stamps-help{stampsError ? ` ${idPrefix}-stamps-error` : ''}"
		></textarea>
		<span class="help" id="{idPrefix}-stamps-help">{t.links.timestampsHint}</span>
		{#if stampsError}
			<span class="field-error" id="{idPrefix}-stamps-error">{stampsError}</span>
		{/if}
	</div>
	<div class="field">
		<label for="{idPrefix}-notes">{t.links.notes}</label>
		<textarea id="{idPrefix}-notes" bind:value={notes} rows="3" maxlength="10000"></textarea>
	</div>
	{#if !doc && effectiveKind === 'web_manual'}
		<label class="check">
			<input type="checkbox" bind:checked={snapshot} aria-describedby="{idPrefix}-snap-hint" />
			<span>{t.links.snapshot}</span>
		</label>
		<p class="check-hint" id="{idPrefix}-snap-hint">{t.links.snapshotHint}</p>
	{/if}
	<div class="form-actions">
		<button type="submit" class="btn btn-primary" disabled={busy}>
			{busy ? t.links.saving : t.links.save}
		</button>
		{#if oncancel}
			<button type="button" class="btn" onclick={oncancel}>{t.links.cancel}</button>
		{/if}
	</div>
</form>

<style>
	.check-hint {
		margin: -4px 0 1rem 28px;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.link-form .check {
		margin-bottom: 0.5rem;
	}
</style>
