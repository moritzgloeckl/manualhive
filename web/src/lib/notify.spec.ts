import { describe, expect, it } from 'vitest';
import type { NotifyChannel } from './api/types';
import {
	buildConfig,
	destination,
	emptyForm,
	eventsFor,
	fieldsFor,
	formFromChannel,
	problems,
	randomSecret
} from './notify';

const channel: NotifyChannel = {
	id: 3,
	name: 'Mail',
	kind: 'email',
	enabled: true,
	config: { host: 'smtp.example.com', port: 465, tls: 'tls', from: 'hive@example.com' },
	secret_set: true,
	events: ['reminder'],
	subscribers: 2,
	last_sent_at: null,
	last_error: null,
	created_at: 0,
	updated_at: 0
};

describe('notification channel forms', () => {
	it('offers document events to machine channels only', () => {
		expect(eventsFor('webhook')).toContain('document.processed');
		expect(eventsFor('email')).toEqual(['reminder', 'warranty', 'link_rot', 'recall']);
		expect(emptyForm('ntfy').events).toEqual(['reminder', 'warranty', 'link_rot', 'recall']);
		expect(fieldsFor('homeassistant')).toEqual(['url']);
	});

	it('builds the config of the kind only, with a numeric port', () => {
		const f = emptyForm('email');
		f.values.host = ' smtp.example.com ';
		f.values.from = 'hive@example.com';
		f.values.url = 'https://ignored.example';
		expect(buildConfig(f)).toEqual({
			host: 'smtp.example.com',
			tls: 'starttls',
			port: 587,
			from: 'hive@example.com'
		});
	});

	it('round-trips a saved channel without its secret', () => {
		const f = formFromChannel(channel);
		expect(f.values.port).toBe('465');
		expect(f.secret).toBe('');
		expect(buildConfig(f)).toEqual(channel.config);
		expect(destination(channel)).toBe('smtp.example.com:465');
	});

	it('flags missing and malformed fields', () => {
		const f = emptyForm('webhook');
		expect(problems(f)).toEqual({ name: 'required', url: 'required', secret: 'required' });
		f.name = 'Hook';
		f.values.url = 'ftp://x';
		f.secret = 'short';
		f.events = [];
		expect(problems(f)).toEqual({ url: 'url', secret: 'short', events: 'events' });
		f.values.url = 'http://192.168.1.5:5678/hook';
		f.secret = randomSecret();
		f.events = ['reminder'];
		expect(f.secret).toMatch(/^[0-9a-f]{32}$/);
		expect(problems(f)).toEqual({});
		// Editing: a stored secret may stay.
		f.secret = '';
		expect(problems(f, true)).toEqual({});
		// ...but not to another server without typing it again.
		const saved = structuredClone(f);
		f.values.url = 'http://192.168.1.5:5678/other';
		expect(problems(f, true, saved)).toEqual({});
		f.values.url = 'http://192.168.1.6:5678/hook';
		expect(problems(f, true, saved)).toEqual({ secret: 'reenter' });
		f.secret = randomSecret();
		expect(problems(f, true, saved)).toEqual({});
		const m = emptyForm('email');
		m.name = 'M';
		m.values.host = 'smtp';
		m.values.from = 'a@b';
		m.values.port = '70000';
		expect(problems(m)).toEqual({ port: 'port' });
	});
});
