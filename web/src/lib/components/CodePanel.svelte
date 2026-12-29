<script lang="ts">
	import { resolve } from '$app/paths';
	import type { CodeIndex, CodeIndexGroup } from '#lib/api/types.ts';
	import { devicePhoto } from '#lib/badge.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import HexBadge from './HexBadge.svelte';

	/** Devices shown before "and N more". */
	const MAX_DEVICES = 4;
	/** Cards and page hits shown per device. */
	const MAX_ROWS = 3;

	let { index, onopen }: { index: CodeIndex; onopen?: () => void } = $props();

	const shown = $derived(index.devices.slice(0, MAX_DEVICES));
	const code = $derived(index.query.trim().toUpperCase());
	const headingId = $props.id();

	type Row =
		| { kind: 'card'; card: CodeIndexGroup['cards'][number] }
		| { kind: 'page'; page: CodeIndexGroup['pages'][number] };

	/** A device's cards, then the pages that only mention the code. */
	function rowsOf(g: CodeIndexGroup): Row[] {
		return [
			...g.cards.map((card): Row => ({ kind: 'card', card })),
			...g.pages.map((page): Row => ({ kind: 'page', page }))
		];
	}

	function href(doc: number, page: number, search: string): string {
		return resolve('/view/[doc]', { doc: String(doc) }) + viewerHash(page, search);
	}
</script>

<section class="code-panel" aria-labelledby={headingId} data-testid="code-panel">
	<h2 id={headingId} class="cp-title">
		<span class="visually-hidden">{fmt(t.codes.panelLabel, { code })}</span>
		<span aria-hidden="true">{t.codes.code} <span class="mono">{code}</span></span>
	</h2>
	<ol class="cp-devices">
		{#each shown as g (g.device.id)}
			{@const rows = rowsOf(g)}
			<li class="cp-device" data-testid="code-device" data-device={g.device.name}>
				<a class="cp-dev" href={resolve('/device/[id]', { id: String(g.device.id) })}>
					<HexBadge
						name={g.device.name}
						size={28}
						emoji={g.device.icon_emoji}
						photo={devicePhoto(g.device)}
					/>
					<span class="cp-name">{g.device.name}</span>
					{#if g.device.brand || g.device.model}
						<span class="muted cp-model">
							{g.device.brand ?? ''}
							{#if g.device.model}<span class="mono">{g.device.model}</span>{/if}
						</span>
					{/if}
				</a>
				<ul class="cp-rows">
					{#each rows.slice(0, MAX_ROWS) as row, i (i)}
						<li>
							{#if row.kind === 'card'}
								{@const c = row.card}
								{#if c.document_id && c.page_no}
									<a
										class="cp-row"
										href={href(c.document_id, c.page_no, c.code)}
										onclick={() => onopen?.()}
										data-testid="code-panel-card"
									>
										<span class="mono cp-code">{c.code}</span>
										<span class="cp-text">
											{#if c.meaning}<span class="cp-meaning">{c.meaning}</span>{/if}
											{#if c.remedy}<span class="cp-remedy">{c.remedy}</span>{/if}
										</span>
										<span class="pageref">{fmt(t.codes.page, { page: c.page_no })}</span>
									</a>
								{:else}
									<div class="cp-row" data-testid="code-panel-card">
										<span class="mono cp-code">{c.code}</span>
										<span class="cp-text">
											{#if c.meaning}<span class="cp-meaning">{c.meaning}</span>{/if}
											{#if c.remedy}<span class="cp-remedy">{c.remedy}</span>{/if}
										</span>
									</div>
								{/if}
							{:else}
								{@const p = row.page}
								<a
									class="cp-row cp-mention"
									href={href(p.document.id, p.page, p.raw)}
									onclick={() => onopen?.()}
									data-testid="code-panel-page"
								>
									<span class="cp-text">
										<span>{fmt(t.codes.mentioned, { page: p.page })}</span>
										<span class="muted">{p.document.title}</span>
									</span>
									<span class="pageref">{fmt(t.codes.page, { page: p.page })}</span>
								</a>
							{/if}
						</li>
					{/each}
				</ul>
			</li>
		{/each}
	</ol>
</section>

<style>
	.code-panel {
		margin-bottom: 18px;
		padding: 14px 16px;
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius);
	}

	.cp-title {
		margin: 0 0 10px;
		font: var(--mh-h2);
		color: var(--mh-text);
	}

	.cp-title .mono {
		font-weight: 700;
	}

	.cp-devices,
	.cp-rows {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.cp-devices {
		display: grid;
		gap: 12px;
	}

	.cp-dev {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 8px;
		min-height: 36px;
		color: var(--mh-text);
		font-weight: 600;
		text-decoration: none;
	}

	.cp-dev:hover .cp-name {
		text-decoration: underline;
	}

	.cp-model {
		font-weight: 500;
		font-size: 13px;
	}

	.cp-rows {
		display: grid;
		gap: 6px;
		margin-top: 6px;
	}

	.cp-row {
		display: flex;
		align-items: flex-start;
		gap: 10px;
		min-height: 44px;
		padding: 8px 12px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		color: var(--mh-text);
		text-decoration: none;
	}

	a.cp-row:hover {
		border-color: var(--mh-honey-deep);
	}

	.cp-code {
		flex: none;
		min-width: 3.2em;
		font-size: 16px;
		font-weight: 700;
	}

	.cp-text {
		flex: 1;
		display: grid;
		gap: 2px;
		min-width: 0;
		font-size: 14px;
	}

	.cp-meaning {
		font-weight: 600;
	}

	.cp-remedy {
		color: var(--mh-muted);
	}

	.cp-mention .cp-text {
		color: var(--mh-text);
	}

	.pageref {
		flex: none;
		align-self: center;
	}
</style>
