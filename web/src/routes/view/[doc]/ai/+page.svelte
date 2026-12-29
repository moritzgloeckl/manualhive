<script lang="ts">
	import { onDestroy, tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type {
		AiDocumentText,
		AiFigure,
		AiPageText,
		AiTextStatus,
		DocumentAi,
		DocumentDetail
	} from '#lib/api/types.ts';
	import {
		approvalPick,
		awaitsApproval,
		figureProposals,
		hasRisky,
		legendLines,
		listDiff,
		outlineLines,
		parseLegend,
		parseKeywords,
		parseQuestions,
		proposalPick,
		reviewOrder,
		reviewProposals,
		wordDiff
	} from '#lib/aitext.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, locale, plural, t } from '#lib/i18n/index.ts';
	import { languageName } from '#lib/languages.ts';
	import { docTitle } from '#lib/titles.ts';
	import { viewerHash } from '#lib/viewer.ts';

	/** While AI works on the document: how often the page looks again. */
	const POLL_MS = 3000;

	const id = $derived(Number(page.params.doc));

	let doc = $state<DocumentDetail | null>(null);
	let ai = $state<DocumentAi | null>(null);
	let error = $state('');
	let notFound = $state(false);
	let actionError = $state('');
	let announce = $state('');
	let busy = $state(false);

	let editing = $state<number | null>(null);
	let editSummary = $state('');
	let editKeywords = $state('');
	let editQuestions = $state('');

	let editingFigure = $state<number | null>(null);
	let editDescription = $state('');
	let editLabels = $state('');
	let editLegend = $state('');

	let timer: ReturnType<typeof setTimeout> | undefined;

	async function load() {
		error = '';
		try {
			const [d, a] = await Promise.all([api().document(id), api().documentAi(id)]);
			doc = d;
			ai = a;
		} catch (e) {
			if (e instanceof ApiError && e.status === 404) notFound = true;
			else if (!handleUnauthorized(e)) error = errorMessage(e, t.aiText.error);
		}
		schedule();
	}

	/** Looks again while a job for the document is queued or running. */
	function schedule() {
		clearTimeout(timer);
		if (ai && (ai.working || ai.rerun_pending)) {
			timer = setTimeout(() => void poll(), POLL_MS);
		}
	}

	async function poll() {
		try {
			ai = await api().documentAi(id);
		} catch {
			// The next action reloads; a failed poll changes nothing.
		}
		schedule();
	}

	$effect(() => {
		void id;
		void load();
	});
	onDestroy(() => clearTimeout(timer));

	const title = $derived(doc ? docTitle(doc) : '');
	/** Page rows by page number. */
	const byPage = $derived.by(() => {
		const out: [number, AiPageText[]][] = [];
		for (const p of ai?.pages ?? []) {
			const last = out.find(([n]) => n === p.page_no);
			if (last) last[1].push(p);
			else out.push([p.page_no, [p]]);
		}
		return out.sort((a, b) => a[0] - b[0]);
	});
	const proposals = $derived(reviewProposals(ai?.pages ?? [], ai?.outlines ?? []));
	const pageProposals = $derived(proposals.pages);
	const outlineProposals = $derived(proposals.outlines);
	const untouchedCount = $derived(
		proposals.untouchedPages.length + proposals.untouchedOutlines.length
	);
	const figProposals = $derived(figureProposals(ai?.figures ?? []));
	const proposalCount = $derived(
		pageProposals.length + outlineProposals.length + figProposals.changed.length
	);
	const untouchedAll = $derived(untouchedCount + figProposals.untouched.length);
	/**
	 * Figures readers cannot see yet come first, those with lines to
	 * check carefully before the rest.
	 */
	const sortedFigures = $derived(reviewOrder(ai?.figures ?? []));
	const awaitingCount = $derived((ai?.figures ?? []).filter(awaitsApproval).length);
	/** Figure numbers on their page ("Picture 2 on p. 5"). */
	function figureLabel(f: AiFigure): string {
		const onPage = (ai?.figures ?? []).filter((x) => x.page_no === f.page_no);
		return fmt(t.aiText.figure, { n: onPage.indexOf(f) + 1, page: f.page_no });
	}

	async function run(f: () => Promise<unknown>, done = ''): Promise<boolean> {
		busy = true;
		actionError = '';
		announce = '';
		try {
			await f();
			ai = await api().documentAi(id);
			schedule();
			announce = done;
			return true;
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
			return false;
		} finally {
			busy = false;
		}
	}

	async function startEdit(row: AiPageText) {
		editing = row.id;
		editSummary = row.summary;
		editKeywords = row.keywords.join(', ');
		editQuestions = row.questions.join('\n');
		await tick();
		document.getElementById(`ai-summary-${row.id}`)?.focus();
	}

	async function saveEdit(e: SubmitEvent, row: AiPageText) {
		e.preventDefault();
		const ok = await run(
			() =>
				api().updateAiPageText(row.id, {
					summary: editSummary,
					keywords: parseKeywords(editKeywords),
					questions: parseQuestions(editQuestions)
				}),
			t.aiText.saved
		);
		if (ok) {
			editing = null;
			await tick();
			document.getElementById(`ai-row-${row.id}`)?.focus();
		}
	}

	function setPageStatus(row: AiPageText, status: Exclude<AiTextStatus, 'edited'>) {
		return run(() => api().updateAiPageText(row.id, { status }), t.aiText.saved);
	}

	async function startFigureEdit(f: AiFigure) {
		// Saved, the text is the editor's own and shown to readers.
		editingFigure = f.id;
		editDescription = f.description;
		editLabels = f.labels.join(', ');
		editLegend = legendLines(f.legend).join('\n');
		await tick();
		document.getElementById(`ai-fig-desc-${f.id}`)?.focus();
	}

	async function saveFigure(e: SubmitEvent, f: AiFigure) {
		e.preventDefault();
		const ok = await run(
			() =>
				api().updateAiFigure(f.id, {
					description: editDescription,
					labels: parseKeywords(editLabels),
					legend: parseLegend(editLegend),
					// The text shown: editing an unreviewed figure publishes it.
					generated_at: f.generated_at
				}),
			t.aiText.saved
		);
		if (ok) {
			editingFigure = null;
			await tick();
			document.getElementById(`ai-fig-${f.id}`)?.focus();
		}
	}

	function setFigureStatus(f: AiFigure, status: Exclude<AiTextStatus, 'edited'>) {
		// Approval shows readers the text only as it was shown here.
		const seen = status === 'approved' ? { generated_at: f.generated_at } : {};
		return run(() => api().updateAiFigure(f.id, { status, ...seen }), t.aiText.saved);
	}

	/** "Approve all for this manual": the unreviewed figures as shown. */
	function approveAll() {
		const pick = approvalPick(ai?.figures ?? []);
		if (!pick.length) return;
		return run(
			() => api().approveAiFigures(id, pick),
			plural(pick.length, t.aiText.approvedAllOne, t.aiText.approvedAll)
		);
	}

	function setOutlineStatus(row: AiDocumentText, status: Exclude<AiTextStatus, 'edited'>) {
		return run(() => api().updateAiDocumentText(row.id, { status }), t.aiText.saved);
	}

	function rerun() {
		return run(() => api().rerunDocumentAi(id), t.aiText.rerunQueued);
	}

	/** Accepts or discards exactly the proposals of these rows, as shown. */
	function resolveProposals(
		action: 'accept' | 'discard',
		pages: AiPageText[],
		outlines: AiDocumentText[],
		figures: AiFigure[] = []
	) {
		const pick = proposalPick(pages, outlines, figures);
		return run(() => api().resolveAiProposals(id, { action, ...pick }), t.aiText.saved);
	}

	/**
	 * "Accept all" takes the changes shown, nothing else: proposals that
	 * change nothing are discarded (the rows keep their status), and one
	 * that arrived after this view was drawn is left for the next look.
	 */
	async function acceptAll() {
		const changed = {
			pages: pageProposals,
			outlines: outlineProposals,
			figures: figProposals.changed
		};
		const same = {
			pages: proposals.untouchedPages,
			outlines: proposals.untouchedOutlines,
			figures: figProposals.untouched
		};
		if (same.pages.length || same.outlines.length || same.figures.length) {
			if (!(await resolveProposals('discard', same.pages, same.outlines, same.figures))) return;
		}
		await resolveProposals('accept', changed.pages, changed.outlines, changed.figures);
	}

	/** "Discard all" also clears the proposals that change nothing. */
	function discardAll() {
		return resolveProposals(
			'discard',
			[...pageProposals, ...proposals.untouchedPages],
			[...outlineProposals, ...proposals.untouchedOutlines],
			[...figProposals.changed, ...figProposals.untouched]
		);
	}

	function when(ms: number): string {
		return new Date(ms).toLocaleDateString(locale, {
			day: 'numeric',
			month: 'short',
			year: 'numeric'
		});
	}

	function provenance(r: { model: string; prompt_version: number; generated_at: number }) {
		return fmt(t.aiText.provenance, {
			model: modelName(r.model),
			version: r.prompt_version,
			date: when(r.generated_at)
		});
	}

	/** `3/llama3.1:8b` → `llama3.1:8b`. */
	function modelName(m: string): string {
		const i = m.indexOf('/');
		return i >= 0 ? m.slice(i + 1) : m;
	}

	function viewHref(p: number): string {
		return resolve('/view/[doc]', { doc: String(id) }) + viewerHash(p, '');
	}

	function figureHref(f: AiFigure): string {
		const b = f.box;
		return (
			resolve('/view/[doc]', { doc: String(id) }) +
			viewerHash(f.page_no, '', { x: b.x0, y: b.y0, w: b.x1 - b.x0, h: b.y1 - b.y0 })
		);
	}
</script>

<svelte:head>
	<title>{t.aiText.title}{title ? ` · ${title}` : ''} · {t.app.name}</title>
</svelte:head>

{#snippet statusChip(status: AiTextStatus)}
	<span class="status status-{status}" data-testid="ai-status">{t.aiText.status[status]}</span>
{/snippet}

{#snippet statusActions(
	status: AiTextStatus,
	label: string,
	set: (s: Exclude<AiTextStatus, 'edited'>) => unknown
)}
	{#if status !== 'approved' && status !== 'hidden'}
		<button
			type="button"
			class="btn small"
			disabled={busy}
			aria-label="{t.aiText.approve}: {label}"
			onclick={() => set('approved')}
		>
			{t.aiText.approve}
		</button>
	{/if}
	{#if status === 'hidden'}
		<button
			type="button"
			class="btn small"
			disabled={busy}
			aria-label="{t.aiText.restore}: {label}"
			onclick={() => set('draft')}
		>
			{t.aiText.restore}
		</button>
	{:else}
		<button
			type="button"
			class="btn small"
			disabled={busy}
			aria-label="{t.aiText.hide}: {label}"
			onclick={() => set('hidden')}
		>
			{t.aiText.hide}
		</button>
	{/if}
{/snippet}

{#snippet diff(before: string, after: string)}
	<p class="diff">
		{#each wordDiff(before, after) as part, i (i)}
			{#if part.kind === 'same'}
				<span class="part">{part.text}</span>
			{:else if part.kind === 'added'}
				<ins class="part"><span class="visually-hidden">{t.aiText.added}:</span> {part.text}</ins>
			{:else}
				<del class="part"><span class="visually-hidden">{t.aiText.removed}:</span> {part.text}</del>
			{/if}
		{/each}
	</p>
{/snippet}

{#snippet listChange(label: string, before: string[], after: string[])}
	{@const d = listDiff(before, after)}
	{#if d.added.length || d.removed.length}
		<p class="small">
			<strong>{label}:</strong>
			{#each d.removed as r (r)}
				<del class="part"><span class="visually-hidden">{t.aiText.removed}:</span> {r}</del>
			{/each}
			{#each d.added as a (a)}
				<ins class="part"><span class="visually-hidden">{t.aiText.added}:</span> {a}</ins>
			{/each}
		</p>
	{/if}
{/snippet}

<div class="container" data-testid="ai-review">
	<p class="back">
		<a href={resolve('/view/[doc]', { doc: String(id) })}>{t.aiText.back}</a>
	</p>
	{#if notFound}
		<StateMessage kind="empty" title={t.viewer.notFound} />
	{:else if error}
		<h1>{t.aiText.title}</h1>
		<StateMessage kind="error" message={error} onretry={load} />
	{:else if !ai || !doc}
		<h1>{t.aiText.title}</h1>
		<StateMessage kind="loading" />
	{:else}
		<h1>{fmt(t.aiText.heading, { title })}</h1>
		<p class="muted">{t.aiText.intro}</p>

		{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
		<p class="ok small" role="status">{announce}</p>

		{#if !ai.eligible}
			<StateMessage kind="empty" message={t.aiText.notEligible} />
		{:else}
			{#if awaitingCount}
				<p class="held-notice" data-testid="ai-awaiting-notice">
					<a href="#figures-h">
						{plural(awaitingCount, t.aiText.awaitingOne, t.aiText.awaiting)}
					</a>
				</p>
			{/if}
			<section class="card tools" aria-label={t.aiText.rerun}>
				{#if ai.working || ai.rerun_pending}
					<StateMessage kind="loading" message={t.aiText.working} />
				{/if}
				{#if ai.available && ai.current_model}
					<p class="muted small" id="rerun-help">
						{fmt(t.aiText.rerunHelp, { model: modelName(ai.current_model) })}
					</p>
					<button
						type="button"
						class="btn"
						disabled={busy || ai.working || ai.rerun_pending}
						aria-describedby="rerun-help"
						data-testid="ai-rerun"
						onclick={rerun}
					>
						{t.aiText.rerun}
					</button>
				{:else}
					<p class="muted small">{t.aiText.rerunUnavailable}</p>
				{/if}
			</section>

			{#if proposalCount || untouchedAll}
				<section class="section" aria-labelledby="proposals-h" data-testid="ai-proposals">
					<h2 id="proposals-h">{t.aiText.proposalsTitle}</h2>
					<p class="muted small">{t.aiText.proposalsHelp}</p>
					<div class="actions">
						{#if proposalCount}
							<button
								type="button"
								class="btn btn-primary"
								disabled={busy || ai.rerun_pending}
								data-testid="ai-accept-all"
								onclick={acceptAll}
							>
								{t.aiText.acceptAll}
							</button>
						{/if}
						<button type="button" class="btn" disabled={busy} onclick={discardAll}>
							{t.aiText.discardAll}
						</button>
					</div>
					<ul class="plain">
						{#each outlineProposals as o (o.id)}
							{@const label = `${t.aiText.outline} (${languageName(o.lang)})`}
							<li class="card change">
								<h3>{label}</h3>
								{@render diff(
									outlineLines(o.outline).join(' · '),
									outlineLines(o.proposal!.content.outline).join(' · ')
								)}
								<p class="muted small">{provenance(o.proposal!)}</p>
								<div class="actions">
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.accept}: {label}"
										onclick={() => resolveProposals('accept', [], [o])}
									>
										{t.aiText.accept}
									</button>
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.discard}: {label}"
										onclick={() => resolveProposals('discard', [], [o])}
									>
										{t.aiText.discard}
									</button>
								</div>
							</li>
						{/each}
						{#each figProposals.changed as f (f.id)}
							{@const label = figureLabel(f)}
							{@const now = f}
							{@const next = f.proposal!.content}
							<li class="card change" data-testid="ai-figure-proposal">
								<h3>{label}</h3>
								{@render diff(now.description, next.description)}
								{@render listChange(t.aiText.labels, now.labels, next.labels)}
								{@render listChange(
									t.aiText.legend,
									legendLines(now.legend),
									legendLines(next.legend)
								)}
								<p class="muted small">{provenance(f.proposal!)}</p>
								<div class="actions">
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.accept}: {label}"
										onclick={() => resolveProposals('accept', [], [], [f])}
									>
										{t.aiText.accept}
									</button>
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.discard}: {label}"
										onclick={() => resolveProposals('discard', [], [], [f])}
									>
										{t.aiText.discard}
									</button>
								</div>
							</li>
						{/each}
						{#each pageProposals as p (p.id)}
							{@const label = `${fmt(t.aiText.page, { page: p.page_no })} (${languageName(p.lang)})`}
							{@const next = p.proposal!.content}
							<li class="card change" data-testid="ai-proposal">
								<h3>{label}</h3>
								{@render diff(p.summary, next.summary)}
								{@render listChange(t.aiText.keywords, p.keywords, next.keywords)}
								{@render listChange(t.aiText.questions, p.questions, next.questions)}
								<p class="muted small">{provenance(p.proposal!)}</p>
								<div class="actions">
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.accept}: {label}"
										onclick={() => resolveProposals('accept', [p], [])}
									>
										{t.aiText.accept}
									</button>
									<button
										type="button"
										class="btn small"
										disabled={busy}
										aria-label="{t.aiText.discard}: {label}"
										onclick={() => resolveProposals('discard', [p], [])}
									>
										{t.aiText.discard}
									</button>
								</div>
							</li>
						{/each}
					</ul>
				</section>
			{/if}

			{#if !ai.pages.length && !ai.outlines.length && !ai.figures.length}
				<StateMessage
					kind="empty"
					message={ai.available || ai.working ? t.aiText.empty : t.aiText.emptyOff}
				/>
			{/if}

			{#if ai.outlines.length}
				<section class="section" aria-labelledby="outline-h">
					<h2 id="outline-h">{t.aiText.outline}</h2>
					<ul class="plain">
						{#each ai.outlines as o (o.id)}
							{@const label = `${t.aiText.outline} (${languageName(o.lang)})`}
							<li class="card row" class:hidden-row={o.status === 'hidden'}>
								<div class="row-head">
									<h3 class="lang">{languageName(o.lang)}</h3>
									{@render statusChip(o.status)}
								</div>
								<ol class="outline">
									{#each o.outline as s (s.from)}
										<li>
											<a href={viewHref(s.from)}>{s.title}</a>
											<span class="muted small">
												{s.from === s.to
													? fmt(t.aiText.outlineRangeOne, { from: s.from })
													: fmt(t.aiText.outlineRange, { from: s.from, to: s.to })}
											</span>
										</li>
									{/each}
								</ol>
								<p class="muted small">{provenance(o)}</p>
								<div class="actions">
									{@render statusActions(o.status, label, (s) => setOutlineStatus(o, s))}
								</div>
							</li>
						{/each}
					</ul>
				</section>
			{/if}

			{#each byPage as [pageNo, rows] (pageNo)}
				<section class="section" aria-labelledby="page-{pageNo}-h" data-testid="ai-page">
					<div class="section-head">
						<h2 id="page-{pageNo}-h">{fmt(t.aiText.page, { page: pageNo })}</h2>
						<a href={viewHref(pageNo)}>{fmt(t.aiText.openPage, { page: pageNo })}</a>
					</div>
					<ul class="plain">
						{#each rows as r (r.id)}
							{@const label = `${fmt(t.aiText.page, { page: pageNo })} (${languageName(r.lang)})`}
							<li
								class="card row"
								class:hidden-row={r.status === 'hidden'}
								id="ai-row-{r.id}"
								tabindex="-1"
								data-testid="ai-page-text"
								data-lang={r.lang}
							>
								<div class="row-head">
									<h3 class="lang">{languageName(r.lang)}</h3>
									{@render statusChip(r.status)}
								</div>
								{#if editing === r.id}
									<form class="edit" onsubmit={(e) => saveEdit(e, r)}>
										<TextField
											id="ai-summary-{r.id}"
											label={t.aiText.summary}
											multiline
											bind:value={editSummary}
										/>
										<TextField
											id="ai-keywords-{r.id}"
											label={t.aiText.keywords}
											help={t.aiText.keywordsHelp}
											bind:value={editKeywords}
											autocomplete="off"
										/>
										<TextField
											id="ai-questions-{r.id}"
											label={t.aiText.questions}
											help={t.aiText.questionsHelp}
											multiline
											bind:value={editQuestions}
										/>
										<div class="actions">
											<button type="submit" class="btn btn-primary" disabled={busy}>
												{t.aiText.save}
											</button>
											<button type="button" class="btn" onclick={() => (editing = null)}>
												{t.aiText.cancel}
											</button>
										</div>
									</form>
								{:else}
									{#if r.summary}<p class="summary" data-testid="ai-summary">{r.summary}</p>{/if}
									{#if r.keywords.length}
										<p class="kws">
											<span class="visually-hidden">{t.aiText.keywords}:</span>
											{#each r.keywords as k (k)}<span class="kw">{k}</span>{/each}
										</p>
									{/if}
									{#if r.questions.length}
										<ul class="questions" aria-label={t.aiText.questions}>
											{#each r.questions as q (q)}<li>{q}</li>{/each}
										</ul>
									{/if}
									<p class="muted small">
										{provenance(r)}{#if r.dropped}
											· {plural(r.dropped, t.aiText.droppedOne, t.aiText.dropped)}{/if}
									</p>
									<div class="actions">
										<button
											type="button"
											class="btn small"
											disabled={busy}
											aria-label="{t.aiText.edit}: {label}"
											onclick={() => startEdit(r)}
										>
											{t.aiText.edit}
										</button>
										{@render statusActions(r.status, label, (s) => setPageStatus(r, s))}
									</div>
								{/if}
							</li>
						{/each}
					</ul>
				</section>
			{/each}

			{#if ai.figures.length}
				<section class="section" aria-labelledby="figures-h" data-testid="ai-figures">
					<h2 id="figures-h">{t.aiText.figuresTitle}</h2>
					<p class="muted small">{t.aiText.figuresHelp}</p>
					{#if !ai.vision}<p class="muted small">{t.aiText.figureVisionOff}</p>{/if}
					{#if awaitingCount}
						<div class="actions approve-all">
							<p class="muted small" id="approve-all-help">{t.aiText.approveAllHelp}</p>
							<button
								type="button"
								class="btn btn-primary"
								disabled={busy}
								aria-describedby="approve-all-help"
								data-testid="ai-approve-all"
								onclick={approveAll}
							>
								{t.aiText.approveAll}
							</button>
						</div>
					{/if}
					<ul class="plain">
						{#each sortedFigures as f (f.id)}
							{@const label = figureLabel(f)}
							{@const risky = awaitsApproval(f) && hasRisky(f)}
							<li
								class="card row"
								class:hidden-row={f.status === 'hidden'}
								class:held-row={risky}
								id="ai-fig-{f.id}"
								tabindex="-1"
								data-testid="ai-figure"
							>
								<div class="row-head">
									<h3 class="lang">{label}</h3>
									<span class="muted small">{t.aiText.figureKind[f.kind]}</span>
									{#if f.model}{@render statusChip(f.status)}{/if}
									{#if risky}
										<span class="status status-held" data-testid="ai-check-carefully">
											{t.aiText.checkCarefully}
										</span>
									{/if}
								</div>
								{#if !f.model}
									<p class="muted small">
										{f.failed ? t.aiText.figureFailed : t.aiText.figureWaiting}
									</p>
								{:else if editingFigure === f.id}
									<form class="edit" onsubmit={(e) => saveFigure(e, f)}>
										<TextField
											id="ai-fig-desc-{f.id}"
											label={t.aiText.description}
											multiline
											bind:value={editDescription}
										/>
										<TextField
											id="ai-fig-labels-{f.id}"
											label={t.aiText.labels}
											help={t.aiText.labelsHelp}
											bind:value={editLabels}
											autocomplete="off"
										/>
										<TextField
											id="ai-fig-legend-{f.id}"
											label={t.aiText.legend}
											help={t.aiText.legendHelp}
											multiline
											bind:value={editLegend}
										/>
										<div class="actions">
											<button type="submit" class="btn btn-primary" disabled={busy}>
												{t.aiText.save}
											</button>
											<button type="button" class="btn" onclick={() => (editingFigure = null)}>
												{t.aiText.cancel}
											</button>
										</div>
									</form>
								{:else}
									{#if f.description}
										<p class="summary" data-testid="ai-figure-description">{f.description}</p>
									{/if}
									{#if f.labels.length}
										<p class="kws">
											<span class="visually-hidden">{t.aiText.labels}:</span>
											{#each f.labels as l (l)}<span class="kw">{l}</span>{/each}
										</p>
									{/if}
									{#if f.legend.length}
										<ul class="questions" aria-label={t.aiText.legend}>
											{#each legendLines(f.legend) as l (l)}<li>{l}</li>{/each}
										</ul>
									{/if}
									{#if risky && f.risky}
										<div
											class="held"
											role="group"
											aria-labelledby="ai-risky-h-{f.id}"
											aria-describedby="ai-risky-help-{f.id}"
											data-testid="ai-figure-risky"
										>
											<h4 id="ai-risky-h-{f.id}">{t.aiText.riskyTitle}</h4>
											<p class="muted small" id="ai-risky-help-{f.id}">{t.aiText.riskyHelp}</p>
											{#if f.risky.description}
												<p class="summary" data-testid="ai-risky-description">
													{f.risky.description}
												</p>
											{/if}
											{#if f.risky.labels.length}
												<p class="kws">
													<span class="visually-hidden">{t.aiText.labels}:</span>
													{#each f.risky.labels as l (l)}<span class="kw">{l}</span>{/each}
												</p>
											{/if}
											{#if f.risky.legend.length}
												<ul class="questions" aria-label={t.aiText.legend}>
													{#each legendLines(f.risky.legend) as l (l)}<li>{l}</li>{/each}
												</ul>
											{/if}
										</div>
									{/if}
									<p class="muted small">
										{provenance({
											model: f.model,
											prompt_version: f.prompt_version ?? 0,
											generated_at: f.generated_at ?? 0
										})}{#if f.dropped}
											· {plural(f.dropped, t.aiText.droppedOne, t.aiText.dropped)}{/if}
									</p>
								{/if}
								<div class="actions">
									<a class="btn small" href={figureHref(f)}>
										{fmt(t.aiText.showOnPage, { page: f.page_no })}
									</a>
									{#if f.model && editingFigure !== f.id}
										<button
											type="button"
											class="btn small"
											disabled={busy}
											aria-label="{t.aiText.edit}: {label}"
											onclick={() => startFigureEdit(f)}
										>
											{t.aiText.edit}
										</button>
										{@render statusActions(f.status, label, (s) => setFigureStatus(f, s))}
									{/if}
								</div>
							</li>
						{/each}
					</ul>
				</section>
			{/if}

			{#if ai.skipped.length}
				<section class="section" aria-labelledby="skipped-h" data-testid="ai-skipped">
					<h2 id="skipped-h">{t.aiText.skippedTitle}</h2>
					<ul class="skipped">
						{#each ai.skipped as s (s.page)}
							<li>
								<a href={viewHref(s.page)}>
									{fmt(t.aiText.skippedLine, {
										page: s.page,
										reason: t.aiText.skipped[s.reason]
									})}
								</a>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		{/if}
	{/if}
</div>

<style>
	.back {
		margin: 0 0 0.5rem;
	}

	h1 {
		overflow-wrap: anywhere;
	}

	.small {
		font-size: 13.5px;
	}

	.plain {
		list-style: none;
		margin: 0.5rem 0 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.tools {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.5rem;
		margin-top: 1rem;
	}

	.row-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}

	.lang {
		font-size: 1rem;
		margin: 0;
	}

	h3 {
		font-size: 1rem;
		margin: 0 0 0.4rem;
	}

	.status {
		display: inline-block;
		padding: 0 8px;
		border: 1px solid var(--mh-line);
		border-radius: 999px;
		font-size: 12.5px;
		line-height: 20px;
		color: var(--mh-text-2);
	}

	.status-approved {
		border-color: var(--mh-ok, var(--mh-line));
	}

	.status-held {
		border-color: var(--mh-honey-line);
		background: var(--mh-honey-soft);
		color: var(--mh-honey-deep);
	}

	.held-row {
		border-color: var(--mh-honey-line);
	}

	.held {
		margin: 0.5rem 0;
		padding: 0.5rem 0.75rem;
		border-left: 3px solid var(--mh-honey);
		background: var(--mh-note-bg);
		border-radius: var(--mh-radius-sm);
		min-width: 0;
	}

	.held h4 {
		font-size: 0.95rem;
		margin: 0 0 0.25rem;
	}

	.approve-all {
		flex-direction: column;
		align-items: flex-start;
		margin: 0.5rem 0;
	}

	.approve-all p {
		margin: 0;
	}

	.held-notice {
		margin: 0.75rem 0 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--mh-honey-line);
		background: var(--mh-honey-soft);
		border-radius: var(--mh-radius-sm);
		overflow-wrap: anywhere;
	}

	.hidden-row .summary,
	.hidden-row .kws,
	.hidden-row .questions {
		opacity: 0.6;
		text-decoration: line-through;
	}

	.summary,
	.questions,
	.diff {
		overflow-wrap: anywhere;
	}

	.kws {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}

	.kw {
		padding: 0 8px;
		border-radius: var(--mh-radius-chip);
		background: var(--mh-bg-2, var(--mh-surface));
		border: 1px solid var(--mh-line);
		font-size: 13.5px;
		overflow-wrap: anywhere;
	}

	.questions {
		margin: 0.4rem 0;
		padding-left: 1.2rem;
	}

	.outline {
		margin: 0.4rem 0;
		padding-left: 1.4rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
	}

	.edit {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin-top: 0.5rem;
	}

	ins {
		text-decoration: underline;
		text-decoration-thickness: 2px;
		background: color-mix(in srgb, var(--mh-accent, #2b6) 14%, transparent);
	}

	del {
		background: color-mix(in srgb, #c33 12%, transparent);
	}

	.skipped {
		margin: 0.4rem 0;
		padding-left: 1.2rem;
	}

	.section-head {
		flex-wrap: wrap;
		gap: 0.5rem;
	}
</style>
