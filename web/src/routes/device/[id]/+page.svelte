<script lang="ts">
	import { onDestroy } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api, ApiError } from '#lib/api/index.ts';
	import type {
		DeviceDetail,
		Document,
		DocumentStatus,
		Favorite,
		Label,
		LinkCreated,
		Location,
		Note,
		Chapter,
		Pin
	} from '#lib/api/types.ts';
	import Consumables from '#lib/components/Consumables.svelte';
	import DeviceLog from '#lib/components/DeviceLog.svelte';
	import Maintenance from '#lib/components/Maintenance.svelte';
	import AiExtractions from '#lib/components/AiExtractions.svelte';
	import DocEditDialog from '#lib/components/DocEditDialog.svelte';
	import WarrantyPapers from '#lib/components/WarrantyPapers.svelte';
	import { devicePhoto } from '#lib/badge.ts';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LinkForm from '#lib/components/LinkForm.svelte';
	import MiniPage from '#lib/components/MiniPage.svelte';
	import PageNotes from '#lib/components/PageNotes.svelte';
	import DeviceAnnotations from '#lib/components/DeviceAnnotations.svelte';
	import DeviceRecalls from '#lib/components/DeviceRecalls.svelte';
	import AskBox from '#lib/components/AskBox.svelte';
	import SearchPanel from '#lib/components/SearchPanel.svelte';
	import ShareLinks from '#lib/components/ShareLinks.svelte';
	import SlimEdition from '#lib/components/SlimEdition.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { customFields, formatDay, formatPrice, mainDocument, warranty } from '#lib/device.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { locationChain, rememberSearch } from '#lib/home.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { viewStatus } from '#lib/processing.ts';
	import { session } from '#lib/session.svelte.ts';
	import { viewerHash } from '#lib/viewer.ts';
	import {
		offlineEntry,
		offlineSupported,
		removeOffline,
		saveOffline,
		type OfflineEntry
	} from '#lib/offline.ts';

	let device = $state<DeviceDetail | null>(null);
	let locations = $state<Location[]>([]);
	let favorite = $state<Favorite | null>(null);
	let labels = $state<Label[]>([]);
	let notes = $state<Note[]>([]);
	let tocs = $state<Record<number, Chapter[]>>({});
	/** Documents whose full chapter list is shown. */
	let allChapters = $state<Record<number, boolean>>({});
	let editing = $state<Document | null>(null);
	/** Chapter chips shown before "All sections (n)". */
	const CHIPS = 6;
	let statuses = $state<Record<number, DocumentStatus>>({});
	let error = $state('');
	let notFound = $state(false);
	let favBusy = $state(false);
	/** The offline copy of this (favorite) device. */
	let offline = $state<OfflineEntry | null>(null);
	let offlineBusy = $state(false);
	let offlineError = $state('');
	const canOffline = offlineSupported();
	let query = $state('');
	let editingPins = $state(false);
	let pinBusy = $state(false);
	let innerWidth = $state(1024);
	/** Bumped when maintenance changes the history or the consumables. */
	let historyVersion = $state(0);
	// Bumped when an AI suggestion is accepted (a new task or part).
	let aiVersion = $state(0);
	/** Phones: the shorter placeholder ("Search {device}"). */
	const narrow = $derived(innerWidth < 600);

	const id = $derived(Number(page.params.id));

	// Each load gets a number; responses of an older load (the user moved on
	// to another device meanwhile) are dropped.
	let generation = 0;
	let destroyed = false;
	onDestroy(() => {
		destroyed = true;
		generation++;
	});

	async function load(deviceId: number) {
		const gen = ++generation;
		error = '';
		notFound = false;
		device = null;
		editingPins = false;
		tocs = {};
		statuses = {};
		const a = api();
		try {
			const [d, favorites, locs, labelList, noteList] = await Promise.all([
				a.device(deviceId),
				a.favorites(),
				a.locations(),
				a.labels(deviceId).catch(() => [] as Label[]),
				a.deviceNotes(deviceId).catch(() => [] as Note[])
			]);
			if (gen !== generation) return;
			device = d;
			favorite = favorites.find((f) => f.device_id === deviceId) ?? null;
			offline = canOffline ? offlineEntry(deviceId) : null;
			offlineError = '';
			locations = locs;
			labels = labelList;
			notes = noteList;
			a.recordRecent({ device_id: deviceId }).catch(() => {});
			for (const doc of d.documents) {
				if (doc.kind === 'link') continue;
				if (doc.status === 'ready') void loadToc(doc.id, gen);
				else if (doc.status !== 'failed') void watch(doc.id, gen);
			}
		} catch (e) {
			if (gen !== generation || handleUnauthorized(e)) return;
			if (e instanceof ApiError && (e.status === 404 || e.status === 400)) notFound = true;
			else error = errorMessage(e, t.device.error);
		}
	}

	async function loadToc(docId: number, gen: number) {
		try {
			const toc = await api().chapters(docId);
			if (gen === generation) tocs = { ...tocs, [docId]: toc };
		} catch {
			// The chapters are a shortcut only.
		}
	}

	/** Polls a document that is being read until it is ready or failed. */
	async function watch(docId: number, gen: number) {
		for (let wait = 1000; gen === generation && !destroyed; wait = Math.min(wait * 1.5, 5000)) {
			try {
				const st = await api().documentStatus(docId);
				if (gen !== generation) return;
				statuses = { ...statuses, [docId]: st };
				if (st.status === 'ready' || st.status === 'failed') {
					if (device) {
						device = {
							...device,
							documents: device.documents.map((d) =>
								d.id === docId ? { ...d, status: st.status, page_count: st.page_count } : d
							)
						};
					}
					if (st.status === 'ready') void loadToc(docId, gen);
					return;
				}
			} catch (e) {
				if (handleUnauthorized(e)) return;
			}
			await new Promise((r) => setTimeout(r, wait));
		}
	}

	async function retry(doc: Document) {
		try {
			const st = await api().reprocess(doc.id);
			statuses = { ...statuses, [doc.id]: st };
			if (device) {
				device = {
					...device,
					documents: device.documents.map((d) =>
						d.id === doc.id ? { ...d, status: st.status } : d
					)
				};
			}
			void watch(doc.id, generation);
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		}
	}

	$effect(() => {
		void load(id);
	});

	async function toggleFavorite() {
		if (!device) return;
		favBusy = true;
		try {
			if (favorite) {
				await api().removeFavorite(favorite.id);
				favorite = null;
				if (canOffline) {
					await removeOffline(device.id);
					offline = null;
				}
			} else {
				favorite = await api().addFavorite({ device_id: device.id });
				if (canOffline) void updateOffline();
			}
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		} finally {
			favBusy = false;
		}
	}

	/** Saves (or refreshes) the offline copy of this favorite device. */
	async function updateOffline() {
		if (!device || !session.user) return;
		const deviceId = device.id;
		offlineBusy = true;
		offlineError = '';
		try {
			const a = api();
			const entry = await saveOffline(deviceId, {
				userId: session.user.id,
				load: (i) => a.device(i),
				c: a.client,
				root: resolve('/')
			});
			if (device?.id === deviceId && favorite) offline = entry;
		} catch {
			offlineError = t.device.offlineFailed;
		} finally {
			offlineBusy = false;
		}
	}

	const docTitle = (docId: number) => {
		const doc = device?.documents.find((d) => d.id === docId);
		return doc ? titleOf(doc, device?.name) : '';
	};

	async function changePins(f: (d: DeviceDetail) => Promise<Pin[]>) {
		if (!device) return;
		pinBusy = true;
		try {
			const d = device;
			const pins = await f(d);
			if (device === d) device = { ...d, pins };
		} catch (e) {
			if (!handleUnauthorized(e)) error = errorMessage(e);
		} finally {
			pinBusy = false;
		}
	}

	function movePin(index: number, delta: number) {
		void changePins((d) => {
			const ids = d.pins.map((p) => p.id);
			const [moved] = ids.splice(index, 1);
			ids.splice(index + delta, 0, moved);
			return api().reorderPins(d.id, ids);
		});
	}

	function removePin(pin: Pin) {
		void changePins(async (d) => {
			await api().deletePin(pin.id);
			return d.pins.filter((p) => p.id !== pin.id);
		});
	}

	function notesChanged(change: { note?: Note; removed?: number }) {
		if (change.removed !== undefined) notes = notes.filter((n) => n.id !== change.removed);
		const note = change.note;
		if (note) {
			notes = notes.some((n) => n.id === note.id)
				? notes.map((n) => (n.id === note.id ? note : n))
				: [...notes, note];
		}
	}

	function linkHref(docId: number): string {
		return resolve('/link/[doc]', { doc: String(docId) });
	}

	function hostOf(url: string): string {
		try {
			return new URL(url).hostname;
		} catch {
			return '';
		}
	}

	/** "Add a link" form (web manuals and videos). */
	let addingLink = $state(false);
	let linkNotice = $state('');

	async function linkCreated(res: LinkCreated) {
		addingLink = false;
		linkNotice = fmt(res.created ? t.links.saved : t.links.known, {
			name: titleOf(res.document, device?.name ?? null)
		});
		if (res.snapshot_error)
			linkNotice += ' ' + fmt(t.links.snapshotFailed, { message: res.snapshot_error });
		try {
			const d = await api().device(id);
			if (device && d.id === device.id) device = d;
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	function viewerHref(docId: number, pageNo: number): string {
		return resolve('/view/[doc]', { doc: String(docId) }) + viewerHash(pageNo);
	}

	function roomHref(locId: number): string {
		return resolve('/browse') + `?location=${locId}`;
	}

	/** Search everything instead of this device (the scope chip's ×). */
	function unscope() {
		const q = query.trim();
		if (q) rememberSearch(q);
		void goto(resolve('/search') + (q ? `?q=${encodeURIComponent(q)}` : ''));
	}

	function docSaved(saved: Document) {
		if (device) {
			device = {
				...device,
				documents: device.documents.map((d) => (d.id === saved.id ? { ...d, ...saved } : d))
			};
		}
	}

	function docMeta(doc: Document): string {
		if (doc.kind === 'link' && doc.link) {
			const type = doc.doc_type === 'video' ? t.docTypes.video : t.docTypes.web_manual;
			return `${type} · ${hostOf(doc.link.url)}`;
		}
		const type = doc.mime.startsWith('image/') ? t.device.typePhoto : t.device.typePdf;
		return doc.page_count
			? `${type} · ${plural(doc.page_count, t.device.pagesOne, t.device.pages)}`
			: type;
	}

	/** Rooms from the top down to the device's room (for the breadcrumb). */
	const path = $derived(device ? locationChain(locations, device.location_id) : []);
	const main = $derived(device ? mainDocument(device.documents) : null);
	const w = $derived(
		device ? warranty(device.warranty_end, device.warranty_start ?? device.purchase_date) : null
	);
	const extra = $derived(device ? customFields(device.custom_fields) : []);
	const details = $derived(
		device
			? (
					[
						[t.device.brand, device.brand, false],
						[t.device.model, device.model, true],
						[t.device.serial, device.serial, true],
						[t.device.category, device.category, false],
						[
							t.device.purchaseDate,
							device.purchase_date ? formatDay(device.purchase_date) : null,
							false
						],
						[t.device.seller, device.seller, false],
						[t.device.price, formatPrice(device.price_cents, device.currency), false],
						...extra.map(([k, v]) => [k, v, false])
					] as [string, string | null, boolean][]
				).filter(([, v]) => v)
			: []
	);
	const sticker = $derived(labels[0] ?? null);
</script>

<svelte:window bind:innerWidth />

<svelte:head>
	<title>{device?.name ?? t.app.loading} · {t.app.name}</title>
</svelte:head>

{#if editing && device}
	<DocEditDialog
		doc={editing}
		deviceName={device.name}
		onsaved={docSaved}
		onclose={() => (editing = null)}
	/>
{/if}

<div class="device-page">
	{#if notFound}
		<StateMessage kind="empty" title={t.device.notFound} />
		<a class="btn" href={resolve('/browse')}>{t.app.navBrowse}</a>
	{:else if error && !device}
		<StateMessage kind="error" message={error} onretry={() => load(id)} />
	{:else if !device}
		<StateMessage kind="loading" />
	{:else}
		<nav class="crumbs" aria-label={t.device.breadcrumb}>
			<ol>
				<li><a href={resolve('/browse')}>{t.app.navBrowse}</a></li>
				{#each path as loc (loc.id)}
					<li><a href={roomHref(loc.id)}>{loc.name}</a></li>
				{/each}
			</ol>
		</nav>

		<div class="head">
			<HexBadge
				name={device.name}
				size={60}
				emoji={device.icon_emoji}
				photo={devicePhoto(device)}
			/>
			<div class="head-text">
				<h1>{device.name}</h1>
				{#if device.brand || device.model || path.length}
					<p class="sub">
						{#if device.brand}{device.brand}{/if}
						{#if device.model}<span class="mono">{device.model}</span>{/if}
						{#if path.length}
							{#if device.brand || device.model}<span aria-hidden="true"> · </span>{/if}
							{path.map((l) => l.name).join(', ')}
						{/if}
					</p>
				{/if}
			</div>
			<div class="actions">
				{#if !session.lan}
					<button
						type="button"
						class="btn star"
						aria-pressed={favorite !== null}
						onclick={toggleFavorite}
						disabled={favBusy}
						title={t.device.favorite}
					>
						<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
							<path
								d="m12 3.5 2.6 5.3 5.9.9-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z"
								stroke-width="1.7"
								stroke-linejoin="round"
							/>
						</svg>
						<span class="visually-hidden">{t.device.favorite}</span>
					</button>
				{/if}
				{#if session.canEdit}
					<a class="btn" href={resolve('/manage/devices/[id]', { id: String(device.id) })}>
						{t.device.edit}<span class="visually-hidden"> {t.device.editHidden}</span>
					</a>
					<a class="btn" href={resolve('/device/[id]/sticker', { id: String(device.id) })}>
						{t.device.printSticker}
					</a>
				{/if}
				<a
					class="btn"
					href={resolve('/device/[id]/cheat-sheet', { id: String(device.id) })}
					data-testid="cheat-sheet-button"
				>
					{t.device.cheatSheet}
				</a>
				<a
					class="btn blinking"
					href={resolve('/device/[id]/blinking', { id: String(device.id) })}
					data-testid="blinking-button"
					title={t.codes.blinkingHint}
				>
					<span class="blink-dot" aria-hidden="true"></span>{t.codes.blinking}
				</a>
				{#if main}
					<a class="btn btn-primary" href={viewerHref(main.id, 1)}>{t.device.openManual}</a>
				{/if}
			</div>
		</div>
		{#if canOffline && favorite}
			<div class="offline" data-testid="offline-status">
				{#if offline}
					<span class="offline-chip" data-testid="offline-available">
						<Icon name="cloud" size={17} />
						{offline.complete ? t.device.offlineAvailable : t.device.offlinePartial}
					</span>
				{:else if !offlineBusy}
					<span class="muted">{t.device.offlineNotYet}</span>
				{/if}
				<button type="button" class="btn small" onclick={updateOffline} disabled={offlineBusy}>
					{offlineBusy ? t.device.offlineSaving : t.device.offlineUpdate}
				</button>
				{#if offlineError}<span class="offline-error" role="alert">{offlineError}</span>{/if}
			</div>
		{/if}
		{#if error}<p class="alert" role="alert">{error}</p>{/if}
		<DeviceRecalls deviceId={device.id} />

		<div class="cols">
			<div class="left">
				<div class="device-search">
					<SearchPanel
						bind:query
						label={t.device.searchIn}
						labelHidden
						placeholder={fmt(
							narrow ? t.device.searchInPlaceholderShort : t.device.searchInPlaceholder,
							{ name: device.name }
						)}
						deviceId={device.id}
						scope={device.name}
						onunscope={unscope}
					/>
				</div>

				{#if !query.trim()}
					<AskBox deviceId={device.id} {narrow} />
					{#if device.pins.length || session.canEdit}
						<section aria-labelledby="pins-h">
							<div class="section-head">
								<h2 id="pins-h">{t.device.pins}</h2>
								{#if session.canEdit && device.pins.length}
									<button
										type="button"
										class="btn small"
										aria-pressed={editingPins}
										onclick={() => (editingPins = !editingPins)}
									>
										{editingPins ? t.device.donePins : t.device.editPins}
									</button>
								{:else if device.pins.length}
									<span class="muted hint">{t.device.pinsFromViewer}</span>
								{/if}
							</div>
							{#if device.pins.length}
								<ul class="pins" data-testid="device-pins">
									{#each device.pins as pin, i (pin.id)}
										<li>
											<a class="pin" href={viewerHref(pin.document_id, pin.page_no)}>
												<MiniPage width={40} height={52} mark={i === 0 ? 3 : 2} />
												<span class="pin-text">
													<span class="pin-title">{pin.title}</span>
													<span class="pin-sub">{docTitle(pin.document_id)}</span>
													<span class="pageref">
														{fmt(t.device.pinPage, { page: pin.page_no })}
													</span>
												</span>
											</a>
											{#if editingPins}
												<div class="pin-tools">
													<button
														type="button"
														class="btn small"
														disabled={pinBusy || i === 0}
														onclick={() => movePin(i, -1)}
														aria-label={fmt(t.device.moveUp, { title: pin.title })}
													>
														↑
													</button>
													<button
														type="button"
														class="btn small"
														disabled={pinBusy || i === device.pins.length - 1}
														onclick={() => movePin(i, 1)}
														aria-label={fmt(t.device.moveDown, { title: pin.title })}
													>
														↓
													</button>
													<button
														type="button"
														class="btn small"
														disabled={pinBusy}
														onclick={() => removePin(pin)}
														aria-label={fmt(t.device.removePin, { title: pin.title })}
													>
														×
													</button>
												</div>
											{/if}
										</li>
									{/each}
								</ul>
							{:else}
								<p class="muted">{t.device.pinHint}</p>
							{/if}
						</section>
					{/if}

					<section aria-labelledby="docs-h">
						<div class="section-head">
							<h2 id="docs-h">{t.device.documents}</h2>
							{#if session.canEdit}
								<div class="head-actions">
									{#if device.documents.length}
										<a class="btn btn-ghost small" href={resolve('/import')}>
											<Icon name="plus" size={16} />{t.device.addDocument}
										</a>
									{/if}
									<button
										type="button"
										class="btn btn-ghost small"
										aria-expanded={addingLink}
										aria-controls="device-link-form"
										onclick={() => {
											addingLink = !addingLink;
											linkNotice = '';
										}}
									>
										<Icon name="link" size={16} />{t.links.addToDevice}
									</button>
								</div>
							{/if}
						</div>
						{#if linkNotice}<p class="notice" role="status">{linkNotice}</p>{/if}
						{#if addingLink}
							<div class="card add-link" id="device-link-form">
								<h3>{fmt(t.links.addToDeviceTitle, { name: device.name })}</h3>
								<LinkForm
									deviceId={device.id}
									idPrefix="device-link"
									oncreated={linkCreated}
									oncancel={() => (addingLink = false)}
								/>
							</div>
						{/if}
						{#if device.documents.length}
							<ul class="docs">
								{#each device.documents as doc (doc.id)}
									{@const st = statuses[doc.id]}
									{@const view = st ? viewStatus(st) : null}
									{@const allChips = tocs[doc.id] ?? []}
									{@const chips = allChapters[doc.id] ? allChips : allChips.slice(0, CHIPS)}
									{#if doc.kind === 'link' && doc.link}
										<li data-testid="device-doc" data-kind="link" data-status={doc.status}>
											<span class="link-tile" aria-hidden="true">
												<Icon name={doc.doc_type === 'video' ? 'play' : 'link'} size={22} />
											</span>
											<div class="doc-text">
												<div class="doc-top">
													<a class="doc-title" href={linkHref(doc.id)}>
														{titleOf(doc, device.name)}
													</a>
												</div>
												<p class="doc-meta">{docMeta(doc)}</p>
												{#if doc.link.timestamps.length}
													<ul
														class="toc-chips"
														aria-label={fmt(t.links.jumpTo + ': {title}', {
															title: titleOf(doc, device.name)
														})}
														data-testid="device-link-timestamps"
													>
														{#each doc.link.timestamps.slice(0, CHIPS) as ts, i (i)}
															<li>
																<a
																	class="chip"
																	href={ts.url}
																	target="_blank"
																	rel="noopener noreferrer external"
																	title={ts.label}
																>
																	<span class="faint">{ts.time}</span>
																	<span class="chip-text">{ts.label || ts.time}</span>
																</a>
															</li>
														{/each}
														{#if doc.link.timestamps.length > CHIPS}
															<li>
																<a class="chip more" href={linkHref(doc.id)}>
																	{fmt(t.device.allSections, { count: doc.link.timestamps.length })}
																</a>
															</li>
														{/if}
													</ul>
												{/if}
											</div>
										</li>
									{:else}
										<li data-testid="device-doc" data-status={doc.status}>
											<MiniPage width={40} height={52} mark={-1} />
											<div class="doc-text">
												<div class="doc-top">
													<a class="doc-title" href={viewerHref(doc.id, 1)}>
														{titleOf(doc, device.name)}
													</a>
													{#if doc.official}
														<span class="official" title={t.provenance.official}>
															{t.provenance.officialBadge}
														</span>
													{/if}
													{#if doc.status === 'failed'}
														<span class="failed">{t.device.failed}</span>
													{:else if doc.status !== 'ready'}
														<span class="reading" role="status">
															<span class="spinner" aria-hidden="true"></span>
															{view && view.total
																? fmt(t.device.reading, { done: view.done, total: view.total })
																: t.device.readingShort}
														</span>
													{/if}
												</div>
												<p class="doc-meta">
													{docMeta(doc)}
													{#if session.canEdit}
														<button
															type="button"
															class="btn btn-ghost small doc-edit-btn"
															onclick={() => (editing = doc)}
														>
															{t.docEdit.open}<span class="visually-hidden">
																{fmt(t.docEdit.openHidden, { name: titleOf(doc, device.name) })}
															</span>
														</button>
													{/if}
												</p>
												{#if doc.status === 'failed' && session.canEdit}
													<button type="button" class="btn small" onclick={() => retry(doc)}>
														{t.device.retry}<span class="visually-hidden">
															{fmt(t.device.retryHidden, {
																title: titleOf(doc, device.name)
															})}
														</span>
													</button>
												{/if}
												{#if chips.length}
													<ul
														class="toc-chips"
														aria-label={fmt(t.device.chapters, {
															title: titleOf(doc, device.name)
														})}
													>
														{#each chips as c (c.id)}
															<li>
																<a
																	class="chip"
																	href={viewerHref(doc.id, c.page_no)}
																	title={c.title}
																>
																	<span class="faint">{c.page_no}</span>
																	<span class="chip-text">{c.title}</span>
																</a>
															</li>
														{/each}
														{#if allChips.length > CHIPS}
															<li>
																<button
																	type="button"
																	class="chip more"
																	aria-expanded={!!allChapters[doc.id]}
																	onclick={() =>
																		(allChapters = {
																			...allChapters,
																			[doc.id]: !allChapters[doc.id]
																		})}
																>
																	{allChapters[doc.id]
																		? t.device.fewerSections
																		: fmt(t.device.allSections, { count: allChips.length })}
																</button>
															</li>
														{/if}
													</ul>
												{/if}
											</div>
										</li>
									{/if}
								{/each}
							</ul>
						{:else}
							<div class="card empty" data-testid="device-empty">
								<h3>{t.device.noDocumentsTitle}</h3>
								<p class="muted">
									{session.canEdit ? t.device.noDocumentsEditor : t.device.noDocumentsReader}
								</p>
								{#if session.canEdit}
									<div class="empty-actions">
										<a class="btn btn-primary" href={resolve('/import')}>{t.device.addADocument}</a>
										<!-- The finder fills in brand and model and files the import here. -->
										<a
											class="btn"
											href="{resolve('/find')}?device={device.id}"
											data-testid="device-find"
										>
											{t.finder.title}
										</a>
									</div>
								{/if}
							</div>
						{/if}
					</section>

					{#if session.canEdit && !session.lan}
						<AiExtractions
							deviceId={device.id}
							onchange={() => {
								aiVersion++;
								historyVersion++;
							}}
						/>
					{/if}
					{#key aiVersion}
						<Maintenance
							deviceId={device.id}
							canEdit={session.canEdit}
							onchange={() => historyVersion++}
						/>
					{/key}
					{#key historyVersion}
						<DeviceLog deviceId={device.id} canEdit={session.canEdit} currency={device.currency} />
						<Consumables deviceId={device.id} canEdit={session.canEdit} />
					{/key}
				{/if}
			</div>

			<div class="right">
				{#if details.length || w}
					<section class="card" aria-labelledby="facts-h">
						<div class="card-head">
							<h2 id="facts-h">{t.device.facts}</h2>
							{#if session.canEdit}
								<a href={resolve('/manage/devices/[id]', { id: String(device.id) })}>
									{t.device.edit}<span class="visually-hidden"> {t.device.facts}</span>
								</a>
							{/if}
						</div>
						<dl class="facts">
							{#each details as [k, v, mono] (k)}
								<div class="row">
									<dt>{k}</dt>
									<dd class:mono>{v}</dd>
								</div>
							{/each}
						</dl>
						{#if w}
							<div class="warranty" data-testid="warranty" data-state={w.state}>
								<dl class="facts">
									<div class="row">
										<dt>{t.device.warranty}</dt>
										<dd class:expired={w.state === 'expired'}>
											{fmt(
												w.state === 'expired'
													? t.device.warrantyExpired
													: w.state === 'expiring'
														? t.device.warrantyEnds
														: t.device.warrantyUntil,
												{ date: w.date }
											)}
										</dd>
									</div>
									{#if device.warranty_start}
										<div class="row">
											<dt>{t.device.warrantyFrom}</dt>
											<dd>{formatDay(device.warranty_start)}</dd>
										</div>
									{/if}
									{#if device.warranty_notes}
										<div class="row">
											<dt>{t.device.extendedWarranty}</dt>
											<dd class="notes">{device.warranty_notes}</dd>
										</div>
									{/if}
								</dl>
								{#if w.state !== 'expired'}
									<div class="wbar" class:soon={w.state === 'expiring'} aria-hidden="true">
										<span style:width="{Math.max(3, Math.round(w.left * 100))}%"></span>
									</div>
									<p class="wnote" class:warn={w.state === 'expiring'}>
										{#if w.state === 'expiring'}
											{w.days === 0
												? t.device.endsToday
												: plural(w.days, t.device.endsSoonOne, t.device.endsSoon)}
										{:else if w.months === 0}
											{t.device.lessThanMonth}
										{:else}
											{plural(w.months, t.device.monthLeft, t.device.monthsLeft)}
										{/if}
									</p>
								{/if}
							</div>
						{/if}
					</section>
				{/if}

				{#if !session.lan}
					<!-- Receipts and warranty cards are not for guests. -->
					<WarrantyPapers deviceId={device.id} canEdit={session.canEdit} />
				{/if}

				{#if notes.length || session.canEdit}
					<div class="card note-card" data-testid="device-note">
						<PageNotes
							deviceId={device.id}
							title={t.device.note}
							empty={t.device.noNote}
							{notes}
							canEdit={session.canEdit}
							onchange={notesChanged}
						/>
					</div>
				{/if}

				{#if !session.lan}
					<DeviceAnnotations deviceId={device.id} />
				{/if}

				<section class="card" aria-labelledby="cheat-h" data-testid="cheat-card">
					<h2 id="cheat-h">{t.device.cheatSheet}</h2>
					<p class="muted sticker-text">{t.device.cheatSheetHelp}</p>
					<a href={resolve('/device/[id]/cheat-sheet', { id: String(device.id) })}>
						{t.device.cheatSheetOpen}
					</a>
				</section>

				{#if !session.lan}
					{#key device.id}
						<SlimEdition deviceId={device.id} />
					{/key}
				{/if}

				{#if session.canEdit && !session.lan}
					{#key device.id}
						<ShareLinks target={{ device: device.id }} intro={t.shareLinks.introDevice} />
					{/key}
				{/if}

				<section class="card" aria-labelledby="sticker-h" data-testid="sticker-card">
					<h2 id="sticker-h">{t.device.sticker}</h2>
					{#if sticker}
						<p class="sticker-text">
							{t.device.stickerOpens}
							<strong>
								{sticker.target === 'page' && sticker.pin_title && sticker.page_no
									? fmt(t.device.stickerPage, { title: sticker.pin_title, page: sticker.page_no })
									: t.device.stickerDevice}
							</strong>.
							<span class="mono faint">{sticker.id}</span>
						</p>
						{#if session.canEdit}
							<a href={resolve('/manage/labels')}>{t.device.stickerChange}</a>
						{/if}
					{:else}
						<p class="muted sticker-text">{t.device.stickerNone}</p>
						{#if session.canEdit}
							<a href={resolve('/device/[id]/sticker', { id: String(device.id) })}>
								{t.device.stickerPrint}
							</a>
						{/if}
					{/if}
				</section>
			</div>
		</div>
	{/if}
</div>

<style>
	.offline {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem 0.75rem;
		margin: 0 0 1rem;
		font-size: 0.95rem;
	}

	.offline-chip {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
		padding: 0.2rem 0.6rem;
		border-radius: var(--mh-radius-chip);
		border: 1px solid var(--mh-line);
		background: var(--mh-surface);
		color: var(--mh-ok);
		font-weight: 600;
	}

	.offline-error {
		color: var(--mh-danger);
	}

	.device-page {
		max-width: 1100px;
		padding: 24px 40px 48px;
	}

	.blink-dot {
		width: 9px;
		height: 9px;
		border-radius: 50%;
		background: var(--mh-danger);
		box-shadow: 0 0 0 3px var(--mh-danger-soft);
	}

	@media (prefers-reduced-motion: no-preference) {
		.blink-dot {
			animation: blink 1.6s steps(2, jump-none) infinite;
		}
	}

	@keyframes blink {
		50% {
			opacity: 0.25;
		}
	}

	.crumbs ol {
		list-style: none;
		margin: 0 0 16px;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 4px;
		font-size: 13.5px;
		color: var(--mh-muted);
	}

	.crumbs li + li::before {
		content: '›';
		margin-right: 4px;
		color: var(--mh-faint);
	}

	.crumbs a {
		text-decoration: none;
	}

	.crumbs a:hover {
		text-decoration: underline;
	}

	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 16px;
		padding-bottom: 22px;
		border-bottom: 1px solid var(--mh-line);
	}

	.head-text {
		flex: 1 1 16rem;
		min-width: 0;
	}

	.head h1 {
		margin: 0;
	}

	.sub {
		margin: 4px 0 0;
		font-size: 14px;
		color: var(--mh-muted);
	}

	.sub .mono {
		font-size: 13px;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
	}

	.star {
		width: var(--mh-tap);
		padding: 0;
	}

	.star svg {
		width: 18px;
		height: 18px;
		fill: none;
		stroke: var(--mh-honey-deep);
	}

	.star[aria-pressed='true'] svg {
		fill: var(--mh-honey);
	}

	.star[aria-pressed='true'] {
		border-color: var(--mh-honey-deep);
	}

	.cols {
		display: flex;
		gap: 28px;
		margin-top: 24px;
		align-items: flex-start;
	}

	.left {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 28px;
	}

	.right {
		flex: none;
		width: 320px;
		display: flex;
		flex-direction: column;
		gap: 16px;
	}

	.hint {
		font-size: 13px;
	}

	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.pins {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 13rem), 1fr));
		gap: 12px;
	}

	.pins li {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}

	.pin {
		flex: 1;
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 14px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		color: var(--mh-text);
		text-decoration: none;
	}

	.pins li:first-child .pin {
		border-color: var(--mh-honey-line);
	}

	.pin:hover {
		border-color: var(--mh-field-line);
	}

	.pin-text {
		min-width: 0;
		display: flex;
		flex-direction: column;
	}

	.pin-title {
		font-weight: 600;
		font-size: 14.5px;
	}

	.pin-sub {
		margin-top: 2px;
		font-size: 12.5px;
		color: var(--mh-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.pin .pageref {
		margin-top: 5px;
	}

	.pin-tools {
		display: flex;
		gap: 6px;
	}

	.head-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}

	.add-link {
		margin-bottom: 1rem;
	}

	.add-link h3 {
		margin-top: 0;
	}

	.link-tile {
		display: flex;
		align-items: center;
		justify-content: center;
		flex: none;
		width: 40px;
		height: 52px;
		border: 1px solid var(--mh-line);
		border-radius: 6px;
		background: var(--mh-honey-soft);
		color: var(--mh-text);
	}

	.docs {
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
	}

	.docs > li {
		display: flex;
		gap: 14px;
		padding: 16px 18px;
	}

	.docs > li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.doc-text {
		flex: 1;
		min-width: 0;
	}

	.doc-top {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		align-items: baseline;
		gap: 4px 12px;
	}

	.doc-title {
		font-weight: 600;
		font-size: 15px;
		color: var(--mh-text);
		text-decoration: none;
	}

	.doc-title:hover {
		text-decoration: underline;
	}

	.doc-meta {
		margin: 3px 0 0;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.reading {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.spinner {
		width: 12px;
		height: 12px;
		border: 2px solid var(--mh-line);
		border-top-color: var(--mh-muted);
		border-radius: 50%;
	}

	@media (prefers-reduced-motion: no-preference) {
		.spinner {
			animation: spin 0.9s linear infinite;
		}
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}

	.failed {
		font-size: 12.5px;
		font-weight: 600;
		color: var(--mh-danger);
		background: var(--mh-danger-soft);
		border-radius: var(--mh-radius-chip);
		padding: 1px 8px;
	}

	.doc-text > .btn {
		margin-top: 8px;
	}

	.toc-chips {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
		margin-top: 10px;
	}

	.toc-chips li {
		max-width: 100%;
		min-width: 0;
	}

	.toc-chips .chip {
		font-size: 12.5px;
		background: var(--mh-bg);
		border-color: var(--mh-line-2);
		padding: 3px 8px;
		max-width: 100%;
		min-width: 0;
	}

	.chip-text {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.toc-chips .more {
		font-weight: 600;
		cursor: pointer;
	}

	.official {
		font-size: 12px;
		font-weight: 600;
		color: var(--mh-honey-deep);
		background: var(--mh-honey-soft);
		border-radius: var(--mh-radius-chip);
		padding: 1px 8px;
	}

	.doc-meta {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px 10px;
	}

	.doc-edit-btn {
		padding: 2px 8px;
	}

	.empty h3 {
		font: var(--mh-h2);
		color: var(--mh-text);
		margin: 0 0 4px;
	}

	.empty .btn {
		margin-top: 12px;
	}

	.empty-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0 8px;
	}

	.card h2 {
		margin: 0 0 10px;
	}

	.card-head {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		margin-bottom: 4px;
	}

	.card-head h2 {
		margin: 0;
	}

	.card-head a,
	.card > a {
		font-size: 13px;
		font-weight: 600;
		text-decoration: none;
	}

	.facts {
		margin: 0;
		font-size: 13.5px;
	}

	.row {
		display: flex;
		justify-content: space-between;
		gap: 12px;
		padding: 9px 0;
		border-top: 1px solid var(--mh-line-2);
	}

	.warranty .row {
		padding-bottom: 2px;
	}

	dt {
		color: var(--mh-muted);
	}

	dd {
		margin: 0;
		text-align: right;
	}

	dd.mono {
		font-size: 13.5px;
		overflow-wrap: anywhere;
	}

	dd.notes {
		overflow-wrap: anywhere;
	}

	dd.expired {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.wbar {
		margin-top: 8px;
		height: 6px;
		border-radius: 3px;
		background: var(--mh-line-2);
		overflow: hidden;
	}

	.wbar span {
		display: block;
		height: 100%;
		border-radius: 3px;
		background: var(--mh-honey);
	}

	.wbar.soon span {
		background: var(--mh-text-2);
	}

	.wnote {
		margin: 6px 0 0;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.wnote.warn {
		color: var(--mh-text);
		font-weight: 600;
	}

	.note-card :global(#notes-h) {
		margin: 0 0 10px;
	}

	.sticker-text {
		margin: 0 0 8px;
		font-size: 13.5px;
		line-height: 1.45;
	}

	@media (max-width: 1100px) {
		/* Stretch: with flex-start, long chapter titles would widen the column. */
		.cols {
			flex-direction: column;
			align-items: stretch;
		}

		.right {
			width: 100%;
		}
	}

	@media (max-width: 899.98px) {
		.device-page {
			padding: 16px 16px 32px;
		}

		.actions {
			width: 100%;
		}

		.actions .btn-primary {
			flex: 1;
		}
	}

	@media (pointer: coarse) {
		.card-head a,
		.card > a,
		.crumbs a {
			display: inline-flex;
			align-items: center;
			min-height: 44px;
		}

		.doc-title {
			display: inline-flex;
			align-items: center;
			min-height: 44px;
		}

		.toc-chips .chip {
			min-height: 44px;
		}
	}
</style>
