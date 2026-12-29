<script lang="ts">
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import type { DeviceAnnotation } from '#lib/api/types.ts';
	import { excerpt, linkPage } from '#lib/annotations.ts';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import StateMessage from './StateMessage.svelte';

	// The highlights and sticky notes in a device's documents, each a
	// link into the viewer at its page. Texts are plain text.
	let { deviceId }: { deviceId: number } = $props();

	let list = $state<DeviceAnnotation[] | null>(null);
	let error = $state('');

	async function load(id: number) {
		list = null;
		error = '';
		try {
			list = await api().deviceAnnotations(id);
		} catch (e) {
			if (!handleUnauthorized(e)) error = t.annotations.loadError;
		}
	}

	$effect(() => {
		void load(deviceId);
	});
</script>

<section class="card" aria-labelledby="dev-marks-h" data-testid="device-annotations">
	<h2 id="dev-marks-h">{t.annotations.devicesTitle}</h2>
	{#if error}
		<StateMessage kind="error" message={error} onretry={() => load(deviceId)} />
	{:else if list === null}
		<StateMessage kind="loading" />
	{:else if list.length === 0}
		<p class="muted">{t.annotations.deviceNone}</p>
	{:else}
		<ul class="list">
			{#each list as m (m.id)}
				{@const page = linkPage(m.page_no, m.document_pages)}
				<li data-testid="device-annotation">
					<a href={resolve('/view/[doc]', { doc: String(m.document_id) }) + viewerHash(page)}>
						<span class="where">
							{fmt(t.annotations.devicePage, { title: m.document_title, page: m.page_no })}
						</span>
						{#if m.kind === 'highlight' && m.quote}
							<span class="quote">“{excerpt(m.quote, 100)}”</span>
						{/if}
						{#if m.body}<span class="body">{excerpt(m.body, 140)}</span>{/if}
						<span class="meta">
							{m.kind === 'note' ? t.annotations.noteKind : t.annotations.highlightKind}
							· {m.author ?? t.annotations.unknownAuthor}{#if m.edited_by}
								· {fmt(t.annotations.editedBy, { name: m.edited_by })}{/if}{#if m.private}
								· {t.annotations.onlyYou}{/if}{#if m.approximate}
								· {t.annotations.approximate}{/if}{#if page !== m.page_no}
								· <span data-testid="page-removed">
									{fmt(t.annotations.pageRemoved, { page: m.page_no, last: page })}
								</span>{/if}
						</span>
					</a>
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	a {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-height: 2.75rem;
		padding: 0.5rem 0.7rem;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm, 8px);
		color: inherit;
		text-decoration: none;
	}

	a:hover .where,
	a:focus-visible .where {
		text-decoration: underline;
	}

	.where {
		font-weight: 600;
		color: var(--mh-link, inherit);
	}

	.quote {
		font-style: italic;
		overflow-wrap: anywhere;
	}

	.body {
		overflow-wrap: anywhere;
	}

	.meta {
		font-size: 0.9rem;
		color: var(--mh-text-2);
	}
</style>
