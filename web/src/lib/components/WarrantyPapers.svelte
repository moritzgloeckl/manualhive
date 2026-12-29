<script lang="ts">
	import { api } from '#lib/api/index.ts';
	import type { Attachment, AttachmentKind } from '#lib/api/types.ts';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import StateMessage from './StateMessage.svelte';

	let { deviceId, canEdit }: { deviceId: number; canEdit: boolean } = $props();

	let items = $state<Attachment[] | null>(null);
	let loadError = $state('');
	let error = $state('');
	let busy = $state<AttachmentKind | null>(null);
	let redact = $state(false);
	const headingId = $props.id();

	const receipts = $derived((items ?? []).filter((a) => a.kind === 'receipt'));
	const cards = $derived((items ?? []).filter((a) => a.kind === 'warranty_card'));
	const nameplates = $derived((items ?? []).filter((a) => a.kind === 'nameplate'));
	const groups = $derived([
		{ label: t.claim.nameplates, list: nameplates, kind: 'nameplate' as const },
		{ label: t.claim.receipts, list: receipts, kind: 'receipt' as const },
		{ label: t.claim.cards, list: cards, kind: 'warranty_card' as const }
	]);
	const packUrl = $derived(api().claimPackUrl(deviceId, redact));

	async function load(id: number) {
		loadError = '';
		try {
			items = await api().attachments(id);
		} catch (e) {
			if (!handleUnauthorized(e)) loadError = errorMessage(e, t.claim.error);
		}
	}

	$effect(() => {
		void load(deviceId);
	});

	async function upload(kind: AttachmentKind, input: HTMLInputElement) {
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		busy = kind;
		error = '';
		try {
			const a = await api().addAttachment(deviceId, kind, file);
			items = [...(items ?? []), a];
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e, t.claim.error);
		} finally {
			busy = null;
		}
	}

	async function remove(a: Attachment) {
		if (!(await confirmDestructive(fmt(t.claim.removeConfirm, { name: a.filename }), t.app.delete)))
			return;
		try {
			await api().deleteAttachment(a.id);
			items = (items ?? []).filter((x) => x.id !== a.id);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		}
	}
</script>

<section class="card papers" aria-labelledby={headingId} data-testid="warranty-papers">
	<h2 id={headingId}>{t.claim.title}</h2>
	{#if loadError}
		<StateMessage kind="error" message={loadError} onretry={() => load(deviceId)} />
	{:else if items === null}
		<StateMessage kind="loading" />
	{:else}
		{#each groups as group (group.kind)}
			{#if group.list.length}
				<h3>{group.label}</h3>
				<ul class="files" data-testid="attachments-{group.kind}">
					{#each group.list as a (a.id)}
						<li>
							<a class="file" href={api().attachmentUrl(a.id)} download={a.filename}>
								<span class="kind mono" aria-hidden="true">
									{a.mime === 'application/pdf' ? 'PDF' : 'IMG'}
								</span>
								<span class="name">{a.filename}</span>
							</a>
							{#if canEdit}
								<button
									type="button"
									class="btn btn-ghost small"
									onclick={() => remove(a)}
									aria-label={fmt(t.claim.remove, { name: a.filename })}
								>
									×
								</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		{/each}
		{#if !items.length}
			<p class="muted">{canEdit ? t.claim.noneEditor : t.claim.none}</p>
		{/if}
		{#if canEdit}
			<div class="uploads">
				{#each [{ kind: 'receipt' as const, label: t.claim.addReceipt }, { kind: 'warranty_card' as const, label: t.claim.addCard }] as u (u.kind)}
					<label class="btn small upload" class:busy={busy === u.kind}>
						<input
							type="file"
							class="visually-hidden"
							accept="application/pdf,image/jpeg,image/png,image/webp"
							disabled={busy !== null}
							onchange={(e) => upload(u.kind, e.currentTarget)}
							data-testid="upload-{u.kind}"
						/>
						{busy === u.kind ? t.claim.uploading : u.label}
					</label>
				{/each}
			</div>
		{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
		<div class="pack">
			<a class="btn" href={packUrl} download data-testid="claim-pack">{t.claim.pack}</a>
			<label class="check">
				<input type="checkbox" bind:checked={redact} data-testid="claim-redact" />
				{t.claim.redact}
			</label>
			<p class="help">{t.claim.packHelp}</p>
		</div>
	{/if}
</section>

<style>
	.papers h3 {
		margin: 10px 0 4px;
		font: var(--mh-h3);
		color: var(--mh-muted);
		text-transform: uppercase;
		letter-spacing: 0.04em;
	}

	.files {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 4px;
	}

	.files li {
		display: flex;
		align-items: center;
		gap: 6px;
	}

	.file {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: 8px;
		min-height: var(--mh-tap);
		color: var(--mh-text);
		text-decoration: none;
	}

	.file:hover .name {
		text-decoration: underline;
	}

	.kind {
		flex: none;
		padding: 1px 5px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-chip);
		font-size: 11px;
		color: var(--mh-muted);
	}

	.name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.uploads {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		margin-top: 10px;
	}

	.upload {
		cursor: pointer;
	}

	.upload:focus-within {
		outline: 2px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	.pack {
		margin-top: 14px;
		padding-top: 12px;
		border-top: 1px solid var(--mh-line-2);
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px 12px;
	}

	.help {
		flex-basis: 100%;
		margin: 2px 0 0;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.alert {
		margin-top: 10px;
	}
</style>
