<script lang="ts">
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { AiExtraction, AiExtractionAccept, IntervalUnit } from '#lib/api/types.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import TextField from './TextField.svelte';

	/**
	 * The AI's structured extraction for a device: error codes,
	 * maintenance intervals and parts found on its manuals' pages. Editors
	 * only; nothing reaches readers until an editor accepts it, and what is
	 * accepted is the text shown here (the page's words or the editor's edit).
	 */
	let { deviceId, onchange }: { deviceId: number; onchange?: () => void } = $props();

	type Form = {
		code: string;
		meaning: string;
		remedy: string;
		title: string;
		every: string;
		unit: IntervalUnit | '';
		name: string;
		part_number: string;
	};

	let items = $state<AiExtraction[]>([]);
	let forms = $state<Record<number, Form>>({});
	let loadError = $state('');
	let error = $state('');
	let status = $state('');
	let busy = $state<number | null>(null);
	const headingId = $props.id();
	const UNITS: IntervalUnit[] = ['day', 'week', 'month', 'year'];

	function formOf(x: AiExtraction): Form {
		const f = x.fields;
		return {
			code: f.code ?? '',
			meaning: f.meaning ?? '',
			remedy: f.remedy ?? '',
			title: f.title ?? '',
			every: f.every ? String(f.every) : '',
			unit: f.unit ?? '',
			name: f.name ?? '',
			part_number: f.part_number ?? ''
		};
	}

	async function load(id: number) {
		loadError = '';
		try {
			const list = await api().aiExtractions(id);
			items = list.enabled ? list.items : [];
			forms = Object.fromEntries(items.map((x) => [x.id, formOf(x)]));
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.aiExtract.error);
		}
	}

	$effect(() => {
		void load(deviceId);
	});

	function what(x: AiExtraction): string {
		const f = forms[x.id];
		const name =
			x.kind === 'code' ? f?.code : x.kind === 'task' ? f?.title : (f?.name ?? f?.part_number);
		return `${t.aiExtract.kinds[x.kind]} ${name ?? ''}`.trim();
	}

	function href(x: AiExtraction): string {
		return resolve('/view/[doc]', { doc: String(x.document_id) }) + viewerHash(x.page_no);
	}

	function input(x: AiExtraction): AiExtractionAccept | string {
		const f = forms[x.id];
		const base = { generated_at: x.generated_at };
		if (x.kind === 'code') {
			if (!f.code.trim()) return t.aiExtract.needText;
			const code = { ...base, code: f.code, meaning: f.meaning, remedy: f.remedy };
			return x.replaces ? { ...code, replaces: x.replaces.id } : code;
		}
		if (x.kind === 'task') {
			const every = Number(f.every.trim());
			if (!/^\d+$/.test(f.every.trim()) || every < 1 || !f.unit) return t.aiExtract.needInterval;
			return { ...base, device_id: deviceId, title: f.title, every, unit: f.unit };
		}
		return { ...base, device_id: deviceId, name: f.name, part_number: f.part_number };
	}

	async function decide(x: AiExtraction, accept: boolean) {
		error = '';
		status = '';
		const body = accept ? input(x) : null;
		if (typeof body === 'string') {
			error = body;
			return;
		}
		busy = x.id;
		const label = what(x);
		try {
			if (body) await api().acceptAiExtraction(x.id, body);
			else await api().dismissAiExtraction(x.id, x.generated_at);
			items = items.filter((i) => i.id !== x.id);
			if (accept) status = fmt(t.aiExtract.accepted, { what: label });
			onchange?.();
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
			await load(deviceId);
		} finally {
			busy = null;
		}
	}
</script>

{#if loadError}
	<p class="alert" role="alert">{loadError}</p>
{:else if items.length || status}
	<section class="card" aria-labelledby={headingId} data-testid="ai-extractions">
		<h2 id={headingId}>
			<span class="ai-badge">{t.aiExtract.label}</span>
			{t.aiExtract.title}
		</h2>
		<p class="muted">{t.aiExtract.help}</p>
		<p class="visually-hidden" role="status">{status}</p>
		{#if status}<p class="ok-text" aria-hidden="true">{status}</p>{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
		<ul class="list">
			{#each items as x (x.id)}
				{@const f = forms[x.id]}
				<li class="item" data-testid="ai-extraction" data-kind={x.kind}>
					<p class="kind">
						<strong>{t.aiExtract.kinds[x.kind]}</strong>
						<a href={href(x)}>
							{fmt(t.aiExtract.page, { doc: x.document_title, page: x.page_no })}
							<span class="visually-hidden">
								{fmt(t.aiExtract.pageLink, { page: x.page_no, doc: x.document_title })}
							</span>
						</a>
					</p>
					{#if x.replaces}
						<div class="replaces" data-testid="ai-extraction-replaces">
							<p><strong>{t.aiExtract.replaces}</strong></p>
							<p class="muted">{t.aiExtract.replacesHelp}</p>
							<p class="old">
								{x.replaces.code}
								{x.replaces.meaning}{x.replaces.remedy ? ` – ${x.replaces.remedy}` : ''}
							</p>
						</div>
					{/if}
					<figure class="quote">
						<figcaption class="muted">{t.aiExtract.quote}</figcaption>
						<blockquote data-testid="ai-quote">{x.quote}</blockquote>
					</figure>
					{#if f}
						<div class="grid">
							{#if x.kind === 'code'}
								<TextField id="ax-{x.id}-code" label={t.aiExtract.code} bind:value={f.code} />
								<TextField
									id="ax-{x.id}-meaning"
									label={t.aiExtract.meaning}
									bind:value={f.meaning}
								/>
								<TextField id="ax-{x.id}-remedy" label={t.aiExtract.remedy} bind:value={f.remedy} />
							{:else if x.kind === 'task'}
								<TextField
									id="ax-{x.id}-title"
									label={t.aiExtract.taskTitle}
									bind:value={f.title}
								/>
								<TextField
									id="ax-{x.id}-every"
									label={t.aiExtract.every}
									inputmode="numeric"
									bind:value={f.every}
								/>
								<div class="field">
									<label for="ax-{x.id}-unit">{t.aiExtract.unit}</label>
									<select id="ax-{x.id}-unit" bind:value={f.unit}>
										<option value=""></option>
										{#each UNITS as u (u)}
											<option value={u}>{t.maintenance.units[u]}</option>
										{/each}
									</select>
								</div>
							{:else}
								<TextField id="ax-{x.id}-name" label={t.aiExtract.name} bind:value={f.name} />
								<TextField
									id="ax-{x.id}-pn"
									label={t.aiExtract.partNumber}
									bind:value={f.part_number}
								/>
							{/if}
						</div>
					{/if}
					<p class="muted small">{fmt(t.aiExtract.model, { model: x.model_id })}</p>
					<div class="form-actions">
						<button
							type="button"
							class="btn btn-primary"
							disabled={busy !== null}
							data-testid="ai-extraction-accept"
							onclick={() => decide(x, true)}
						>
							{x.replaces ? t.aiExtract.replaceAccept : t.aiExtract.accept}<span
								class="visually-hidden"
							>
								{fmt(t.aiExtract.acceptHidden, { what: what(x) })}
							</span>
						</button>
						<button
							type="button"
							class="btn"
							disabled={busy !== null}
							onclick={() => decide(x, false)}
						>
							{t.aiExtract.dismiss}<span class="visually-hidden">
								{fmt(t.aiExtract.dismissHidden, { what: what(x) })}
							</span>
						</button>
					</div>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	h2 {
		display: flex;
		align-items: center;
		gap: 0.5rem;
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

	.list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.item {
		border-top: 1px solid var(--mh-line);
		padding-top: 0.8rem;
	}

	.kind {
		display: flex;
		flex-wrap: wrap;
		gap: 0.3rem 1rem;
		margin: 0 0 0.4rem;
	}

	.quote {
		margin: 0 0 0.6rem;
	}

	.replaces {
		margin: 0 0 0.6rem;
	}

	.replaces p {
		margin: 0 0 0.2rem;
	}

	.replaces .old {
		text-decoration: line-through;
		overflow-wrap: anywhere;
	}

	.quote blockquote {
		margin: 0.2rem 0 0;
		padding: 0.4rem 0.7rem;
		border-left: 3px solid var(--mh-line);
		overflow-wrap: anywhere;
		white-space: pre-wrap;
	}

	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 14rem), 1fr));
		column-gap: 1rem;
	}

	.small {
		font-size: 0.85rem;
		margin: 0 0 0.4rem;
	}

	.ok-text {
		color: var(--mh-ok);
		margin: 0;
	}
</style>
