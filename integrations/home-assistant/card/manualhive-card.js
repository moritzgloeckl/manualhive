/*
 * Manual Hive card for Home Assistant dashboards (MIT License).
 *
 * Plain JavaScript, no build step. Shows a device's pinned manual pages and
 * its next reminder from the Manual Hive integration's warranty sensor, and
 * opens a page in Manual Hive: through Home Assistant Ingress when the
 * Manual Hive app runs on this Home Assistant (and you may open it),
 * otherwise at the address Manual Hive gave.
 *
 *   type: custom:manualhive-card
 *   entity: sensor.dishwasher_warranty_end
 *   # optional:
 *   title: Dishwasher
 *   app: local_manualhive   # the app's slug; found automatically
 *   max_pins: 6
 *
 * Everything shown comes from Manual Hive and is set as text, never as
 * HTML.
 */

const CARD_VERSION = '1.0.1';
const LINK_PATH = /^\/(device|view)\/\d+(#page=\d+)?$/;

/** The Manual Hive app's slug from the panels Home Assistant registered. */
function findApp(hass) {
	const panels = (hass && hass.panels) || {};
	for (const panel of Object.values(panels)) {
		const config = (panel && panel.config) || {};
		const slug = config.addon || config.ingress;
		if (typeof slug === 'string' && /(^|_)manualhive$/.test(slug)) return slug;
	}
	return null;
}

/** An Ingress URL for `path` in the app `slug`, or null. */
async function ingressUrl(hass, slug, path) {
	let info;
	let session;
	try {
		info = await hass.callWS({ type: 'supervisor/ingress/info', slug });
		session = (await hass.callWS({ type: 'supervisor/ingress/session', slug })).session;
	} catch {
		// Home Assistant before 2026.12: the Supervisor API passthrough.
		info = await hass.callWS({
			type: 'supervisor/api',
			endpoint: `/addons/${slug}/info`,
			method: 'get'
		});
		session = (
			await hass.callWS({ type: 'supervisor/api', endpoint: '/ingress/session', method: 'post' })
		).session;
	}
	const base = info && info.ingress_url;
	if (typeof base !== 'string' || !base.startsWith('/api/hassio_ingress/') || !session) {
		return null;
	}
	const secure = location.protocol === 'https:' ? ';Secure' : '';
	document.cookie = `ingress_session=${session};path=/api/hassio_ingress/;SameSite=Strict${secure}`;
	return base.replace(/\/+$/, '') + path;
}

function safeUrl(url) {
	return typeof url === 'string' && /^https?:\/\//.test(url) ? url : null;
}

function formatDate(hass, iso) {
	if (typeof iso !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(iso)) return '';
	const [y, m, d] = iso.split('-').map(Number);
	const lang = (hass && hass.locale && hass.locale.language) || (hass && hass.language) || 'en';
	try {
		return new Date(y, m - 1, d).toLocaleDateString(lang, {
			day: 'numeric',
			month: 'short',
			year: 'numeric'
		});
	} catch {
		return iso;
	}
}

const TEXT = {
	en: {
		pinned: 'Pinned pages',
		noPins: 'No pinned pages yet.',
		next: 'Next reminder',
		noReminder: 'No reminders.',
		overdue: 'overdue',
		today: 'due today',
		page: 'p. {n}',
		warranty: 'Warranty until {date}',
		open: 'Open in Manual Hive',
		missing: 'Entity not found: {entity}',
		notManualHive: 'This is not a Manual Hive warranty sensor.'
	},
	de: {
		pinned: 'Angeheftete Seiten',
		noPins: 'Noch keine angehefteten Seiten.',
		next: 'Nächste Erinnerung',
		noReminder: 'Keine Erinnerungen.',
		overdue: 'überfällig',
		today: 'heute fällig',
		page: 'S. {n}',
		warranty: 'Garantie bis {date}',
		open: 'In Manual Hive öffnen',
		missing: 'Entität nicht gefunden: {entity}',
		notManualHive: 'Das ist kein Garantie-Sensor von Manual Hive.'
	}
};

function tr(hass, key, vars = {}) {
	const lang = ((hass && hass.locale && hass.locale.language) || (hass && hass.language) || 'en')
		.slice(0, 2)
		.toLowerCase();
	const table = TEXT[lang] || TEXT.en;
	let s = table[key] || TEXT.en[key] || key;
	for (const [k, v] of Object.entries(vars)) s = s.replace(`{${k}}`, String(v));
	return s;
}

const STYLE = `
:host { display: block; }
ha-card { padding: 16px; }
.head { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; flex-wrap: wrap; }
h2 { margin: 0; font-size: 1.15rem; font-weight: 600; overflow-wrap: anywhere; }
.muted { color: var(--secondary-text-color, #666); font-size: 0.875rem; }
h3 { margin: 16px 0 8px; font-size: 0.95rem; font-weight: 600; }
ul { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 6px; }
button { all: unset; box-sizing: border-box; cursor: pointer; display: flex; justify-content: space-between; align-items: center;
  gap: 8px; width: 100%; min-height: 44px; padding: 8px 12px; border-radius: 10px;
  background: var(--secondary-background-color, #f3f3f3); color: var(--primary-text-color, #111); }
button:focus-visible { outline: 2px solid var(--primary-color, #03a9f4); outline-offset: 2px; }
button:hover { filter: brightness(0.97); }
.title { overflow-wrap: anywhere; }
.page { color: var(--secondary-text-color, #666); white-space: nowrap; }
.overdue { color: var(--error-color, #b00020); font-weight: 600; }
.open { margin-top: 12px; justify-content: center; font-weight: 600;
  background: var(--card-background-color, #fff); color: var(--primary-text-color, #111);
  border: 1px solid var(--divider-color, #bbb); }
`;

class ManualHiveCard extends HTMLElement {
	constructor() {
		super();
		this._config = null;
		this._hass = null;
		this._signature = '';
		this.attachShadow({ mode: 'open' });
	}

	static getStubConfig(hass) {
		const states = (hass && hass.states) || {};
		const entity = Object.keys(states).find(
			(id) => id.startsWith('sensor.') && states[id].attributes.manualhive_path
		);
		return { entity: entity || 'sensor.dishwasher_warranty_end' };
	}

	setConfig(config) {
		if (!config || typeof config.entity !== 'string' || !config.entity.startsWith('sensor.')) {
			throw new Error('manualhive-card: set "entity" to a Manual Hive warranty sensor');
		}
		this._config = { max_pins: 6, ...config };
		this._signature = '';
		this._render();
	}

	set hass(hass) {
		this._hass = hass;
		this._render();
	}

	get hass() {
		return this._hass;
	}

	getCardSize() {
		return 4;
	}

	getGridOptions() {
		return { columns: 6, min_columns: 4, rows: 'auto' };
	}

	/** Opens `item` (a pin, the device or its reminder) in Manual Hive. */
	async _open(item) {
		const path = typeof item.path === 'string' && LINK_PATH.test(item.path) ? item.path : null;
		const direct = safeUrl(item.url);
		// Opened now, inside the click, so pop-up blockers allow it.
		const win = window.open('', '_blank');
		let target = null;
		const slug = (this._config && this._config.app) || findApp(this._hass);
		if (slug && path && this._hass && typeof this._hass.callWS === 'function') {
			try {
				target = await ingressUrl(this._hass, slug, path);
			} catch {
				target = null;
			}
		}
		target = target || direct;
		if (!target) {
			if (win) win.close();
			return;
		}
		if (win) {
			win.opener = null;
			win.location.href = target;
		} else {
			window.open(target, '_blank', 'noopener');
		}
	}

	_button(label, detail, item, extraClass) {
		const b = document.createElement('button');
		b.type = 'button';
		if (extraClass) b.className = extraClass;
		const t = document.createElement('span');
		t.className = 'title';
		t.textContent = label;
		b.append(t);
		if (detail) {
			const d = document.createElement('span');
			d.className = 'page';
			d.textContent = detail;
			b.append(d);
		}
		b.addEventListener('click', () => {
			void this._open(item);
		});
		return b;
	}

	_render() {
		if (!this._config || !this._hass) return;
		const hass = this._hass;
		const state = hass.states[this._config.entity];
		const attrs = (state && state.attributes) || {};
		const signature = JSON.stringify([
			this._config,
			state && state.state,
			attrs,
			hass.locale && hass.locale.language
		]);
		if (signature === this._signature) return;
		this._signature = signature;

		const root = this.shadowRoot;
		root.replaceChildren();
		const style = document.createElement('style');
		style.textContent = STYLE;
		const card = document.createElement('ha-card');
		root.append(style, card);

		if (!state) {
			const p = document.createElement('p');
			p.className = 'muted';
			p.textContent = tr(hass, 'missing', { entity: this._config.entity });
			card.append(p);
			return;
		}
		if (!attrs.manualhive_path) {
			const p = document.createElement('p');
			p.className = 'muted';
			p.textContent = tr(hass, 'notManualHive');
			card.append(p);
			return;
		}

		const head = document.createElement('div');
		head.className = 'head';
		const h = document.createElement('h2');
		h.textContent = this._config.title || attrs.device_name || attrs.friendly_name || '';
		head.append(h);
		const meta = document.createElement('span');
		meta.className = 'muted';
		const where = typeof attrs.location === 'string' ? attrs.location : '';
		const warranty = formatDate(hass, state.state);
		meta.textContent = [where, warranty ? tr(hass, 'warranty', { date: warranty }) : '']
			.filter(Boolean)
			.join(' · ');
		head.append(meta);
		card.append(head);

		const pinsTitle = document.createElement('h3');
		pinsTitle.textContent = tr(hass, 'pinned');
		card.append(pinsTitle);
		const pins = Array.isArray(attrs.pinned_pages) ? attrs.pinned_pages : [];
		if (pins.length) {
			const list = document.createElement('ul');
			list.setAttribute('aria-label', tr(hass, 'pinned'));
			for (const pin of pins.slice(0, Number(this._config.max_pins) || 6)) {
				const li = document.createElement('li');
				li.append(
					this._button(String(pin.title || ''), tr(hass, 'page', { n: pin.page }), pin, '')
				);
				list.append(li);
			}
			card.append(list);
		} else {
			const p = document.createElement('p');
			p.className = 'muted';
			p.textContent = tr(hass, 'noPins');
			card.append(p);
		}

		const nextTitle = document.createElement('h3');
		nextTitle.textContent = tr(hass, 'next');
		card.append(nextTitle);
		const next = attrs.next_reminder;
		const p = document.createElement('p');
		p.className = 'reminder';
		if (next && typeof next === 'object') {
			const title = document.createElement('span');
			title.textContent = `${next.title || ''} · ${formatDate(hass, next.due)}`;
			p.append(title);
			if (typeof next.days_left === 'number' && next.days_left <= 0) {
				const flag = document.createElement('span');
				flag.className = next.days_left < 0 ? 'overdue' : '';
				flag.textContent = ` · ${tr(hass, next.days_left < 0 ? 'overdue' : 'today')}`;
				p.append(flag);
			}
		} else {
			p.className = 'muted';
			p.textContent = tr(hass, 'noReminder');
		}
		card.append(p);

		card.append(
			this._button(
				tr(hass, 'open'),
				'',
				{ path: attrs.manualhive_path, url: attrs.manual },
				'open'
			)
		);
	}
}

if (!customElements.get('manualhive-card')) {
	customElements.define('manualhive-card', ManualHiveCard);
	window.customCards = window.customCards || [];
	window.customCards.push({
		type: 'manualhive-card',
		name: 'Manual Hive',
		description: "A device's pinned manual pages and next reminder from Manual Hive.",
		documentationURL:
			'https://github.com/moritzgloeckl/manualhive/tree/main/integrations/home-assistant'
	});
	console.info(`manualhive-card ${CARD_VERSION}`);
}
