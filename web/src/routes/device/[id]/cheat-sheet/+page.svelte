<script lang="ts">
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type {
		CheatAiRequested,
		CheatLine,
		CheatLineChange,
		CheatSectionId,
		CheatSheet
	} from '#lib/api/types.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, t } from '#lib/i18n/index.ts';
	import { viewerHash } from '#lib/viewer.ts';

	const id = $derived(Number(page.params.id));

	let sheet = $state<CheatSheet | null>(null);
	let preview = $state<CheatSheet | null>(null);
	let error = $state('');
	let notFound = $state(false);
	/** Editors start in the editor; readers only have the print preview. */
	let mode = $state<'edit' | 'preview'>('edit');
	let busyKey = $state('');
	let actionError = $state('');
	let aiNote = $state('');
	let aiBusy = $state(false);
	let editing = $state<string | null>(null);
	let draft = $state('');

	let generation = 0;
	let pollTimer: ReturnType<typeof setTimeout> | undefined;

	async function load(deviceId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		try {
			const a = api();
			const s = await a.cheatSheet(deviceId);
			if (gen !== generation) return;
			sheet = s;
			if (!s.editor) mode = 'preview';
			preview = s.editor ? await a.cheatSheet(deviceId, true) : s;
			if (gen !== generation) return;
			schedulePoll();
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.cheat.error);
		}
	}

	/** While the AI writes, the sheet is reloaded now and then. */
	function schedulePoll() {
		clearTimeout(pollTimer);
		if (!sheet?.ai?.running) return;
		const deviceId = sheet.device_id;
		pollTimer = setTimeout(() => void load(deviceId), 2500);
	}

	$effect(() => {
		void load(id);
		return () => clearTimeout(pollTimer);
	});

	const SECTIONS: CheatSectionId[] = ['functions', 'codes', 'maintenance', 'consumables'];

	function sectionTitle(id: CheatSectionId): string {
		return t.cheat.sections[id];
	}

	function pageHref(line: CheatLine): string {
		return (
			resolve('/view/[doc]', { doc: String(line.document_id) }) +
			viewerHash(line.page_no, line.source === 'card' ? line.label : undefined)
		);
	}

	const shown = $derived(mode === 'edit' ? sheet : preview);
	const isEmpty = $derived(!!shown && shown.sections.every((s) => s.lines.length === 0));

	async function change(line: { key: string }, c: Omit<CheatLineChange, 'key'>) {
		if (!sheet) return;
		busyKey = line.key;
		actionError = '';
		try {
			const a = api();
			sheet = await a.updateCheatLine(sheet.device_id, { key: line.key, ...c });
			preview = await a.cheatSheet(sheet.device_id, true);
			editing = null;
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && e.status === 409) {
				actionError = t.cheat.changed;
				void load(sheet.device_id);
			} else actionError = errorMessage(e);
		} finally {
			busyKey = '';
		}
	}

	function startEdit(line: CheatLine) {
		editing = line.key;
		draft = line.text;
	}

	function saveEdit(e: SubmitEvent, line: CheatLine) {
		e.preventDefault();
		const trimmed = draft.trim();
		const text = trimmed && trimmed !== line.review?.generated ? trimmed : null;
		// Unchanged: nothing is sent (a wording change also re-bases the
		// line on the current generated text, which must not happen
		// silently).
		const current = line.review?.edited ? line.text : null;
		if (text === current) {
			editing = null;
			return;
		}
		void change(line, { text });
	}

	async function requestAi() {
		if (!sheet) return;
		aiBusy = true;
		aiNote = '';
		actionError = '';
		try {
			const r: CheatAiRequested = await api().requestCheatAi(sheet.device_id);
			sheet = { ...sheet, ai: r.ai };
			aiNote =
				r.result === 'up_to_date'
					? t.cheat.aiUpToDate
					: r.result === 'no_pages'
						? t.cheat.aiNoPages
						: r.result === 'off'
							? t.cheat.aiOff
							: '';
			schedulePoll();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			actionError = e instanceof ApiError && e.status === 409 ? t.cheat.aiOff : errorMessage(e);
		} finally {
			aiBusy = false;
		}
	}

	/** Prints what readers see. */
	async function printSheet() {
		mode = 'preview';
		await tick();
		window.print();
	}

	function when(ts: number): string {
		return new Date(ts * 1000).toLocaleDateString(locale, {
			year: 'numeric',
			month: 'short',
			day: 'numeric'
		});
	}
</script>

<svelte:head>
	<title>{t.cheat.title}{sheet ? ` · ${sheet.name}` : ''} · {t.app.name}</title>
</svelte:head>

<div class="container cheat-page">
	{#if notFound}
		<StateMessage kind="empty" title={t.device.notFound} />
		<a class="btn" href={resolve('/browse')}>{t.app.navBrowse}</a>
	{:else if error}
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !sheet || !shown}
		<StateMessage kind="loading" />
	{:else}
		<div class="no-print">
			<p class="back">
				<a href={resolve('/device/[id]', { id: String(sheet.device_id) })}>
					← {fmt(t.cheat.back, { name: sheet.name })}
				</a>
			</p>
			<h1>{t.cheat.title}</h1>
			<p class="muted">{fmt(t.cheat.intro, { name: sheet.name })}</p>
			{#if sheet.guest}
				<p class="muted small">{t.cheat.guestNote}</p>
			{/if}

			{#if sheet.editor}
				<div class="tabs-row" role="group" aria-label={t.cheat.viewLegend}>
					<button
						type="button"
						class="chip"
						aria-pressed={mode === 'edit'}
						onclick={() => (mode = 'edit')}
					>
						{t.cheat.editTab}
					</button>
					<button
						type="button"
						class="chip"
						aria-pressed={mode === 'preview'}
						onclick={() => (mode = 'preview')}
					>
						{t.cheat.previewTab}
					</button>
				</div>
			{/if}

			<div class="actions">
				<button type="button" class="btn btn-primary" onclick={printSheet}>
					{t.cheat.print}
				</button>
				<a class="btn" href={api().cheatSheetPdfUrl(sheet.device_id, 'a4')} download>
					{t.cheat.pdfA4}
				</a>
				<a class="btn" href={api().cheatSheetPdfUrl(sheet.device_id, 'letter')} download>
					{t.cheat.pdfLetter}
				</a>
			</div>
			{#if mode === 'preview' && sheet.editor}
				<p class="muted small">{t.cheat.previewHelp}</p>
			{/if}

			{#if sheet.editor && mode === 'edit' && sheet.ai}
				<section class="card ai-card" aria-labelledby="cheat-ai-h">
					<h2 id="cheat-ai-h">{t.cheat.aiTitle}</h2>
					{#if !sheet.ai.enabled}
						<p class="muted">{t.cheat.aiOff}</p>
					{:else}
						{#if sheet.ai.running}
							<p role="status">{t.cheat.aiRunning}</p>
						{:else if sheet.ai.generated_at > 0}
							<p class="muted">
								{fmt(t.cheat.aiWhen, {
									date: when(sheet.ai.generated_at),
									model: sheet.ai.model ?? 'AI'
								})}
							</p>
						{:else}
							<p class="muted">{t.cheat.aiNever}</p>
						{/if}
						<p class="muted small">{t.cheat.aiReview}</p>
						<button
							type="button"
							class="btn"
							disabled={aiBusy || sheet.ai.running}
							onclick={requestAi}
						>
							{t.cheat.aiWrite}
						</button>
						{#if aiNote}<p role="status" class="muted">{aiNote}</p>{/if}
					{/if}
				</section>
			{/if}

			{#if actionError}
				<p class="error" role="alert">{actionError}</p>
			{/if}

			{#if sheet.editor && mode === 'edit' && sheet.orphans?.length}
				<section class="card orphans" aria-labelledby="cheat-orphans-h" data-testid="cheat-orphans">
					<h2 id="cheat-orphans-h">{t.cheat.orphansTitle}</h2>
					<p class="muted small">{t.cheat.orphansHelp}</p>
					<ul>
						{#each sheet.orphans as o (o.key)}
							<li data-key={o.key}>
								<strong>{t.cheat.orphanKinds[o.kind]}{o.name ? `: ${o.name}` : ''}</strong>
								{#if o.hidden}<p class="small">{t.cheat.orphanHidden}</p>{/if}
								{#if o.text}
									<p class="small">{fmt(t.cheat.orphanText, { text: o.text })}</p>
								{:else if o.approved}
									<p class="small">{fmt(t.cheat.orphanApproved, { text: o.base_text })}</p>
								{/if}
								<button
									type="button"
									class="btn"
									disabled={busyKey === o.key}
									onclick={() => change(o, { discard: true })}
								>
									{t.cheat.discard}<span class="visually-hidden">
										{fmt(t.cheat.discardHidden, { name: o.name || t.cheat.orphanKinds[o.kind] })}
									</span>
								</button>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		</div>

		<article class="sheet" class:preview={mode === 'preview'} data-testid="cheat-sheet">
			<header class="sheet-head">
				<h2 class="sheet-title">{shown.name}</h2>
				{#if shown.subtitle}<p class="muted">{shown.subtitle}</p>{/if}
			</header>
			{#if isEmpty}
				<p class="muted">{t.cheat.empty}</p>
			{/if}
			<div class="columns">
				{#each SECTIONS as sid (sid)}
					{@const section = shown.sections.find((s) => s.id === sid)}
					{#if section && section.lines.length}
						<section class="sheet-section" aria-labelledby="cs-{sid}">
							<h3 id="cs-{sid}">{sectionTitle(sid)}</h3>
							<ul>
								{#each section.lines as line (line.key)}
									{@const r = mode === 'edit' ? line.review : undefined}
									<li
										class:dim={r?.hidden}
										class:not-reader={r && !r.reader_visible}
										data-key={line.key}
									>
										<div class="line">
											<strong class="label">{line.label}</strong>
											{#if line.text}<span class="text">{line.text}</span>{/if}
											<a class="page" href={pageHref(line)}>
												{fmt(t.cheat.page, { page: line.page_no })}<span class="visually-hidden">
													{fmt(t.cheat.pageLink, { title: line.document_title })}
												</span>
											</a>
											{#if line.ai}
												<span class="badge" title={t.cheat.aiLabel}>
													{t.cheat.aiBadge}<span class="visually-hidden">: {t.cheat.aiLabel}</span>
												</span>
											{/if}
										</div>
										{#if r}
											<div class="review">
												{#if r.needs_approval}
													<span class="flag warn">{t.cheat.needsApproval}</span>
												{/if}
												{#if r.unconfirmed}<span class="flag">{t.cheat.unconfirmed}</span>{/if}
												{#if r.hidden}<span class="flag">{t.cheat.hiddenBadge}</span>{/if}
												{#if r.edited}<span class="flag">{t.cheat.editedBadge}</span>{/if}
												{#if r.stale}
													<span class="flag warn">
														{r.edited ? t.cheat.stale : t.cheat.staleApproval}
													</span>
												{/if}
												{#if r.edited || r.stale}
													<p class="muted small">
														{fmt(t.cheat.generatedWas, { text: r.generated })}
													</p>
												{/if}
												{#if editing === line.key}
													<form class="edit" onsubmit={(e) => saveEdit(e, line)}>
														<label class="visually-hidden" for="edit-{line.key}">
															{fmt(t.cheat.textLabel, { label: line.label })}
														</label>
														<textarea
															id="edit-{line.key}"
															rows="2"
															maxlength="500"
															bind:value={draft}></textarea>
														<div class="row-actions">
															<button
																type="submit"
																class="btn btn-primary"
																disabled={busyKey === line.key}
															>
																{t.cheat.save}
															</button>
															<button type="button" class="btn" onclick={() => (editing = null)}>
																{t.cheat.cancel}
															</button>
														</div>
													</form>
												{:else}
													<div class="row-actions">
														{#if line.ai && !r.edited && (!r.approved || r.stale)}
															<button
																type="button"
																class="btn btn-primary"
																disabled={busyKey === line.key}
																onclick={() => change(line, { approved: true, seen: r.generated })}
															>
																{t.cheat.approve}<span class="visually-hidden">
																	{fmt(t.cheat.approveHidden, { label: line.label })}
																</span>
															</button>
														{/if}
														<button
															type="button"
															class="btn"
															disabled={busyKey === line.key}
															onclick={() => startEdit(line)}
														>
															{t.cheat.editLine}<span class="visually-hidden">
																{fmt(t.cheat.editLineHidden, { label: line.label })}
															</span>
														</button>
														<button
															type="button"
															class="btn"
															disabled={busyKey === line.key}
															onclick={() => change(line, { hidden: !r.hidden })}
														>
															{r.hidden ? t.cheat.show : t.cheat.hide}<span class="visually-hidden">
																{line.label}
															</span>
														</button>
														{#if r.edited}
															<button
																type="button"
																class="btn"
																disabled={busyKey === line.key}
																onclick={() => change(line, { text: null })}
															>
																{t.cheat.revert}<span class="visually-hidden"> {line.label}</span>
															</button>
														{/if}
													</div>
												{/if}
											</div>
										{/if}
									</li>
								{/each}
							</ul>
							{#if section.more > 0}
								<p class="muted small">{fmt(t.cheat.more, { count: section.more })}</p>
							{/if}
						</section>
					{/if}
				{/each}
			</div>
		</article>
	{/if}
</div>

<style>
	.back {
		margin: 0 0 8px;
	}
	.small {
		font-size: 13.5px;
	}
	.tabs-row,
	.actions,
	.row-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		margin: 12px 0;
	}
	.ai-card,
	.orphans {
		margin: 16px 0;
	}
	.error {
		color: var(--mh-danger);
	}
	.sheet {
		background: var(--mh-paper);
		color: var(--mh-text);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 18px;
		margin-top: 16px;
		overflow-wrap: anywhere;
	}
	.sheet-title {
		margin: 0;
	}
	.sheet-head p {
		margin: 2px 0 10px;
	}
	.columns {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 18px;
	}
	@media (min-width: 900px) {
		.preview .columns {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	.sheet-section h3 {
		font-size: 16px;
		margin: 0 0 6px;
		border-bottom: 1px solid var(--mh-line);
		padding-bottom: 4px;
	}
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	li {
		padding: 6px 0;
		border-bottom: 1px dashed var(--mh-line);
	}
	li.dim .line {
		opacity: 0.6;
	}
	.line {
		display: flex;
		flex-wrap: wrap;
		gap: 4px 8px;
		align-items: baseline;
	}
	.label {
		font-weight: 700;
	}
	.page {
		font-size: 13px;
		white-space: nowrap;
	}
	.review {
		margin-top: 4px;
	}
	.flag {
		display: inline-block;
		font-size: 12.5px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-chip);
		padding: 0 6px;
		margin-right: 4px;
	}
	.flag.warn {
		border-color: var(--mh-honey-line);
		background: var(--mh-honey-soft);
	}
	.edit textarea {
		width: 100%;
		box-sizing: border-box;
		font: inherit;
		margin-top: 6px;
	}
	@media print {
		.no-print,
		:global(header.topbar),
		:global(header.plain-head),
		:global(nav) {
			display: none !important;
		}
		.sheet {
			border: none;
			padding: 0;
			margin: 0;
			font-size: 10pt;
		}
		.columns {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
		.review,
		li.not-reader {
			display: none;
		}
		a.page {
			color: inherit;
			text-decoration: none;
		}
	}
</style>
