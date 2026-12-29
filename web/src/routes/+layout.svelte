<script lang="ts">
	import '../app.css';
	import { SvelteSet } from 'svelte/reactivity';
	import { afterNavigate, goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { api } from '#lib/api/index.ts';
	import ConfirmHost from '#lib/components/ConfirmHost.svelte';
	import Forbidden from '#lib/components/Forbidden.svelte';
	import HexBadge from '#lib/components/HexBadge.svelte';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';
	import Logo from '#lib/components/Logo.svelte';
	import SpaceSwitcher from '#lib/components/SpaceSwitcher.svelte';
	import QuickSearch from '#lib/components/QuickSearch.svelte';
	import { errorMessage, handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { appPath, session } from '#lib/session.svelte.ts';
	import { shell } from '#lib/shell.svelte.ts';
	import { uploadFile } from '#lib/upload.ts';
	import { clearOffline } from '#lib/offline.ts';
	import type { LayoutProps } from './$types';

	let { children, data }: LayoutProps = $props();
	let signingOut = $state(false);
	let drawer = $state<HTMLDialogElement>();
	let menuOpen = $state(false);
	const expanded = new SvelteSet<number>();

	interface Toast {
		kind: 'busy' | 'done' | 'error';
		text: string;
		inbox: boolean;
	}
	let toast = $state<Toast | null>(null);

	afterNavigate(() => {
		drawer?.close();
		void shell.refresh();
	});

	async function signOut() {
		signingOut = true;
		session.leaving = true;
		try {
			try {
				await api().logout();
			} catch {
				// The cookie is gone or the server is unreachable: sign out locally anyway.
			}
			session.signedOut();
			shell.clear();
			// Privacy: offline copies of favorites leave with the user.
			await clearOffline();
			signingOut = false;
			drawer?.close();
			await goto(resolve('/login'));
		} finally {
			session.leaving = false;
		}
	}

	const name = $derived(session.user ? (session.user.display_name ?? session.user.username) : '');
	/** Reading on the home network: sign in and come back here. */
	const signInHref = $derived(
		resolve('/login') +
			`?next=${encodeURIComponent(appPath(page.url.pathname, resolve('/')) + page.url.search)}`
	);
	const routeId = $derived(page.route.id ?? '');
	const current = (prefix: string) =>
		prefix === '/'
			? routeId === '/'
				? 'page'
				: undefined
			: routeId === prefix || routeId.startsWith(prefix + '/')
				? 'page'
				: undefined;
	/** Home and the results page have their own big search box. */
	const ownSearch = $derived(routeId === '/' || routeId === '/search');
	const activeRoom = $derived(
		routeId === '/browse' ? Number(page.url.searchParams.get('location')) || null : null
	);

	// Open the room whose sub-room is the current one.
	$effect(() => {
		const id = activeRoom;
		if (id === null) return;
		const parent = shell.rooms.find((r) => r.children.some((c) => c.location.id === id));
		if (parent) expanded.add(parent.location.id);
	});

	function roomHref(id: number): string {
		return resolve('/browse') + `?location=${id}`;
	}

	function toggleRoom(id: number) {
		if (expanded.has(id)) expanded.delete(id);
		else expanded.add(id);
	}

	function openMenu() {
		drawer?.showModal();
		menuOpen = true;
	}

	function closeMenu() {
		drawer?.close();
	}

	/** `/` focuses the search of the page (or the sidebar's) from anywhere. */
	function windowKey(e: KeyboardEvent) {
		if (e.key !== '/' || e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented) return;
		const el = e.target as HTMLElement | null;
		if (el && (el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName ?? '')))
			return;
		const box = Array.from(
			document.querySelectorAll<HTMLInputElement>('input[data-global-search]')
		).find((b) => b.getClientRects().length > 0);
		if (!box) return;
		e.preventDefault();
		box.focus();
		box.select();
	}

	/** The phone "Add" tab opens a small action sheet. */
	let addSheet = $state<HTMLDialogElement>();
	let addTab = $state<HTMLButtonElement>();
	let addInput = $state<HTMLInputElement>();

	function openAddSheet() {
		addSheet?.showModal();
		addSheet?.querySelector<HTMLElement>('.sheet-action')?.focus();
	}

	function closeAddSheet() {
		addSheet?.close();
	}

	/** Keep Tab inside the sheet (a modal dialog makes the page inert; this wraps around). */
	function sheetKey(e: KeyboardEvent) {
		if (e.key !== 'Tab' || !addSheet) return;
		const items = Array.from(
			addSheet.querySelectorAll<HTMLElement>('.sheet-action, .sheet-cancel')
		).filter((el) => el.getClientRects().length > 0);
		if (!items.length) return;
		const first = items[0];
		const last = items[items.length - 1];
		const active = document.activeElement;
		const inside = addSheet.contains(active);
		if (e.shiftKey && (active === first || !inside)) {
			e.preventDefault();
			last.focus();
		} else if (!e.shiftKey && (active === last || !inside)) {
			e.preventDefault();
			first.focus();
		}
	}

	/** On phones the tab bar steps aside while the keyboard is up. */
	let typing = $state(false);

	function isTextField(el: EventTarget | null): boolean {
		if (!(el instanceof HTMLElement)) return false;
		if (el.isContentEditable || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') return true;
		if (el.tagName !== 'INPUT') return false;
		const type = (el as HTMLInputElement).type;
		return ![
			'checkbox',
			'radio',
			'file',
			'button',
			'submit',
			'reset',
			'range',
			'color',
			'image',
			'hidden'
		].includes(type);
	}

	/**
	 * Whether the person went to the focused field: tapped it (or its label)
	 * or tabbed to it. A field the page focuses by itself (the search box on
	 * /search) brings up no keyboard on phones, so it does not count; a
	 * keyboard the viewport reports always does.
	 */
	let tapped: Element | null = null;
	let tabbedAt = 0;

	function onPointerDown(e: PointerEvent) {
		tapped = e.target instanceof Element ? e.target : null;
		// Tapping the field that already has focus brings the keyboard back.
		setTimeout(updateTyping, 0);
	}

	function onKeyDown(e: KeyboardEvent) {
		if (e.key === 'Tab') tabbedAt = Date.now();
	}

	function wentTo(el: Element | null): boolean {
		if (!el) return false;
		if (Date.now() - tabbedAt < 1500) return true;
		if (!tapped) return false;
		if (tapped === el || el.contains(tapped)) return true;
		const label = tapped.closest('label');
		return !!label && label.control === el;
	}

	function typingNow(): boolean {
		const narrow = window.matchMedia('(max-width: 899.98px)').matches;
		const vv = window.visualViewport;
		const keyboard = vv ? vv.height < window.innerHeight * 0.75 : false;
		const active = document.activeElement;
		if (!isTextField(active)) return narrow && keyboard;
		return narrow && (keyboard || typing || wentTo(active));
	}

	let typingTimer: ReturnType<typeof setTimeout> | undefined;

	/**
	 * Hides the bar at once; shows it again only after a moment, so the tap
	 * that moved focus away lands on what was under the finger, not on the
	 * returning bar (and the page does not jump under it).
	 */
	function updateTyping() {
		clearTimeout(typingTimer);
		if (typingNow()) typing = true;
		else if (typing) typingTimer = setTimeout(() => (typing = typingNow()), 250);
	}

	$effect(() => {
		document.addEventListener('pointerdown', onPointerDown, true);
		document.addEventListener('keydown', onKeyDown, true);
		document.addEventListener('focusin', updateTyping);
		document.addEventListener('focusout', updateTyping);
		window.visualViewport?.addEventListener('resize', updateTyping);
		window.addEventListener('resize', updateTyping);
		return () => {
			clearTimeout(typingTimer);
			document.removeEventListener('pointerdown', onPointerDown, true);
			document.removeEventListener('keydown', onKeyDown, true);
			document.removeEventListener('focusin', updateTyping);
			document.removeEventListener('focusout', updateTyping);
			window.visualViewport?.removeEventListener('resize', updateTyping);
			window.removeEventListener('resize', updateTyping);
		};
	});

	/** The phone "Add" sheet: photos or PDFs go straight to the Inbox. */
	async function addFiles(input: HTMLInputElement) {
		const files = Array.from(input.files ?? []);
		input.value = '';
		closeAddSheet();
		for (const file of files) {
			toast = { kind: 'busy', text: fmt(t.app.adding, { name: file.name }), inbox: false };
			try {
				const r = await uploadFile(api().uploadUrl(), file);
				const doc = r.documents[0];
				if (r.rejected.length || !doc) {
					const message = r.rejected[0]?.message ?? t.errors.generic;
					toast = {
						kind: 'error',
						text: fmt(t.app.addFailed, { name: file.name, message }),
						inbox: false
					};
				} else {
					toast = {
						kind: 'done',
						text: fmt(doc.created ? t.app.added : t.app.addedDuplicate, { name: file.name }),
						inbox: true
					};
				}
			} catch (e) {
				if (handleUnauthorized(e)) {
					toast = null;
					return;
				}
				toast = {
					kind: 'error',
					text: fmt(t.app.addFailed, { name: file.name, message: errorMessage(e) }),
					inbox: false
				};
			}
		}
		void shell.refresh();
	}

	const navItems = $derived(
		[
			{ href: resolve('/'), route: '/', label: t.app.navHome, icon: 'home', show: true },
			{
				href: resolve('/browse'),
				route: '/browse',
				label: t.app.navBrowse,
				icon: 'hex',
				show: true
			},
			{
				href: resolve('/inbox'),
				route: '/inbox',
				label: t.app.navInbox,
				icon: 'inbox',
				show: session.canEdit
			},
			{
				href: resolve('/import'),
				route: '/import',
				label: t.app.navImport,
				icon: 'upload',
				show: session.canEdit
			},
			{
				href: resolve('/manage'),
				route: '/manage',
				label: t.app.navManage,
				icon: 'sliders',
				show: session.canEdit
			},
			{
				href: resolve('/account'),
				route: '/account',
				label: t.app.navAccount,
				icon: 'user',
				show: !session.canEdit && !session.lan
			}
		].filter((i) => i.show) as {
			href: string;
			route: string;
			label: string;
			icon: IconName;
		}[]
	);
</script>

<svelte:window onkeydown={windowKey} />

<a class="skip" href="#main">{t.app.skipToContent}</a>

{#snippet sidebar(where: string)}
	<a class="brand" href={resolve('/')}>
		<Logo size={28} />
		<span>{t.app.name}</span>
	</a>
	<SpaceSwitcher id="{where}-space" />
	{#if !ownSearch}
		<div class="side-search"><QuickSearch id="{where}-quick-search" /></div>
	{/if}
	<nav aria-label={t.app.mainNav} class="nav">
		{#each navItems as item (item.route)}
			<a href={item.href} aria-current={current(item.route)}>
				<span class="ic"><Icon name={item.icon} size={19} /></span>
				{item.label}
				{#if item.route === '/inbox' && shell.inboxCount}
					<span class="count" title={fmt(t.app.inboxCount, { count: shell.inboxCount })}>
						<span aria-hidden="true">{shell.inboxCount}</span>
						<span class="visually-hidden">
							({fmt(t.app.inboxCount, { count: shell.inboxCount })})
						</span>
					</span>
				{/if}
			</a>
		{/each}
	</nav>
	{#if shell.rooms.length}
		<h2 class="rooms-h" id="{where}-rooms-h">{t.app.rooms}</h2>
		<nav aria-labelledby="{where}-rooms-h" class="rooms">
			<ul>
				{#each shell.rooms as room (room.location.id)}
					{@const open = expanded.has(room.location.id)}
					<li>
						<div class="room-row">
							<a
								href={roomHref(room.location.id)}
								aria-current={activeRoom === room.location.id ? 'page' : undefined}
							>
								<svg class="marker" width="10" height="11" viewBox="0 0 40 44" aria-hidden="true">
									<path d="M20 1.5 38.5 12v20L20 42.5 1.5 32V12z" />
								</svg>
								<span class="room-name">{room.location.name}</span>
								<span class="room-count">{room.count}</span>
							</a>
							{#if room.children.length}
								<button
									type="button"
									class="disclose"
									aria-expanded={open}
									aria-controls="{where}-room-{room.location.id}"
									aria-label={fmt(t.app.showRooms, { name: room.location.name })}
									onclick={() => toggleRoom(room.location.id)}
								>
									<Icon name="chev" size={14} />
								</button>
							{/if}
						</div>
						{#if room.children.length}
							<ul id="{where}-room-{room.location.id}" class="sub" hidden={!open}>
								{#each room.children as child (child.location.id)}
									<li>
										<a
											href={roomHref(child.location.id)}
											aria-current={activeRoom === child.location.id ? 'page' : undefined}
										>
											<svg
												class="marker"
												width="8"
												height="9"
												viewBox="0 0 40 44"
												aria-hidden="true"
											>
												<path d="M20 1.5 38.5 12v20L20 42.5 1.5 32V12z" />
											</svg>
											<span class="room-name">{child.location.name}</span>
											<span class="room-count">{child.count}</span>
										</a>
									</li>
								{/each}
							</ul>
						{/if}
					</li>
				{/each}
			</ul>
		</nav>
	{/if}
	<div class="account">
		<HexBadge {name} size={28} />
		<span class="who" title={fmt(t.app.signedInAs, { name })}>{name}</span>
		<span class="acct-links">
			{#if session.lan}
				<a href={signInHref} data-testid="lan-sign-in">{t.app.lanSignIn}</a>
			{:else}
				{#if session.canEdit}
					<a href={resolve('/account')} aria-current={current('/account')}>{t.app.navAccount}</a>
				{/if}
				<button type="button" class="signout" onclick={signOut} disabled={signingOut}>
					{t.app.signOut}
				</button>
			{/if}
		</span>
	</div>
{/snippet}

<!-- The page (main) stays mounted when the session changes (signing out). -->
<div class="app" class:plain={!session.user} class:full={routeId === '/view/[doc]'} class:typing>
	{#if session.user}
		<aside class="sidebar">
			{@render sidebar('side')}
		</aside>
	{/if}

	<div class="column">
		{#if session.user}
			<header class="topbar">
				<a class="brand" href={resolve('/')}>
					<Logo size={26} />
					<span class:visually-hidden={!ownSearch}>{t.app.name}</span>
				</a>
				{#if !ownSearch}
					<div class="top-search"><QuickSearch id="top-quick-search" /></div>
				{/if}
				<button
					type="button"
					class="menu-btn"
					aria-haspopup="dialog"
					aria-expanded={menuOpen}
					onclick={openMenu}
				>
					<Icon name="menu" size={22} />
					<span class="visually-hidden">{t.app.menu}</span>
				</button>
			</header>
		{:else}
			<header class="plain-head">
				<a class="brand" href={resolve('/')}>
					<Logo size={30} />
					<span>{t.app.name}</span>
				</a>
			</header>
		{/if}

		{#if session.lan}
			<div class="lan-banner" role="note" data-testid="lan-banner">
				<Icon name="home" size={18} />
				<span>
					<strong>{t.app.lanBanner}</strong> <span class="lan-help">{t.app.lanBannerHelp}</span>
				</span>
				<a href={signInHref}>{t.app.lanSignIn}</a>
			</div>
		{/if}

		<main id="main" tabindex="-1">
			{#if data.forbidden}
				<Forbidden />
			{:else}
				{@render children()}
			{/if}
		</main>
	</div>

	{#if session.user}
		<nav class="tabs" aria-label={t.app.tabsNav}>
			{#each [{ href: resolve('/'), route: '/', label: t.app.navHome, icon: 'home' }, { href: resolve('/search'), route: '/search', label: t.app.navSearch, icon: 'search' }, { href: resolve('/browse'), route: '/browse', label: t.app.navBrowse, icon: 'hex' }] as tab (tab.route)}
				<a href={tab.href} aria-current={current(tab.route)}>
					<span class="tab-ic">
						<svg class="tab-hex" width="40" height="28" viewBox="0 0 40 28" aria-hidden="true">
							<path d="M11 1h18l10 13-10 13H11L1 14z" />
						</svg>
						<Icon name={tab.icon as IconName} size={21} />
					</span>
					{tab.label}
				</a>
			{/each}
			{#if session.canEdit}
				<button
					type="button"
					class="add"
					bind:this={addTab}
					aria-haspopup="dialog"
					onclick={openAddSheet}
					data-testid="add-tab"
				>
					<span class="tab-ic"><Icon name="plus" size={21} /></span>
					{t.app.add}
				</button>
			{/if}
		</nav>

		{#if session.canEdit}
			<dialog
				class="sheet"
				bind:this={addSheet}
				aria-labelledby="add-sheet-h"
				data-testid="add-sheet"
				onkeydown={sheetKey}
				onclose={() => addTab?.focus()}
				onclick={(e) => {
					if (e.target === addSheet) closeAddSheet();
				}}
			>
				<div class="sheet-inner">
					<h2 id="add-sheet-h">{t.app.addSheet}</h2>
					<input
						type="file"
						class="visually-hidden"
						tabindex="-1"
						accept="image/*,application/pdf"
						multiple
						aria-label={t.app.addLabel}
						data-testid="add-file"
						bind:this={addInput}
						onchange={(e) => addFiles(e.currentTarget)}
					/>
					<button
						type="button"
						class="sheet-action"
						onclick={() => addInput?.click()}
						data-testid="add-choose"
					>
						<Icon name="upload" size={20} />
						<span>
							<strong>{t.app.addChoose}</strong>
							<small>{t.app.addChooseHelp}</small>
						</span>
					</button>
					<a
						class="sheet-action"
						href={resolve('/scan')}
						onclick={closeAddSheet}
						data-testid="add-scan"
					>
						<Icon name="camera" size={20} />
						<span>
							<strong>{t.app.addScan}</strong>
							<small>{t.app.addScanHelp}</small>
						</span>
					</a>
					<a
						class="sheet-action"
						href={resolve('/nameplates')}
						onclick={closeAddSheet}
						data-testid="add-nameplate"
					>
						<Icon name="page" size={20} />
						<span>
							<strong>{t.app.addNameplate}</strong>
							<small>{t.app.addNameplateHelp}</small>
						</span>
					</a>
					<a
						class="sheet-action"
						href="{resolve('/find')}?purge=1"
						onclick={closeAddSheet}
						data-testid="add-find"
					>
						<Icon name="search" size={20} />
						<span>
							<strong>{t.app.addFind}</strong>
							<small>{t.app.addFindHelp}</small>
						</span>
					</a>
					<a
						class="sheet-action"
						href="{resolve('/import')}#url"
						onclick={closeAddSheet}
						data-testid="add-link"
					>
						<Icon name="link" size={20} />
						<span>
							<strong>{t.app.addLink}</strong>
							<small>{t.app.addLinkHelp}</small>
						</span>
					</a>
					<a
						class="sheet-action"
						href={resolve('/import')}
						onclick={closeAddSheet}
						data-testid="add-import"
					>
						<Icon name="inbox" size={20} />
						<span>
							<strong>{t.app.addImportPage}</strong>
							<small>{t.app.addImportPageHelp}</small>
						</span>
					</a>
					<button type="button" class="btn sheet-cancel" onclick={closeAddSheet}>
						{t.app.cancel}
					</button>
				</div>
			</dialog>
		{/if}

		<dialog
			class="drawer"
			bind:this={drawer}
			aria-label={t.app.menu}
			onclose={() => (menuOpen = false)}
			onclick={(e) => {
				if (e.target === drawer) closeMenu();
			}}
		>
			<div class="drawer-inner">
				<button type="button" class="close" onclick={closeMenu}>
					<Icon name="close" size={20} />
					<span class="visually-hidden">{t.app.closeMenu}</span>
				</button>
				{@render sidebar('drawer')}
			</div>
		</dialog>

		<div class="toast-slot" aria-live="polite">
			{#if toast}
				<div class="toast" class:error={toast.kind === 'error'} data-testid="add-toast">
					<span>{toast.text}</span>
					{#if toast.inbox}
						<a href={resolve('/inbox')} onclick={() => (toast = null)}>{t.app.openInbox}</a>
					{/if}
					{#if toast.kind !== 'busy'}
						<button type="button" class="dismiss" onclick={() => (toast = null)}>
							<Icon name="close" size={16} />
							<span class="visually-hidden">{t.app.dismiss}</span>
						</button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</div>

<ConfirmHost />

<style>
	.lan-banner {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.4rem 0.75rem;
		margin: 0;
		padding: 0.55rem 1rem;
		border-bottom: 1px solid var(--mh-honey-line);
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font-size: 0.95rem;
	}

	.lan-banner > span {
		flex: 1 1 14rem;
	}

	.lan-banner .lan-help {
		color: var(--mh-muted);
	}

	.lan-banner a {
		display: inline-flex;
		align-items: center;
		min-height: var(--mh-tap);
		font-weight: 600;
	}

	.skip {
		position: absolute;
		left: 0.5rem;
		top: -4rem;
		z-index: 30;
		background: var(--mh-surface);
		color: var(--mh-text);
		padding: 0.75rem 1rem;
		border-radius: var(--mh-radius-sm);
		font-weight: 700;
	}

	.skip:focus {
		top: 0.5rem;
	}

	main:focus {
		outline: none;
	}

	.brand {
		display: flex;
		align-items: center;
		gap: 10px;
		color: var(--mh-text);
		text-decoration: none;
		font-weight: 700;
		font-size: 16.5px;
		letter-spacing: -0.015em;
	}

	/* ---------------------------------------------------------- desktop */
	.app {
		display: flex;
		min-height: 100vh;
	}

	.sidebar {
		flex: none;
		width: 244px;
		position: sticky;
		top: 0;
		height: 100vh;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		padding: 18px 14px 12px;
		background: var(--mh-sidebar);
		border-right: 1px solid var(--mh-line);
	}

	.sidebar .brand,
	.drawer .brand {
		padding: 0 8px;
		margin-bottom: 18px;
		min-height: 36px;
	}

	.side-search {
		margin-bottom: 16px;
	}

	.nav {
		display: flex;
		flex-direction: column;
		gap: 2px;
	}

	.nav a {
		display: flex;
		align-items: center;
		gap: 11px;
		min-height: 38px;
		padding: 0 10px;
		border-radius: var(--mh-radius-sm);
		text-decoration: none;
		font-size: 14.5px;
		font-weight: 500;
		color: var(--mh-text-2);
	}

	.nav .ic {
		display: grid;
		color: var(--mh-faint);
	}

	.nav a:hover {
		background: var(--mh-row-active);
		color: var(--mh-text);
	}

	.nav a[aria-current='page'] {
		background: var(--mh-honey-soft);
		color: var(--mh-text);
		font-weight: 600;
	}

	.nav a[aria-current='page'] .ic {
		color: var(--mh-honey-deep);
	}

	.count {
		margin-left: auto;
		font-size: 12px;
		font-weight: 600;
		background: var(--mh-honey);
		color: var(--mh-on-honey);
		padding: 1px 7px;
		border-radius: 9px;
	}

	.rooms-h {
		margin: 26px 10px 8px;
		font: var(--mh-h3);
		color: var(--mh-faint);
	}

	.rooms ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 1px;
	}

	.room-row {
		display: flex;
		align-items: center;
		gap: 2px;
	}

	.rooms a {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		gap: 11px;
		min-height: 34px;
		padding: 0 10px;
		border-radius: var(--mh-radius-sm);
		text-decoration: none;
		font-size: 14px;
		font-weight: 500;
		color: var(--mh-text-2);
	}

	.rooms a:hover {
		background: var(--mh-row-active);
		color: var(--mh-text);
	}

	.room-name {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.room-count {
		margin-left: auto;
		font-size: 12.5px;
		color: var(--mh-faint);
	}

	.marker {
		flex: none;
	}

	.marker path {
		fill: none;
		stroke: var(--mh-hex-line);
		stroke-width: 4;
	}

	.rooms a[aria-current='page'] {
		background: var(--mh-row-active);
		color: var(--mh-text);
		font-weight: 600;
	}

	.rooms a[aria-current='page'] .marker path {
		fill: var(--mh-honey);
		stroke: var(--mh-honey-deep);
	}

	.disclose {
		flex: none;
		display: grid;
		place-items: center;
		width: 30px;
		height: 30px;
		border: none;
		border-radius: 6px;
		background: transparent;
		color: var(--mh-muted);
		cursor: pointer;
	}

	.disclose:hover {
		background: var(--mh-row-active);
	}

	.disclose[aria-expanded='true'] :global(svg) {
		transform: rotate(90deg);
	}

	.sub {
		padding-left: 14px !important;
	}

	.sub[hidden] {
		display: none;
	}

	.sub a {
		font-size: 13.5px;
		min-height: 32px;
	}

	.account {
		margin-top: auto;
		padding: 12px 6px 4px;
		border-top: 1px solid var(--mh-line-2);
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 10px;
		font-size: 14px;
	}

	.who {
		flex: 1;
		min-width: 0;
		font-weight: 500;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.acct-links {
		flex-basis: 100%;
		display: flex;
		gap: 14px;
		padding-left: 36px;
	}

	.account a,
	.signout {
		font: inherit;
		font-size: 13px;
		color: var(--mh-muted);
		text-decoration: none;
		background: none;
		border: none;
		padding: 4px 2px;
		border-radius: 4px;
		cursor: pointer;
	}

	.account a:hover,
	.signout:hover {
		color: var(--mh-text);
		text-decoration: underline;
	}

	.account a[aria-current='page'] {
		color: var(--mh-text);
		font-weight: 600;
	}

	.column {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
	}

	.column > main {
		flex: 1;
	}

	.topbar,
	.tabs,
	.drawer {
		display: none;
	}

	/* Signed-out screens (login, setup): just the name above the page. */
	.plain-head {
		max-width: 30rem;
		margin: 0 auto;
		padding: 28px 20px 0;
	}

	/* The phone "Add" action sheet. */
	.sheet {
		margin: auto auto 0;
		width: 100%;
		max-width: 32rem;
		max-height: none;
		padding: 0;
		border: none;
		border-radius: 16px 16px 0 0;
		background: var(--mh-surface);
		color: var(--mh-text);
	}

	.sheet::backdrop {
		background: rgb(20 18 14 / 40%);
	}

	.sheet-inner {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 16px 14px calc(14px + env(safe-area-inset-bottom));
	}

	.sheet h2 {
		margin: 0 4px 6px;
		font-size: 17px;
	}

	.sheet-action {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 56px;
		width: 100%;
		padding: 8px 12px;
		border: 1px solid var(--mh-line);
		border-radius: var(--mh-radius);
		background: var(--mh-surface);
		color: var(--mh-text);
		font: inherit;
		text-align: start;
		text-decoration: none;
		cursor: pointer;
	}

	.sheet-action:hover {
		background: var(--mh-row-hover);
	}

	.sheet-action span {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}

	.sheet-action small {
		color: var(--mh-muted);
		font-size: 13px;
	}

	.sheet-cancel {
		min-height: 48px;
		margin-top: 4px;
	}

	/* ------------------------------------------------------------ phones */
	@media (max-width: 899.98px) {
		.sidebar {
			display: none;
		}

		.topbar {
			position: sticky;
			top: 0;
			z-index: 5;
			display: flex;
			align-items: center;
			gap: 10px;
			min-height: var(--mh-topbar-h);
			padding: 6px 8px 6px 14px;
			background: var(--mh-surface);
			border-bottom: 1px solid var(--mh-line);
		}

		.topbar .brand {
			min-height: 44px;
		}

		.top-search {
			flex: 1;
			min-width: 0;
		}

		.menu-btn {
			margin-left: auto;
			flex: none;
			display: grid;
			place-items: center;
			width: 44px;
			height: 44px;
			border: none;
			border-radius: var(--mh-radius-sm);
			background: transparent;
			color: var(--mh-text);
			cursor: pointer;
		}

		.column > main {
			padding-bottom: var(--mh-tabbar-h);
		}

		.tabs {
			position: fixed;
			left: 0;
			right: 0;
			bottom: 0;
			z-index: 5;
			display: grid;
			grid-auto-flow: column;
			grid-auto-columns: minmax(0, 1fr);
			align-items: start;
			padding: 6px 8px calc(6px + env(safe-area-inset-bottom));
			background: var(--mh-surface);
			border-top: 1px solid var(--mh-line);
		}

		.tabs a,
		.tabs .add {
			display: flex;
			flex-direction: column;
			align-items: center;
			gap: 2px;
			min-height: 52px;
			padding-top: 2px;
			border-radius: var(--mh-radius-sm);
			color: var(--mh-muted);
			text-decoration: none;
			font-size: 11.5px;
			font-weight: 500;
			cursor: pointer;
		}

		.tab-ic {
			position: relative;
			display: grid;
			place-items: center;
			width: 40px;
			height: 28px;
		}

		.tab-ic > :global(svg.icon) {
			position: relative;
		}

		.tab-hex {
			position: absolute;
			inset: 0;
			visibility: hidden;
		}

		.tab-hex path {
			fill: var(--mh-honey-soft);
		}

		.tabs a[aria-current='page'] {
			color: var(--mh-honey-deep);
			font-weight: 600;
		}

		.tabs a[aria-current='page'] .tab-hex {
			visibility: visible;
		}

		.tabs .add {
			border: none;
			background: transparent;
			font-family: inherit;
		}

		/* The keyboard is up: the tab bar would sit on top of it. */
		.app.typing .tabs {
			display: none;
		}

		.app.typing .column > main {
			padding-bottom: env(safe-area-inset-bottom);
		}

		.drawer[open] {
			display: block;
		}

		.drawer {
			margin: 0;
			width: min(300px, 86vw);
			max-width: none;
			height: 100%;
			max-height: none;
			padding: 0;
			border: none;
			border-right: 1px solid var(--mh-line);
			background: var(--mh-sidebar);
			color: var(--mh-text);
		}

		.drawer::backdrop {
			background: rgb(20 18 14 / 40%);
		}

		.drawer-inner {
			position: relative;
			min-height: 100%;
			display: flex;
			flex-direction: column;
			padding: 18px 14px 16px;
		}

		.close {
			position: absolute;
			top: 10px;
			right: 8px;
			display: grid;
			place-items: center;
			width: 44px;
			height: 44px;
			border: none;
			border-radius: var(--mh-radius-sm);
			background: transparent;
			color: var(--mh-text);
			cursor: pointer;
		}

		.drawer .nav a,
		.drawer .rooms a {
			min-height: 44px;
		}

		.drawer .disclose {
			width: 44px;
			height: 44px;
		}

		.drawer .account a,
		.drawer .signout {
			min-height: 44px;
			padding: 0 6px;
		}

		/* Above the tab bar (`.app` outranks the base rule further down). */
		.app .toast-slot {
			bottom: calc(var(--mh-tabbar-h) + 8px);
		}

		/* The page viewer uses the whole screen: its own bar has the way back. */
		.app.full .topbar,
		.app.full .tabs {
			display: none;
		}

		.app.full .column > main {
			padding-bottom: 0;
		}

		.app.full .toast-slot,
		.app.typing .toast-slot {
			bottom: 24px;
		}
	}

	.toast-slot {
		position: fixed;
		left: 50%;
		transform: translateX(-50%);
		bottom: 24px;
		z-index: 6;
		width: min(28rem, calc(100vw - 24px));
	}

	.toast {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 6px 12px;
		padding: 10px 8px 10px 14px;
		background: var(--mh-surface);
		border: 1px solid var(--mh-honey-line);
		border-left: 4px solid var(--mh-honey-deep);
		border-radius: var(--mh-radius);
		box-shadow: 0 6px 20px rgb(35 32 26 / 12%);
		font-size: 14px;
	}

	.toast.error {
		border-color: var(--mh-danger);
		background: var(--mh-danger-soft);
		color: var(--mh-danger);
	}

	.toast > span {
		flex: 1 1 0;
		min-width: 0;
	}

	.toast .dismiss {
		order: 1;
		flex: none;
	}

	/* "Open the Inbox" goes on its own line; the text keeps the close button beside it. */
	.toast a {
		order: 2;
		flex-basis: 100%;
		font-weight: 600;
		min-height: 44px;
		display: inline-flex;
		align-items: center;
	}

	.dismiss {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border: none;
		border-radius: var(--mh-radius-sm);
		background: transparent;
		color: inherit;
		cursor: pointer;
	}
</style>
