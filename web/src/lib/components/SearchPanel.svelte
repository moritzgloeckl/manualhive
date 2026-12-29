<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, isAbort } from '#lib/api/index.ts';
	import type { CodeIndex, SearchHit, SearchResponse } from '#lib/api/types.ts';
	import { looksLikeCode } from '#lib/codes.ts';
	import { debouncedSearch } from '#lib/debounce.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { aiOriginLabel } from '#lib/aitext.ts';
	import { bestMatch, deviceChips, queryVariants, rememberSearch } from '#lib/home.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { deviceLabel, type DeviceInfo } from '#lib/labels.ts';
	import { languageName } from '#lib/languages.ts';
	import { session } from '#lib/session.svelte.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import CodePanel from './CodePanel.svelte';
	import Icon from './Icon.svelte';
	import Snippet from './Snippet.svelte';
	import StateMessage from './StateMessage.svelte';

	/** Wait after the last keystroke before searching. */
	const DEBOUNCE_MS = 200;

	let {
		query = $bindable(''),
		label,
		labelHidden = false,
		placeholder,
		hint = '',
		big = false,
		shortcut = false,
		deviceId,
		scope,
		onunscope,
		devices = new Map(),
		autofocus = false,
		onquery
	}: {
		query?: string;
		label: string;
		/** The label is for screen readers only (the placeholder says it). */
		labelHidden?: boolean;
		placeholder: string;
		/** Quiet text at the right end of the field, e.g. "41 pages in 7 documents". */
		hint?: string;
		/** The 50px home-screen field. */
		big?: boolean;
		/** `/` focuses this field (shows the key). */
		shortcut?: boolean;
		/** Search only this device's documents. */
		deviceId?: number;
		/** The device searched (with `deviceId`): results say "Results in {scope}". */
		scope?: string;
		/** "Search all devices": search everything instead. */
		onunscope?: () => void;
		devices?: Map<number, DeviceInfo>;
		autofocus?: boolean;
		onquery?: (q: string) => void;
	} = $props();

	let status = $state<'idle' | 'loading' | 'done' | 'error'>('idle');
	let response = $state<SearchResponse | null>(null);
	let error = $state('');
	let filter = $state<number | null>(null);
	let input = $state<HTMLInputElement>();
	let results = $state<HTMLElement>();
	const inputId = $props.id();

	/** "Show them": ignore the user's "My language only" for this search. */
	let allLanguages = $state(false);

	/** The cross-device code panel's answer (global search of a code only). */
	let codes = $state<CodeIndex | null>(null);

	const searcher = debouncedSearch<{ r: SearchResponse; codes: CodeIndex | null }>(DEBOUNCE_MS, {
		run: async (q, signal) => {
			const codeLookup =
				deviceId === undefined && looksLikeCode(q)
					? api()
							.codeIndex(q.trim(), signal)
							.catch((e) => {
								if (isAbort(e)) throw e;
								return null; // the panel is a shortcut only
							})
					: Promise.resolve(null);
			const [r, c] = await Promise.all([
				api().search(q, { device: deviceId, allLanguages }, signal),
				codeLookup
			]);
			return { r, codes: c };
		},
		onStart: (q) => {
			status = 'loading';
			// The URL follows the search (debounced), not every keystroke.
			onquery?.(q);
		},
		onResult: (_q, { r, codes: c }) => {
			response = r;
			codes = c && c.devices.length ? c : null;
			filter = null;
			status = 'done';
		},
		onError: (_q, e) => {
			if (isAbort(e) || handleUnauthorized(e)) return;
			error = errorMessage(e, t.search.error);
			status = 'error';
		},
		onClear: () => {
			response = null;
			codes = null;
			status = 'idle';
			onquery?.('');
		}
	});

	onMount(() => {
		if (query.trim()) searcher.flush(query);
	});
	onDestroy(() => searcher.cancel());

	function changed(value: string) {
		query = value;
		searcher.update(value);
	}

	/** Searches for `value` right away (a suggestion or recent search). */
	function searchFor(value: string) {
		query = value;
		searcher.flush(value);
		input?.focus();
	}

	function clear() {
		changed('');
		input?.focus();
	}

	/** Shows (or hides again) pages in other languages. */
	function setAllLanguages(on: boolean) {
		allLanguages = on;
		if (query.trim()) searcher.flush(query);
	}

	function submit(e: SubmitEvent) {
		e.preventDefault();
		if (query.trim()) rememberSearch(query);
		searcher.flush(query);
	}

	function links(): HTMLAnchorElement[] {
		return results ? Array.from(results.querySelectorAll<HTMLAnchorElement>('a.hit')) : [];
	}

	function inputKey(e: KeyboardEvent) {
		if (e.key === 'Escape' && query) {
			e.preventDefault();
			clear();
		} else if (e.key === 'ArrowDown') {
			const first = links()[0];
			if (first) {
				e.preventDefault();
				first.focus();
			}
		}
	}

	function listKey(e: KeyboardEvent) {
		if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
		const all = links();
		const i = all.indexOf(document.activeElement as HTMLAnchorElement);
		if (i < 0) return;
		e.preventDefault();
		if (e.key === 'ArrowDown') all[Math.min(i + 1, all.length - 1)]?.focus();
		else if (i === 0) input?.focus();
		else all[i - 1]?.focus();
	}

	function devicesOf(hit: SearchHit): string | null {
		if (!hit.devices.length) return null;
		return hit.devices
			.map((d) => {
				const info = devices.get(d.id);
				return info ? deviceLabel(info) : d.name;
			})
			.join(', ');
	}

	function href(hit: SearchHit, q: string): string {
		if (hit.document.kind === 'link')
			return resolve('/link/[doc]', { doc: String(hit.document.id) });
		return (
			resolve('/view/[doc]', { doc: String(hit.document.id) }) +
			viewerHash(hit.page, q, hit.ai?.figure)
		);
	}

	const shown = $derived(query.trim() !== '' && response !== null);
	const chips = $derived(response && deviceId === undefined ? deviceChips(response.hits) : []);
	const activeFilter = $derived(chips.some((c) => c.id === filter) ? filter : null);
	const visible = $derived(
		response
			? response.hits.filter(
					(h) => activeFilter === null || h.devices.some((d) => d.id === activeFilter)
				)
			: []
	);
	const best = $derived(bestMatch(visible));
	const others = $derived(best ? visible.filter((h) => h !== best) : visible);
	const variants = $derived(response ? queryVariants(response.query) : []);
	const hiddenCount = $derived(response?.hidden_other_languages ?? 0);
	const preferred = $derived(session.user?.language_only ?? null);
</script>

{#snippet languageLine()}
	{#if hiddenCount > 0}
		<p class="lang-line" data-testid="search-hidden-languages">
			{plural(hiddenCount, t.search.hiddenLanguagesOne, t.search.hiddenLanguages)}
			<button type="button" class="btn btn-ghost small" onclick={() => setAllLanguages(true)}>
				{t.search.showAllLanguages}
			</button>
		</p>
	{:else if allLanguages && preferred}
		<p class="lang-line" data-testid="search-all-languages">
			{t.search.allLanguagesOn}
			<button type="button" class="btn btn-ghost small" onclick={() => setAllLanguages(false)}>
				{fmt(t.search.onlyLanguageAgain, { lang: languageName(preferred) })}
			</button>
		</p>
	{/if}
{/snippet}

<form role="search" class="search" class:big onsubmit={submit}>
	<label for={inputId} class="search-label" class:visually-hidden={labelHidden}>{label}</label>
	<div class="box">
		<span class="glass"><Icon name="search" size={big ? 19 : 17} /></span>
		<!-- svelte-ignore a11y_autofocus -->
		<input
			bind:this={input}
			id={inputId}
			type="search"
			name="q"
			value={query}
			{placeholder}
			{autofocus}
			autocomplete="off"
			autocapitalize="off"
			spellcheck="false"
			enterkeyhint="search"
			aria-controls="{inputId}-results"
			aria-keyshortcuts={shortcut ? '/' : undefined}
			data-global-search={shortcut ? '' : undefined}
			oninput={(e) => changed(e.currentTarget.value)}
			onkeydown={inputKey}
		/>
		{#if query}
			<button type="button" class="clear" onclick={clear} aria-label={t.home.clear}>
				<Icon name="close" size={18} />
			</button>
		{:else}
			{#if hint}<span class="hint">{hint}</span>{/if}
			{#if shortcut}<kbd class="key" aria-hidden="true">/</kbd>{/if}
		{/if}
	</div>
</form>

<div id="{inputId}-results" class="results" bind:this={results}>
	<p class="visually-hidden" role="status" aria-live="polite">
		{#if status === 'loading'}{t.search
				.searching}{:else if status === 'done' && response}{response.total === 0
				? fmt(t.search.none, { q: response.query })
				: plural(response.total, t.search.countOne, t.search.count)}{/if}
	</p>

	{#if status === 'error'}
		<StateMessage kind="error" message={error} onretry={() => searcher.flush(query)} />
	{:else if status === 'loading' && !shown}
		<StateMessage kind="loading" message={t.search.searching} />
	{/if}

	{#if shown && response && status !== 'error'}
		<section aria-labelledby="{inputId}-heading" class:stale={status === 'loading'}>
			<h2 id="{inputId}-heading" class="visually-hidden">{t.search.results}</h2>
			{#if response.indexing}
				<p class="note" data-testid="search-indexing">{t.search.indexing}</p>
			{/if}
			{#if codes && codes.query.trim() === response.query.trim()}
				<CodePanel index={codes} onopen={() => rememberSearch(response!.query)} />
			{/if}
			{#if response.total === 0}
				<div class="none" data-testid="search-none">
					<p class="none-title">{fmt(t.search.none, { q: response.query })}</p>
					{@render languageLine()}
					<p class="muted">{t.search.noneHint}</p>
					{#if variants.length || (deviceId !== undefined && onunscope)}
						<p class="try">
							{#if variants.length}
								<span class="muted">{t.search.tryInstead}</span>
								{#each variants as v (v)}
									<button type="button" class="chip mono" onclick={() => searchFor(v)}>{v}</button>
								{/each}
							{/if}
							{#if deviceId !== undefined && onunscope}
								<button type="button" class="btn small" onclick={onunscope}>
									{t.search.searchEverywhere}
								</button>
							{/if}
						</p>
					{/if}
				</div>
			{:else}
				{#if chips.length > 1}
					<div class="chips" role="group" aria-label={t.search.filter}>
						<button
							type="button"
							class="chip"
							aria-pressed={activeFilter === null}
							onclick={() => (filter = null)}
						>
							{fmt(t.search.all, { count: response.total })}
						</button>
						{#each chips as c (c.id)}
							<button
								type="button"
								class="chip"
								aria-pressed={activeFilter === c.id}
								onclick={() => (filter = c.id)}
							>
								{c.name} <span class="chip-count">{c.count}</span>
							</button>
						{/each}
					</div>
				{/if}
				{#if scope && onunscope}
					<p class="scope-line" data-testid="search-scope">
						{fmt(t.search.resultsIn, { name: scope })}
						<span aria-hidden="true"> · </span>
						<a
							href={resolve('/search') + `?q=${encodeURIComponent(response.query)}`}
							onclick={() => rememberSearch(response!.query)}
						>
							{t.search.searchAllDevices}
						</a>
					</p>
				{/if}
				<p class="count muted" aria-hidden="true">
					{plural(response.total, t.search.countOne, t.search.count)}
				</p>
				{@render languageLine()}
				<!-- svelte-ignore a11y_no_static_element_interactions -->
				<div onkeydown={listKey}>
					{#if best}
						{@const dev = devicesOf(best)}
						<a
							class="hit best"
							href={href(best, response.query)}
							onclick={() => rememberSearch(response!.query)}
							data-testid="best-match"
						>
							<span class="best-label">{t.search.bestMatch}</span>
							<span class="best-title">
								{fmt(t.search.bestTitle, { device: dev ?? best.document.title, page: best.page })}
							</span>
							<Snippet snippet={best.snippet} />
							<span class="best-foot">
								<span class="muted">
									{best.document.title}{#if best.document.newer_version_id}
										· <span class="newer" data-testid="newer-version-badge">
											{t.search.newerVersion}
										</span>{/if}
								</span>
								<span class="open">{t.search.openPage}</span>
							</span>
						</a>
						{#if others.length}
							<h3 class="others">{t.search.otherMatches}</h3>
						{/if}
					{/if}
					{#if others.length}
						<ol class="rows">
							{#each others as hit (`${hit.document.id}:${hit.page}`)}
								{@const dev = devicesOf(hit)}
								<li>
									<a
										class="row-link hit"
										href={href(hit, response.query)}
										onclick={() => rememberSearch(response!.query)}
									>
										<span class="row-title">
											<span>{dev ?? hit.document.title}</span>
											<span class="pageref">
												{fmt(t.search.page, { page: hit.page })}{#if hit.source === 'semantic'}<span
														class="semantic"
														data-testid="semantic-match"
													>
														{t.search.semanticMatch}
													</span><span class="visually-hidden">
														{t.search.semanticMatchHelp}
													</span>{/if}
											</span>
										</span>
										<Snippet snippet={hit.snippet} />
										{#if aiOriginLabel(hit)}
											<span class="ai-origin" data-testid="ai-match">
												{aiOriginLabel(hit)}<span class="visually-hidden">
													. {t.search.aiMatchHelp}
												</span>
											</span>
										{/if}
										<span class="row-sub">
											{dev
												? hit.document.title
												: t.search.unassigned}{#if hit.document.newer_version_id}
												· <span class="newer" data-testid="newer-version-badge">
													{t.search.newerVersion}
												</span>{/if}
										</span>
									</a>
								</li>
							{/each}
						</ol>
					{/if}
				</div>
				{#if response.total > response.hits.length}
					<p class="muted more">
						{fmt(t.search.more, { count: response.total - response.hits.length })}
					</p>
				{/if}
			{/if}
		</section>
	{/if}
</div>

<style>
	/* Found by meaning only: a quiet tag, no colour of its own. */
	.ai-origin {
		display: block;
		margin-top: 2px;
		font-size: 13px;
		font-style: italic;
		color: var(--mh-text-2);
		overflow-wrap: anywhere;
	}
	.semantic {
		display: inline-block;
		margin-left: 6px;
		padding: 0 6px;
		border: 1px solid var(--mh-line);
		border-radius: 999px;
		font-family: var(--mh-font);
		font-size: 12px;
		font-weight: 500;
		line-height: 18px;
		color: var(--mh-text-2);
		white-space: nowrap;
	}

	.newer {
		color: var(--mh-text-2);
		font-weight: 600;
	}

	.lang-line {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px 8px;
		margin: 0 0 8px;
		font-size: 13.5px;
		color: var(--mh-muted);
	}

	.scope-line {
		margin: 0 0 6px;
		font-size: 13.5px;
		color: var(--mh-muted);
	}

	.scope-line a {
		font-weight: 600;
	}

	.search-label {
		display: block;
		font: var(--mh-h2);
		margin-bottom: 8px;
	}

	.box {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 42px;
		padding: 0 6px 0 14px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius);
		box-shadow: var(--mh-shadow);
	}

	.big .box {
		min-height: 50px;
		padding-left: 16px;
		gap: 12px;
		border-color: var(--mh-line);
		box-shadow: 0 1px 2px rgb(35 32 26 / 4%);
	}

	.big .box:hover {
		border-color: var(--mh-field-line);
	}

	/* The ring goes around the whole field (chip, input and buttons). */
	.box:has(input:focus-visible) {
		outline: 2px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	input:focus-visible {
		outline-color: transparent;
	}

	.glass {
		display: grid;
		color: var(--mh-muted);
	}

	input {
		flex: 1;
		min-width: 0;
		min-height: 40px;
		padding: 0;
		border: none;
		background: transparent;
		font-size: 15px;
		font-weight: 500;
	}

	.big input {
		min-height: 48px;
		font-size: 16px;
	}

	@media (pointer: coarse), (max-width: 899.98px) {
		input {
			font-size: 16px;
		}
	}

	/* The clear button replaces the browser's own. */
	input::-webkit-search-cancel-button {
		appearance: none;
	}

	.hint {
		flex: none;
		font-size: 12.5px;
		color: var(--mh-faint);
		white-space: nowrap;
	}

	.key {
		flex: none;
		margin-right: 6px;
		font-size: 12px;
		color: var(--mh-muted);
		background: var(--mh-bg);
		border: 1px solid var(--mh-line);
		border-radius: 5px;
		padding: 1px 7px;
	}

	.clear {
		flex: none;
		width: var(--mh-tap);
		height: var(--mh-tap);
		border: none;
		border-radius: var(--mh-radius-sm);
		background: transparent;
		color: var(--mh-text);
		cursor: pointer;
		display: grid;
		place-items: center;
	}

	.clear:hover {
		background: var(--mh-honey-soft);
	}

	.results {
		margin-top: 14px;
	}

	.row-title {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.25rem 0.6rem;
	}

	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		margin-bottom: 12px;
	}

	.chip-count {
		color: var(--mh-muted);
		font-weight: 500;
	}

	.count {
		margin: 0 0 10px;
		font-size: 13px;
	}

	.note {
		margin: 0 0 12px;
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius-sm);
		padding: 8px 12px;
		font-size: 14px;
	}

	.best {
		display: block;
		margin-bottom: 18px;
		padding: 16px 18px;
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius);
		color: var(--mh-text);
		text-decoration: none;
	}

	.best:hover {
		border-color: var(--mh-honey-deep);
	}

	.best-label {
		display: block;
		font-size: 12.5px;
		font-weight: 600;
		color: var(--mh-honey-deep);
	}

	.best-title {
		display: block;
		margin: 3px 0 4px;
		font-size: 18px;
		font-weight: 700;
		letter-spacing: -0.01em;
	}

	.best-foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		margin-top: 12px;
		font-size: 13.5px;
	}

	.open {
		display: inline-flex;
		align-items: center;
		min-height: 34px;
		padding: 0 14px;
		border-radius: var(--mh-radius-sm);
		background: var(--mh-honey);
		border: 1px solid var(--mh-primary-line);
		color: var(--mh-on-honey);
		font-weight: 600;
	}

	.others {
		margin: 0 4px 8px;
	}

	.none {
		padding: 18px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
	}

	.none p {
		margin: 0;
	}

	.none-title {
		font: var(--mh-h2);
		margin-bottom: 4px !important;
	}

	.try {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
		margin-top: 12px !important;
	}

	.stale {
		opacity: 0.6;
	}

	.more {
		margin-top: 1rem;
	}

	@media (max-width: 520px) {
		.hint {
			display: none;
		}
	}

	@media (pointer: coarse) {
		.key {
			display: none;
		}
	}

	@media (max-width: 899.98px) {
		.key {
			display: none;
		}
	}
</style>
