<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type {
		Accepted,
		AcceptInput,
		Brand,
		Device,
		DocType,
		InboxItem,
		Location
	} from '#lib/api/types.ts';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf, suggestTitle } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { DOC_TYPES, locationOptions } from '#lib/manage.ts';
	import { confirmRetype, guardedAccept, lookupAiText, warnAiTextLost } from '#lib/retype.ts';

	let {
		item,
		devices,
		locations,
		brands,
		onaccepted,
		ondeleted
	}: {
		item: InboxItem;
		devices: Device[];
		locations: Location[];
		brands: Brand[];
		onaccepted: (item: InboxItem, result: Accepted) => void;
		ondeleted: (item: InboxItem) => void;
	} = $props();

	let mode = $state<'view' | 'edit' | 'assign'>('view');
	let busy = $state(false);
	let error = $state('');
	let submitted = $state(false);

	// Edit form, prefilled from the suggestions when opened.
	let name = $state('');
	let brand = $state('');
	let model = $state('');
	let deviceType = $state('');
	let docType = $state<DocType>('manual');
	let locationId = $state('');
	let assignId = $state('');
	let docName = $state('');

	const s = $derived(item.suggestions);
	const title = $derived(titleOf(item));
	const hasSuggestion = $derived(!!(s.brand || s.model || s.device_type));
	const canAccept = $derived(item.existing_device !== null || hasSuggestion);
	const suggestedDocType = $derived((s.doc_type?.value ?? item.doc_type) as DocType);
	const idBase = $derived(`inbox-${item.id}`);
	const editInvalid = $derived(
		submitted && !name.trim() && !brand.trim() && !model.trim() && !deviceType.trim()
	);
	const assignInvalid = $derived(submitted && !assignId);
	const facts = $derived(
		(
			[
				[t.inbox.brand, s.brand],
				[t.inbox.model, s.model],
				[t.inbox.deviceType, s.device_type]
			] as const
		).filter(([, v]) => !!v)
	);

	const ai = $derived(item.ai ?? null);
	const aiFacts = $derived(
		ai
			? (
					[
						[t.inbox.brand, ai.brand, false],
						[t.inbox.model, ai.model, false],
						[t.inbox.deviceType, ai.device_type, false],
						[t.inbox.docType, ai.doc_type, true]
					] as const
				).filter(([, f]) => !!f)
			: []
	);
	const aiFills = $derived(aiFacts.some(([, f]) => f!.status === 'fill'));
	const aiStatus = (status: string) =>
		({
			fill: t.inbox.aiFill,
			same: t.inbox.aiSame,
			differs: t.inbox.aiDiffers,
			unverified: t.inbox.aiUnverified
		})[status] ?? '';
	/** An AI value the user may take: only where the rules found nothing. */
	const aiFill = (f: { value: string; status: string } | null | undefined) =>
		f && f.status === 'fill' ? f.value : '';

	/** The title to prefill (the document's own, else a suggestion). */
	function titleSuggestion(deviceName?: string | null, type: string = suggestedDocType): string {
		if (item.title?.trim()) return item.title.trim();
		return suggestTitle({
			suggested: item.suggested_title,
			brand: s.brand?.value,
			model: s.model?.value,
			deviceName: deviceName ?? item.existing_device?.name,
			docType: type,
			filename: item.original_filename
		});
	}

	// Filing the document as a receipt or warranty paper deletes its AI text
	// for good: the same warning as the edit dialog, shown as soon as
	// such a type is chosen until a lookup finds no AI text.
	let aiText = $state<boolean | null>(null);
	let lookedUp = false;
	const filedType = $derived(mode === 'assign' ? suggestedDocType : docType);
	const warnAi = $derived(mode !== 'view' && warnAiTextLost(item.doc_type, filedType, aiText));
	$effect(() => {
		if (!warnAi || lookedUp) return;
		lookedUp = true;
		void lookupAiText(() => api().documentAi(item.id)).then((has) => (aiText = has));
	});

	/** The device the import hinted at, when no brand/model match exists. */
	const hinted = $derived(item.existing_device ? null : (item.hinted_device ?? null));

	function openEdit(useAi = false) {
		const fromAi = useAi && ai;
		name = hasSuggestion || fromAi ? '' : (item.import?.device_hint ?? '');
		brand = s.brand?.value ?? (fromAi ? aiFill(ai.brand) : '');
		model = s.model?.value ?? (fromAi ? aiFill(ai.model) : '');
		deviceType = s.device_type?.value ?? (fromAi ? aiFill(ai.device_type) : '');
		const aiDoc = fromAi && !s.doc_type ? (aiFill(ai.doc_type) as DocType) : '';
		const wantDoc = aiDoc || suggestedDocType;
		docType = DOC_TYPES.includes(wantDoc) ? wantDoc : 'manual';
		docName = titleSuggestion();
		locationId = '';
		submitted = false;
		error = '';
		mode = 'edit';
		queueMicrotask(() => document.getElementById(`${idBase}-name`)?.focus());
	}

	function openAssign() {
		const pick = item.existing_device ?? hinted;
		assignId = pick ? String(pick.id) : '';
		docName = titleSuggestion();
		submitted = false;
		error = '';
		mode = 'assign';
		queueMicrotask(() => document.getElementById(`${idBase}-device`)?.focus());
	}

	function close() {
		mode = 'view';
		error = '';
	}

	async function accept(input: AcceptInput) {
		busy = true;
		error = '';
		try {
			const result = await api().acceptInbox(item.id, input);
			onaccepted(item, result);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	/**
	 * One-click Accept / "Add to <device>": files the document with the
	 * suggested type. When that type is a receipt or warranty paper and the
	 * document has AI text, the user confirms first.
	 */
	async function quickAccept(input: AcceptInput) {
		const type = suggestedDocType;
		// Busy from the first click (before the AI-text lookup and the
		// question): a double click files the document once.
		await guardedAccept(
			{ get: () => busy, set: (v) => (busy = v) },
			() =>
				confirmRetype(
					item.doc_type,
					type,
					() => lookupAiText(() => api().documentAi(item.id)),
					() =>
						confirmDestructive(
							fmt(t.inbox.aiTextLostConfirm, { name: title, type: docTypeLabel(type) }),
							t.inbox.aiTextLostAction
						)
				),
			() => accept(DOC_TYPES.includes(type) ? { ...input, doc_type: type } : input)
		);
	}

	function submitEdit(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		if (editInvalid) {
			document.getElementById(`${idBase}-name`)?.focus();
			return;
		}
		void accept({
			name: name.trim(),
			brand: brand.trim(),
			model: model.trim(),
			device_type: deviceType.trim(),
			doc_type: docType,
			location_id: locationId ? Number(locationId) : undefined,
			title: docName.trim()
		});
	}

	function submitAssign(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		if (assignInvalid) {
			document.getElementById(`${idBase}-device`)?.focus();
			return;
		}
		void accept({
			device_id: Number(assignId),
			doc_type: suggestedDocType,
			title: docName.trim()
		});
	}

	async function remove() {
		if (!(await confirmDestructive(fmt(t.inbox.deleteConfirm, { name: title }), t.inbox.delete)))
			return;
		busy = true;
		error = '';
		try {
			await api().deleteDocument(item.id);
			ondeleted(item);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	const docTypeLabel = (v: string) => (t.docTypes as Record<string, string>)[v] ?? v;
	const meta = $derived(
		[
			// The file name helps to tell which upload this is.
			title !== item.original_filename && item.kind !== 'link' ? item.original_filename : '',
			docTypeLabel(suggestedDocType),
			// Web links show their address instead of pages.
			item.kind === 'link'
				? (item.link?.url ?? '')
				: item.page_count
					? plural(item.page_count, t.inbox.pagesOne, t.device.pages)
					: ''
		]
			.filter(Boolean)
			.join(' · ')
	);
	const sortedDevices = $derived([...devices].sort((a, b) => a.name.localeCompare(b.name)));
</script>

<article class="card item" aria-labelledby="{idBase}-title" data-testid="inbox-item">
	<div class="head">
		<div>
			<h3 id="{idBase}-title">{title}</h3>
			<p class="muted meta">
				{meta}
			</p>
			{#if item.import}
				<p class="muted meta" data-testid="inbox-origin">{item.import.detail}</p>
			{/if}
			{#if item.found_by}
				<p class="muted meta" data-testid="inbox-finder">
					{fmt(t.finder.foundBy, {
						source: (t.finder.sourceNames as Record<string, string>)[item.found_by] ?? item.found_by
					})}{#if item.source_url}
						· <span class="source-url">{item.source_url}</span>{/if}
				</p>
			{/if}
		</div>
	</div>

	{#if item.status === 'pending' || item.status === 'processing'}
		<p class="muted small-text">{t.inbox.processing}</p>
	{:else if item.status === 'failed'}
		<p class="field-error">{fmt(t.inbox.failed, { error: item.error ?? '' })}</p>
	{/if}

	{#if item.existing_device}
		<p class="match">
			<strong>{fmt(t.inbox.existing, { name: item.existing_device.name })}</strong>
		</p>
	{/if}
	{#if facts.length}
		<div class="suggestion">
			<span class="muted">{t.inbox.looksLike}</span>
			<dl>
				{#each facts as [label, sug] (label)}
					<div title={fmt(t.inbox.reason, { reason: sug!.reason })}>
						<dt>{label}</dt>
						<dd data-testid="suggestion">{sug!.value}</dd>
					</div>
				{/each}
			</dl>
		</div>
	{:else if !item.existing_device}
		<p class="muted">{t.inbox.noSuggestion}</p>
	{/if}
	{#if ai && aiFacts.length}
		<section class="ai-box" aria-labelledby="{idBase}-ai" data-testid="inbox-ai">
			<h4 id="{idBase}-ai">
				<span class="ai-badge" data-testid="ai-label">{t.inbox.aiLabel}</span>
				{t.inbox.aiTitle}
			</h4>
			<p class="muted small-text">{fmt(t.inbox.aiHelp, { model: ai.model_id })}</p>
			<dl>
				{#each aiFacts as [label, f, isDocType] (label)}
					<div data-status={f!.status} data-testid="ai-field">
						<dt>{label}</dt>
						<dd class:struck={f!.status === 'unverified'}>
							{isDocType ? docTypeLabel(f!.value) : f!.value}
						</dd>
						<dd class="note">{aiStatus(f!.status)}</dd>
					</div>
				{/each}
			</dl>
			{#if aiFills && mode === 'view'}
				<div>
					<button
						type="button"
						class="btn"
						disabled={busy}
						data-testid="inbox-ai-use"
						onclick={() => openEdit(true)}
					>
						{t.inbox.aiUse}
					</button>
				</div>
			{/if}
		</section>
	{/if}

	{#if error}<p class="alert" role="alert">{error}</p>{/if}

	{#if mode === 'view'}
		<div class="form-actions">
			{#if hinted}
				<button
					type="button"
					class="btn btn-primary"
					disabled={busy}
					onclick={() =>
						quickAccept({
							device_id: hinted.id,
							...(titleSuggestion(hinted.name) ? { title: titleSuggestion(hinted.name) } : {})
						})}
				>
					{fmt(t.inbox.acceptExisting, { name: hinted.name })}
				</button>
			{/if}
			{#if canAccept}
				<button
					type="button"
					class="btn"
					class:btn-primary={!hinted}
					disabled={busy}
					onclick={() => quickAccept(titleSuggestion() ? { title: titleSuggestion() } : {})}
				>
					{busy
						? t.inbox.accepting
						: item.existing_device
							? fmt(t.inbox.acceptExisting, { name: item.existing_device.name })
							: t.inbox.accept}
				</button>
			{/if}
			<button
				type="button"
				class="btn"
				class:btn-primary={!canAccept && !hinted}
				disabled={busy}
				onclick={() => openEdit()}
			>
				{t.inbox.edit}
			</button>
			{#if devices.length}
				<button type="button" class="btn" disabled={busy} onclick={openAssign}>
					{t.inbox.assign}
				</button>
			{/if}
			<button type="button" class="btn danger" disabled={busy} onclick={remove}>
				{t.inbox.delete}
			</button>
		</div>
	{:else if mode === 'edit'}
		<form class="sub" onsubmit={submitEdit} novalidate>
			<h4>{t.inbox.editTitle}</h4>
			{#if editInvalid}<p class="field-error" role="alert">{t.inbox.needSomething}</p>{/if}
			<TextField
				id="{idBase}-docname"
				label={t.inbox.docTitle}
				help={t.inbox.docTitleHelp}
				bind:value={docName}
			/>
			<div class="grid">
				<TextField
					id="{idBase}-name"
					label={t.inbox.name}
					help={t.inbox.nameHelp}
					bind:value={name}
				/>
				<TextField
					id="{idBase}-brand"
					label={t.inbox.brand}
					bind:value={brand}
					list="{idBase}-brands"
					autocomplete="off"
				/>
				<TextField
					id="{idBase}-model"
					label={t.inbox.model}
					bind:value={model}
					autocomplete="off"
					autocapitalize="characters"
					spellcheck="false"
				/>
				<TextField id="{idBase}-type" label={t.inbox.deviceType} bind:value={deviceType} />
				<div class="field">
					<label for="{idBase}-doctype">{t.inbox.docType}</label>
					<select
						id="{idBase}-doctype"
						bind:value={docType}
						aria-describedby={warnAi ? `${idBase}-ai-lost` : undefined}
					>
						{#each DOC_TYPES as dt (dt)}
							<option value={dt}>{docTypeLabel(dt)}</option>
						{/each}
					</select>
				</div>
				<div class="field">
					<label for="{idBase}-location">{t.inbox.location}</label>
					<select id="{idBase}-location" bind:value={locationId}>
						<option value="">{t.app.none}</option>
						{#each locationOptions(locations) as o (o.id)}
							<option value={String(o.id)}>{o.label}</option>
						{/each}
					</select>
				</div>
			</div>
			{#if warnAi}
				<p class="warn" id="{idBase}-ai-lost" role="status" data-testid="inbox-ai-lost">
					{t.docEdit.aiTextLost}
				</p>
			{/if}
			<datalist id="{idBase}-brands">
				{#each brands as b (b.id)}<option value={b.name}></option>{/each}
			</datalist>
			<div class="form-actions">
				<button type="submit" class="btn btn-primary" disabled={busy}>
					{busy ? t.inbox.accepting : t.inbox.accept}
				</button>
				<button type="button" class="btn" onclick={close} disabled={busy}>{t.app.cancel}</button>
			</div>
		</form>
	{:else}
		<form class="sub" onsubmit={submitAssign} novalidate>
			<div class="field">
				<label for="{idBase}-device">{t.inbox.assignLabel}</label>
				<select
					id="{idBase}-device"
					bind:value={assignId}
					aria-invalid={assignInvalid ? true : undefined}
					aria-describedby={assignInvalid ? `${idBase}-device-error` : undefined}
				>
					<option value="">{t.inbox.assignChoose}</option>
					{#each sortedDevices as d (d.id)}
						<option value={String(d.id)}>{d.name}</option>
					{/each}
				</select>
				{#if assignInvalid}
					<span class="field-error" id="{idBase}-device-error">{t.inbox.assignRequired}</span>
				{/if}
			</div>
			<TextField
				id="{idBase}-docname"
				label={t.inbox.docTitle}
				help={t.inbox.docTitleHelp}
				bind:value={docName}
			/>
			{#if warnAi}
				<p class="warn" id="{idBase}-ai-lost" role="status" data-testid="inbox-ai-lost">
					{t.docEdit.aiTextLost}
				</p>
			{/if}
			<div class="form-actions">
				<button type="submit" class="btn btn-primary" disabled={busy}>
					{busy ? t.inbox.accepting : t.inbox.assignSubmit}
				</button>
				<button type="button" class="btn" onclick={close} disabled={busy}>{t.app.cancel}</button>
			</div>
		</form>
	{/if}
</article>

<style>
	.item {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.item > * {
		margin: 0;
	}

	h3 {
		margin: 0;
		font-size: 1.05rem;
		color: var(--mh-text);
	}

	h4 {
		margin: 0 0 0.75rem;
		font-size: 1.05rem;
	}

	.meta {
		margin: 0.15rem 0 0;
		overflow-wrap: anywhere;
	}

	.small-text {
		font-size: 0.95rem;
	}

	.match {
		color: var(--mh-ok);
	}

	.suggestion {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		padding: 0.75rem 0.9rem;
		border-radius: var(--mh-radius-sm);
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
	}

	.suggestion .muted {
		color: var(--mh-text);
		font-weight: 600;
		font-size: 0.9rem;
	}

	dl {
		margin: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem 1.5rem;
	}

	dt {
		font-size: 0.85rem;
		font-weight: 600;
	}

	dd {
		margin: 0;
		font-size: 1.1rem;
		font-weight: 650;
	}

	.ai-box {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.75rem 0.9rem;
		border-radius: var(--mh-radius-sm);
		border: 1px dashed var(--mh-line);
	}

	.ai-box h4 {
		margin: 0;
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 0.95rem;
	}

	.ai-box p {
		margin: 0;
	}

	.ai-badge {
		display: inline-block;
		padding: 0.05rem 0.45rem;
		border-radius: 999px;
		border: 1px solid currentColor;
		font-size: 0.8rem;
		font-weight: 700;
		letter-spacing: 0.04em;
	}

	.ai-box dd {
		overflow-wrap: anywhere;
	}

	.ai-box dd.note {
		font-size: 0.85rem;
		font-weight: 400;
	}

	.struck {
		text-decoration: line-through;
	}

	.sub {
		border-top: 1px solid var(--mh-line);
		padding-top: 0.9rem;
	}

	.warn {
		margin: 0.75rem 0 0;
		padding: 8px 10px;
		font-size: 13px;
		color: var(--mh-text);
		background: var(--mh-note-bg);
		border: 1px solid var(--mh-note-line);
		border-radius: var(--mh-radius-sm);
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		column-gap: 1rem;
	}
</style>
