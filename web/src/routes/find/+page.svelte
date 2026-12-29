<script lang="ts">
	// Manual finder and smart drawer purge. The finder chain runs on
	// the server; nothing is imported until the user presses Import, which
	// is a normal URL import recording which source found the file.
	import { onMount, tick, type Component } from 'svelte';
	import { page } from '$app/state';
	import { resolve } from '$app/paths';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type { DeviceDetail, FinderCandidate, FinderFound } from '#lib/api/types.ts';
	import Icon from '#lib/components/Icon.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import {
		candidateHost,
		candidateMeta,
		candidateTrust,
		createDetector,
		importRequest,
		purgeOutcome,
		readCode,
		searchQuery
	} from '#lib/finder.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	type Mode = 'code' | 'model' | 'cover';

	const params = page.url.searchParams;
	const purge = params.get('purge') === '1';
	let mode = $state<Mode>(purge ? 'cover' : params.get('code') ? 'code' : 'model');
	let code = $state(params.get('code') ?? '');
	let brand = $state(params.get('brand') ?? '');
	let model = $state(params.get('model') ?? '');
	const deviceParam = Number(params.get('device'));
	const deviceId = Number.isInteger(deviceParam) && deviceParam > 0 ? deviceParam : null;
	let device = $state<DeviceDetail | null>(null);

	let canScan = $state(false);
	let scanner = $state<Component<{
		oncode: (code: string) => void;
		onerror: (message: string) => void;
	}> | null>(null);
	let scanOn = $state(false);
	let scanNote = $state('');

	let coverTake = $state<HTMLInputElement>();
	let coverChoose = $state<HTMLInputElement>();
	let codePhoto = $state<HTMLInputElement>();
	let coverBusy = $state(false);
	let coverNote = $state('');

	let searching = $state(false);
	let found = $state<FinderFound | null>(null);
	/** Whether the shown results get a drawer-purge verdict (purge mode or a cover photo). */
	let fromCover = $state(false);
	let error = $state('');
	let disabled = $state(false);
	let controller: AbortController | null = null;

	let importing = $state<string | null>(null);
	let imported = $state<{ text: string; docId: number; deviceId: number | null } | null>(null);
	let importError = $state('');
	let resultsEl = $state<HTMLElement>();

	const outcome = $derived(purgeOutcome(found));

	onMount(async () => {
		canScan = (await createDetector()) !== null;
		if (deviceId !== null) {
			try {
				device = await api().device(deviceId);
				if (!model && device.model) model = device.model;
				if (!brand && device.brand) brand = device.brand;
			} catch (e) {
				if (handleUnauthorized(e)) return;
			}
		}
		// Prefilled fields (?code, ?model, ?device) never search on their
		// own: nothing leaves the server until the user presses Find.
	});

	async function search() {
		error = '';
		importError = '';
		imported = null;
		const q = searchQuery(mode === 'code' ? code : '', brand, model);
		if (!q) {
			error = t.finder.needInput;
			return;
		}
		controller?.abort();
		controller = new AbortController();
		searching = true;
		fromCover = purge || mode === 'cover';
		try {
			found = await api().finderSearch(q, controller.signal);
			disabled = false;
			await tick();
			resultsEl?.focus();
		} catch (e) {
			if (isAbort(e)) return;
			if (handleUnauthorized(e)) return;
			found = null;
			if (e instanceof ApiError && e.code === 'feature_disabled') disabled = true;
			else error = fmt(t.finder.error, { message: errorMessage(e) });
		} finally {
			searching = false;
		}
	}

	async function startScan() {
		scanNote = '';
		if (!scanner) {
			const m = await import('#lib/components/CodeScanner.svelte');
			scanner = m.default;
		}
		scanOn = true;
	}

	function scanned(text: string) {
		scanOn = false;
		code = text;
		scanNote = fmt(t.finder.codeRead, { code: text });
		void search();
	}

	async function codeFromPhoto(input: HTMLInputElement) {
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		scanNote = t.finder.scanning;
		const detector = await createDetector();
		if (!detector) {
			scanNote = t.finder.scanUnsupported;
			return;
		}
		let bitmap: ImageBitmap | null = null;
		try {
			bitmap = await createImageBitmap(file);
			const text = await readCode(detector, bitmap);
			if (text) scanned(text);
			else scanNote = t.finder.noCodeFound;
		} catch {
			scanNote = t.finder.noCodeFound;
		} finally {
			bitmap?.close();
		}
	}

	async function readCover(input: HTMLInputElement) {
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		coverBusy = true;
		coverNote = '';
		found = null;
		imported = null;
		try {
			const r = await api().finderCover(file);
			if (!r.ocr_available) {
				coverNote = t.finder.coverNoOcr;
				return;
			}
			if (r.brand) brand = r.brand;
			if (r.model) model = r.model;
			const what = [r.brand, r.model].filter(Boolean).join(' ');
			if (!r.model) {
				coverNote = t.finder.coverNothing;
				return;
			}
			coverNote = fmt(t.finder.coverRead, { what });
			await search();
		} catch (e) {
			if (!handleUnauthorized(e)) coverNote = fmt(t.finder.error, { message: errorMessage(e) });
		} finally {
			coverBusy = false;
		}
	}

	async function importCandidate(c: FinderCandidate) {
		importing = c.url;
		importError = '';
		imported = null;
		try {
			const res = await api().importUrl(importRequest(c, deviceId));
			const title = res.document.title ?? res.document.original_filename;
			// With a device the document is filed there, not in the Inbox.
			const target = device && res.device_id === device.id ? device : null;
			imported = {
				text: target
					? fmt(t.finder.importedDevice, { title, name: target.name })
					: fmt(res.created ? t.finder.imported : t.finder.importedKnown, { title }),
				docId: res.document.id,
				deviceId: target?.id ?? null
			};
		} catch (e) {
			if (!handleUnauthorized(e))
				importError = fmt(t.finder.importFailed, { message: errorMessage(e) });
		} finally {
			importing = null;
		}
	}

	function nextCover() {
		found = null;
		imported = null;
		importError = '';
		coverNote = '';
		brand = '';
		model = '';
		coverTake?.focus();
	}

	const sourceName = (s: string) => (t.finder.sourceNames as Record<string, string>)[s] ?? s;
	const linkKind = (k: string | null) =>
		k ? ((t.finder.linkKinds as Record<string, string>)[k] ?? k) : '';
	const statusText = (status: string, count: number) =>
		fmt((t.finder.sourceStatus as Record<string, string>)[status] ?? status, { count });
</script>

<svelte:head>
	<title>{purge ? t.finder.purgeTitle : t.finder.title} · {t.app.name}</title>
</svelte:head>

<div class="container find">
	<h1>{purge ? t.finder.purgeTitle : t.finder.title}</h1>
	<p class="muted">{purge ? t.finder.purgeIntro : t.finder.intro}</p>
	{#if device}
		<p class="notice" data-testid="finder-device">
			{fmt(t.finder.viaDevice, { name: device.name })}
		</p>
	{/if}

	{#if disabled}
		<p class="alert" role="alert" data-testid="finder-disabled">
			{t.finder.disabled}
			{#if session.isAdmin}
				<a href={resolve('/manage/settings')}>{t.finder.disabledAdmin}</a>
			{/if}
		</p>
	{/if}

	<div class="modes" role="group" aria-label={t.finder.title}>
		{#each [['cover', t.finder.modeCover], ['code', t.finder.modeCode], ['model', t.finder.modeModel]] as [m, label] (m)}
			<button
				type="button"
				class="chip"
				aria-pressed={mode === m}
				onclick={() => (mode = m as Mode)}
				data-testid="finder-mode-{m}"
			>
				{label}
			</button>
		{/each}
	</div>

	<form
		class="card"
		onsubmit={(e) => {
			e.preventDefault();
			void search();
		}}
	>
		{#if mode === 'cover'}
			<div class="actions">
				<button
					type="button"
					class="btn btn-primary"
					onclick={() => coverTake?.click()}
					disabled={coverBusy}
					data-testid="finder-cover-take"
				>
					<Icon name="camera" size={18} />
					{t.finder.coverTake}
				</button>
				<button type="button" class="btn" onclick={() => coverChoose?.click()} disabled={coverBusy}>
					<Icon name="upload" size={18} />
					{t.finder.coverChoose}
				</button>
			</div>
			<input
				bind:this={coverTake}
				class="visually-hidden"
				type="file"
				accept="image/*"
				capture="environment"
				tabindex="-1"
				aria-label={t.finder.coverTake}
				onchange={(e) => readCover(e.currentTarget)}
			/>
			<input
				bind:this={coverChoose}
				class="visually-hidden"
				type="file"
				accept="image/jpeg,image/png,image/webp"
				tabindex="-1"
				aria-label={t.finder.coverChoose}
				data-testid="finder-cover-input"
				onchange={(e) => readCover(e.currentTarget)}
			/>
			<p class="help muted">{t.finder.coverHelp}</p>
			{#if coverBusy}
				<p role="status" data-testid="finder-cover-busy">{t.finder.coverReading}</p>
			{:else if coverNote}
				<p role="status" data-testid="finder-cover-note">{coverNote}</p>
			{/if}
		{/if}

		{#if mode === 'code'}
			<div class="field">
				<label for="finder-code">{t.finder.codeLabel}</label>
				<input
					id="finder-code"
					type="text"
					inputmode="text"
					autocomplete="off"
					spellcheck="false"
					placeholder={t.finder.codePlaceholder}
					bind:value={code}
					aria-describedby="finder-code-help"
					data-testid="finder-code"
				/>
				<span class="help" id="finder-code-help">{t.finder.codeHelp}</span>
			</div>
			{#if canScan}
				<div class="actions">
					{#if scanOn}
						<button type="button" class="btn" onclick={() => (scanOn = false)}>
							{t.finder.scanStop}
						</button>
					{:else}
						<button type="button" class="btn" onclick={startScan} data-testid="finder-scan">
							<Icon name="camera" size={18} />
							{t.finder.scanCamera}
						</button>
						<button type="button" class="btn" onclick={() => codePhoto?.click()}>
							{t.finder.scanPhoto}
						</button>
					{/if}
				</div>
				<input
					bind:this={codePhoto}
					class="visually-hidden"
					type="file"
					accept="image/*"
					capture="environment"
					tabindex="-1"
					aria-label={t.finder.scanPhoto}
					onchange={(e) => codeFromPhoto(e.currentTarget)}
				/>
				{#if scanOn && scanner}
					{@const Scanner = scanner}
					<Scanner
						oncode={scanned}
						onerror={(m) => {
							scanOn = false;
							scanNote = m;
						}}
					/>
				{/if}
			{/if}
			{#if scanNote}<p role="status" class="muted">{scanNote}</p>{/if}
		{/if}

		{#if mode !== 'code'}
			<div class="pair">
				<div class="field">
					<label for="finder-brand">{t.finder.brand}</label>
					<input
						id="finder-brand"
						type="text"
						autocomplete="off"
						bind:value={brand}
						data-testid="finder-brand"
					/>
				</div>
				<div class="field">
					<label for="finder-model">{t.finder.model}</label>
					<input
						id="finder-model"
						type="text"
						autocomplete="off"
						spellcheck="false"
						class="mono"
						bind:value={model}
						aria-describedby="finder-model-help"
						data-testid="finder-model"
					/>
					<span class="help" id="finder-model-help">{t.finder.modelHelp}</span>
				</div>
			</div>
		{/if}

		{#if error}<p class="field-error" role="alert">{error}</p>{/if}
		<div class="form-actions">
			<button
				type="submit"
				class="btn {mode === 'cover' ? '' : 'btn-primary'}"
				disabled={searching || coverBusy}
				data-testid="finder-search"
			>
				<Icon name="search" size={18} />
				{searching ? t.finder.finding : t.finder.find}
			</button>
		</div>
	</form>

	{#if searching}
		<p role="status" class="muted">{t.finder.finding}</p>
	{/if}

	{#if found}
		<section class="section results" aria-labelledby="finder-results-h">
			<h2 id="finder-results-h" tabindex="-1" bind:this={resultsEl}>
				{t.finder.results}
				<span class="badge" data-testid="finder-count">
					{fmt(plural(found.candidates.length, t.finder.resultsOne, t.finder.resultsCount), {
						count: found.candidates.length
					})}
				</span>
			</h2>

			{#if fromCover}
				<p
					class="verdict {outcome}"
					role="status"
					data-testid="finder-verdict"
					data-outcome={outcome}
				>
					{outcome === 'official'
						? t.finder.purgeFound
						: outcome === 'other'
							? t.finder.purgeOther
							: t.finder.purgeNone}
				</p>
			{/if}

			{#if imported}
				<p class="notice" role="status" data-testid="finder-imported">
					{imported.text}
					{#if imported.deviceId !== null}
						<a href={resolve('/device/[id]', { id: String(imported.deviceId) })}>
							{t.finder.openDevice}
						</a>
					{:else}
						<a href={resolve('/inbox')}>{t.finder.openInbox}</a>
					{/if}
					·
					<a href={resolve('/view/[doc]', { doc: String(imported.docId) })}>
						{t.finder.openDocument}
					</a>
				</p>
			{/if}
			{#if importError}<p class="field-error" role="alert">{importError}</p>{/if}

			{#if found.candidates.length === 0}
				<div class="card empty">
					<p><strong>{t.finder.none}</strong></p>
					<p class="muted">{t.finder.noneHelp}</p>
				</div>
			{:else}
				<ul class="list">
					{#each found.candidates as c, i (c.url)}
						<li class="card candidate" data-testid="finder-candidate" data-source={c.source}>
							<div class="info">
								<h3>{c.title}</h3>
								<p class="muted small">
									<span
										class="chip-static {c.official ? 'official' : ''}"
										data-testid="finder-trust"
									>
										{candidateTrust(c)}
									</span>
									{sourceName(c.source)}
									{#if c.link_kind}· {linkKind(c.link_kind)}{/if}
									· {c.source_detail}
								</p>
								<p class="muted small">
									<span class="host">{candidateHost(c)}</span>
									{#if candidateMeta(c)}· {candidateMeta(c)}{/if}
								</p>
								{#if c.link_only}
									<p class="muted small">{t.finder.linkOnly}</p>
								{/if}
							</div>
							{#if c.link_only && c.page_url}
								<a
									class="btn"
									href={c.page_url}
									target="_blank"
									rel="noopener noreferrer external"
									aria-label="{t.finder.openPage}: {c.title}"
									data-testid="finder-open-page"
								>
									{t.finder.openPage}
								</a>
							{:else}
								<button
									type="button"
									class="btn {i === 0 ? 'btn-primary' : ''}"
									onclick={() => importCandidate(c)}
									disabled={importing !== null}
									aria-label="{t.finder.import}: {c.title}"
									data-testid="finder-import"
								>
									{importing === c.url ? t.finder.importing : t.finder.import}
								</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}

			{#if fromCover}
				<div class="form-actions">
					{#if outcome !== 'official'}
						<a class="btn btn-primary" href={resolve('/scan')} data-testid="finder-scan-it">
							{t.finder.scanIt}
						</a>
					{/if}
					<button type="button" class="btn" onclick={nextCover} data-testid="finder-next">
						{t.finder.nextCover}
					</button>
				</div>
			{/if}

			<details class="sources">
				<summary>{t.finder.sources}</summary>
				<ul>
					{#each found.sources as s (s.source)}
						<li data-testid="finder-source" data-status={s.status}>
							<strong>{sourceName(s.source)}</strong>: {statusText(s.status, s.found)}
							{#if s.message}<span class="muted">({s.message})</span>{/if}
						</li>
					{/each}
				</ul>
				{#if found.code_error}<p class="muted">{found.code_error}</p>{/if}
			</details>
		</section>
	{/if}
</div>

<style>
	.find h1 {
		margin-bottom: 0.3rem;
	}

	.modes {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin: 1rem 0;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.6rem;
		margin-bottom: 0.6rem;
	}

	.pair {
		display: grid;
		gap: 0 1rem;
		grid-template-columns: 1fr;
		margin-top: 0.8rem;
	}

	@media (min-width: 640px) {
		.pair {
			grid-template-columns: 1fr 1fr;
		}
	}

	.mono {
		font-family: var(--mh-mono, ui-monospace, monospace);
	}

	.results h2 {
		display: flex;
		align-items: center;
		gap: 0.6rem;
		font-size: var(--mh-h2, 15px);
	}

	.results h2:focus-visible {
		outline: 2px solid var(--mh-honey-deep);
		outline-offset: 2px;
	}

	.list {
		list-style: none;
		padding: 0;
		margin: 0;
		display: grid;
		gap: 0.7rem;
	}

	.candidate {
		display: flex;
		gap: 1rem;
		align-items: center;
		justify-content: space-between;
		flex-wrap: wrap;
	}

	.candidate .info {
		min-width: 0;
		flex: 1 1 16rem;
	}

	.candidate h3 {
		font-size: 15px;
		margin: 0 0 0.2rem;
		overflow-wrap: anywhere;
	}

	.small {
		font-size: 13.5px;
		margin: 0.1rem 0;
		overflow-wrap: anywhere;
	}

	.host {
		font-family: var(--mh-mono, ui-monospace, monospace);
	}

	.chip-static {
		display: inline-block;
		padding: 0 0.4rem;
		border-radius: 6px;
		border: 1px solid var(--mh-line);
		color: var(--mh-text);
		font-weight: 600;
	}

	.chip-static.official {
		background: var(--mh-honey-soft);
		border-color: var(--mh-honey-line);
		color: var(--mh-text);
	}

	.verdict {
		padding: 0.8rem 1rem;
		border-radius: 10px;
		font-weight: 600;
		border: 1px solid var(--mh-line);
		background: var(--mh-surface);
	}

	.verdict.official {
		background: var(--mh-honey-soft);
		border-color: var(--mh-honey-line);
	}

	.sources {
		margin-top: 1rem;
	}

	.sources ul {
		padding-left: 1.2rem;
	}
</style>
