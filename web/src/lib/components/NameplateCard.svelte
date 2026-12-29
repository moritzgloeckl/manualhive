<script lang="ts">
	import { untrack } from 'svelte';
	import { api } from '#lib/api/index.ts';
	import type {
		Brand,
		Device,
		DraftFields,
		Location,
		NameplateDraft,
		NameplateFiled
	} from '#lib/api/types.ts';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { locationOptions } from '#lib/manage.ts';
	import { cleanFields, fieldsOf, hasFacts, withAiFills, type FieldForm } from '#lib/nameplates.ts';

	let {
		draft,
		devices,
		locations,
		brands,
		onfiled,
		ondiscarded,
		onchanged,
		onediting
	}: {
		draft: NameplateDraft;
		devices: Device[];
		locations: Location[];
		brands: Brand[];
		onfiled: (draft: NameplateDraft, result: NameplateFiled) => void;
		ondiscarded: (draft: NameplateDraft) => void;
		onchanged: (draft: NameplateDraft) => void;
		onediting: (id: number, editing: boolean) => void;
	} = $props();

	let mode = $state<'view' | 'edit' | 'assign'>('view');
	let busy = $state(false);
	let error = $state('');
	let submitted = $state(false);
	// The form is (re)filled from the draft each time editing starts.
	let form = $state<FieldForm>(fieldsOf(untrack(() => draft)));
	let locationId = $state('');
	let assignId = $state('');

	const idBase = $derived(`np-${draft.id}`);
	const pending = $derived(draft.status === 'pending' && !draft.edited);
	const match = $derived(draft.matches[0] ?? null);
	const title = $derived(draft.name || draft.filename);
	const facts = $derived(
		(
			[
				[t.nameplates.brand, draft.brand, false],
				[t.nameplates.model, draft.model, true],
				[t.nameplates.serial, draft.serial, true],
				[t.nameplates.productionDate, draft.production_date, false],
				[t.nameplates.deviceType, draft.device_type, false]
			] as const
		).filter(([, v]) => !!v)
	);
	const canFile = $derived(!pending && hasFacts(draft));
	const editInvalid = $derived(submitted && !hasFacts(form));
	const assignInvalid = $derived(submitted && !assignId);
	const sortedDevices = $derived([...devices].sort((a, b) => a.name.localeCompare(b.name)));

	function setMode(m: 'view' | 'edit' | 'assign') {
		mode = m;
		submitted = false;
		error = '';
		onediting(draft.id, m === 'edit');
	}

	const ai = $derived(draft.ai ?? null);
	const aiFacts = $derived(
		ai
			? (
					[
						[t.nameplates.brand, ai.brand, false],
						[t.nameplates.model, ai.model, true],
						[t.nameplates.serial, ai.serial, true],
						[t.nameplates.deviceType, ai.device_type, false]
					] as const
				).filter(([, f]) => !!f)
			: []
	);
	const aiFills = $derived(aiFacts.some(([, f]) => f!.status === 'fill'));
	const aiStatus = (status: string) =>
		({
			fill: t.nameplates.aiFill,
			same: t.nameplates.aiSame,
			differs: t.nameplates.aiDiffers,
			unverified: t.nameplates.aiUnverified
		})[status] ?? '';

	function openEdit(useAi = false) {
		form = useAi ? withAiFills(fieldsOf(draft), ai) : fieldsOf(draft);
		setMode('edit');
		queueMicrotask(() => document.getElementById(`${idBase}-name`)?.focus());
	}

	function openAssign() {
		assignId = match ? String(match.id) : '';
		setMode('assign');
		queueMicrotask(() => document.getElementById(`${idBase}-device`)?.focus());
	}

	async function run<T>(f: () => Promise<T>): Promise<T | undefined> {
		busy = true;
		error = '';
		try {
			return await f();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
			return undefined;
		} finally {
			busy = false;
		}
	}

	async function accept(fields?: DraftFields) {
		const r = await run(() =>
			api().acceptNameplate(draft.id, {
				...(fields ? { fields } : {}),
				location_id: locationId ? Number(locationId) : null
			})
		);
		if (r) {
			onediting(draft.id, false);
			onfiled(draft, r);
		}
	}

	async function merge(deviceId: number) {
		const r = await run(() => api().mergeNameplate(draft.id, deviceId));
		if (r) {
			onediting(draft.id, false);
			onfiled(draft, r);
		}
	}

	async function save(andCreate: boolean) {
		submitted = true;
		if (!hasFacts(form)) {
			document.getElementById(`${idBase}-name`)?.focus();
			return;
		}
		const fields = cleanFields(form);
		if (andCreate) {
			await accept(fields);
			return;
		}
		const d = await run(() => api().updateNameplate(draft.id, fields));
		if (d) {
			setMode('view');
			onchanged(d);
		}
	}

	function submitEdit(e: SubmitEvent) {
		e.preventDefault();
		void save(true);
	}

	function submitAssign(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		if (!assignId) {
			document.getElementById(`${idBase}-device`)?.focus();
			return;
		}
		void merge(Number(assignId));
	}

	async function retry() {
		const d = await run(() => api().retryNameplate(draft.id));
		if (d) onchanged(d);
	}

	async function discard() {
		if (
			!(await confirmDestructive(
				fmt(t.nameplates.discardConfirm, { name: draft.filename }),
				t.nameplates.discard
			))
		)
			return;
		const ok = await run(async () => {
			await api().discardNameplate(draft.id);
			return true;
		});
		if (ok) {
			onediting(draft.id, false);
			ondiscarded(draft);
		}
	}
</script>

<article
	class="card draft"
	aria-labelledby="{idBase}-title"
	aria-busy={pending || busy}
	data-testid="nameplate-draft"
	data-status={draft.status}
>
	<a class="photo" href={api().nameplatePhotoUrl(draft.id)} target="_blank" rel="noopener">
		<img
			src={api().nameplatePhotoUrl(draft.id)}
			alt={fmt(t.nameplates.photoAlt, { name: draft.filename })}
			loading="lazy"
			decoding="async"
		/>
	</a>
	<div class="body">
		<h3 id="{idBase}-title">{title}</h3>
		{#if draft.name && draft.name !== draft.filename}
			<p class="muted file">{draft.filename}</p>
		{/if}

		{#if pending}
			<p class="status muted" role="status" data-testid="nameplate-status">
				<span class="spinner" aria-hidden="true"></span>
				{t.nameplates.reading}
			</p>
		{:else if draft.status === 'failed'}
			<p class="field-error" data-testid="nameplate-status">
				{fmt(t.nameplates.failed, { error: draft.error ?? '' })}
			</p>
		{/if}

		{#if match && mode === 'view'}
			<p class="match">{fmt(t.nameplates.matches, { name: match.name })}</p>
		{/if}

		{#if mode === 'view'}
			{#if facts.length}
				<dl class="facts">
					{#each facts as [label, value, mono] (label)}
						<div>
							<dt>{label}</dt>
							<dd class:mono>{value}</dd>
						</div>
					{/each}
				</dl>
			{:else if !pending}
				<p class="muted">{t.nameplates.nothingRead}</p>
			{/if}
			{#if ai && aiFacts.length}
				<section class="ai-box" aria-labelledby="{idBase}-ai" data-testid="nameplate-ai">
					<h4 id="{idBase}-ai">
						<span class="ai-badge">{t.nameplates.aiLabel}</span>
						{t.nameplates.aiTitle}
					</h4>
					<p class="muted small">{fmt(t.nameplates.aiHelp, { model: ai.model_id })}</p>
					<dl class="facts">
						{#each aiFacts as [label, f, mono] (label)}
							<div data-status={f!.status}>
								<dt>{label}</dt>
								<dd class:mono class:struck={f!.status === 'unverified'}>{f!.value}</dd>
								<dd class="note">{aiStatus(f!.status)}</dd>
							</div>
						{/each}
					</dl>
					{#if aiFills}
						<div>
							<button
								type="button"
								class="btn"
								disabled={busy}
								data-testid="nameplate-ai-use"
								onclick={() => openEdit(true)}
							>
								{t.nameplates.aiUse}
							</button>
						</div>
					{/if}
				</section>
			{/if}
			{#if draft.ocr_text}
				<details class="ocr">
					<summary>{t.nameplates.ocrText}</summary>
					<pre>{draft.ocr_text}</pre>
				</details>
			{/if}
		{/if}

		{#if error}<p class="alert" role="alert">{error}</p>{/if}

		{#if mode === 'view'}
			<div class="actions">
				{#if match}
					<button
						type="button"
						class="btn btn-primary"
						disabled={busy || pending}
						onclick={() => merge(match.id)}
						data-testid="nameplate-merge"
					>
						{fmt(t.nameplates.merge, { name: match.name })}
					</button>
				{/if}
				<button
					type="button"
					class="btn"
					class:btn-primary={!match}
					disabled={busy || !canFile}
					onclick={() => accept()}
					data-testid="nameplate-accept"
				>
					{busy ? t.nameplates.accepting : t.nameplates.accept}
				</button>
				<button
					type="button"
					class="btn"
					disabled={busy}
					onclick={() => openEdit()}
					data-testid="nameplate-edit"
				>
					{t.nameplates.edit}
				</button>
				{#if devices.length}
					<button
						type="button"
						class="btn"
						disabled={busy || pending}
						onclick={openAssign}
						data-testid="nameplate-assign"
					>
						{t.nameplates.mergeOther}
					</button>
				{/if}
				{#if draft.status === 'failed'}
					<button type="button" class="btn" disabled={busy} onclick={retry}>
						{t.nameplates.retry}
					</button>
				{/if}
				<button
					type="button"
					class="btn btn-ghost danger"
					disabled={busy}
					onclick={discard}
					data-testid="nameplate-discard"
				>
					{t.nameplates.discard}
				</button>
			</div>
		{:else if mode === 'edit'}
			<form class="sub" onsubmit={submitEdit} novalidate>
				{#if editInvalid}<p class="field-error" role="alert">{t.nameplates.needSomething}</p>{/if}
				<div class="grid">
					<TextField id="{idBase}-name" label={t.nameplates.name} bind:value={form.name} />
					<TextField
						id="{idBase}-brand"
						label={t.nameplates.brand}
						bind:value={form.brand}
						list="{idBase}-brands"
						autocomplete="off"
					/>
					<TextField
						id="{idBase}-model"
						label={t.nameplates.model}
						bind:value={form.model}
						autocomplete="off"
						autocapitalize="characters"
						spellcheck="false"
					/>
					<TextField
						id="{idBase}-serial"
						label={t.nameplates.serial}
						bind:value={form.serial}
						autocomplete="off"
						autocapitalize="characters"
						spellcheck="false"
					/>
					<TextField
						id="{idBase}-date"
						label={t.nameplates.productionDate}
						bind:value={form.production_date}
						placeholder="YYYY-MM"
					/>
					<TextField
						id="{idBase}-type"
						label={t.nameplates.deviceType}
						bind:value={form.device_type}
					/>
					<div class="field">
						<label for="{idBase}-location">{t.nameplates.location}</label>
						<select id="{idBase}-location" bind:value={locationId}>
							<option value="">{t.app.none}</option>
							{#each locationOptions(locations) as o (o.id)}
								<option value={String(o.id)}>{o.label}</option>
							{/each}
						</select>
					</div>
				</div>
				<datalist id="{idBase}-brands">
					{#each brands as b (b.id)}<option value={b.name}></option>{/each}
				</datalist>
				<div class="actions">
					<button
						type="submit"
						class="btn btn-primary"
						disabled={busy}
						data-testid="nameplate-save-create"
					>
						{busy ? t.nameplates.accepting : t.nameplates.saveAndCreate}
					</button>
					<button type="button" class="btn" disabled={busy} onclick={() => save(false)}>
						{t.nameplates.save}
					</button>
					<button
						type="button"
						class="btn btn-ghost"
						disabled={busy}
						onclick={() => setMode('view')}
					>
						{t.app.cancel}
					</button>
				</div>
			</form>
		{:else}
			<form class="sub" onsubmit={submitAssign} novalidate>
				<div class="field">
					<label for="{idBase}-device">{t.nameplates.mergeLabel}</label>
					<select
						id="{idBase}-device"
						bind:value={assignId}
						aria-invalid={assignInvalid ? true : undefined}
						aria-describedby={assignInvalid ? `${idBase}-device-error` : undefined}
					>
						<option value="">{t.nameplates.mergeChoose}</option>
						{#each sortedDevices as d (d.id)}
							<option value={String(d.id)}>{d.name}</option>
						{/each}
					</select>
					{#if assignInvalid}
						<span class="field-error" id="{idBase}-device-error">{t.nameplates.mergeRequired}</span>
					{/if}
				</div>
				<div class="actions">
					<button type="submit" class="btn btn-primary" disabled={busy}>
						{t.nameplates.mergeSubmit}
					</button>
					<button
						type="button"
						class="btn btn-ghost"
						disabled={busy}
						onclick={() => setMode('view')}
					>
						{t.app.cancel}
					</button>
				</div>
			</form>
		{/if}
	</div>
</article>

<style>
	.draft {
		display: grid;
		gap: 12px;
	}

	@media (min-width: 700px) {
		.draft {
			grid-template-columns: 220px 1fr;
			align-items: start;
		}
	}

	.photo {
		display: block;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-chip);
		background: var(--mh-line-2);
		overflow: hidden;
	}

	.photo img {
		display: block;
		width: 100%;
		max-height: 220px;
		object-fit: contain;
	}

	.body {
		display: flex;
		flex-direction: column;
		gap: 8px;
		min-width: 0;
	}

	.body > * {
		margin: 0;
	}

	h3 {
		margin: 0;
		font: var(--mh-h2);
		color: var(--mh-text);
		overflow-wrap: anywhere;
	}

	.file {
		font-size: 13px;
		overflow-wrap: anywhere;
	}

	.status {
		display: flex;
		align-items: center;
		gap: 8px;
	}

	.spinner {
		width: 1rem;
		height: 1rem;
		border: 1px solid var(--mh-line);
		border-top-color: var(--mh-text);
		border-radius: 50%;
	}

	@media (prefers-reduced-motion: no-preference) {
		.spinner {
			animation: np-spin 0.8s linear infinite;
		}
	}

	@keyframes np-spin {
		to {
			transform: rotate(360deg);
		}
	}

	.match {
		padding: 6px 10px;
		border-radius: var(--mh-radius-chip);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font-weight: 600;
	}

	.facts {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
		gap: 6px 16px;
		margin: 0;
	}

	.facts dt {
		font: var(--mh-h3);
		color: var(--mh-faint);
	}

	.facts dd {
		margin: 0;
		overflow-wrap: anywhere;
	}

	.mono {
		font-family: var(--mh-mono);
	}

	.ocr summary {
		cursor: pointer;
		font-size: 13px;
		color: var(--mh-muted);
		min-height: 32px;
		display: flex;
		align-items: center;
	}

	.ocr pre {
		margin: 4px 0 0;
		padding: 8px;
		max-height: 160px;
		overflow: auto;
		white-space: pre-wrap;
		font-size: 12px;
		background: var(--mh-bg);
		border-radius: var(--mh-radius-chip);
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.grid {
		display: grid;
		gap: 0 12px;
	}

	@media (min-width: 560px) {
		.grid {
			grid-template-columns: 1fr 1fr;
		}
	}

	.sub {
		border-top: 1px solid var(--mh-line-2);
		padding-top: 10px;
	}

	.ai-box {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.6rem 0.8rem;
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

	.ai-box .small {
		font-size: 0.9rem;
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
</style>
