<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type { DeviceDetail, Label, PublicUrl, StickerLayout } from '#lib/api/types.ts';
	import NfcWriter from '#lib/components/NfcWriter.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';
	import {
		LAYOUTS,
		appRoot,
		baseUrlProblem,
		existingLabel,
		initialBaseUrl,
		positionCell,
		printCaption,
		stickerUrl,
		unprintableChars
	} from '#lib/stickers.ts';

	const id = $derived(Number(page.params.id));

	let device = $state<DeviceDetail | null>(null);
	let labels = $state<Label[]>([]);
	let publicUrl = $state<PublicUrl | null>(null);
	let error = $state('');
	let notFound = $state(false);

	let target = $state('device');
	let layout = $state<StickerLayout>('avery-l7160');
	let position = $state(1);
	let address = $state('');
	let overrideAddress = $state(false);
	let saveAddress = $state(true);
	let submitted = $state(false);
	let busy = $state(false);
	let actionError = $state('');
	let ready = $state<{ code: string; url: string; link: string } | null>(null);

	let generation = 0;

	async function load(deviceId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		device = null;
		ready = null;
		try {
			const a = api();
			const [d, l, p] = await Promise.all([a.device(deviceId), a.labels(deviceId), a.publicUrl()]);
			if (gen !== generation) return;
			device = d;
			labels = l;
			publicUrl = p;
			address = initialBaseUrl({
				saved: p.public_base_url,
				suggested: p.suggested,
				ingress: p.ingress,
				browserRoot: appRoot(location.href, resolve('/'))
			});
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.stickers.error);
		}
	}

	$effect(() => {
		void load(id);
	});

	const layoutInfo = $derived(LAYOUTS.find((l) => l.id === layout) ?? LAYOUTS[0]);
	const pinId = $derived(target.startsWith('pin:') ? Number(target.slice(4)) : undefined);
	const reuse = $derived(
		device
			? existingLabel(labels, pinId !== undefined ? { pin_id: pinId } : { device_id: device.id })
			: null
	);
	/** What the sticker will print under the code, and what of it cannot be printed. */
	const captionText = $derived(
		device
			? printCaption(
					reuse?.caption,
					device.name,
					pinId !== undefined ? device.pins.find((p) => p.id === pinId)?.title : null
				)
			: ''
	);
	const badChars = $derived(unprintableChars(captionText));
	/** The saved address is used as is unless the user chose another one. */
	const editingAddress = $derived(!publicUrl?.public_base_url || overrideAddress);
	const problem = $derived(editingAddress ? baseUrlProblem(address) : null);
	const addressError = $derived(
		submitted && problem
			? problem === 'empty'
				? t.stickers.addressRequired
				: problem === 'ingress'
					? t.stickers.addressIngressInvalid
					: t.stickers.addressInvalid
			: ''
	);
	const effectiveAddress = $derived(
		editingAddress ? address.trim() : (publicUrl?.public_base_url ?? '')
	);
	const ingressNotice = $derived(
		!!publicUrl && !publicUrl.public_base_url && (publicUrl.ingress || address === '')
	);

	async function create(e: SubmitEvent) {
		e.preventDefault();
		if (!device) return;
		submitted = true;
		actionError = '';
		ready = null;
		if (problem) {
			document.getElementById('sticker-address')?.focus();
			return;
		}
		busy = true;
		try {
			const a = api();
			const base = effectiveAddress.replace(/\/+$/, '');
			// Admins confirming an address for the first time (or changing it)
			// save it for every sticker.
			if (session.isAdmin && editingAddress && saveAddress) {
				publicUrl = await a.setPublicUrl(base);
				overrideAddress = false;
			}
			let label = reuse;
			if (!label) {
				label = await a.createLabel(
					pinId !== undefined ? { pin_id: pinId } : { device_id: device.id }
				);
				labels = [...labels, label];
			}
			const savedNow = publicUrl?.public_base_url === base;
			ready = {
				code: label.id,
				link: stickerUrl(base, label.id),
				url: a.stickerPdfUrl({
					ids: [label.id],
					layout,
					start: layoutInfo.positions > 1 ? position : undefined,
					baseUrl: savedNow ? undefined : base
				})
			};
		} catch (err) {
			if (!handleUnauthorized(err)) actionError = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title>{t.stickers.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	{#if notFound}
		<StateMessage kind="empty" title={t.device.notFound} />
		<a class="btn" href={resolve('/browse')}>{t.app.navBrowse}</a>
	{:else if error}
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !device || !publicUrl}
		<StateMessage kind="loading" />
	{:else}
		<p class="back">
			<a href={resolve('/device/[id]', { id: String(device.id) })}>
				← {fmt(t.stickers.back, { name: device.name })}
			</a>
		</p>
		<h1>{t.stickers.title}</h1>
		<p class="muted">{fmt(t.stickers.intro, { name: device.name })}</p>

		<form class="card" onsubmit={create} novalidate>
			<fieldset>
				<legend>{t.stickers.targetLegend}</legend>
				<label class="choice">
					<input type="radio" name="target" value="device" bind:group={target} />
					<span>
						<strong>{t.stickers.targetDevice}</strong>
						<span class="muted help">
							{fmt(t.stickers.targetDeviceHelp, { name: device.name })}
						</span>
					</span>
				</label>
				{#each device.pins as pin (pin.id)}
					<label class="choice">
						<input type="radio" name="target" value="pin:{pin.id}" bind:group={target} />
						<span>
							<strong>{fmt(t.stickers.targetPage, { title: pin.title })}</strong>
							<span class="muted help">
								{fmt(t.stickers.targetPageHelp, { page: pin.page_no })}
							</span>
						</span>
					</label>
				{/each}
				{#if reuse}
					<p class="notice" data-testid="reuse">{fmt(t.stickers.existing, { code: reuse.id })}</p>
				{/if}
				{#if badChars.length}
					<p class="warning" data-testid="unprintable-warning">
						{fmt(t.stickers.unprintable, { text: captionText, chars: badChars.join(' ') })}
					</p>
				{/if}
			</fieldset>

			<fieldset>
				<legend>{t.stickers.layoutLegend}</legend>
				<label class="choice">
					<input type="radio" name="layout" value="avery-l7160" bind:group={layout} />
					<span>
						<strong>{t.stickers.layoutA4}</strong>
						<span class="muted help">{t.stickers.layoutA4Help}</span>
					</span>
				</label>
				<label class="choice">
					<input type="radio" name="layout" value="brother-ql-62" bind:group={layout} />
					<span>
						<strong>{t.stickers.layoutRoll}</strong>
						<span class="muted help">{t.stickers.layoutRollHelp}</span>
					</span>
				</label>
			</fieldset>

			{#if layoutInfo.positions > 1}
				<fieldset aria-describedby="pos-help">
					<legend>{t.stickers.positionLegend}</legend>
					<p class="muted help" id="pos-help">{t.stickers.positionHelp}</p>
					<div class="sheet" style:--cols={layoutInfo.cols} data-testid="sheet">
						{#each Array.from({ length: layoutInfo.positions }, (_, i) => i + 1) as n (n)}
							{@const cell = positionCell(n, layoutInfo.cols)}
							<label class="slot" class:used={n < position}>
								<input
									type="radio"
									name="position"
									value={n}
									bind:group={position}
									aria-label={fmt(t.stickers.position, { n, row: cell.row, col: cell.col })}
								/>
								<span aria-hidden="true">{n}</span>
							</label>
						{/each}
					</div>
				</fieldset>
			{/if}

			<fieldset>
				<legend>{t.stickers.addressLabel}</legend>
				{#if !editingAddress}
					<p class="address" data-testid="saved-address">{publicUrl.public_base_url}</p>
					<p class="muted help">{t.stickers.addressSaved}</p>
					<button type="button" class="btn small" onclick={() => (overrideAddress = true)}>
						{t.stickers.addressChange}
					</button>
				{:else}
					{#if ingressNotice}
						<p class="warning" data-testid="ingress-warning">{t.stickers.addressIngress}</p>
					{/if}
					<TextField
						id="sticker-address"
						label={t.stickers.addressLabel}
						type="url"
						bind:value={address}
						error={addressError}
						help={publicUrl.public_base_url
							? t.stickers.addressHelp
							: `${t.stickers.addressHelp} ${t.stickers.addressSuggested}`}
						autocomplete="off"
						spellcheck="false"
						placeholder="https://manuals.example.com"
					/>
					{#if session.isAdmin}
						<label class="check">
							<input type="checkbox" bind:checked={saveAddress} />
							<span>{t.stickers.saveAddress}</span>
						</label>
					{/if}
				{/if}
				{#if effectiveAddress && !problem}
					<p class="muted help preview" data-testid="preview">
						{fmt(t.stickers.preview, {
							url: stickerUrl(effectiveAddress, reuse?.id ?? '…')
						})}
					</p>
				{/if}
			</fieldset>

			{#if actionError}<p class="alert" role="alert">{actionError}</p>{/if}
			<button type="submit" class="btn btn-primary" disabled={busy}>
				{busy ? t.stickers.creating : t.stickers.create}
			</button>
		</form>

		{#if ready}
			<section class="card ready" aria-labelledby="ready-h" data-testid="sticker-ready">
				<h2 id="ready-h">{fmt(t.stickers.readyTitle, { code: ready.code })}</h2>
				<p class="code" aria-hidden="true">{ready.code}</p>
				<a class="btn btn-primary" href={ready.url} target="_blank" rel="noopener">
					{t.stickers.open}
				</a>
				<p class="muted help">{t.stickers.printTip}</p>
				<NfcWriter url={ready.link} />
			</section>
		{/if}

		<p class="more"><a href={resolve('/manage/labels')}>{t.stickers.manageLink}</a></p>
	{/if}
</div>

<style>
	.back {
		margin: 0 0 0.5rem;
	}

	.back a,
	.more a {
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
	}

	fieldset {
		border: none;
		margin: 0 0 1.5rem;
		padding: 0;
		min-width: 0;
	}

	legend {
		font-weight: 700;
		font-size: 1.1rem;
		margin-bottom: 0.5rem;
		padding: 0;
	}

	.choice {
		display: flex;
		align-items: flex-start;
		gap: 0.75rem;
		padding: 0.75rem;
		min-height: var(--mh-tap);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius-sm);
		margin-bottom: 0.5rem;
		cursor: pointer;
		background: var(--mh-surface);
	}

	.choice:has(input:checked) {
		border-color: var(--mh-text);
		background: var(--mh-honey-soft);
	}

	.choice input {
		margin-top: 0.3rem;
		flex: none;
	}

	.choice > span {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}

	.help {
		font-size: 0.9rem;
		margin: 0.2rem 0 0.5rem;
	}

	.sheet {
		display: grid;
		grid-template-columns: repeat(var(--cols), minmax(0, 1fr));
		gap: 0.35rem;
		max-width: 18rem;
		padding: 0.5rem;
		border: 1px solid var(--mh-line);
		border-radius: 6px;
		background: var(--mh-surface);
	}

	.slot {
		position: relative;
		display: flex;
		align-items: center;
		justify-content: center;
		min-height: 2.75rem;
		border: 1px solid var(--mh-line);
		border-radius: 6px;
		cursor: pointer;
		font-weight: 600;
	}

	.slot input {
		position: absolute;
		opacity: 0;
		inset: 0;
		margin: 0;
		cursor: pointer;
	}

	.slot.used {
		background: var(--mh-canvas);
		color: var(--mh-muted);
		text-decoration: line-through;
	}

	.warning {
		border-radius: var(--mh-radius-sm);
		padding: 0.75rem 1rem;
		margin: 0 0 1rem;
		border: 1px solid var(--mh-honey-line);
		border-left-width: 4px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.slot:has(input:checked) {
		background: var(--mh-honey);
		color: var(--mh-on-honey);
		border-color: var(--mh-on-honey);
	}

	.slot:has(input:focus-visible) {
		outline: 3px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	.address {
		font-family: ui-monospace, monospace;
		font-size: 1.05rem;
		overflow-wrap: anywhere;
		margin: 0;
	}

	.preview {
		overflow-wrap: anywhere;
	}

	.small {
		min-height: 2.75rem;
		padding: 0.3rem 0.9rem;
	}

	.ready {
		margin-top: 1rem;
	}

	.ready .code {
		font-size: 2.5rem;
		font-weight: 650;
		letter-spacing: 0.1em;
		font-family: ui-monospace, monospace;
		margin: 0 0 0.75rem;
	}
</style>
