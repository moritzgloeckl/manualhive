import type { ImportSource } from '#lib/api/types.ts';

/** The e-mail import form (all text, as typed). */
export interface EmailForm {
	enabled: boolean;
	host: string;
	tls: 'tls' | 'starttls';
	port: string;
	username: string;
	/** Typed password; empty keeps the stored one. */
	password: string;
	mailbox: string;
	/** One address or domain per line (or comma separated). */
	senders: string;
	after: 'flag' | 'move';
	moveTo: string;
	intervalMinutes: string;
	importLinks: boolean;
}

export const EMAIL_PORT: Record<EmailForm['tls'], string> = { tls: '993', starttls: '143' };

const str = (v: unknown) => (typeof v === 'string' ? v : typeof v === 'number' ? String(v) : '');

export function emailForm(s: ImportSource | undefined): EmailForm {
	const c = s?.config ?? {};
	const tls = c.tls === 'starttls' ? 'starttls' : 'tls';
	const interval = typeof c.interval_secs === 'number' ? c.interval_secs : 300;
	return {
		enabled: s?.enabled ?? false,
		host: str(c.host),
		tls,
		port: c.port !== undefined ? str(c.port) : '',
		username: str(c.username),
		password: '',
		mailbox: str(c.mailbox) || 'INBOX',
		senders: Array.isArray(c.allowed_senders) ? c.allowed_senders.map(str).join('\n') : '',
		after: c.after === 'move' ? 'move' : 'flag',
		moveTo: str(c.move_to),
		intervalMinutes: String(Math.max(1, Math.round(interval / 60))),
		importLinks: c.import_links !== false
	};
}

/** The allow-list as typed: addresses or domains, one per line or comma separated. */
export function parseSenders(raw: string): string[] {
	return raw
		.split(/[\n,;]+/)
		.map((s) => s.trim())
		.filter(Boolean);
}

/** The `config` object for `PUT /api/import/sources/email`. */
export function emailConfig(f: EmailForm): Record<string, unknown> {
	const config: Record<string, unknown> = {
		host: f.host.trim(),
		tls: f.tls,
		username: f.username.trim(),
		mailbox: f.mailbox.trim() || 'INBOX',
		allowed_senders: parseSenders(f.senders),
		after: f.after,
		import_links: f.importLinks
	};
	const port = Number(f.port.trim());
	if (f.port.trim() && Number.isInteger(port)) config.port = port;
	const minutes = Number(f.intervalMinutes);
	if (Number.isFinite(minutes) && minutes > 0) config.interval_secs = Math.round(minutes * 60);
	if (f.after === 'move') config.move_to = f.moveTo.trim();
	return config;
}

/** Client-side checks; keys are form fields. */
export function emailProblems(
	f: EmailForm,
	passwordStored: boolean
): Partial<Record<keyof EmailForm, 'required' | 'invalid'>> {
	const out: Partial<Record<keyof EmailForm, 'required' | 'invalid'>> = {};
	if (!f.enabled) return out;
	if (!f.host.trim()) out.host = 'required';
	if (!f.username.trim()) out.username = 'required';
	if (!f.password && !passwordStored) out.password = 'required';
	if (!parseSenders(f.senders).length) out.senders = 'required';
	if (f.port.trim() && !/^\d{1,5}$/.test(f.port.trim())) out.port = 'invalid';
	const m = Number(f.intervalMinutes);
	if (!Number.isInteger(m) || m < 1 || m > 1440) out.intervalMinutes = 'invalid';
	if (f.after === 'move' && !f.moveTo.trim()) out.moveTo = 'required';
	return out;
}

/** Health of a source for its badge. */
export function health(s: ImportSource): 'off' | 'never' | 'error' | 'ok' {
	if (!s.enabled) return 'off';
	if (s.last_error) return 'error';
	if (!s.last_poll_at) return 'never';
	return 'ok';
}
