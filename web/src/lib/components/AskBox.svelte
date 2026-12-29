<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, isAbort } from '#lib/api/index.ts';
	import {
		SOURCES_CHANGED,
		applyEvent,
		citationSearch,
		newTurn,
		sentenceParts,
		turnState,
		type AskCitation,
		type AskInput,
		type AskPage,
		type AskStatus,
		type AskTurn
	} from '#lib/ask.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import Snippet from './Snippet.svelte';

	let {
		deviceId,
		narrow = false
	}: {
		/** Ask about this device's manuals only (else all manuals). */
		deviceId?: number;
		/** A short placeholder (phones). */
		narrow?: boolean;
	} = $props();

	/** The longest question the server takes. */
	const MAX_CHARS = 500;

	const uid = $props.id();
	let status = $state<AskStatus | null>(null);
	let question = $state('');
	let followUp = $state('');
	let turns = $state<AskTurn[]>([]);
	let streaming = $state(false);
	let formError = $state('');
	let rateError = $state('');
	let controller: AbortController | null = null;

	onMount(async () => {
		// The home network's guests cannot ask (it is AI, for household members).
		if (!session.user || session.lan) return;
		try {
			status = await api().askStatus();
		} catch (e) {
			handleUnauthorized(e);
			status = null;
		}
	});

	onDestroy(() => controller?.abort());

	const shown = $derived(status?.available === true && session.user !== null && !session.lan);
	const last = $derived(turns.length ? turns[turns.length - 1] : null);
	const canFollowUp = $derived(
		!streaming &&
			last !== null &&
			last.answerId !== null &&
			last.done !== null &&
			last.done.verdict !== 'error'
	);

	async function run(input: AskInput, append: boolean) {
		formError = '';
		rateError = '';
		controller?.abort();
		const ctrl = new AbortController();
		controller = ctrl;
		const turn = newTurn(input.question);
		turns = append ? [...turns, turn] : [turn];
		const index = turns.length - 1;
		streaming = true;
		try {
			await api().ask(
				input,
				(e) => {
					if (controller !== ctrl) return;
					turns[index] = applyEvent(turns[index], e);
				},
				ctrl.signal
			);
		} catch (e) {
			if (isAbort(e)) return;
			if (handleUnauthorized(e)) return;
			if (controller === ctrl) turns[index] = { ...turns[index], error: errorMessage(e) };
		} finally {
			if (controller === ctrl) {
				streaming = false;
				controller = null;
			}
		}
	}

	function submit(e: SubmitEvent) {
		e.preventDefault();
		const q = question.trim();
		if (!q) return;
		if (q.length > MAX_CHARS) {
			formError = t.ask.tooLong;
			return;
		}
		void run({ question: q, device_id: deviceId }, false);
	}

	function submitFollowUp(e: SubmitEvent) {
		e.preventDefault();
		const q = followUp.trim();
		if (!q || !last?.answerId) return;
		if (q.length > MAX_CHARS) {
			formError = t.ask.tooLong;
			return;
		}
		followUp = '';
		void run({ question: q, follow_up_of: last.answerId }, true);
	}

	function stop() {
		controller?.abort();
		controller = null;
		streaming = false;
	}

	function reset() {
		stop();
		turns = [];
		question = '';
		followUp = '';
		formError = '';
	}

	async function rate(i: number, helpful: boolean) {
		const turn = turns[i];
		if (turn.answerId === null) return;
		rateError = '';
		try {
			await api().rateAnswer(turn.answerId, helpful);
			turns[i] = { ...turn, rating: helpful };
		} catch (e) {
			if (handleUnauthorized(e)) return;
			rateError = errorMessage(e, t.ask.rateError);
		}
	}

	function titleOf(p: AskPage): string {
		return p.document.title;
	}

	function pageHref(p: AskPage): string {
		return resolve('/view/[doc]', { doc: String(p.document.id) }) + viewerHash(p.page);
	}

	function citationHref(c: AskCitation): string {
		return (
			resolve('/view/[doc]', { doc: String(c.document_id) }) + viewerHash(c.page, citationSearch(c))
		);
	}

	function citationLabel(turn: AskTurn, c: AskCitation): string {
		const p = turn.pages.find((x) => x.n === c.n);
		return fmt(t.ask.cite, {
			page: c.page,
			title: p ? titleOf(p) : `#${c.document_id}`,
			n: c.n
		});
	}

	function pagesOnlyText(reason: string | null | undefined): string {
		const m = t.ask.pagesOnly as Record<string, string>;
		return (reason && m[reason]) || m.no_chat_model;
	}
</script>

{#if shown}
	<section class="ask card" aria-labelledby="{uid}-h" data-testid="ask">
		<h2 id="{uid}-h">{deviceId === undefined ? t.ask.title : t.ask.titleDevice}</h2>
		<form class="ask-form" onsubmit={submit}>
			<label class="visually-hidden" for="{uid}-q">{t.ask.label}</label>
			<input
				id="{uid}-q"
				type="text"
				name="question"
				autocomplete="off"
				enterkeyhint="send"
				maxlength={MAX_CHARS + 50}
				placeholder={narrow ? t.ask.placeholderShort : t.ask.placeholder}
				bind:value={question}
			/>
			{#if streaming}
				<button type="button" class="btn" onclick={stop}>{t.ask.stop}</button>
			{:else}
				<button type="submit" class="btn btn-primary" disabled={!question.trim()}>
					{t.ask.submit}
				</button>
			{/if}
		</form>
		{#if formError}<p class="form-error" role="alert">{formError}</p>{/if}

		{#each turns as turn, i (i)}
			{@const state = turnState(turn, streaming && i === turns.length - 1)}
			<article class="turn" aria-busy={state === 'waiting' || state === 'answering'}>
				{#if turns.length > 1 || i > 0}
					<h3 class="question">{turn.question}</h3>
				{/if}
				{#if state === 'waiting'}
					<p class="status" role="status">
						<span class="spinner" aria-hidden="true"></span>{t.ask.finding}
					</p>
				{/if}

				{#if turn.pages.length}
					<div class="pages">
						<h4>{t.ask.pagesTitle}</h4>
						<ol class="page-list" data-testid="ask-pages">
							{#each turn.pages as p (p.n)}
								<li>
									<a class="page" href={pageHref(p)}>
										<span class="n" aria-hidden="true">{p.n}</span>
										<span class="page-text">
											<span class="page-title">
												{titleOf(p)}
												<span class="pageref">{fmt(t.ask.page, { page: p.page })}</span>
											</span>
											<span class="snip"><Snippet snippet={p.snippet} /></span>
										</span>
									</a>
								</li>
							{/each}
						</ol>
					</div>
				{/if}

				<div class="answer" aria-live="polite" data-testid="ask-answer" data-state={state}>
					{#if state === 'answering' && !turn.sentences.length}
						<p class="status"><span class="spinner" aria-hidden="true"></span>{t.ask.answering}</p>
					{/if}
					{#if turn.sentences.length}
						<h4>{t.ask.answerTitle}</h4>
						<p class="sentences">
							{#each turn.sentences as s, k (k)}
								{@const parts = sentenceParts(s.text)}
								<span class="sentence">
									{parts.body}
									{#each s.citations as c (c.n)}
										<a
											class="cite"
											href={citationHref(c)}
											aria-label={citationLabel(turn, c)}
											data-testid="ask-citation"
										>
											{c.n}
										</a>
									{/each}{parts.end}
								</span>
							{/each}
						</p>
						<p class="ai-note">{t.ask.aiNote}</p>
						{#if turn.done && turn.done.removed > 0 && state === 'answered'}
							<p class="ai-note">
								{plural(turn.done.removed, t.ask.removedOne, t.ask.removed)}
							</p>
						{/if}
					{/if}
					{#if state === 'refused'}
						<div class="refused" data-testid="ask-refused">
							<p class="refused-title"><strong>{t.ask.refusedTitle}</strong></p>
							<p>{turn.pages.length ? t.ask.refusedText : t.ask.refusedNoPages}</p>
						</div>
					{:else if state === 'pages_only'}
						<p class="muted" data-testid="ask-pages-only">{pagesOnlyText(turn.done?.reason)}</p>
					{:else if state === 'cancelled'}
						<p class="muted">{t.ask.cancelled}</p>
					{:else if state === 'error'}
						<p class="form-error" role="alert">
							{turn.error ||
								(turn.done?.reason === SOURCES_CHANGED ? t.ask.sourcesChanged : t.ask.error)}
						</p>
					{/if}
				</div>

				{#if turn.done && turn.answerId !== null && (state === 'answered' || state === 'refused')}
					<div class="rate">
						{#if turn.rating === null}
							<span class="muted" id="{uid}-rate-{i}">{t.ask.rateQuestion}</span>
							<span class="rate-buttons" role="group" aria-labelledby="{uid}-rate-{i}">
								<button type="button" class="btn small" onclick={() => rate(i, true)}>
									{t.ask.helpful}
								</button>
								<button type="button" class="btn small" onclick={() => rate(i, false)}>
									{t.ask.notHelpful}
								</button>
							</span>
						{:else}
							<span class="muted" role="status">{t.ask.thanks}</span>
						{/if}
					</div>
				{/if}
			</article>
		{/each}
		{#if rateError}<p class="form-error" role="alert">{rateError}</p>{/if}

		{#if canFollowUp}
			<form class="ask-form follow" onsubmit={submitFollowUp}>
				<label class="visually-hidden" for="{uid}-f">{t.ask.followUpLabel}</label>
				<input
					id="{uid}-f"
					type="text"
					name="follow-up"
					autocomplete="off"
					enterkeyhint="send"
					maxlength={MAX_CHARS + 50}
					placeholder={t.ask.followUpPlaceholder}
					bind:value={followUp}
				/>
				<button type="submit" class="btn" disabled={!followUp.trim()}>{t.ask.followUp}</button>
			</form>
			<button type="button" class="btn btn-ghost small" onclick={reset}>{t.ask.newQuestion}</button>
		{/if}
	</section>
{/if}

<style>
	.ask {
		display: grid;
		gap: 12px;
		min-width: 0;
	}

	.ask h2 {
		margin: 0;
		font: var(--mh-h3);
	}

	h4 {
		margin: 0 0 6px;
		font-size: 13px;
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--mh-muted);
	}

	.ask-form {
		display: flex;
		gap: 8px;
		min-width: 0;
	}

	.ask-form input {
		flex: 1;
		min-width: 0;
		min-height: var(--mh-tap);
		padding: 0 12px;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
		font-size: 16px;
	}

	.turn {
		display: grid;
		gap: 10px;
		min-width: 0;
		padding-top: 10px;
		border-top: 1px solid var(--mh-line);
	}

	.question {
		margin: 0;
		font-size: 15px;
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.status {
		display: flex;
		align-items: center;
		gap: 8px;
		margin: 0;
		color: var(--mh-muted);
	}

	.spinner {
		width: 14px;
		height: 14px;
		border: 2px solid var(--mh-line);
		border-top-color: var(--mh-honey-deep);
		border-radius: 50%;
		animation: spin 0.9s linear infinite;
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.spinner {
			animation: none;
		}
	}

	.page-list {
		display: grid;
		gap: 6px;
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.page {
		display: flex;
		gap: 10px;
		min-height: var(--mh-tap);
		padding: 8px 10px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		color: inherit;
		text-decoration: none;
	}

	.page:hover {
		background: var(--mh-row-hover);
	}

	.n {
		flex: none;
		display: grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		background: var(--mh-honey-soft);
		font-size: 12px;
		font-weight: 700;
	}

	.page-text {
		display: grid;
		min-width: 0;
	}

	.page-title {
		font-weight: 600;
		overflow-wrap: anywhere;
	}

	.pageref {
		margin-left: 6px;
		font-weight: 500;
		color: var(--mh-muted);
	}

	.snip {
		display: -webkit-box;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		-webkit-box-orient: vertical;
		overflow: hidden;
		font-size: 13.5px;
		color: var(--mh-text-2);
		overflow-wrap: anywhere;
	}

	.sentences {
		margin: 0;
		line-height: 1.6;
		overflow-wrap: anywhere;
	}

	.sentence + .sentence {
		margin-left: 0.3em;
	}

	.cite {
		display: inline-grid;
		place-items: center;
		min-width: 24px;
		min-height: 24px;
		margin-left: 3px;
		padding: 0 4px;
		border: 1px solid var(--mh-honey-line);
		border-radius: 999px;
		background: var(--mh-honey-soft);
		font-size: 12px;
		font-weight: 700;
		line-height: 1;
		color: var(--mh-text);
		text-decoration: none;
		vertical-align: 1px;
	}

	.cite:hover {
		border-color: var(--mh-honey-deep);
	}

	.ai-note {
		margin: 6px 0 0;
		font-size: 13px;
		font-style: italic;
		color: var(--mh-muted);
	}

	.refused {
		padding: 10px 12px;
		border: 1px solid var(--mh-note-line);
		border-radius: var(--mh-radius);
		background: var(--mh-note-bg);
	}

	.refused p {
		margin: 0;
	}

	.refused-title {
		margin-bottom: 4px !important;
	}

	.rate {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
		font-size: 14px;
	}

	.rate-buttons {
		display: flex;
		gap: 6px;
	}

	.form-error {
		margin: 0;
		color: var(--mh-danger);
	}

	.follow {
		margin-top: 4px;
	}
</style>
