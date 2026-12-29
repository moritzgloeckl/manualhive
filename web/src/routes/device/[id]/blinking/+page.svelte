<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { CodeCard, CodeCardUpdate, DeviceDetail } from '#lib/api/types.ts';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { devicePhoto } from '#lib/badge.ts';
	import { filterCards } from '#lib/codes.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { docTitle } from '#lib/titles.ts';
	import { viewerHash } from '#lib/viewer.ts';

	const LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ'.split('');
	const DIGITS = '1234567890'.split('');
	/** Longest code typed on the keypad. */
	const MAX_TYPED = 8;

	const id = $derived(Number(page.params.id));

	let device = $state<DeviceDetail | null>(null);
	let cards = $state<CodeCard[]>([]);
	let error = $state('');
	let notFound = $state(false);
	let actionError = $state('');
	let typed = $state('');
	let busy = $state(false);
	let showHidden = $state(false);
	/** The card being edited (`'new'`: the add form). */
	let editing = $state<number | 'new' | null>(null);
	let form = $state({ code: '', meaning: '', remedy: '', doc: '', page: '' });
	let formError = $state('');

	let generation = 0;

	async function load(deviceId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		device = null;
		try {
			const a = api();
			const [d, c] = await Promise.all([a.device(deviceId), a.deviceCodes(deviceId)]);
			if (gen !== generation) return;
			device = d;
			cards = c;
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.codes.error);
		}
	}

	$effect(() => {
		void load(id);
	});

	function press(key: string) {
		if (typed.length < MAX_TYPED) typed += key;
	}

	function backspace() {
		typed = typed.slice(0, -1);
	}

	/** A hardware keyboard types on the keypad too (not while editing a card). */
	function windowKey(e: KeyboardEvent) {
		if (e.ctrlKey || e.metaKey || e.altKey) return;
		const target = e.target as HTMLElement | null;
		if (target?.closest('input, textarea, select, [contenteditable="true"]')) return;
		if (/^[a-zA-Z0-9]$/.test(e.key)) {
			e.preventDefault();
			press(e.key.toUpperCase());
		} else if (e.key === 'Backspace') {
			e.preventDefault();
			backspace();
		} else if (e.key === 'Escape' && typed) {
			e.preventDefault();
			typed = '';
		}
	}

	const filtered = $derived(filterCards(cards, typed));
	const hidden = $derived(cards.filter((c) => c.status === 'hidden'));
	const langs = $derived(new Set(cards.map((c) => c.lang).filter(Boolean)));

	function languageName(code: string): string {
		return (t.languages as Record<string, string>)[code] ?? code.toUpperCase();
	}

	function documentOf(card: CodeCard) {
		return device?.documents.find((d) => d.id === card.document_id) ?? null;
	}

	function pageHref(card: CodeCard): string {
		return (
			resolve('/view/[doc]', { doc: String(card.document_id) }) +
			viewerHash(card.page_no ?? 1, card.code)
		);
	}

	function replace(card: CodeCard) {
		cards = cards.map((c) => (c.id === card.id ? card : c));
	}

	async function change(card: CodeCard, update: CodeCardUpdate) {
		busy = true;
		actionError = '';
		try {
			replace(await api().updateCode(card.id, update));
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	async function remove(card: CodeCard) {
		if (!(await confirmDestructive(fmt(t.codes.deleteAsk, { code: card.code }), t.codes.remove)))
			return;
		busy = true;
		actionError = '';
		try {
			await api().deleteCode(card.id);
			cards = cards.filter((c) => c.id !== card.id);
		} catch (e) {
			if (!handleUnauthorized(e)) actionError = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function startEdit(card: CodeCard | null) {
		formError = '';
		if (card) {
			editing = card.id;
			form = {
				code: card.code,
				meaning: card.meaning,
				remedy: card.remedy,
				doc: card.document_id ? String(card.document_id) : '',
				page: card.page_no ? String(card.page_no) : ''
			};
		} else {
			editing = 'new';
			form = {
				code: typed,
				meaning: '',
				remedy: '',
				doc: device?.documents.length === 1 ? String(device.documents[0].id) : '',
				page: ''
			};
		}
	}

	async function save(e: SubmitEvent, card: CodeCard | null) {
		e.preventDefault();
		if (!device) return;
		if (!form.code.trim()) {
			formError = t.codes.codeRequired;
			return;
		}
		const docId = form.doc ? Number(form.doc) : null;
		const pageNo = docId && form.page ? Number(form.page) : null;
		busy = true;
		formError = '';
		try {
			if (card) {
				const update: CodeCardUpdate = {
					code: form.code,
					meaning: form.meaning,
					remedy: form.remedy
				};
				if (card.origin === 'user') {
					update.document_id = docId;
					update.page_no = pageNo;
				}
				replace(await api().updateCode(card.id, update));
			} else {
				const created = await api().createCode(device.id, {
					code: form.code,
					meaning: form.meaning,
					remedy: form.remedy,
					document_id: docId,
					page_no: pageNo
				});
				cards = [...cards, created];
			}
			editing = null;
		} catch (err) {
			if (!handleUnauthorized(err)) formError = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:window onkeydown={windowKey} />

<svelte:head>
	<title>{t.codes.blinking} · {device?.name ?? t.app.loading} · {t.app.name}</title>
</svelte:head>

{#snippet cardForm(card: CodeCard | null)}
	<form class="card-form" onsubmit={(e) => save(e, card)} data-testid="code-form">
		<h3>{card ? fmt(t.codes.editTitle, { code: card.code }) : t.codes.addTitle}</h3>
		<div class="field">
			<label for="code-code">{t.codes.code}</label>
			<input
				id="code-code"
				class="mono"
				bind:value={form.code}
				maxlength="32"
				autocomplete="off"
				autocapitalize="characters"
				required
			/>
		</div>
		<div class="field">
			<label for="code-meaning">{t.codes.meaning}</label>
			<input id="code-meaning" bind:value={form.meaning} maxlength="500" />
		</div>
		<div class="field">
			<label for="code-remedy">{t.codes.remedy}</label>
			<textarea id="code-remedy" bind:value={form.remedy} maxlength="2000" rows="3"></textarea>
		</div>
		{#if (!card || card.origin === 'user') && device && device.documents.length}
			<div class="field-row">
				<div class="field">
					<label for="code-doc">{t.codes.document}</label>
					<select id="code-doc" bind:value={form.doc}>
						<option value="">{t.codes.noDocument}</option>
						{#each device.documents as d (d.id)}
							<option value={String(d.id)}>{docTitle(d, device.name)}</option>
						{/each}
					</select>
				</div>
				{#if form.doc}
					<div class="field page-field">
						<label for="code-page">{t.codes.pageNo}</label>
						<input id="code-page" type="number" min="1" bind:value={form.page} />
					</div>
				{/if}
			</div>
		{/if}
		{#if formError}<p class="alert" role="alert">{formError}</p>{/if}
		<div class="form-actions">
			<button type="submit" class="btn btn-primary" disabled={busy}>{t.codes.save}</button>
			<button type="button" class="btn" onclick={() => (editing = null)}>{t.codes.cancel}</button>
		</div>
	</form>
{/snippet}

{#snippet codeCard(card: CodeCard)}
	{@const doc = documentOf(card)}
	<li class="code-card" data-testid="code-card" data-code={card.code} data-status={card.status}>
		{#if editing === card.id}
			{@render cardForm(card)}
		{:else}
			<div class="cc-top">
				<span class="cc-code mono">{card.code}</span>
				{#if card.status === 'suggested'}
					<span class="tag" title={t.codes.suggestedHint}>{t.codes.suggested}</span>
				{/if}
				{#if langs.size > 1 && card.lang}
					<span class="tag lang">{languageName(card.lang)}</span>
				{/if}
				{#if card.document_id && card.page_no}
					<a class="cc-page pageref" href={pageHref(card)} data-testid="code-page-link">
						{fmt(t.codes.page, { page: card.page_no })}<span class="visually-hidden">
							· {doc ? docTitle(doc, device?.name) : ''}
						</span>
					</a>
				{/if}
			</div>
			{#if card.meaning}<p class="cc-meaning">{card.meaning}</p>{/if}
			{#if card.remedy}<p class="cc-remedy">{card.remedy}</p>{/if}
			{#if session.canEdit}
				<div class="cc-actions">
					{#if card.status === 'suggested'}
						<button
							type="button"
							class="btn small"
							disabled={busy}
							onclick={() => change(card, { status: 'confirmed' })}
						>
							{t.codes.confirm}<span class="visually-hidden">
								{fmt(t.codes.actionHidden, { code: card.code })}
							</span>
						</button>
					{/if}
					{#if card.status === 'hidden'}
						<button
							type="button"
							class="btn small"
							disabled={busy}
							onclick={() => change(card, { status: 'suggested' })}
						>
							{t.codes.restore}<span class="visually-hidden">
								{fmt(t.codes.actionHidden, { code: card.code })}
							</span>
						</button>
					{:else}
						<button type="button" class="btn btn-ghost small" onclick={() => startEdit(card)}>
							{t.codes.edit}<span class="visually-hidden">
								{fmt(t.codes.actionHidden, { code: card.code })}
							</span>
						</button>
						{#if card.origin === 'user'}
							<button
								type="button"
								class="btn btn-ghost small"
								disabled={busy}
								onclick={() => remove(card)}
							>
								{t.codes.remove}<span class="visually-hidden">
									{fmt(t.codes.actionHidden, { code: card.code })}
								</span>
							</button>
						{:else}
							<button
								type="button"
								class="btn btn-ghost small"
								disabled={busy}
								onclick={() => change(card, { status: 'hidden' })}
							>
								{t.codes.hide}<span class="visually-hidden">
									{fmt(t.codes.actionHidden, { code: card.code })}
								</span>
							</button>
						{/if}
					{/if}
				</div>
			{/if}
		{/if}
	</li>
{/snippet}

<div class="blinking">
	{#if notFound}
		<StateMessage kind="empty" title={t.device.notFound} />
		<a class="btn" href={resolve('/browse')}>{t.app.navBrowse}</a>
	{:else if error && !device}
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !device}
		<StateMessage kind="loading" />
	{:else}
		<a class="back" href={resolve('/device/[id]', { id: String(device.id) })}>
			<span aria-hidden="true">‹</span>
			{fmt(t.codes.back, { name: device.name })}
		</a>
		<div class="head">
			<HexBadge
				name={device.name}
				size={44}
				emoji={device.icon_emoji}
				photo={devicePhoto(device)}
			/>
			<div>
				<h1>{t.codes.title}</h1>
				<p class="muted sub">{device.name}</p>
			</div>
		</div>

		<div class="cols">
			<div class="pad-col">
				<div class="display" data-testid="code-display">
					<span class="visually-hidden">{t.codes.typed}:</span>
					<output aria-live="polite" class="mono" class:placeholder={!typed}>
						{typed || t.codes.typeHint}
					</output>
				</div>
				<div class="keypad" role="group" aria-label={t.codes.keypad}>
					<div class="keys letters" role="group" aria-label={t.codes.letters}>
						{#each LETTERS as k (k)}
							<button
								type="button"
								class="key"
								onclick={() => press(k)}
								aria-label={fmt(t.codes.key, { key: k })}
							>
								{k}
							</button>
						{/each}
					</div>
					<div class="keys digits" role="group" aria-label={t.codes.digits}>
						{#each DIGITS as k (k)}
							<button
								type="button"
								class="key"
								onclick={() => press(k)}
								aria-label={fmt(t.codes.key, { key: k })}
							>
								{k}
							</button>
						{/each}
						<button
							type="button"
							class="key wide"
							onclick={backspace}
							disabled={!typed}
							aria-label={t.codes.backspace}
						>
							⌫
						</button>
						<button
							type="button"
							class="key wide clear"
							onclick={() => (typed = '')}
							disabled={!typed}
						>
							{t.codes.clearCode}
						</button>
					</div>
				</div>
			</div>

			<section class="list-col" aria-labelledby="codes-h">
				<div class="section-head">
					<h2 id="codes-h">
						{#if !typed}
							{t.codes.all}
						{:else if filtered.mode === 'exact'}
							{fmt(t.codes.matches, { code: typed })}
						{:else if filtered.mode === 'prefix'}
							{fmt(t.codes.startsWith, { code: typed })}
						{:else}
							{fmt(t.codes.noMatch, { code: typed })}
						{/if}
					</h2>
					{#if session.canEdit && editing !== 'new'}
						<button type="button" class="btn small" onclick={() => startEdit(null)}>
							{t.codes.add}
						</button>
					{/if}
				</div>
				{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
				<p class="visually-hidden" role="status" aria-live="polite">
					{plural(filtered.cards.length, t.codes.countOne, t.codes.count)}
				</p>
				{#if editing === 'new'}
					<div class="code-card">{@render cardForm(null)}</div>
				{/if}
				{#if filtered.cards.length}
					<ul class="cards" data-testid="code-cards">
						{#each filtered.cards as card (card.id)}
							{@render codeCard(card)}
						{/each}
					</ul>
				{:else if typed}
					<div class="card none">
						<a class="btn" href={resolve('/search') + `?q=${encodeURIComponent(typed)}`}>
							{fmt(t.codes.searchManuals, { code: typed })}
						</a>
					</div>
				{:else if !cards.length}
					<div class="card none" data-testid="codes-empty">
						<h3>{t.codes.empty}</h3>
						<p class="muted">{session.canEdit ? t.codes.emptyEditor : t.codes.emptyHint}</p>
					</div>
				{/if}

				{#if session.canEdit && hidden.length}
					<button
						type="button"
						class="btn btn-ghost small hidden-toggle"
						aria-expanded={showHidden}
						onclick={() => (showHidden = !showHidden)}
					>
						{showHidden ? t.codes.hideHidden : fmt(t.codes.showHidden, { count: hidden.length })}
					</button>
					{#if showHidden}
						<h3 class="visually-hidden">{t.codes.hiddenList}</h3>
						<ul class="cards hidden-cards">
							{#each hidden as card (card.id)}
								{@render codeCard(card)}
							{/each}
						</ul>
					{/if}
				{/if}
			</section>
		</div>
	{/if}
</div>

<style>
	.blinking {
		max-width: 1100px;
		padding: 20px 40px 48px;
	}

	.back {
		display: inline-flex;
		gap: 6px;
		align-items: center;
		min-height: 44px;
		font-size: 14px;
		font-weight: 600;
		text-decoration: none;
	}

	.back:hover {
		text-decoration: underline;
	}

	.head {
		display: flex;
		align-items: center;
		gap: 14px;
		margin: 4px 0 18px;
	}

	.head h1 {
		margin: 0;
		font-size: 27px;
		line-height: 1.2;
	}

	.sub {
		margin: 2px 0 0;
	}

	.cols {
		display: grid;
		grid-template-columns: minmax(300px, 380px) 1fr;
		gap: 28px;
		align-items: start;
	}

	.display {
		display: flex;
		align-items: center;
		justify-content: center;
		min-height: 72px;
		margin-bottom: 12px;
		border: 2px solid var(--mh-honey-deep);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
	}

	.display output {
		font-size: 36px;
		letter-spacing: 0.08em;
		color: var(--mh-text);
	}

	.display output.placeholder {
		font: 500 17px var(--mh-font);
		letter-spacing: 0;
		color: var(--mh-faint);
	}

	.keys {
		display: grid;
		gap: 6px;
	}

	.letters {
		grid-template-columns: repeat(7, 1fr);
		margin-bottom: 10px;
	}

	.digits {
		grid-template-columns: repeat(5, 1fr);
	}

	.key {
		min-height: 46px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-surface);
		color: var(--mh-text);
		font: 600 19px var(--mh-mono);
		cursor: pointer;
		touch-action: manipulation;
	}

	.key:hover {
		border-color: var(--mh-field-line);
	}

	.key:active {
		background: var(--mh-honey-soft);
	}

	.key:disabled {
		color: var(--mh-faint);
		cursor: default;
	}

	.digits .wide {
		grid-column: span 2;
	}

	.digits .clear {
		grid-column: span 3;
		font: 600 15px var(--mh-font);
	}

	.section-head h2 {
		font: var(--mh-h2);
	}

	.cards {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 10px;
	}

	.code-card {
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		padding: 14px 16px;
	}

	.code-card[data-status='confirmed'] {
		border-color: var(--mh-honey-line);
	}

	.code-card[data-status='hidden'] {
		background: transparent;
	}

	.cc-top {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 8px;
	}

	.cc-code {
		font-size: 22px;
		font-weight: 700;
	}

	.tag {
		padding: 1px 7px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-chip);
		font-size: 12px;
		color: var(--mh-muted);
	}

	.cc-page {
		margin-left: auto;
		display: inline-flex;
		align-items: center;
		min-height: 44px;
		min-width: 44px;
		justify-content: flex-end;
		font-size: 15px;
	}

	.cc-meaning {
		margin: 6px 0 0;
		font-weight: 600;
	}

	.cc-remedy {
		margin: 4px 0 0;
		color: var(--mh-text);
		white-space: pre-line;
	}

	.cc-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin-top: 10px;
	}

	.none {
		text-align: center;
	}

	.none h3 {
		font: var(--mh-h2);
	}

	.hidden-toggle {
		margin-top: 14px;
	}

	.hidden-cards {
		margin-top: 8px;
	}

	.card-form h3 {
		margin: 0 0 10px;
		font: var(--mh-h2);
	}

	.field {
		display: grid;
		gap: 4px;
		margin-bottom: 10px;
	}

	.field label {
		font-size: 13.5px;
		font-weight: 600;
	}

	.field input,
	.field textarea,
	.field select {
		min-height: var(--mh-tap);
		padding: 8px 10px;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-surface);
		color: var(--mh-text);
		font: inherit;
	}

	.field-row {
		display: flex;
		gap: 10px;
		flex-wrap: wrap;
	}

	.field-row .field {
		flex: 1 1 200px;
	}

	.field-row .page-field {
		flex: 0 0 90px;
	}

	.form-actions {
		display: flex;
		gap: 8px;
	}

	@media (max-width: 899px) {
		.blinking {
			padding: 12px 16px 32px;
		}

		.cols {
			grid-template-columns: 1fr;
			gap: 18px;
		}

		.head h1 {
			font-size: 22px;
		}
	}
</style>
