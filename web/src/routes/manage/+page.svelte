<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '#lib/api/index.ts';
	import { handleUnauthorized } from '#lib/errors.ts';
	import { fmt, t } from '#lib/i18n/index.ts';
	import { session } from '#lib/session.svelte.ts';

	let inboxTotal = $state<number | null>(null);

	onMount(async () => {
		try {
			inboxTotal = (await api().inbox({ limit: 1 })).total;
		} catch (e) {
			handleUnauthorized(e);
		}
	});

	const library = $derived([
		{ href: resolve('/import'), title: t.manage.import, help: t.manage.importHelp },
		{
			href: resolve('/inbox'),
			title: t.manage.inbox,
			help: inboxTotal ? fmt(t.app.inboxCount, { count: inboxTotal }) : t.manage.inboxHelp
		},
		{ href: resolve('/manage/devices'), title: t.manage.devices, help: t.manage.devicesHelp },
		{ href: resolve('/manage/locations'), title: t.manage.locations, help: t.manage.locationsHelp },
		{
			href: resolve('/manage/essentials'),
			title: t.manage.essentials,
			help: t.manage.essentialsHelp
		},
		{ href: resolve('/manage/labels'), title: t.manage.labels, help: t.manage.labelsHelp },
		{ href: resolve('/manage/handover'), title: t.manage.handover, help: t.manage.handoverHelp },
		{ href: resolve('/manage/synonyms'), title: t.manage.synonyms, help: t.manage.synonymsHelp },
		{ href: resolve('/manage/recalls'), title: t.manage.recalls, help: t.manage.recallsHelp },
		{
			href: resolve('/manage/source-watch'),
			title: t.manage.sourceWatch,
			help: t.manage.sourceWatchHelp
		},
		{
			href: resolve('/manage/home-assistant'),
			title: t.manage.homeAssistant,
			help: t.manage.homeAssistantHelp
		}
	]);
	const household = $derived([
		{ href: resolve('/shopping'), title: t.manage.shopping, help: t.manage.shoppingHelp },
		...(session.isAdmin
			? [
					{ href: resolve('/manage/users'), title: t.manage.users, help: t.manage.usersHelp },
					{
						href: resolve('/manage/spaces'),
						title: t.spaces.title,
						help: t.spaces.manageHelp
					},
					{
						href: resolve('/manage/settings'),
						title: t.manage.settings,
						help: t.manage.settingsHelp
					},
					{ href: resolve('/manage/sign-in'), title: t.manage.signIn, help: t.manage.signInHelp },
					{
						href: resolve('/manage/notifications'),
						title: t.manage.notifications,
						help: t.manage.notificationsHelp
					},
					{
						href: resolve('/manage/import-sources'),
						title: t.manage.importSources,
						help: t.manage.importSourcesHelp
					},
					{
						href: resolve('/manage/finder'),
						title: t.manage.finder,
						help: t.manage.finderHelp
					},
					{
						href: resolve('/manage/integrations'),
						title: t.manage.integrations,
						help: t.manage.integrationsHelp
					},
					{ href: resolve('/manage/ai'), title: t.manage.ai, help: t.manage.aiHelp },
					{ href: resolve('/manage/mcp'), title: t.manage.mcp, help: t.manage.mcpHelp },
					{
						href: resolve('/manage/pdf-folder'),
						title: t.manage.pdfFolder,
						help: t.manage.pdfFolderHelp
					},
					{ href: resolve('/manage/ledger'), title: t.manage.ledger, help: t.manage.ledgerHelp }
				]
			: []),
		{ href: resolve('/account'), title: t.manage.account, help: t.manage.accountHelp }
	]);
</script>

<svelte:head>
	<title>{t.manage.title} · {t.app.name}</title>
</svelte:head>

<div class="container">
	<h1>{t.manage.title}</h1>
	<p class="muted">{t.manage.intro}</p>

	{#each [{ h: t.manage.library, id: 'lib', links: library }, { h: t.manage.household, id: 'house', links: household }] as group (group.id)}
		<section class="section" aria-labelledby="{group.id}-h">
			<h2 id="{group.id}-h">{group.h}</h2>
			<ul class="rows">
				{#each group.links as l (l.href)}
					<li>
						<a class="row-link" href={l.href}>
							<span class="row-title">{l.title}</span>
							<span class="row-sub">{l.help}</span>
						</a>
					</li>
				{/each}
			</ul>
		</section>
	{/each}
</div>
