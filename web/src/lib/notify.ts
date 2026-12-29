import type { NotifyChannel, NotifyEvent, NotifyKind } from '#lib/api/types.ts';

/** Every channel type, in the order the form offers them. */
export const KINDS: NotifyKind[] = [
	'email',
	'ntfy',
	'gotify',
	'apprise',
	'webhook',
	'homeassistant'
];

/** Event categories, in display order. */
export const EVENTS: NotifyEvent[] = [
	'reminder',
	'warranty',
	'link_rot',
	'recall',
	'document.imported',
	'document.processed',
	'document.failed'
];

/** Channels people opt in to themselves (the others send every event). */
export function isPersonal(kind: NotifyKind): boolean {
	return kind === 'email' || kind === 'ntfy' || kind === 'gotify' || kind === 'apprise';
}

/** Events a channel of this kind can carry (document events: machines only). */
export function eventsFor(kind: NotifyKind): NotifyEvent[] {
	return isPersonal(kind) ? EVENTS.filter((e) => !e.startsWith('document.')) : EVENTS;
}

export type Field = 'url' | 'topic' | 'tag' | 'host' | 'port' | 'tls' | 'from' | 'username';

/** The settings fields of a kind, in form order. */
export function fieldsFor(kind: NotifyKind): Field[] {
	switch (kind) {
		case 'email':
			return ['host', 'tls', 'port', 'from', 'username'];
		case 'ntfy':
			return ['url', 'topic'];
		case 'apprise':
			return ['url', 'tag'];
		default:
			return ['url'];
	}
}

/** Whether a secret is required for the kind. */
export function secretRequired(kind: NotifyKind): boolean {
	return kind === 'gotify' || kind === 'webhook' || kind === 'homeassistant';
}

/** Whether the kind has a secret field at all (Apprise keeps its key in the address). */
export function hasSecret(kind: NotifyKind): boolean {
	return kind !== 'apprise';
}

export const DEFAULT_PORT: Record<string, string> = { starttls: '587', tls: '465', none: '25' };

/** The form's text values. */
export type ChannelForm = {
	name: string;
	kind: NotifyKind;
	values: Record<Field, string>;
	secret: string;
	events: NotifyEvent[];
};

export function emptyForm(kind: NotifyKind = 'webhook'): ChannelForm {
	return {
		name: '',
		kind,
		values: {
			url: '',
			topic: '',
			tag: '',
			host: '',
			port: DEFAULT_PORT.starttls,
			tls: 'starttls',
			from: '',
			username: ''
		},
		secret: '',
		events: [...eventsFor(kind)]
	};
}

/** The form for editing a saved channel (the secret stays empty: write-only). */
export function formFromChannel(c: NotifyChannel): ChannelForm {
	const f = emptyForm(c.kind);
	f.name = c.name;
	for (const k of Object.keys(f.values) as Field[]) {
		const v = c.config[k];
		if (v !== undefined && v !== null) f.values[k] = String(v);
	}
	f.events = [...c.events];
	return f;
}

/** The `config` object the API takes for the form's kind. */
export function buildConfig(f: ChannelForm): Record<string, string | number> {
	const out: Record<string, string | number> = {};
	for (const k of fieldsFor(f.kind)) {
		const v = f.values[k].trim();
		if (!v) continue;
		out[k] = k === 'port' ? Number(v) : v;
	}
	return out;
}

function isHttpUrl(s: string): boolean {
	try {
		const u = new URL(s.trim());
		return (u.protocol === 'http:' || u.protocol === 'https:') && !!u.hostname;
	} catch {
		return false;
	}
}

export type Problem = 'required' | 'url' | 'port' | 'short' | 'events' | 'reenter';

/**
 * Where a channel's secret goes: the mail server and port, or the URL's
 * origin (as the server compares it).
 */
export function secretHost(f: ChannelForm): string {
	if (f.kind === 'email') return `${f.values.host.trim().toLowerCase()}:${f.values.port.trim()}`;
	try {
		return new URL(f.values.url.trim()).origin;
	} catch {
		return f.values.url.trim();
	}
}

/**
 * Client-side checks (the server checks again): field → problem.
 * `secretSet` is true when editing a channel whose secret is stored;
 * `saved` is that channel as saved: a stored secret is not sent to another
 * server unless typed again.
 */
export function problems(
	f: ChannelForm,
	secretSet = false,
	saved?: ChannelForm
): Partial<Record<string, Problem>> {
	const p: Partial<Record<string, Problem>> = {};
	if (!f.name.trim()) p.name = 'required';
	const optional: Field[] = ['tag', 'username'];
	for (const k of fieldsFor(f.kind)) {
		const v = f.values[k].trim();
		if (!v) {
			if (!optional.includes(k)) p[k] = 'required';
			continue;
		}
		if (k === 'url' && !isHttpUrl(v)) p[k] = 'url';
		if (k === 'port' && !(/^\d+$/.test(v) && Number(v) >= 1 && Number(v) <= 65535)) p[k] = 'port';
	}
	const secret = f.secret;
	if (secretRequired(f.kind) && !secret && !secretSet) p.secret = 'required';
	if (secretSet && saved && !secret && secretHost(f) !== secretHost(saved)) p.secret = 'reenter';
	if (f.kind === 'webhook' && secret && secret.length < 16) p.secret = 'short';
	if (!f.events.length) p.events = 'events';
	return p;
}

/** A random signing secret (32 hex characters). */
export function randomSecret(): string {
	const bytes = new Uint8Array(16);
	crypto.getRandomValues(bytes);
	return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/** A short summary of where a channel sends to (never the secret). */
export function destination(c: NotifyChannel): string {
	const cfg = c.config;
	if (c.kind === 'email') return `${cfg.host ?? ''}:${cfg.port ?? ''}`;
	if (c.kind === 'ntfy') return `${cfg.url ?? ''} · ${cfg.topic ?? ''}`;
	return String(cfg.url ?? '');
}
