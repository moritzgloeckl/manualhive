<script lang="ts">
	import { onDestroy } from 'svelte';
	import { beforeNavigate, goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { api, ApiError, isAbort } from '#lib/api/index.ts';
	import type { DocumentStatus } from '#lib/api/types.ts';
	import Icon from '#lib/components/Icon.svelte';
	import { confirmDestructive } from '#lib/confirm.svelte.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { poll } from '#lib/poll.ts';
	import { isSettled, statusChanged, viewStatus } from '#lib/processing.ts';
	import { uploadFile } from '#lib/upload.ts';
	import CornerEditor from '#lib/scan/CornerEditor.svelte';
	import { fullQuad, isConvex, type Quad } from '#lib/scan/geometry.ts';
	import { stripMetadata } from '#lib/scan/exif.ts';
	import { DecodeError, flatten, forget, grabFrame, prepare } from '#lib/scan/image.ts';
	import { cleanOriginals, move, removeAt, scanFileName } from '#lib/scan/pages.ts';
	import { buildPdf } from '#lib/scan/pdf.ts';
	import { serialQueue } from '#lib/scan/queue.ts';
	import { SCAN_MODES, type ScanMode } from '#lib/scan/warp.ts';

	interface ScanPage {
		id: number;
		/** The photo as taken (attached to the PDF when kept). */
		photo: Blob;
		mime: string;
		modified: number;
		preview: string | null;
		aspect: number;
		/** Normalised corners (0..1). */
		quad: Quad | null;
		detected: Quad | null;
		found: boolean;
		/** The flattened page (JPEG) and its object URL. */
		result: Blob | null;
		resultUrl: string | null;
		busy: boolean;
		error: string;
		/** Bumped when the photo changes, so results of the old photo are dropped. */
		generation: number;
	}

	type Phase = 'edit' | 'building' | 'uploading' | 'processing' | 'done' | 'duplicate';

	let pages = $state<ScanPage[]>([]);
	let nextId = 1;
	/** All decoding and flattening runs here, one photo at a time. */
	const queue = serialQueue();
	let mode = $state<ScanMode>('enhanced');
	let keepOriginals = $state(true);
	let announcement = $state('');

	let takeInput = $state<HTMLInputElement>();
	let chooseInput = $state<HTMLInputElement>();
	let retakeInput = $state<HTMLInputElement>();
	let retakeId: number | null = null;

	// Corner editor
	let editingId = $state<number | null>(null);
	let draft = $state<Quad | null>(null);
	const editing = $derived(pages.find((p) => p.id === editingId) ?? null);
	const editingIndex = $derived(pages.findIndex((p) => p.id === editingId));
	const draftTwisted = $derived(draft !== null && !isConvex(draft));

	// Upload
	let phase = $state<Phase>('edit');
	let sent = $state(0);
	let uploadError = $state('');
	/** Originals that could not be cleaned (HEIC) and were left out of the PDF. */
	let skippedOriginals = $state(0);
	let docId = $state<number | null>(null);
	let status = $state<DocumentStatus | null>(null);
	let uploadController: AbortController | null = null;
	let leaving = false;

	// Live camera
	const canLive =
		typeof window !== 'undefined' &&
		window.isSecureContext &&
		typeof navigator.mediaDevices?.getUserMedia === 'function';
	let camera = $state<'off' | 'starting' | 'on'>('off');
	let cameraError = $state('');
	let stream: MediaStream | null = null;
	let video = $state<HTMLVideoElement>();

	const ready = $derived(pages.length > 0 && pages.every((p) => p.result && !p.busy));
	const anyBusy = $derived(pages.some((p) => p.busy));
	const unsaved = $derived(pages.length > 0 && (phase === 'edit' || phase === 'building'));

	onDestroy(() => {
		stopCamera();
		uploadController?.abort();
		for (const p of pages) revoke(p);
	});

	beforeNavigate((nav) => {
		if (!unsaved || leaving) return;
		if (nav.willUnload) {
			nav.cancel();
			return;
		}
		const to = nav.to?.url;
		nav.cancel();
		if (!to) return;
		void confirmDestructive(t.scan.leaveConfirm, t.scan.leaveAction).then((ok) => {
			if (!ok) return;
			leaving = true;
			void goto(to);
		});
	});

	function revoke(p: ScanPage) {
		if (p.preview) URL.revokeObjectURL(p.preview);
		if (p.resultUrl) URL.revokeObjectURL(p.resultUrl);
	}

	function find(id: number): ScanPage | undefined {
		return pages.find((p) => p.id === id);
	}

	function update(id: number, change: Partial<ScanPage>) {
		const p = find(id);
		if (p) Object.assign(p, change);
	}

	function problem(e: unknown): string {
		return e instanceof DecodeError
			? t.scan.decodeError
			: fmt(t.scan.pageError, { message: e instanceof Error ? e.message : String(e) });
	}

	/** Whether page `id` still shows the photo of `generation` (not removed or retaken). */
	function current(id: number, generation: number): ScanPage | undefined {
		const p = find(id);
		return p && p.generation === generation ? p : undefined;
	}

	/** Finds the page in a new photo and flattens it. */
	function load(id: number): Promise<void> {
		const p = find(id);
		if (!p) return Promise.resolve();
		const generation = p.generation;
		update(id, { busy: true, error: '' });
		return queue(async () => {
			const cur = current(id, generation);
			if (!cur) return;
			try {
				const prep = await prepare(cur.photo);
				const now = current(id, generation);
				if (!now) return;
				if (now.preview) URL.revokeObjectURL(now.preview);
				update(id, {
					preview: URL.createObjectURL(prep.preview),
					aspect: prep.aspect,
					quad: prep.quad,
					detected: prep.quad,
					found: prep.found
				});
				await flattenNow(id, generation);
			} catch (e) {
				if (current(id, generation)) update(id, { busy: false, error: problem(e) });
			}
		});
	}

	/** (Re)builds the flattened page from the photo, corners and clean-up mode. */
	function render(id: number): Promise<void> {
		const p = find(id);
		if (!p?.quad) return Promise.resolve();
		const generation = p.generation;
		update(id, { busy: true, error: '' });
		return queue(async () => {
			if (!current(id, generation)) return;
			try {
				await flattenNow(id, generation);
			} catch (e) {
				if (current(id, generation)) update(id, { busy: false, error: problem(e) });
			}
		});
	}

	/** Flattens page `id` now (inside the queue); drops the result if the photo changed. */
	async function flattenNow(id: number, generation: number) {
		const p = current(id, generation);
		if (!p?.quad) return;
		const out = await flatten(p.photo, p.quad, mode);
		const cur = current(id, generation);
		if (!cur) return;
		if (cur.resultUrl) URL.revokeObjectURL(cur.resultUrl);
		update(id, { result: out.jpeg, resultUrl: URL.createObjectURL(out.jpeg), busy: false });
	}

	function addPhotos(files: Blob[]) {
		if (phase !== 'edit') return;
		for (const file of files) {
			const id = nextId++;
			pages.push({
				id,
				photo: file,
				mime: file.type,
				modified: file instanceof File ? file.lastModified : Date.now(),
				preview: null,
				aspect: 4 / 3,
				quad: null,
				detected: null,
				found: false,
				result: null,
				resultUrl: null,
				busy: true,
				error: '',
				generation: 0
			});
			announcement = fmt(t.scan.added, { n: pages.length });
			// Queued: photos are decoded one at a time, even across selections.
			void load(id);
		}
	}

	function picked(input: HTMLInputElement) {
		const files = Array.from(input.files ?? []);
		input.value = '';
		addPhotos(files);
	}

	function retake(p: ScanPage) {
		retakeId = p.id;
		retakeInput?.click();
	}

	function retaken(input: HTMLInputElement) {
		const file = input.files?.[0];
		input.value = '';
		const id = retakeId;
		retakeId = null;
		if (!file || id === null) return;
		const p = find(id);
		if (!p || p.busy) return;
		revoke(p);
		forget(p.photo);
		update(id, {
			generation: p.generation + 1,
			photo: file,
			mime: file.type,
			modified: file.lastModified,
			preview: null,
			resultUrl: null,
			result: null,
			quad: null,
			detected: null
		});
		void load(id);
	}

	function reorder(i: number, to: number) {
		pages = move(pages, i, to);
		announcement = fmt(t.scan.moved, { n: Math.min(pages.length, Math.max(1, to + 1)) });
		// Keep focus on the same button of the moved page where possible.
		const dir = to < i ? 'up' : 'down';
		queueMicrotask(() =>
			document
				.querySelector<HTMLButtonElement>(`[data-testid="scan-page"]:nth-child(${to + 1}) .${dir}`)
				?.focus()
		);
	}

	function removePage(i: number) {
		const p = pages[i];
		if (p.busy) return;
		if (p.id === editingId) closeEditor();
		revoke(p);
		forget(p.photo);
		pages = removeAt(pages, i);
		announcement = fmt(t.scan.removed, { n: i + 1 });
	}

	function openEditor(p: ScanPage) {
		if (!p.quad) return;
		editingId = p.id;
		draft = p.quad.map((c) => ({ ...c })) as Quad;
		queueMicrotask(() => document.getElementById('adjust-h')?.focus());
	}

	function closeEditor() {
		const id = editingId;
		editingId = null;
		draft = null;
		if (id !== null)
			queueMicrotask(() => document.querySelector<HTMLElement>(`[data-adjust="${id}"]`)?.focus());
	}

	function resetDetected() {
		const q = editing?.detected;
		if (q) draft = q.map((c) => ({ ...c })) as Quad;
	}

	function applyEditor() {
		if (!editing || !draft || draftTwisted) return;
		const id = editing.id;
		update(id, { quad: draft });
		closeEditor();
		void render(id);
	}

	async function setMode(m: ScanMode) {
		mode = m;
		await Promise.all(pages.filter((p) => p.quad).map((p) => render(p.id)));
	}

	// --------------------------------------------------------- camera --
	async function startCamera() {
		cameraError = '';
		camera = 'starting';
		try {
			stream = await navigator.mediaDevices.getUserMedia({
				video: {
					facingMode: { ideal: 'environment' },
					width: { ideal: 3840 },
					height: { ideal: 2160 }
				},
				audio: false
			});
			camera = 'on';
			queueMicrotask(() => {
				if (video && stream) {
					video.srcObject = stream;
					void video.play().catch(() => {});
				}
			});
		} catch (e) {
			stopCamera();
			const name = e instanceof DOMException ? e.name : '';
			cameraError =
				name === 'NotAllowedError' || name === 'SecurityError'
					? t.scan.cameraDenied
					: t.scan.cameraUnavailable;
		}
	}

	function stopCamera() {
		for (const track of stream?.getTracks() ?? []) track.stop();
		stream = null;
		if (video) video.srcObject = null;
		camera = 'off';
	}

	async function captureFrame() {
		if (!video || !video.videoWidth) return;
		const blob = await grabFrame(video);
		addPhotos([new File([blob], 'camera.jpg', { type: 'image/jpeg', lastModified: Date.now() })]);
	}

	// --------------------------------------------------------- upload --
	async function upload() {
		if (!ready || phase !== 'edit') return;
		uploadError = '';
		phase = 'building';
		stopCamera();
		let file: File;
		try {
			const jpegs = await Promise.all(
				pages.map(async (p) => ({ jpeg: new Uint8Array(await p.result!.arrayBuffer()) }))
			);
			// Originals go in without GPS position and camera details;
			// a format that cannot be cleaned (HEIC) is left out.
			const cleaned = keepOriginals
				? cleanOriginals(
						await Promise.all(
							pages.map(async (p) => ({
								data: new Uint8Array(await p.photo.arrayBuffer()),
								mime: p.mime,
								modified: p.modified
							}))
						),
						stripMetadata
					)
				: { originals: [], skipped: 0 };
			const originals = cleaned.originals;
			skippedOriginals = cleaned.skipped;
			const now = new Date();
			const name = scanFileName(now);
			const pdf = buildPdf(jpegs, originals, { title: name.replace(/\.pdf$/, ''), created: now });
			file = new File([pdf], name, { type: 'application/pdf' });
		} catch (e) {
			phase = 'edit';
			uploadError = fmt(t.scan.uploadError, { message: errorMessage(e) });
			return;
		}
		phase = 'uploading';
		sent = 0;
		uploadController = new AbortController();
		try {
			const res = await uploadFile(api().uploadUrl(), file, {
				signal: uploadController.signal,
				onProgress: (f) => (sent = f)
			});
			const doc = res.documents[0];
			if (!doc) {
				phase = 'edit';
				uploadError = fmt(t.scan.uploadError, {
					message: res.rejected[0]?.message ?? t.errors.generic
				});
				return;
			}
			docId = doc.id;
			if (!doc.created) {
				phase = 'duplicate';
				announcement = t.scan.duplicate;
				return;
			}
			phase = 'processing';
			announcement = t.scan.done;
			void follow(doc.id);
		} catch (e) {
			if (isAbort(e)) return;
			phase = 'edit';
			if (!handleUnauthorized(e))
				uploadError = fmt(t.scan.uploadError, {
					message: e instanceof ApiError ? e.message : errorMessage(e)
				});
		}
	}

	async function follow(id: number) {
		const controller = new AbortController();
		uploadController = controller;
		try {
			const st = await poll<DocumentStatus>({
				fetch: (signal) => api().documentStatus(id, signal),
				done: isSettled,
				changed: statusChanged,
				onUpdate: (s) => (status = s),
				signal: controller.signal
			});
			status = st;
			phase = 'done';
		} catch (e) {
			if (!isAbort(e)) handleUnauthorized(e);
		}
	}

	function statusText(): string {
		if (!status) return t.importer.waiting;
		if (status.status === 'ready') {
			const n = status.page_count;
			return n
				? fmt(t.importer.ready, { pages: plural(n, '1 page', '{count} pages') })
				: t.importer.readyNoPages;
		}
		if (status.status === 'failed') return fmt(t.importer.failed, { error: status.error ?? '' });
		const v = viewStatus(status);
		switch (v.phase) {
			case 'reading':
				return fmt(t.importer.reading, { done: v.done, total: v.total });
			case 'ocr':
				return fmt(t.importer.ocr, { done: Math.min(v.total, v.done + 1), total: v.total });
			case 'analyzing':
				return fmt(t.importer.analyzing, { done: v.done, total: v.total });
			case 'no_engine':
				return t.importer.noEngine;
			default:
				return t.importer.waiting;
		}
	}

	function restart() {
		uploadController?.abort();
		for (const p of pages) revoke(p);
		pages = [];
		phase = 'edit';
		status = null;
		docId = null;
		uploadError = '';
		skippedOriginals = 0;
		queueMicrotask(() => document.getElementById('scan-h')?.focus());
	}

	const modeLabel: Record<ScanMode, string> = {
		enhanced: t.scan.modeEnhanced,
		gray: t.scan.modeGray,
		color: t.scan.modeColor
	};
</script>

<svelte:head>
	<title>{t.scan.title} · {t.app.name}</title>
</svelte:head>

<div class="container scan">
	<h1 id="scan-h" tabindex="-1">{t.scan.title}</h1>
	<p class="muted">{t.scan.intro}</p>

	<p class="visually-hidden" role="status" aria-live="polite">{announcement}</p>

	{#if phase === 'edit' || phase === 'building'}
		<section class="card capture" aria-label={t.scan.title}>
			<div class="capture-actions">
				<button
					type="button"
					class="btn btn-primary"
					onclick={() => takeInput?.click()}
					disabled={phase !== 'edit'}
					data-testid="scan-take"
				>
					<Icon name="camera" size={18} />
					{t.scan.takePhoto}
				</button>
				<button
					type="button"
					class="btn"
					onclick={() => chooseInput?.click()}
					disabled={phase !== 'edit'}
					data-testid="scan-choose"
				>
					<Icon name="upload" size={18} />
					{t.scan.choosePhotos}
				</button>
				{#if canLive && camera === 'off'}
					<button type="button" class="btn" onclick={startCamera} data-testid="scan-live">
						{t.scan.liveCamera}
					</button>
				{/if}
			</div>
			<input
				bind:this={takeInput}
				class="visually-hidden"
				type="file"
				accept="image/*"
				capture="environment"
				tabindex="-1"
				aria-label={t.scan.takePhoto}
				data-testid="scan-take-input"
				onchange={(e) => picked(e.currentTarget)}
			/>
			<input
				bind:this={chooseInput}
				class="visually-hidden"
				type="file"
				accept="image/*"
				multiple
				tabindex="-1"
				aria-label={t.scan.choosePhotos}
				data-testid="scan-file-input"
				onchange={(e) => picked(e.currentTarget)}
			/>
			<input
				bind:this={retakeInput}
				class="visually-hidden"
				type="file"
				accept="image/*"
				capture="environment"
				tabindex="-1"
				aria-hidden="true"
				onchange={(e) => retaken(e.currentTarget)}
			/>
			<p class="help muted">{t.scan.pickHint}</p>
			{#if cameraError}<p class="alert" role="alert" data-testid="camera-error">
					{cameraError}
				</p>{/if}
			{#if camera !== 'off'}
				<div class="live">
					<video
						bind:this={video}
						playsinline
						muted
						aria-label={t.scan.cameraVideo}
						data-testid="scan-video"
					></video>
					{#if camera === 'starting'}<p class="muted" role="status">{t.scan.cameraStarting}</p>{/if}
					<div class="capture-actions">
						<button
							type="button"
							class="btn btn-primary"
							onclick={captureFrame}
							disabled={camera !== 'on'}
						>
							<Icon name="camera" size={18} />
							{t.scan.capture}
						</button>
						<button type="button" class="btn" onclick={stopCamera}>{t.scan.closeCamera}</button>
					</div>
				</div>
			{/if}
		</section>

		{#if editing && draft && editing.preview}
			<section class="card adjust" aria-labelledby="adjust-h" data-testid="corner-editor">
				<h2 id="adjust-h" tabindex="-1">{fmt(t.scan.adjustTitle, { n: editingIndex + 1 })}</h2>
				<CornerEditor src={editing.preview} aspect={editing.aspect} bind:quad={draft} />
				{#if draftTwisted}<p class="field-error" role="alert">{t.scan.twisted}</p>{/if}
				<div class="form-actions">
					<button
						type="button"
						class="btn btn-primary"
						onclick={applyEditor}
						disabled={draftTwisted}
						data-testid="corner-apply"
					>
						{t.scan.apply}
					</button>
					<button type="button" class="btn" onclick={closeEditor}>{t.scan.cancelAdjust}</button>
					{#if editing.detected}
						<button type="button" class="btn btn-ghost" onclick={resetDetected}>
							{t.scan.detected}
						</button>
					{/if}
					<button type="button" class="btn btn-ghost" onclick={() => (draft = fullQuad(1, 1))}>
						{t.scan.wholePhoto}
					</button>
				</div>
			</section>
		{/if}

		<section class="section" aria-labelledby="pages-h">
			<h2 id="pages-h">{t.scan.pages}</h2>
			{#if !pages.length}
				<div class="card empty" data-testid="scan-empty">
					<h3>{t.scan.empty}</h3>
					<p class="muted">{t.scan.emptyHelp}</p>
				</div>
			{:else}
				<ol class="pages" data-testid="scan-pages">
					{#each pages as p, i (p.id)}
						<li
							class="card page"
							data-testid="scan-page"
							data-ready={p.result && !p.busy ? 'true' : 'false'}
						>
							<div class="thumb">
								{#if p.resultUrl && !p.busy}
									<img src={p.resultUrl} alt={fmt(t.scan.thumbAlt, { n: i + 1 })} />
								{:else if p.busy}
									<span class="spinner" aria-hidden="true"></span>
								{/if}
							</div>
							<div class="page-body">
								<strong>{fmt(t.scan.pageN, { n: i + 1 })}</strong>
								{#if p.busy}
									<span class="muted" role="status">{t.scan.processing}</span>
								{:else if p.error}
									<span class="field-error" role="alert">{p.error}</span>
								{:else if !p.found}
									<span class="warn" data-testid="scan-not-found">{t.scan.notFound}</span>
								{/if}
								<div class="page-actions">
									<button
										type="button"
										class="btn small"
										data-adjust={p.id}
										disabled={!p.quad || p.busy || phase !== 'edit'}
										onclick={() => openEditor(p)}
										data-testid="scan-adjust"
									>
										{t.scan.adjust}
									</button>
									<button
										type="button"
										class="btn small icon up"
										disabled={i === 0 || phase !== 'edit'}
										onclick={() => reorder(i, i - 1)}
										aria-label={fmt(t.scan.moveUp, { n: i + 1 })}
										title={fmt(t.scan.moveUp, { n: i + 1 })}
									>
										<Icon name="up" size={16} />
									</button>
									<button
										type="button"
										class="btn small icon down"
										disabled={i === pages.length - 1 || phase !== 'edit'}
										onclick={() => reorder(i, i + 1)}
										aria-label={fmt(t.scan.moveDown, { n: i + 1 })}
										title={fmt(t.scan.moveDown, { n: i + 1 })}
									>
										<Icon name="down" size={16} />
									</button>
									<button
										type="button"
										class="btn small icon"
										disabled={p.busy || phase !== 'edit'}
										onclick={() => retake(p)}
										aria-label={fmt(t.scan.retake, { n: i + 1 })}
										title={fmt(t.scan.retake, { n: i + 1 })}
									>
										<Icon name="camera" size={16} />
									</button>
									<button
										type="button"
										class="btn small icon danger"
										disabled={p.busy || phase !== 'edit'}
										onclick={() => removePage(i)}
										aria-label={fmt(t.scan.remove, { n: i + 1 })}
										title={fmt(t.scan.remove, { n: i + 1 })}
										data-testid="scan-remove"
									>
										<Icon name="close" size={16} />
									</button>
								</div>
							</div>
						</li>
					{/each}
				</ol>
			{/if}
		</section>

		{#if pages.length}
			<section class="card options" aria-label={t.scan.mode}>
				<fieldset>
					<legend>{t.scan.mode}</legend>
					<div class="modes">
						{#each SCAN_MODES as m (m)}
							<label class="check">
								<input
									type="radio"
									name="scan-mode"
									value={m}
									checked={mode === m}
									disabled={phase !== 'edit' || anyBusy}
									onchange={() => setMode(m)}
								/>
								{modeLabel[m]}
							</label>
						{/each}
					</div>
				</fieldset>
				<label class="check">
					<input type="checkbox" bind:checked={keepOriginals} disabled={phase !== 'edit'} />
					<span>
						{t.scan.keepOriginals}
						<small class="muted">{t.scan.keepOriginalsHelp}</small>
					</span>
				</label>
				{#if uploadError}<p class="alert" role="alert">{uploadError}</p>{/if}
				<button
					type="button"
					class="btn btn-primary btn-block"
					disabled={!ready || phase !== 'edit' || editingId !== null}
					onclick={upload}
					data-testid="scan-upload"
				>
					{phase === 'building'
						? t.scan.building
						: fmt(t.scan.upload, { pages: plural(pages.length, '1 page', '{count} pages') })}
				</button>
			</section>
		{/if}
	{:else}
		<section class="card result" aria-labelledby="result-h" data-testid="scan-result">
			{#if phase === 'uploading'}
				<h2 id="result-h">{fmt(t.scan.uploading, { percent: Math.round(sent * 100) })}</h2>
				<div
					class="bar"
					role="progressbar"
					aria-label={t.scan.uploadProgress}
					aria-valuemin="0"
					aria-valuemax="100"
					aria-valuenow={Math.round(sent * 100)}
				>
					<span style:width="{Math.round(sent * 100)}%"></span>
				</div>
			{:else}
				<h2 id="result-h">{phase === 'duplicate' ? t.scan.duplicate : t.scan.done}</h2>
				{#if skippedOriginals > 0}
					<p class="notice" role="status" data-testid="scan-originals-skipped">
						{fmt(plural(skippedOriginals, t.scan.originalsSkippedOne, t.scan.originalsSkipped), {
							count: skippedOriginals
						})}
					</p>
				{/if}
				{#if phase !== 'duplicate'}
					<p data-testid="scan-status" data-status={status?.status ?? 'queued'}>{statusText()}</p>
				{/if}
				<div class="form-actions">
					<a class="btn btn-primary" href={resolve('/inbox')}>{t.scan.openInbox}</a>
					{#if docId !== null}
						<a class="btn" href={resolve('/view/[doc]', { doc: String(docId) })}>
							{t.scan.openDocument}
						</a>
					{/if}
					<button type="button" class="btn" onclick={restart} data-testid="scan-again">
						{t.scan.again}
					</button>
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	.scan h1:focus,
	.adjust h2:focus {
		outline: none;
	}

	.capture,
	.adjust,
	.options,
	.result {
		margin-top: 1rem;
	}

	.capture-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
	}

	.capture-actions .btn {
		gap: 0.4rem;
	}

	.help {
		margin: 0.6rem 0 0;
		font-size: 14px;
	}

	.capture .alert {
		margin: 0.6rem 0 0;
	}

	.live {
		margin-top: 0.75rem;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.live video {
		width: 100%;
		max-height: 60vh;
		background: #000;
		border-radius: var(--mh-radius-sm);
	}

	.pages {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 0.6rem;
	}

	.page {
		display: flex;
		gap: 0.8rem;
		align-items: flex-start;
		margin: 0;
	}

	.thumb {
		flex: 0 0 72px;
		height: 96px;
		display: grid;
		place-items: center;
		background: var(--mh-canvas);
		border-radius: var(--mh-radius-chip);
		overflow: hidden;
	}

	.thumb img {
		max-width: 100%;
		max-height: 100%;
		display: block;
	}

	.page-body {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		min-width: 0;
		flex: 1;
	}

	.page-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.35rem;
	}

	.btn.icon {
		min-width: var(--mh-tap);
		padding-inline: 0.5rem;
	}

	.warn {
		color: var(--mh-honey-deep);
		font-weight: 600;
		font-size: 14px;
	}

	fieldset {
		border: 0;
		margin: 0 0 0.75rem;
		padding: 0;
	}

	legend {
		font: var(--mh-h2);
		margin-bottom: 0.4rem;
	}

	.modes {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 1rem;
	}

	.options .check small {
		display: block;
	}

	.options .btn-block {
		margin-top: 0.75rem;
	}

	.empty h3 {
		margin: 0 0 0.25rem;
	}

	.empty p {
		margin: 0;
	}

	.spinner {
		width: 1.25rem;
		height: 1.25rem;
		border: 1px solid var(--mh-line);
		border-top-color: var(--mh-text);
		border-radius: 50%;
	}

	@media (prefers-reduced-motion: no-preference) {
		.spinner {
			animation: spin 0.8s linear infinite;
		}
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}

	@media (min-width: 900px) {
		.pages {
			grid-template-columns: repeat(auto-fill, minmax(320px, 1fr));
		}
	}
</style>
