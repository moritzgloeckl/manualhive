<script lang="ts">
	import { onDestroy, onMount } from 'svelte';
	import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type {
		DocumentStatus,
		IntegrationStatus,
		LinkCreated,
		SharedFiles,
		UploadResult
	} from '#lib/api/types.ts';
	import HomeboxPanel from '#lib/components/HomeboxPanel.svelte';
	import LinkForm from '#lib/components/LinkForm.svelte';
	import PaperlessPanel from '#lib/components/PaperlessPanel.svelte';
	import TextField from '#lib/components/TextField.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { poll } from '#lib/poll.ts';
	import { isSettled, statusChanged, viewStatus } from '#lib/processing.ts';
	import { ACCEPT, formatSize, uploadFile } from '#lib/upload.ts';
	import { isWebUrl } from '#lib/validate.ts';
	import { bookmarklet } from '#lib/links.ts';
	import { session } from '#lib/session.svelte.ts';

	type ItemState =
		| 'queued'
		| 'uploading'
		| 'processing'
		| 'done'
		| 'failed'
		| 'duplicate'
		| 'rejected'
		| 'error'
		| 'canceled';

	interface Item {
		key: number;
		/** null for URL imports (already on the server). */
		file: File | null;
		name: string;
		size: number | null;
		state: ItemState;
		/** Upload progress 0..1. */
		sent: number;
		message: string;
		docId: number | null;
		status: DocumentStatus | null;
		controller: AbortController;
	}

	type Tab = 'files' | 'paperless' | 'homebox';
	/** Paperless-ngx / Homebox: tabs appear once either is set up. */
	let integrations = $state<IntegrationStatus | null>(null);
	let tab = $state<Tab>('files');
	const tabs = $derived<Tab[]>(
		integrations
			? (['files', 'paperless', 'homebox'] as Tab[]).filter(
					(k) => k === 'files' || integrations![k]
				)
			: ['files']
	);
	const tabbed = $derived(tabs.length > 1);
	const tabLabel = (k: Tab) =>
		k === 'files'
			? t.integrations.tabFiles
			: k === 'paperless'
				? t.integrations.tabPaperless
				: t.integrations.tabHomebox;

	function tabKey(event: KeyboardEvent) {
		const i = tabs.indexOf(tab);
		let next = -1;
		if (event.key === 'ArrowRight') next = (i + 1) % tabs.length;
		else if (event.key === 'ArrowLeft') next = (i - 1 + tabs.length) % tabs.length;
		else if (event.key === 'Home') next = 0;
		else if (event.key === 'End') next = tabs.length - 1;
		if (next < 0) return;
		event.preventDefault();
		tab = tabs[next];
		document.getElementById(`tab-${tab}`)?.focus();
	}

	onMount(() => {
		if (!session.canEdit) return;
		api()
			.integrations()
			.then((s) => (integrations = s))
			.catch(() => {});
	});

	/** Uploads at once: enough to keep the line busy, few enough to show progress. */
	const PARALLEL = 2;

	let items = $state<Item[]>([]);
	let nextKey = 1;
	let dragDepth = $state(0);
	let picker = $state<HTMLInputElement>();
	let announcement = $state('');
	let inboxTotal = $state<number | null>(null);

	let url = $state('');
	let official = $state(false);
	let urlTouched = $state(false);
	let urlServerError = $state('');
	let urlBusy = $state(false);
	let urlNotice = $state('');
	let urlAlert = $state('');

	const urlError = $derived(
		urlServerError ||
			(urlTouched
				? !url.trim()
					? t.importer.urlRequired
					: isWebUrl(url)
						? ''
						: t.importer.urlInvalid
				: '')
	);

	let destroyed = false;
	onDestroy(() => {
		destroyed = true;
		// Stop polling; uploads already under way finish on their own.
		for (const it of items) if (it.state === 'processing') it.controller.abort();
	});

	/** `/import#url` (the phone Add sheet's "Import from a link"): focus the link field. */
	function focusUrlField() {
		if (location.hash !== '#url') return;
		const field = document.getElementById('url');
		field?.scrollIntoView({ block: 'center' });
		field?.focus();
	}

	onMount(() => {
		void refreshInbox();
		focusUrlField();
	});
	afterNavigate(() => {
		readShareParams();
		queueMicrotask(focusUrlField);
	});

	// ------------------------------------------- share target --
	// The installed app's share target posts to the server's `share` route,
	// which parks the files for this user and redirects here with
	// `?share=<id>`. Nothing is imported until "Import" is clicked (a normal
	// CSRF-guarded API call), so a cross-site form posting to `share` can at
	// most park files that the user then sees and discards.

	let shared = $state<SharedFiles | null>(null);
	let shareId = $state('');
	let shareBusy = $state(false);
	let shareNotice = $state('');
	let shareError = $state('');
	/** A shared or bookmarked link: prefills the link form. */
	let linkUrl = $state('');
	let linkTitle = $state('');
	let linkFormKey = $state(0);
	let linkNotice = $state('');
	let linkNoticeHref = $state('');
	let lastSearch = '';
	let sharedLink = $state(false);

	const SHARE_ERRORS = [
		'signin',
		'forbidden',
		'empty',
		'too_large',
		'invalid',
		'cross_site'
	] as const;

	function readShareParams() {
		const q = page.url.searchParams;
		const search = page.url.search;
		if (search === lastSearch) return;
		lastSearch = search;
		const err = q.get('share_error');
		shareError = err
			? (SHARE_ERRORS as readonly string[]).includes(err)
				? t.share[err as (typeof SHARE_ERRORS)[number]]
				: t.share.invalid
			: '';
		const id = q.get('share');
		if (id && id !== shareId) {
			shareId = id;
			void loadShare(id);
		}
		const sharedUrl = q.get('url');
		if (sharedUrl) {
			linkUrl = sharedUrl;
			linkTitle = q.get('title') ?? '';
			linkFormKey++;
			url = sharedUrl;
			sharedLink = true;
			queueMicrotask(() => {
				const field = document.getElementById('link-url');
				field?.scrollIntoView({ block: 'center' });
			});
		}
	}

	async function loadShare(id: string) {
		shareNotice = '';
		try {
			shared = await api().shared(id);
			if (shared.url && !linkUrl) {
				linkUrl = shared.url;
				linkTitle = shared.title;
				linkFormKey++;
			}
		} catch (e) {
			if (handleUnauthorized(e)) return;
			shared = null;
			shareError = e instanceof ApiError && e.status === 404 ? t.share.gone : errorMessage(e);
		}
	}

	/** Puts server-side results (shared files) into the progress list. */
	function track(res: UploadResult) {
		for (const doc of res.documents) {
			const key = nextKey++;
			const name = titleOf(doc);
			items.push({
				key,
				file: null,
				name,
				size: doc.size,
				state: doc.created ? 'processing' : 'duplicate',
				sent: 1,
				message: '',
				docId: doc.id,
				status: null,
				controller: new AbortController()
			});
			if (doc.created) void follow(key, doc.id);
		}
		for (const r of res.rejected) {
			items.push({
				key: nextKey++,
				file: null,
				name: r.filename,
				size: null,
				state: 'rejected',
				sent: 0,
				message: r.message,
				docId: null,
				status: null,
				controller: new AbortController()
			});
		}
	}

	async function importShared() {
		if (!shared) return;
		shareBusy = true;
		try {
			const res = await api().importShared(shared.id);
			shared = null;
			shareNotice = t.share.imported;
			track(res);
			void refreshInbox();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			shareError = e instanceof ApiError && e.status === 404 ? t.share.gone : errorMessage(e);
			if (e instanceof ApiError && e.status === 404) shared = null;
		} finally {
			shareBusy = false;
		}
	}

	async function discardShared() {
		if (!shared) return;
		shareBusy = true;
		try {
			await api().discardShared(shared.id);
		} catch (e) {
			if (handleUnauthorized(e)) return;
		} finally {
			shared = null;
			shareBusy = false;
			shareNotice = t.share.discarded;
		}
	}

	function linkCreated(res: LinkCreated) {
		const name = titleOf(res.document);
		linkNotice =
			fmt(res.created ? t.links.saved : t.links.known, { name }) +
			(res.snapshot_error
				? ' ' + fmt(t.links.snapshotFailed, { message: res.snapshot_error })
				: '');
		linkNoticeHref = resolve('/link/[doc]', { doc: String(res.document.id) });
		linkUrl = '';
		linkTitle = '';
		void refreshInbox();
	}

	/** The bookmarklet points at this instance's import screen (ingress prefix included). */
	const bookmarkletHref = $derived(bookmarklet(new URL(resolve('/import'), page.url.href).href));

	/** Files not on the server yet: leaving the page drops them. */
	const pending = $derived(items.some((i) => i.state === 'queued' || i.state === 'uploading'));
	let leaving = false;

	beforeNavigate((nav) => {
		if (!pending || leaving) return;
		// Closing or reloading the tab: the browser asks.
		if (nav.willUnload) {
			nav.cancel();
			return;
		}
		const to = nav.to?.url;
		nav.cancel();
		if (!to) return;
		void confirmDestructive(t.importer.leaveConfirm, t.importer.leaveAction).then((ok) => {
			if (!ok) return;
			leaving = true;
			void goto(to);
		});
	});

	async function refreshInbox() {
		try {
			inboxTotal = (await api().inbox({ limit: 1 })).total;
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	function find(key: number): Item | undefined {
		return items.find((i) => i.key === key);
	}

	function update(key: number, change: Partial<Item>) {
		const it = find(key);
		if (it) Object.assign(it, change);
	}

	function addFiles(list: FileList | File[] | null | undefined) {
		if (!list) return;
		tab = 'files';
		for (const file of Array.from(list)) {
			items.push({
				key: nextKey++,
				file,
				name: file.name,
				size: file.size,
				state: 'queued',
				sent: 0,
				message: '',
				docId: null,
				status: null,
				controller: new AbortController()
			});
		}
		pump();
	}

	/** Starts queued uploads while fewer than PARALLEL are running. */
	function pump() {
		let running = items.filter((i) => i.state === 'uploading').length;
		for (const it of items) {
			if (running >= PARALLEL) break;
			if (it.state !== 'queued') continue;
			running++;
			void upload(it.key);
		}
	}

	async function upload(key: number) {
		const it = find(key);
		if (!it?.file) return;
		update(key, { state: 'uploading', sent: 0, message: '' });
		try {
			const res = await uploadFile(api().uploadUrl(), it.file, {
				signal: it.controller.signal,
				onProgress: (f) => update(key, { sent: f })
			});
			const doc = res.documents[0];
			if (doc) {
				if (doc.created) {
					update(key, { state: 'processing', docId: doc.id, sent: 1 });
					announce(key, t.importer.waiting);
					void follow(key, doc.id);
				} else {
					update(key, { state: 'duplicate', docId: doc.id, sent: 1 });
					announce(key, t.importer.duplicate);
				}
			} else {
				const msg = res.rejected[0]?.message ?? t.errors.generic;
				update(key, { state: 'rejected', message: msg });
				announce(key, fmt(t.importer.rejected, { message: msg }));
			}
		} catch (e) {
			if (isAbort(e)) {
				update(key, { state: 'canceled' });
			} else if (
				e instanceof ApiError &&
				(e.code === 'unsupported_media_type' || e.code === 'payload_too_large')
			) {
				// Retrying would not help: the file itself is refused.
				const msg = e.code === 'unsupported_media_type' ? t.importer.unsupported : e.message;
				update(key, { state: 'rejected', message: msg });
				announce(key, fmt(t.importer.rejected, { message: msg }));
			} else if (!handleUnauthorized(e)) {
				const msg = errorMessage(e);
				update(key, { state: 'error', message: msg });
				announce(key, fmt(t.importer.uploadError, { message: msg }));
			}
		} finally {
			if (!destroyed) pump();
		}
	}

	/** Polls the processing status until the document is ready or failed. */
	async function follow(key: number, docId: number) {
		const it = find(key);
		if (!it) return;
		const controller = new AbortController();
		it.controller = controller;
		try {
			const st = await poll<DocumentStatus>({
				fetch: (signal) => api().documentStatus(docId, signal),
				done: isSettled,
				changed: statusChanged,
				onUpdate: (status) => update(key, { status }),
				signal: controller.signal
			});
			const ok = st.status === 'ready';
			update(key, { state: ok ? 'done' : 'failed', message: st.error ?? '' });
			announce(
				key,
				ok ? t.importer.readyNoPages : fmt(t.importer.failed, { error: st.error ?? '' })
			);
			void refreshInbox();
		} catch (e) {
			if (isAbort(e) || destroyed) return;
			if (!handleUnauthorized(e)) update(key, { state: 'error', message: errorMessage(e) });
		}
	}

	function announce(key: number, text: string) {
		const it = find(key);
		if (it) announcement = `${it.name}: ${text}`;
	}

	function cancel(it: Item) {
		it.controller.abort();
		if (it.state === 'queued') it.state = 'canceled';
	}

	function retry(it: Item) {
		it.controller = new AbortController();
		if (it.docId !== null) {
			// The file is on the server; only following its processing failed.
			it.state = 'processing';
			it.message = '';
			void follow(it.key, it.docId);
			return;
		}
		it.state = 'queued';
		pump();
	}

	const canRetry = (it: Item) =>
		(it.state === 'error' || it.state === 'canceled') && (it.file !== null || it.docId !== null);

	function clearDone() {
		items = items.filter((i) => !['done', 'duplicate', 'rejected', 'canceled'].includes(i.state));
	}

	// ------------------------------------------------------- drag and drop --

	const hasFiles = (e: DragEvent) => Array.from(e.dataTransfer?.types ?? []).includes('Files');

	function onDragEnter(e: DragEvent) {
		if (!hasFiles(e)) return;
		e.preventDefault();
		dragDepth++;
	}

	function onDragOver(e: DragEvent) {
		if (!hasFiles(e)) return;
		e.preventDefault();
		if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
	}

	function onDragLeave(e: DragEvent) {
		if (!hasFiles(e)) return;
		dragDepth = Math.max(0, dragDepth - 1);
	}

	function onDrop(e: DragEvent) {
		if (!hasFiles(e)) return;
		e.preventDefault();
		dragDepth = 0;
		addFiles(e.dataTransfer?.files);
	}

	// ----------------------------------------------------------- URL import --

	function importUrl(e: SubmitEvent) {
		e.preventDefault();
		void submitUrl();
	}

	async function submitUrl() {
		urlTouched = true;
		urlServerError = '';
		urlNotice = '';
		urlAlert = '';
		if (urlError) {
			document.getElementById('url')?.focus();
			return;
		}
		urlBusy = true;
		try {
			const res = await api().importUrl({ url: url.trim(), official });
			const name = titleOf(res.document);
			urlNotice = fmt(res.created ? t.importer.urlDone : t.importer.urlKnown, { name });
			if (res.created) {
				const key = nextKey++;
				items.push({
					key,
					file: null,
					name,
					size: res.document.size,
					state: 'processing',
					sent: 1,
					message: '',
					docId: res.document.id,
					status: null,
					controller: new AbortController()
				});
				void follow(key, res.document.id);
			}
			url = '';
			urlTouched = false;
			official = false;
			void refreshInbox();
		} catch (err) {
			if (handleUnauthorized(err)) return;
			if (err instanceof ApiError && err.code === 'feature_disabled') {
				urlServerError = t.importer.urlDisabled;
			} else if (err instanceof ApiError && err.status >= 400 && err.status < 500) {
				// Refused addresses, unsupported files, too large: about this link.
				urlServerError = err.message;
			} else {
				urlAlert = errorMessage(err);
			}
			if (urlServerError) document.getElementById('url')?.focus();
		} finally {
			urlBusy = false;
		}
	}

	// -------------------------------------------------------------- display --

	function statusText(it: Item): string {
		switch (it.state) {
			case 'queued':
				return t.importer.queued;
			case 'uploading':
				return fmt(t.importer.uploading, { percent: Math.round(it.sent * 100) });
			case 'duplicate':
				return t.importer.duplicate;
			case 'rejected':
				return fmt(t.importer.rejected, { message: it.message });
			case 'error':
				return fmt(t.importer.uploadError, { message: it.message });
			case 'canceled':
				return t.importer.canceled;
			case 'failed':
				return fmt(t.importer.failed, { error: it.message || it.status?.error || '' });
			case 'done': {
				const n = it.status?.page_count;
				return n
					? fmt(t.importer.ready, { pages: plural(n, '1 page', '{count} pages') })
					: t.importer.readyNoPages;
			}
			case 'processing': {
				if (!it.status) return t.importer.waiting;
				const v = viewStatus(it.status);
				switch (v.phase) {
					case 'reading':
						return fmt(t.importer.reading, { done: v.done, total: v.total });
					case 'ocr':
						return fmt(t.importer.ocr, {
							done: Math.min(v.total, v.done + 1),
							total: v.total
						});
					case 'analyzing':
						return fmt(t.importer.analyzing, { done: v.done, total: v.total });
					case 'no_engine':
						return t.importer.noEngine;
					default:
						return t.importer.waiting;
				}
			}
		}
	}

	/** Progress 0..1 for the bar, or null for none. */
	function barValue(it: Item): number | null {
		if (it.state === 'uploading') return it.sent;
		if (it.state === 'processing') return it.status ? viewStatus(it.status).fraction : null;
		return null;
	}

	const finished = $derived(
		items.some((i) => ['done', 'duplicate', 'rejected', 'canceled'].includes(i.state))
	);
	const tone = (it: Item) =>
		it.state === 'done' || it.state === 'duplicate'
			? 'ok'
			: it.state === 'failed' || it.state === 'rejected' || it.state === 'error'
				? 'bad'
				: '';
</script>

<svelte:head>
	<title>{t.importer.title} · {t.app.name}</title>
</svelte:head>

<svelte:window
	ondragenter={onDragEnter}
	ondragover={onDragOver}
	ondragleave={onDragLeave}
	ondrop={onDrop}
/>

<div class="container" data-testid="import">
	<h1>{t.importer.title}</h1>
	<p class="muted">{t.importer.intro}</p>

	{#if tabbed}
		<div
			class="tabs"
			role="tablist"
			aria-label={t.integrations.tabsLabel}
			data-testid="import-tabs"
		>
			{#each tabs as k (k)}
				<button
					type="button"
					role="tab"
					id="tab-{k}"
					aria-selected={tab === k}
					aria-controls="panel-{k}"
					tabindex={tab === k ? 0 : -1}
					class="tab"
					onclick={() => (tab = k)}
					onkeydown={tabKey}
				>
					{tabLabel(k)}
				</button>
			{/each}
		</div>
		{#if tab === 'paperless'}
			<div id="panel-paperless" role="tabpanel" aria-labelledby="tab-paperless" class="panel">
				<PaperlessPanel />
			</div>
		{:else if tab === 'homebox'}
			<div id="panel-homebox" role="tabpanel" aria-labelledby="tab-homebox" class="panel">
				<HomeboxPanel />
			</div>
		{/if}
	{/if}

	<div
		id="panel-files"
		role={tabbed ? 'tabpanel' : undefined}
		aria-labelledby={tabbed ? 'tab-files' : undefined}
		hidden={tabbed && tab !== 'files'}
	>
		{#if shareError}<p class="alert" role="alert" data-testid="share-error">{shareError}</p>{/if}
		{#if shareNotice}<p class="notice" role="status">{shareNotice}</p>{/if}
		{#if sharedLink}<p class="notice" data-testid="shared-link">{t.share.fromText}</p>{/if}
		{#if shared && shared.files.length + shared.rejected.length > 0}
			<section class="section card shared" aria-labelledby="shared-h" data-testid="shared">
				<h2 id="shared-h">{t.share.title}</h2>
				<p class="muted">{t.share.intro}</p>
				<ul class="shared-files">
					{#each shared.files as f, i (i)}
						<li>
							<span class="file-name">{f.name}</span>
							<span class="muted size">{formatSize(f.size)}</span>
						</li>
					{/each}
					{#each shared.rejected as r, i (i)}
						<li class="bad">
							<span class="file-name">{r.filename}</span>
							<span>{fmt(t.importer.rejected, { message: r.message })}</span>
						</li>
					{/each}
				</ul>
				<div class="form-actions">
					<button
						type="button"
						class="btn btn-primary"
						disabled={shareBusy || shared.files.length === 0}
						onclick={importShared}
					>
						{shareBusy ? t.share.importing : t.share.import}
					</button>
					<button type="button" class="btn" disabled={shareBusy} onclick={discardShared}>
						{t.share.discard}
					</button>
				</div>
			</section>
		{/if}

		<div class="zone" class:active={dragDepth > 0} data-testid="dropzone">
			<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
				<path
					d="M12 16V4m0 0-4.5 4.5M12 4l4.5 4.5M4 15v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3"
					fill="none"
					stroke="currentColor"
					stroke-width="2"
					stroke-linecap="round"
					stroke-linejoin="round"
				/>
			</svg>
			<p class="zone-title" aria-hidden="true">
				{dragDepth > 0 ? t.importer.dropActive : t.importer.drop}
			</p>
			<p class="muted zone-or" aria-hidden="true">{t.importer.dropHint}</p>
			<button type="button" class="btn btn-primary" onclick={() => picker?.click()}>
				{t.importer.pick}
			</button>
			<input
				bind:this={picker}
				class="visually-hidden"
				type="file"
				multiple
				accept={ACCEPT}
				tabindex="-1"
				aria-label={t.importer.pick}
				data-testid="file-input"
				onchange={(e) => {
					addFiles(e.currentTarget.files);
					e.currentTarget.value = '';
				}}
			/>
			<p class="help muted">{t.importer.pickHint}</p>
		</div>
		<p class="scan-link">
			<a href={resolve('/scan')} data-testid="import-scan">{t.scan.importLink}</a>
			<span aria-hidden="true">·</span>
			<a href={resolve('/nameplates')} data-testid="import-nameplates">{t.nameplates.importLink}</a>
			<span aria-hidden="true">·</span>
			<a href={resolve('/find')} data-testid="import-find">{t.finder.importLink}</a>
			<span aria-hidden="true">·</span>
			<a href="{resolve('/find')}?purge=1" data-testid="import-purge">{t.finder.purgeLink}</a>
		</p>

		<p class="visually-hidden" role="status" aria-live="polite">{announcement}</p>

		{#if items.length}
			<section class="section" aria-labelledby="uploads-h">
				<div class="page-head">
					<h2 id="uploads-h">{t.importer.files}</h2>
					{#if finished}
						<button type="button" class="btn small" onclick={clearDone}>
							{t.importer.clearDone}
						</button>
					{/if}
				</div>
				<ul class="files" data-testid="uploads">
					{#each items as it (it.key)}
						{@const value = barValue(it)}
						<li class="file card" data-state={it.state} data-testid="upload">
							<div class="file-head">
								<span class="file-name">{it.name}</span>
								{#if it.size !== null}<span class="muted size">{formatSize(it.size)}</span>{/if}
							</div>
							{#if it.state === 'uploading' || it.state === 'processing'}
								<div
									class="bar"
									role="progressbar"
									aria-label={fmt(
										it.state === 'uploading'
											? t.importer.uploadProgress
											: t.importer.processProgress,
										{ name: it.name }
									)}
									aria-valuemin="0"
									aria-valuemax="100"
									aria-valuenow={value === null ? undefined : Math.round(value * 100)}
								>
									<span
										class:indeterminate={value === null}
										style:width="{Math.round((value ?? 0.15) * 100)}%"
									></span>
								</div>
							{/if}
							<div class="file-foot">
								<span class="file-status {tone(it)}" data-testid="upload-status">
									{statusText(it)}
								</span>
								{#if it.state === 'uploading' || it.state === 'queued'}
									<button type="button" class="btn small" onclick={() => cancel(it)}>
										{t.importer.cancel}
									</button>
								{:else if canRetry(it)}
									<button type="button" class="btn small" onclick={() => retry(it)}>
										{t.importer.retry}
									</button>
								{/if}
							</div>
						</li>
					{/each}
				</ul>
			</section>
		{/if}

		{#if inboxTotal}
			<div class="inbox-cta card">
				<p>
					{inboxTotal === 1
						? t.importer.inboxWaitingOne
						: fmt(t.importer.inboxWaiting, { count: inboxTotal })}
				</p>
				<a class="btn btn-primary" href={resolve('/inbox')}>{t.importer.toInbox}</a>
			</div>
		{/if}

		<section class="section" aria-labelledby="url-h" id="import-url">
			<h2 id="url-h">{t.importer.urlTitle}</h2>
			<p class="muted">{t.importer.urlIntro}</p>
			<form class="card" onsubmit={importUrl} novalidate>
				{#if urlAlert}
					<div class="alert url-alert" role="alert">
						<span>{urlAlert}</span>
						<button type="button" class="btn small" onclick={submitUrl} disabled={urlBusy}>
							{t.importer.retry}
						</button>
					</div>
				{/if}
				{#if urlNotice}<p class="notice" role="status">{urlNotice}</p>{/if}
				<TextField
					id="url"
					type="url"
					label={t.importer.urlLabel}
					placeholder={t.importer.urlPlaceholder}
					bind:value={url}
					error={urlError}
					autocomplete="off"
					autocapitalize="off"
					spellcheck="false"
					inputmode="url"
					oninput={() => (urlServerError = '')}
				/>
				<label class="check">
					<input type="checkbox" bind:checked={official} aria-describedby="url-official-hint" />
					<span>{t.provenance.official}</span>
				</label>
				<p class="check-hint" id="url-official-hint">{t.provenance.officialHint}</p>
				<div class="form-actions">
					<button type="submit" class="btn btn-primary" disabled={urlBusy}>
						{urlBusy ? t.importer.urlSubmitting : t.importer.urlSubmit}
					</button>
				</div>
			</form>
		</section>

		{#if session.canEdit}
			<section class="section" aria-labelledby="link-h" id="save-link">
				<h2 id="link-h">{t.links.sectionTitle}</h2>
				<p class="muted">{t.links.sectionIntro}</p>
				<div class="card">
					{#if linkNotice}
						<p class="notice" role="status" data-testid="link-notice">
							{linkNotice}
							<a href={linkNoticeHref}>{t.links.toLinkShort}</a>
						</p>
					{/if}
					{#key linkFormKey}
						<LinkForm initialUrl={linkUrl} initialTitle={linkTitle} oncreated={linkCreated} />
					{/key}
				</div>
			</section>

			<section class="section" aria-labelledby="bm-h">
				<h2 id="bm-h">{t.share.bookmarklet}</h2>
				<p class="muted">{t.share.bookmarkletIntro}</p>
				<!-- A bookmarklet is a javascript: link by design; it only opens this page. -->
				<!-- eslint-disable-next-line svelte/no-navigating-without-resolve -->
				<a class="btn bookmarklet" href={bookmarkletHref} data-testid="bookmarklet">
					{t.share.bookmarkletLabel}
				</a>
				<p class="muted hint">{t.share.shareHint}</p>
			</section>
		{/if}
	</div>
</div>

{#if dragDepth > 0}
	<div class="overlay" aria-hidden="true">
		<p>{t.importer.dropActive}</p>
	</div>
{/if}

<style>
	.tabs {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
		margin: 1rem 0 0.75rem;
		border-bottom: 1px solid var(--mh-line);
	}

	.tab {
		min-height: 44px;
		padding: 0.5rem 0.9rem;
		border: 0;
		border-bottom: 3px solid transparent;
		background: none;
		color: var(--mh-text);
		font: inherit;
		font-weight: 600;
		cursor: pointer;
	}

	.tab[aria-selected='true'] {
		border-bottom-color: var(--mh-honey-deep);
	}

	.tab:focus-visible {
		outline: 2px solid var(--mh-focus, var(--mh-honey-deep));
		outline-offset: 2px;
	}

	.panel {
		margin-bottom: 1.5rem;
	}

	.shared {
		margin-top: 1rem;
	}

	.shared-files {
		list-style: none;
		margin: 0 0 1rem;
		padding: 0;
	}

	.shared-files li {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
		padding: 0.4rem 0;
		border-bottom: 1px solid var(--mh-line);
	}

	.shared-files li.bad {
		color: var(--mh-danger);
	}

	.bookmarklet {
		cursor: grab;
	}

	.hint {
		margin-top: 0.75rem;
		font-size: 0.9rem;
	}

	.check-hint {
		margin: -4px 0 0 28px;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.url-alert {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
	}

	.scan-link {
		margin: 0.6rem 0 0;
		font-weight: 600;
	}

	.zone {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.4rem;
		margin-top: 1rem;
		padding: 1.75rem 1rem;
		border: 3px dashed var(--mh-field-line);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
		text-align: center;
	}

	.zone.active {
		border-color: var(--mh-text);
		background: var(--mh-honey-soft);
	}

	.zone svg {
		width: 2.75rem;
		height: 2.75rem;
	}

	.zone p {
		margin: 0;
	}

	.zone-title {
		font-size: 1.25rem;
		font-weight: 650;
	}

	.zone .help {
		margin-top: 0.4rem;
		font-size: 0.9rem;
	}

	/* Phones have no drag and drop: lead with the picker. */
	@media (pointer: coarse), (hover: none) {
		.zone-title,
		.zone-or {
			display: none;
		}
	}

	.files {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.file {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.85rem 1rem;
	}

	.file-head,
	.file-foot {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.25rem 0.75rem;
	}

	.file-name {
		font-weight: 700;
	}

	.size {
		font-size: 0.9rem;
	}

	.file-status {
		font-weight: 600;
	}

	.file-status.ok {
		color: var(--mh-ok);
	}

	.file-status.bad {
		color: var(--mh-danger);
	}

	@media (prefers-reduced-motion: no-preference) {
		.bar > span {
			transition: width 0.3s;
		}

		.bar > span.indeterminate {
			animation: pulse 1.2s ease-in-out infinite alternate;
		}
	}

	@keyframes pulse {
		from {
			opacity: 0.35;
		}
		to {
			opacity: 1;
		}
	}

	form .check {
		margin-bottom: 1rem;
	}

	.inbox-cta {
		margin-top: 1.25rem;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
	}

	.inbox-cta p {
		margin: 0;
		font-weight: 700;
	}

	.overlay {
		position: fixed;
		inset: 0;
		z-index: 20;
		display: flex;
		align-items: center;
		justify-content: center;
		background: rgb(244 180 0 / 22%);
		border: 6px dashed var(--mh-on-honey);
		pointer-events: none;
	}

	.overlay p {
		padding: 1rem 1.5rem;
		border-radius: var(--mh-radius);
		background: var(--mh-paper);
		color: var(--mh-on-honey);
		font-size: 1.5rem;
		font-weight: 650;
	}
</style>
