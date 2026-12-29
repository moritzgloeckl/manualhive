<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '#lib/api/index.ts';
	import type {
		ShareLink,
		ShareLinkCreated,
		ShareLinkKind,
		ShareLinkList,
		ShareLinkViews,
		ShareTarget
	} from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import {
		DEFAULT_DAYS,
		MAX_NOTE_CHARS,
		expiryChoices,
		shareInput,
		shareUrl,
		sortLinks
	} from '#lib/sharelinks.ts';
	import { appRoot } from '#lib/stickers.ts';

	// Share links made for one device, location or space: create
	// (shown once), list with status, expiry and views, revoke, view log.
	// On a device, the same box makes technician passes: one repair
	// visit, at most 14 days, with a note. Hidden for anyone who cannot make
	// them there (readers, other spaces).

	let {
		target,
		intro,
		level = 2
	}: { target: ShareTarget; intro: string; level?: 2 | 3 } = $props();

	const key = $derived(
		'device' in target
			? `device-${target.device}`
			: 'location' in target
				? `location-${target.location}`
				: `space-${target.space}`
	);

	let list = $state<ShareLinkList | null>(null);
	let hidden = $state(false);
	let loadError = $state('');

	let recipient = $state('');
	let kind = $state<ShareLinkKind>('share');
	let note = $state('');
	let days = $state<number>(DEFAULT_DAYS);
	let includeFiles = $state(false);
	let allowDownload = $state(false);
	let submitted = $state(false);
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');
	let created = $state<{ data: ShareLinkCreated; url: string | null } | null>(null);
	let copied = $state(false);
	let log = $state<ShareLinkViews | null>(null);
	let logError = $state('');

	const isDevice = $derived('device' in target);
	const technician = $derived(isDevice && kind === 'technician');
	const maxNote = $derived(list?.max_note_chars ?? MAX_NOTE_CHARS);
	const recipientError = $derived(
		submitted && !recipient.trim() ? t.shareLinks.recipientRequired : ''
	);
	const noteError = $derived(
		technician && note.trim().length > maxNote
			? fmt(t.shareLinks.noteTooLong, { max: maxNote })
			: ''
	);
	const choices = $derived(expiryChoices(technician ? 'technician' : 'share'));
	const links = $derived(list ? sortLinks(list.links) : []);

	const when = (ms: number) =>
		new Date(ms).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

	async function load() {
		loadError = '';
		try {
			list = await api().shareLinks(target);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 403 || e.status === 404)) {
				hidden = true;
			} else {
				loadError = errorMessage(e);
			}
		}
	}

	onMount(() => {
		if (!session.canEdit || session.lan || session.readerDevice) {
			hidden = true;
			return;
		}
		void load();
	});

	async function create(e: SubmitEvent) {
		e.preventDefault();
		submitted = true;
		error = '';
		notice = '';
		if (!recipient.trim()) {
			document.getElementById(`${key}-recipient`)?.focus();
			return;
		}
		if (noteError) {
			document.getElementById(`${key}-note`)?.focus();
			return;
		}
		busy = true;
		try {
			const data = await api().createShareLink(
				shareInput(target, {
					recipient,
					days,
					includeFiles,
					allowDownload,
					kind: technician ? 'technician' : 'share',
					note
				})
			);
			const root = appRoot(window.location.href, resolve('/'));
			created = { data, url: shareUrl(data, root) };
			copied = false;
			recipient = '';
			note = '';
			submitted = false;
			includeFiles = false;
			allowDownload = false;
			days = DEFAULT_DAYS;
			await load();
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		} finally {
			busy = false;
		}
	}

	async function copy(text: string) {
		copied = false;
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
		} catch {
			const el = document.getElementById(`${key}-url`);
			if (el) window.getSelection()?.selectAllChildren(el);
		}
	}

	async function revoke(link: ShareLink) {
		const ok = await confirmDestructive(
			`${fmt(t.shareLinks.revokeTitle, { name: link.recipient })} ${t.shareLinks.revokeBody}`,
			t.shareLinks.revoke
		);
		if (!ok) return;
		error = '';
		notice = '';
		try {
			await api().revokeShareLink(link.id);
			if (created?.data.link.id === link.id) created = null;
			notice = fmt(t.shareLinks.revoked, { name: link.recipient });
			await load();
		} catch (err) {
			if (!handleUnauthorized(err)) error = errorMessage(err);
		}
	}

	async function toggleLog(link: ShareLink) {
		logError = '';
		if (log?.link.id === link.id) {
			log = null;
			return;
		}
		try {
			log = await api().shareLinkViews(link.id);
		} catch (err) {
			if (!handleUnauthorized(err)) logError = errorMessage(err);
		}
	}

	function kindChanged() {
		if (!choices.includes(days as (typeof choices)[number])) days = DEFAULT_DAYS;
	}

	function what(l: ShareLink): string {
		if (!l.include_files) return t.shareLinks.notesOnly;
		return l.allow_download
			? `${t.shareLinks.files}, ${t.shareLinks.download}`
			: t.shareLinks.files;
	}
</script>

{#if !hidden}
	<section class="card share" aria-labelledby="{key}-share-h" data-testid="share-links">
		<svelte:element this={`h${level}`} id="{key}-share-h">{t.shareLinks.title}</svelte:element>
		<p class="muted small">{intro}</p>
		{#if loadError}
			<StateMessage kind="error" message={loadError} onretry={load} />
		{:else if !list}
			<StateMessage kind="loading" />
		{:else}
			{#if !list.enabled}
				<p class="muted small" data-testid="share-links-off">
					{session.isAdmin ? t.shareLinks.offAdmin : t.shareLinks.off}
				</p>
			{:else}
				<form class="create" onsubmit={create} novalidate>
					{#if isDevice}
						<fieldset class="kinds">
							<legend>{t.shareLinks.kindLegend}</legend>
							{#each ['share', 'technician'] as const as k (k)}
								<label class="check">
									<input
										type="radio"
										name="{key}-kind"
										value={k}
										bind:group={kind}
										onchange={kindChanged}
									/>
									<span>
										<strong>{t.shareLinks.kinds[k]}</strong><br />
										<span class="muted small">{t.shareLinks.kindHelp[k]}</span>
									</span>
								</label>
							{/each}
						</fieldset>
					{/if}
					<TextField
						id="{key}-recipient"
						label={t.shareLinks.recipient}
						help={technician ? t.shareLinks.technicianRecipientHelp : t.shareLinks.recipientHelp}
						error={recipientError}
						autocomplete="off"
						maxlength={100}
						bind:value={recipient}
					/>
					<div class="field">
						<label for="{key}-days">{t.shareLinks.expiry}</label>
						<select id="{key}-days" bind:value={days}>
							{#each choices as d (d)}
								<option value={d}>{t.shareLinks.days[d]}</option>
							{/each}
						</select>
					</div>
					{#if technician}
						<TextField
							id="{key}-note"
							label={t.shareLinks.note}
							help={fmt(t.shareLinks.noteHelp, { max: maxNote })}
							error={noteError}
							multiline
							bind:value={note}
						/>
					{/if}
					<label class="check">
						<input
							type="checkbox"
							bind:checked={includeFiles}
							aria-describedby="{key}-files-help"
							onchange={() => {
								if (!includeFiles) allowDownload = false;
							}}
						/>
						{t.shareLinks.includeFiles}
					</label>
					<p class="muted small help" id="{key}-files-help">{t.shareLinks.includeFilesHelp}</p>
					<label class="check">
						<input
							type="checkbox"
							bind:checked={allowDownload}
							disabled={!includeFiles}
							aria-describedby="{key}-dl-help"
						/>
						{t.shareLinks.allowDownload}
					</label>
					<p class="muted small help" id="{key}-dl-help">{t.shareLinks.allowDownloadHelp}</p>
					<div>
						<button type="submit" class="btn btn-primary" disabled={busy}>
							{busy
								? t.shareLinks.creating
								: technician
									? t.shareLinks.createPass
									: t.shareLinks.create}
						</button>
					</div>
				</form>
			{/if}

			{#if created}
				<div class="secret" role="status" data-testid="share-link-created">
					<p>
						<strong>
							{fmt(
								created.data.link.kind === 'technician'
									? t.shareLinks.passCreated
									: t.shareLinks.created,
								{ name: created.data.link.recipient }
							)}
						</strong>
					</p>
					{#if created.url}
						<div class="copyrow">
							<code
								id="{key}-url"
								class="value"
								data-testid="share-link-url"
								aria-label={fmt(t.shareLinks.linkLabel, { name: created.data.link.recipient })}
							>
								{created.url}
							</code>
							<button type="button" class="btn" onclick={() => copy(created!.url!)}>
								{copied ? t.shareLinks.copied : t.shareLinks.copy}
							</button>
						</div>
					{:else}
						<p class="warning">{fmt(t.shareLinks.noUrl, { path: created.data.path })}</p>
					{/if}
					{#if created.url && !created.data.public_base_url_set}
						<p class="muted small" data-testid="share-link-no-public-url">
							{t.shareLinks.noPublicAddress}
						</p>
					{/if}
					<button type="button" class="btn btn-ghost" onclick={() => (created = null)}>
						{t.shareLinks.done}
					</button>
				</div>
			{/if}
			{#if error}<p class="alert" role="alert">{error}</p>{/if}
			{#if notice}<p class="notice" role="status">{notice}</p>{/if}

			<svelte:element this={`h${level + 1}`} class="list-h">
				{t.shareLinks.listTitle}
			</svelte:element>
			{#if !links.length}
				<p class="muted small">{t.shareLinks.none}</p>
			{:else}
				<ul class="links" data-testid="share-link-list">
					{#each links as l (l.id)}
						<li data-testid="share-link-{l.id}">
							<div class="row">
								<div class="who">
									<strong>{l.recipient}</strong>
									{#if l.kind === 'technician'}
										<span class="chip kind" data-testid="share-link-kind">
											{t.shareLinks.technicianChip}
										</span>
									{/if}
									<span class="chip {l.status}">{t.shareLinks.status[l.status]}</span>
								</div>
								<div class="actions">
									<button
										type="button"
										class="btn btn-ghost"
										aria-expanded={log?.link.id === l.id}
										onclick={() => toggleLog(l)}
									>
										{log?.link.id === l.id ? t.shareLinks.hideLog : t.shareLinks.showLog}
									</button>
									{#if l.status === 'active'}
										<button
											type="button"
											class="btn danger"
											aria-label="{t.shareLinks.revoke}: {l.recipient}"
											onclick={() => revoke(l)}
										>
											{t.shareLinks.revoke}
										</button>
									{/if}
								</div>
							</div>
							<p class="muted small meta">
								{#if l.status === 'revoked' && l.revoked_at}
									{fmt(t.shareLinks.revokedAt, { date: when(l.revoked_at) })}
								{:else if l.status === 'expired'}
									{fmt(t.shareLinks.expired, { date: when(l.expires_at) })}
								{:else}
									{fmt(t.shareLinks.expires, { date: when(l.expires_at) })}
								{/if}
								· {what(l)} ·
								{plural(l.view_count, t.shareLinks.viewsOne, t.shareLinks.views)},
								{l.last_view_at
									? fmt(t.shareLinks.lastView, { date: when(l.last_view_at) })
									: t.shareLinks.neverViewed}
							</p>
							{#if log?.link.id === l.id}
								<div class="log" data-testid="share-link-log">
									{#if !log.views.length}
										<p class="muted small">{t.shareLinks.logEmpty}</p>
									{:else}
										<table>
											<caption class="visually-hidden">
												{fmt(t.shareLinks.logTitle, { name: l.recipient })}
											</caption>
											<thead>
												<tr>
													<th scope="col">{t.shareLinks.logWhen}</th>
													<th scope="col">{t.shareLinks.logWhat}</th>
													<th scope="col">{t.shareLinks.logClient}</th>
												</tr>
											</thead>
											<tbody>
												{#each log.views as v, i (i)}
													<tr>
														<td>{when(v.at)}</td>
														<td>{t.shareLinks.what[v.what]}</td>
														<td>{v.browser}, {v.os}</td>
													</tr>
												{/each}
											</tbody>
										</table>
									{/if}
								</div>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
			{#if logError}<p class="alert" role="alert">{logError}</p>{/if}
		{/if}
	</section>
{/if}

<style>
	.share {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 1rem;
		margin: 1rem 0;
	}

	.share :global(h2),
	.share :global(h3) {
		margin: 0;
		font-size: var(--mh-h2, 15px);
		font-weight: 600;
	}

	.share :global(.list-h) {
		margin-top: 0.75rem;
		font-size: var(--mh-body, 14px);
	}

	.small {
		font-size: 0.9rem;
	}

	.create {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
	}

	.field label {
		font-weight: 600;
	}

	.kinds {
		border: 0;
		margin: 0 0 0.25rem;
		padding: 0;
	}

	.kinds legend {
		font-weight: 600;
		padding: 0;
		margin-bottom: 0.2rem;
	}

	.kinds .check {
		align-items: flex-start;
		padding: 0.35rem 0;
	}

	.kinds input {
		margin-top: 0.2rem;
	}

	select {
		font: inherit;
		min-height: 44px;
		padding: 0.4rem 0.6rem;
		border: 1px solid var(--mh-field-line);
		border-radius: var(--mh-radius-sm);
		background: var(--mh-surface);
		color: var(--mh-text);
		max-width: 20rem;
	}

	@media (pointer: coarse), (max-width: 899.98px) {
		select {
			font-size: max(16px, 1rem);
		}
	}

	.help {
		margin: -0.4rem 0 0.25rem 1.9rem;
	}

	.copyrow {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}

	.value {
		font-family: var(--mh-mono);
		background: var(--mh-surface-2, var(--mh-surface));
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		padding: 0.4rem 0.6rem;
		overflow-wrap: anywhere;
		max-width: 100%;
	}

	.secret {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.4rem;
		margin-top: 0.5rem;
	}

	.links {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.links li {
		padding: 0.5rem 0;
		border-bottom: 1px solid var(--mh-line);
	}

	.row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}

	.who {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		overflow-wrap: anywhere;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.4rem;
	}

	.meta {
		margin: 0.25rem 0 0;
	}

	.chip {
		display: inline-block;
		padding: 0.1rem 0.5rem;
		border-radius: var(--mh-radius-chip);
		border: 1px solid var(--mh-line);
		font-size: 0.85rem;
		font-weight: 600;
	}

	.chip.active {
		color: var(--mh-ok);
	}

	.chip.kind {
		color: var(--mh-text);
		background: var(--mh-honey-soft);
		border-color: var(--mh-honey-line);
	}

	.chip.revoked,
	.chip.expired {
		color: var(--mh-muted);
	}

	.warning {
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
		margin: 0;
		border: 1px solid var(--mh-honey-line);
		border-left-width: 4px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.log {
		overflow-x: auto;
		margin-top: 0.4rem;
	}

	table {
		border-collapse: collapse;
		font-size: 0.9rem;
		width: 100%;
	}

	th,
	td {
		text-align: left;
		padding: 0.3rem 0.5rem 0.3rem 0;
		border-bottom: 1px solid var(--mh-line);
	}
</style>
