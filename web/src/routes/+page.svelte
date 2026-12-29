<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api } from '#lib/api/index.ts';
	import type {
		Device,
		Document,
		DueTask,
		WarrantyEnding,
		Essential,
		Favorite,
		Location,
		Pin,
		Recent
	} from '#lib/api/types.ts';
	import { devicePhoto } from '#lib/badge.ts';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import WarrantyChip from '#lib/components/WarrantyChip.svelte';
	import MiniPage from '#lib/components/MiniPage.svelte';
	import AskBox from '#lib/components/AskBox.svelte';
	import SearchPanel from '#lib/components/SearchPanel.svelte';
	import StateMessage from '#lib/components/StateMessage.svelte';
	import { formatDay } from '#lib/device.ts';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { homeGrid, libraryStats, locationPath, recentSearches, relativeTime } from '#lib/home.ts';
	import { docTitle as titleOf } from '#lib/titles.ts';
	import { fmt, plural, t } from '#lib/i18n/index.ts';
	import { deviceIndex, deviceLabel, type DeviceInfo } from '#lib/labels.ts';
	import { session } from '#lib/session.svelte.ts';
	import { shell } from '#lib/shell.svelte.ts';
	import { viewerHash } from '#lib/viewer.ts';

	/** Favorites (or recently opened devices) on Home: at most this many. */
	const GRID_MAX = 6;
	const RECENTS_MAX = 4;
	const PINS_MAX = 5;

	interface HomeData {
		devices: Map<number, Device>;
		info: Map<number, DeviceInfo>;
		documents: Map<number, Document>;
		locations: Location[];
		favorites: Favorite[];
		recents: Recent[];
		essentials: Essential[];
	}

	let query = $state(page.url.searchParams.get('q') ?? '');
	/**
	 * Focus the search only with a mouse on a wide screen: on phones the
	 * keyboard would cover the house essentials.
	 */
	const focusSearch =
		typeof window !== 'undefined' &&
		window.matchMedia('(hover: hover) and (pointer: fine)').matches &&
		window.innerWidth >= 900;
	let innerWidth = $state(1024);
	/** Phones: the long placeholder would be cut off. */
	const narrow = $derived(innerWidth < 480);
	let data = $state<HomeData | null>(null);
	let pins = $state<{ pin: Pin; device: string }[]>([]);
	let due = $state<DueTask[]>([]);
	let dueError = $state('');
	let ending = $state<WarrantyEnding[]>([]);
	let endingError = $state('');
	let loadError = $state('');
	let searches = $state<string[]>([]);

	async function load() {
		loadError = '';
		const a = api();
		try {
			const [devices, brands, documents, locations, favorites, recents, essentials] =
				await Promise.all([
					a.devices(),
					a.brands(),
					a.documents(),
					a.locations(),
					a.favorites(),
					a.recents(12),
					a.essentials()
				]);
			data = {
				devices: new Map(devices.map((d) => [d.id, d])),
				info: deviceIndex(devices, brands),
				documents: new Map(documents.map((d) => [d.id, d])),
				locations,
				favorites,
				recents,
				essentials
			};
			void loadPins();
			void loadDue();
			void loadEnding();
		} catch (e) {
			if (handleUnauthorized(e)) return;
			loadError = errorMessage(e, t.home.loadError);
		}
	}

	/** Quick pages of the devices on the grid (a few small requests). */
	async function loadPins() {
		const shown = gridDevices;
		try {
			const lists = await Promise.all(shown.map((d) => api().devicePins(d.id)));
			pins = lists
				.flatMap((list, i) => list.map((pin) => ({ pin, device: shown[i].name })))
				.slice(0, PINS_MAX);
		} catch (e) {
			handleUnauthorized(e);
		}
	}

	/** Overdue tasks and tasks due within two weeks. */
	async function loadDue() {
		dueError = '';
		try {
			due = await api().dueTasks(14);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			dueError = errorMessage(e, t.home.dueError);
		}
	}

	/** Warranties that end within the next 60 days. */
	async function loadEnding() {
		endingError = '';
		// Warranty dates are household paperwork, not for guests.
		if (session.lan) {
			ending = [];
			return;
		}
		try {
			ending = await api().warrantiesEnding(60);
		} catch (e) {
			if (handleUnauthorized(e)) return;
			endingError = errorMessage(e, t.home.endingError);
		}
	}

	onMount(() => {
		searches = recentSearches();
		void load();
	});

	function syncUrl(q: string) {
		const url = new URL(page.url.href);
		if (q) url.searchParams.set('q', q);
		else url.searchParams.delete('q');
		// A real (replacing) navigation, so Back from the viewer restores the query.
		void goto(url, { replace: true, reset: false });
		if (!q) searches = recentSearches();
	}

	function docTitle(id: number): string {
		const d = data?.documents.get(id);
		return d ? titleOf(d) : `#${id}`;
	}

	function deviceHref(id: number): string {
		return resolve('/device/[id]', { id: String(id) });
	}

	function viewerHref(doc: number, pageNo: number | null): string {
		return resolve('/view/[doc]', { doc: String(doc) }) + viewerHash(pageNo ?? 1);
	}

	function roomOf(d: Device): string | null {
		if (!data) return null;
		const path = locationPath(data.locations, d.location_id);
		return path.length ? path[path.length - 1] : null;
	}

	/** First words of an essential's Markdown body, as plain text. */
	function excerpt(body: string): string {
		const text = body
			.replace(/[#*_`>[\]]/g, '')
			.replace(/\s+/g, ' ')
			.trim();
		return text.length > 80 ? `${text.slice(0, 79)}…` : text;
	}

	/** Where an essential is, or the start of its text. */
	function essentialSub(e: Essential): string {
		if (data && e.location_id !== null) {
			const path = locationPath(data.locations, e.location_id);
			if (path.length) return path.join(' › ');
		}
		return excerpt(e.body);
	}

	const searching = $derived(query.trim() !== '');
	const firstRun = $derived(data !== null && data.devices.size === 0);

	const favoriteDevices = $derived(
		data
			? data.favorites
					.filter((f) => f.device_id !== null && data!.devices.has(f.device_id))
					.map((f) => data!.devices.get(f.device_id!)!)
			: []
	);
	const favoriteDocs = $derived(
		data
			? data.favorites.filter((f) => f.document_id !== null && data!.documents.has(f.document_id))
			: []
	);
	/** Devices opened lately: the grid when nothing is a favorite yet. */
	const recentDevices = $derived.by(() => {
		if (!data) return [];
		const seen: number[] = [];
		for (const r of data.recents) {
			if (r.device_id !== null && data.devices.has(r.device_id) && !seen.includes(r.device_id))
				seen.push(r.device_id);
		}
		return seen.map((id) => data!.devices.get(id)!);
	});
	const grid = $derived(
		homeGrid(
			favoriteDevices,
			favoriteDocs.length,
			recentDevices,
			data ? data.devices.values() : [],
			GRID_MAX
		)
	);
	const usingFavorites = $derived(grid.mode === 'favorites');
	const gridDevices = $derived(grid.devices);
	const gridDocs = $derived(
		usingFavorites ? favoriteDocs.slice(0, Math.max(0, GRID_MAX - gridDevices.length)) : []
	);
	const showAddTile = $derived(session.canEdit && gridDevices.length + gridDocs.length < GRID_MAX);
	const recents = $derived(
		data
			? data.recents
					.filter(
						(r) =>
							(r.document_id !== null && data!.documents.has(r.document_id)) ||
							(r.device_id !== null && data!.devices.has(r.device_id))
					)
					.slice(0, RECENTS_MAX)
			: []
	);
	const hint = $derived.by(() => {
		if (!data) return '';
		const stats = libraryStats([...data.documents.values()]);
		if (!stats.pages) return '';
		return fmt(t.home.libraryHint, {
			pages: plural(stats.pages, t.home.pagesOne, t.home.pages),
			documents: plural(stats.documents, t.home.documentsOne, t.home.documents)
		});
	});
	const inboxCount = $derived(session.canEdit ? (shell.inboxCount ?? 0) : 0);
</script>

<svelte:head>
	<title>{t.app.name}</title>
</svelte:head>

<svelte:window bind:innerWidth />

{#snippet inboxBanner()}
	{#if inboxCount > 0}
		<a class="inbox-banner" href={resolve('/inbox')} data-testid="inbox-banner">
			<span class="ic"><Icon name="inbox" size={20} /></span>
			<span class="banner-text">
				{plural(inboxCount, t.home.inboxBannerOne, t.home.inboxBanner)}
			</span>
			<span class="review">{t.home.inboxReview}</span>
		</a>
	{/if}
{/snippet}

<div class="home">
	<h1 class="visually-hidden">{t.home.title}</h1>
	<SearchPanel
		bind:query
		label={t.home.searchLabel}
		labelHidden
		placeholder={narrow ? t.home.searchPlaceholderShort : t.home.searchPlaceholder}
		{hint}
		big
		shortcut
		devices={data?.info}
		autofocus={focusSearch}
		onquery={syncUrl}
	/>

	{#if !searching}
		{#if data && !firstRun}
			<div class="ask-home"><AskBox {narrow} /></div>
		{/if}
		{#if searches.length}
			<p class="recent-searches">
				<span>{t.home.recentSearches}</span>
				{#each searches as s (s)}
					<a class="chip mono" href={resolve('/search') + `?q=${encodeURIComponent(s)}`}>{s}</a>
				{/each}
			</p>
		{/if}

		{#if loadError}
			<StateMessage kind="error" message={loadError} onretry={load} />
		{:else if !data}
			<StateMessage kind="loading" />
		{:else if firstRun}
			<div class="first-run">
				{@render inboxBanner()}
				<section class="card welcome" aria-labelledby="welcome-h">
					<h2 id="welcome-h">{t.home.emptyLibraryTitle}</h2>
					{#if session.canEdit}
						<p class="muted">{t.home.emptyLibraryIntro}</p>
						<ol class="steps">
							{#each t.home.emptyLibrarySteps as step, i (i)}
								<li><span class="step-no" aria-hidden="true">{i + 1}</span>{step}</li>
							{/each}
						</ol>
						<a class="btn btn-primary" href={resolve('/import')}>{t.home.emptyLibraryAction}</a>
					{:else}
						<p class="muted">{t.home.emptyLibraryReader}</p>
					{/if}
				</section>
			</div>
		{:else}
			<div class="layout">
				<div class="main-col">
					{#if data.essentials.length}
						<section class="essentials-sec" aria-labelledby="essentials-h">
							<div class="section-head">
								<h2 id="essentials-h">{t.home.essentials}</h2>
								{#if session.canEdit}
									<a href={resolve('/manage/essentials')}>
										{t.home.editEssentials}<span class="visually-hidden">
											{t.home.editEssentialsHidden}
										</span>
									</a>
								{/if}
							</div>
							<ul class="essentials">
								{#each data.essentials as e (e.id)}
									<li>
										{#if e.document_id !== null}
											<a class="essential" href={viewerHref(e.document_id, e.page_no)}>
												<HexBadge name={e.title} size={36} />
												<span class="ess-text">
													<span class="ess-title">{e.title}</span>
													<span class="ess-sub">
														{essentialSub(e)}
														{#if e.page_no}
															<span class="pageref">{fmt(t.search.page, { page: e.page_no })}</span>
														{/if}
													</span>
												</span>
											</a>
										{:else}
											<div class="essential">
												<HexBadge name={e.title} size={36} />
												<span class="ess-text">
													<span class="ess-title">{e.title}</span>
													<span class="ess-sub">{essentialSub(e)}</span>
												</span>
											</div>
										{/if}
									</li>
								{/each}
							</ul>
						</section>
					{:else if session.canEdit}
						<p class="hint-line essentials-sec" data-testid="essentials-hint">
							{t.home.essentialsHint}
							<a href={resolve('/manage/essentials')}>{t.home.essentialsAction}</a>
						</p>
					{/if}

					<section class="favorites-sec" aria-labelledby="favorites-h">
						<div class="section-head">
							<h2 id="favorites-h">
								{grid.mode === 'favorites'
									? t.home.favorites
									: grid.mode === 'recent'
										? t.home.recentDevices
										: t.home.yourDevices}
							</h2>
							<a href={resolve('/browse')}>
								{t.home.viewAll}<span class="visually-hidden"> {t.home.viewAllHidden}</span>
							</a>
						</div>
						{#if gridDevices.length || gridDocs.length || showAddTile}
							<ul class="grid">
								{#each gridDevices as d (d.id)}
									{@const info = data.info.get(d.id)}
									{@const room = roomOf(d)}
									<li>
										<a class="dev" href={deviceHref(d.id)}>
											<HexBadge
												name={d.name}
												size={38}
												emoji={d.icon_emoji}
												photo={devicePhoto(d)}
											/>
											<span class="dev-text">
												<span class="dev-name">{d.name}</span>
												{#if info?.brand || info?.model}
													<span class="dev-model">
														{#if info.brand}{info.brand}{/if}
														{#if info.model}<span class="mono">{info.model}</span>{/if}
													</span>
												{/if}
												{#if room}<span class="room-chip">{room}</span>{/if}
												<WarrantyChip device={d} />
											</span>
										</a>
									</li>
								{/each}
								{#each gridDocs as f (f.id)}
									<li>
										<a class="dev" href={viewerHref(f.document_id!, 1)}>
											<MiniPage width={30} height={40} mark={-1} />
											<span class="dev-text">
												<span class="dev-name">{docTitle(f.document_id!)}</span>
											</span>
										</a>
									</li>
								{/each}
								{#if showAddTile}
									<li>
										<a class="add-tile" href={resolve('/manage/devices/new')}>
											<Icon name="plus" size={20} />
											{t.home.addDevice}
										</a>
									</li>
								{/if}
							</ul>
						{/if}
						{#if !usingFavorites}
							<p class="hint-line">{t.home.noFavorites}</p>
						{/if}
					</section>
				</div>

				<div class="side-col">
					<div class="banner-slot">{@render inboxBanner()}</div>

					{#if dueError}
						<section class="due-sec" aria-labelledby="due-h" data-testid="due-soon">
							<div class="section-head"><h2 id="due-h">{t.home.dueTitle}</h2></div>
							<StateMessage kind="error" message={dueError} onretry={loadDue} />
						</section>
					{:else if due.length}
						<section class="due-sec" aria-labelledby="due-h" data-testid="due-soon">
							<div class="section-head"><h2 id="due-h">{t.home.dueTitle}</h2></div>
							<ul class="list">
								{#each due as task (task.id)}
									<li>
										<a class="due" href={deviceHref(task.device_id)} data-testid="due-task">
											<span class="due-text">
												<span class="due-title">{task.title}</span>
												<span class="muted"> · {task.device_name}</span>
											</span>
											<span class="due-when" class:overdue={task.days_left < 0}>
												{task.days_left < 0
													? t.home.overdue
													: task.days_left === 0
														? t.maintenance.dueToday
														: fmt(t.maintenance.due, { date: formatDay(task.next_due) })}
											</span>
										</a>
									</li>
								{/each}
							</ul>
						</section>
					{/if}

					{#if endingError}
						<section class="due-sec" aria-labelledby="ending-h" data-testid="warranties-ending">
							<div class="section-head"><h2 id="ending-h">{t.home.endingTitle}</h2></div>
							<StateMessage kind="error" message={endingError} onretry={loadEnding} />
						</section>
					{:else if ending.length}
						<section class="due-sec" aria-labelledby="ending-h" data-testid="warranties-ending">
							<div class="section-head"><h2 id="ending-h">{t.home.endingTitle}</h2></div>
							<ul class="list">
								{#each ending as w (w.device_id)}
									<li>
										<a class="due" href={deviceHref(w.device_id)} data-testid="warranty-ending">
											<span class="due-text"><span class="due-title">{w.name}</span></span>
											<span class="due-when">
												{w.days_left === 0
													? t.warrantyChip.endsToday
													: fmt(t.home.endingOn, { date: formatDay(w.warranty_end) })}
											</span>
										</a>
									</li>
								{/each}
							</ul>
						</section>
					{/if}

					{#if recents.length}
						<section class="recents-sec" aria-labelledby="recents-h">
							<div class="section-head"><h2 id="recents-h">{t.home.recents}</h2></div>
							<ol class="list">
								{#each recents as r (r.id)}
									<li>
										{#if r.document_id !== null}
											<a class="recent" href={viewerHref(r.document_id, r.page_no)}>
												<MiniPage />
												<span class="recent-text">
													<span class="recent-top">
														<span class="recent-title">
															{docTitle(r.document_id)}
															{#if r.page_no}<span class="pageref">
																	{fmt(t.search.page, { page: r.page_no })}
																</span>{/if}
														</span>
														<span class="when">{relativeTime(r.viewed_at)}</span>
													</span>
												</span>
											</a>
										{:else if r.device_id !== null}
											{@const d = data.devices.get(r.device_id)!}
											<a class="recent" href={deviceHref(r.device_id)}>
												<HexBadge
													name={d.name}
													size={30}
													emoji={d.icon_emoji}
													photo={devicePhoto(d)}
												/>
												<span class="recent-text">
													<span class="recent-top">
														<span class="recent-title">{deviceLabel(data.info.get(d.id)!)}</span>
														<span class="when">{relativeTime(r.viewed_at)}</span>
													</span>
													{#if roomOf(d)}<span class="recent-sub">{roomOf(d)}</span>{/if}
												</span>
											</a>
										{/if}
									</li>
								{/each}
							</ol>
						</section>
					{/if}

					{#if pins.length}
						<section class="pins-sec" aria-labelledby="pins-h">
							<div class="section-head"><h2 id="pins-h">{t.home.pins}</h2></div>
							<ul class="list">
								{#each pins as { pin, device } (pin.id)}
									<li>
										<a class="pin" href={viewerHref(pin.document_id, pin.page_no)}>
											<span class="ic"><Icon name="pin" size={16} /></span>
											<span class="pin-text">
												<span class="pin-title">{pin.title}</span>
												<span class="muted"> · {device}</span>
											</span>
											<span class="pageref">{fmt(t.search.page, { page: pin.page_no })}</span>
										</a>
									</li>
								{/each}
							</ul>
						</section>
					{/if}
				</div>
			</div>
		{/if}
	{/if}
</div>

<style>
	.ask-home {
		margin: 14px 0 4px;
	}

	.home {
		max-width: 1080px;
		padding: 28px 40px 48px;
	}

	.recent-searches {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 8px;
		margin: 10px 0 0;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.recent-searches .chip {
		font-size: 12.5px;
	}

	.layout {
		display: flex;
		gap: 28px;
		margin-top: 30px;
		align-items: flex-start;
	}

	.main-col {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		gap: 30px;
	}

	.side-col {
		flex: none;
		width: 340px;
		display: flex;
		flex-direction: column;
		gap: 22px;
	}

	.due {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 10px;
		padding: 10px 12px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		color: var(--mh-text);
		text-decoration: none;
		font-size: 13.5px;
	}

	.due-sec li + li {
		margin-top: 6px;
	}

	.due-title {
		font-weight: 600;
	}

	.due-when {
		flex: none;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.due-when.overdue {
		color: var(--mh-danger);
		font-weight: 600;
	}

	.banner-slot:empty {
		display: none;
	}

	ul,
	ol {
		list-style: none;
		margin: 0;
		padding: 0;
	}

	.essentials,
	.grid {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 12px;
	}

	.essentials li,
	.grid li {
		display: flex;
	}

	.essential,
	.dev {
		flex: 1;
		display: flex;
		gap: 12px;
		padding: 14px 16px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		color: var(--mh-text);
		text-decoration: none;
	}

	.essential {
		align-items: center;
	}

	a.essential:hover,
	a.dev:hover,
	.add-tile:hover {
		border-color: var(--mh-field-line);
	}

	.ess-text,
	.dev-text {
		min-width: 0;
		display: flex;
		flex-direction: column;
	}

	.ess-title,
	.dev-name {
		font-weight: 600;
		font-size: 14.5px;
	}

	.ess-sub {
		margin-top: 2px;
		font-size: 13px;
		color: var(--mh-muted);
	}

	.dev-model {
		margin-top: 3px;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.dev-model .mono {
		font-size: 12px;
	}

	.room-chip {
		align-self: flex-start;
		margin-top: 10px;
		padding: 1px 7px;
		font-size: 12.5px;
		color: var(--mh-muted);
		background: var(--mh-bg);
		border: 1px solid var(--mh-line-2);
		border-radius: var(--mh-radius-chip);
	}

	.add-tile {
		flex: 1;
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 6px;
		min-height: 96px;
		padding: 14px;
		border: 1.5px dashed var(--mh-hex-line);
		border-radius: var(--mh-radius);
		color: var(--mh-muted);
		text-decoration: none;
		font-size: 13.5px;
		font-weight: 500;
	}

	.add-tile :global(svg) {
		color: var(--mh-honey-deep);
	}

	.hint-line {
		margin: 10px 0 0;
		font-size: 14px;
		color: var(--mh-muted);
	}

	p.essentials-sec {
		margin: 0;
	}

	.inbox-banner {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 12px 14px;
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		border-radius: var(--mh-radius);
		color: var(--mh-text);
		text-decoration: none;
		font-size: 14px;
	}

	.inbox-banner .ic,
	.pin .ic {
		display: grid;
		color: var(--mh-honey-deep);
	}

	.banner-text {
		flex: 1;
		font-weight: 500;
	}

	.review {
		font-size: 13.5px;
		font-weight: 600;
		color: var(--mh-honey-deep);
	}

	.list {
		background: var(--mh-surface);
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		overflow: hidden;
	}

	.list > li + li {
		border-top: 1px solid var(--mh-line-2);
	}

	.recent,
	.pin {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 12px 14px;
		color: var(--mh-text);
		text-decoration: none;
	}

	.recent:hover,
	.pin:hover {
		background: var(--mh-row-hover);
	}

	.recent-text,
	.pin-text {
		flex: 1;
		min-width: 0;
	}

	.recent-top {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		gap: 8px;
	}

	.recent-title,
	.pin-title {
		font-weight: 600;
		font-size: 14px;
	}

	.recent-sub {
		display: block;
		font-size: 12.5px;
		color: var(--mh-muted);
	}

	.when {
		flex: none;
		font-size: 12px;
		color: var(--mh-faint);
	}

	.pin-text .muted {
		font-size: 12.5px;
	}

	.first-run {
		margin-top: 30px;
		max-width: 40rem;
		display: flex;
		flex-direction: column;
		gap: 16px;
	}

	.welcome h2 {
		font-size: 18px;
		margin-bottom: 6px;
	}

	.steps {
		margin: 14px 0 18px;
		display: flex;
		flex-direction: column;
		gap: 10px;
	}

	.steps li {
		display: flex;
		align-items: baseline;
		gap: 10px;
		font-size: 14.5px;
	}

	.step-no {
		flex: none;
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		background: var(--mh-honey-soft);
		border: 1px solid var(--mh-honey-line);
		color: var(--mh-honey-deep);
		font-size: 12.5px;
		font-weight: 700;
	}

	@media (max-width: 1180px) {
		.essentials,
		.grid {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}

		.side-col {
			width: 300px;
		}
	}

	/* Narrow: one column; essentials first, then the Inbox reminder. */
	@media (max-width: 899.98px) {
		.home {
			padding: 16px 16px 32px;
		}

		.layout {
			flex-direction: column;
			gap: 26px;
			margin-top: 18px;
		}

		.main-col,
		.side-col {
			display: contents;
		}

		.layout > * > * {
			width: 100%;
		}

		.essentials-sec {
			order: 1;
		}

		.banner-slot {
			order: 2;
		}

		.favorites-sec {
			order: 3;
		}

		.recents-sec {
			order: 4;
		}

		.pins-sec {
			order: 5;
		}

		.essentials {
			grid-template-columns: minmax(0, 1fr);
			gap: 8px;
		}

		.essential {
			min-height: 56px;
			padding: 8px 14px;
		}
	}

	@media (max-width: 560px) {
		.grid {
			grid-template-columns: minmax(0, 1fr);
			gap: 8px;
		}

		.room-chip {
			margin-top: 6px;
		}
	}

	@media (pointer: coarse) {
		.recent-searches .chip {
			min-height: 44px;
		}

		.section-head a {
			display: inline-flex;
			align-items: center;
			min-height: 44px;
			min-width: 44px;
		}

		.hint-line a {
			display: inline-flex;
			align-items: center;
			min-height: 44px;
		}
	}
</style>
