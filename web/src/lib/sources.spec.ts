import { describe, expect, it } from 'vitest';
import type { ImportSource } from './api/types';
import { emailConfig, emailForm, emailProblems, health, parseSenders } from './sources';

const email: ImportSource = {
	source: 'email',
	enabled: true,
	config: {
		host: 'imap.example.com',
		port: 993,
		tls: 'tls',
		username: 'hive',
		mailbox: 'Manuals',
		allowed_senders: ['me@example.com', '@scans.example'],
		after: 'move',
		move_to: 'Done',
		interval_secs: 600,
		import_links: false
	},
	secret_set: true,
	last_poll_at: null,
	last_success_at: null,
	last_error: null,
	imported: 0,
	duplicates: 0,
	failed: 0,
	ignored: 0,
	last_import_at: null
};

describe('e-mail import form', () => {
	it('round-trips the stored settings', () => {
		const f = emailForm(email);
		expect(f.senders).toBe('me@example.com\n@scans.example');
		expect(f.intervalMinutes).toBe('10');
		expect(f.password).toBe('');
		expect(emailConfig(f)).toEqual(email.config);
	});

	it('splits the allow-list on lines, commas and semicolons', () => {
		expect(parseSenders(' a@b.example,\n\nc.example ; d@e.example ')).toEqual([
			'a@b.example',
			'c.example',
			'd@e.example'
		]);
	});

	it('checks required fields only when switched on', () => {
		const f = emailForm(undefined);
		expect(emailProblems(f, false)).toEqual({});
		f.enabled = true;
		expect(emailProblems(f, false)).toEqual({
			host: 'required',
			username: 'required',
			password: 'required',
			senders: 'required'
		});
		const g = emailForm(email);
		expect(emailProblems(g, true)).toEqual({});
		g.moveTo = '';
		g.port = 'x';
		expect(emailProblems(g, true)).toEqual({ moveTo: 'required', port: 'invalid' });
	});

	it('summarises health', () => {
		expect(health(email)).toBe('never');
		expect(health({ ...email, last_poll_at: 1 })).toBe('ok');
		expect(health({ ...email, last_poll_at: 1, last_error: 'x' })).toBe('error');
		expect(health({ ...email, enabled: false })).toBe('off');
	});
});
