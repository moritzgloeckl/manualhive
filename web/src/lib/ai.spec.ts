import { describe, expect, it } from 'vitest';
import {
	CHAT_FEATURES,
	billions,
	count,
	defaultAddress,
	gigabytes,
	hardwareLines,
	isDefaultAddress,
	otherRoles,
	pagesOnly,
	probeLines,
	recommendationFor,
	rolesToSave,
	suggestedFeatures,
	testLines
} from './ai';
import type { AiHardware, AiProbeResult, AiProvider, AiSettings } from './api/types';

const defaults: AiSettings['defaults'] = {
	anthropic_model: 'claude-opus-5-5',
	anthropic_url: 'https://api.anthropic.com',
	anthropic_version: '2026-10-21',
	efforts: ['low', 'medium', 'high'],
	ollama_url: 'http://localhost:11434',
	max_concurrency: 4,
	vision_min_px: 256,
	vision_max_px: 4096,
	max_ask_daily_cap: 100000,
	max_ask_concurrency: 8,
	max_ask_per_minute: 120,
	min_retention_days: 32,
	max_retention_days: 3650,
	delete_phrase: 'DELETE AI DATA'
};

describe('defaultAddress', () => {
	it('prefills the known addresses only', () => {
		expect(defaultAddress('anthropic', defaults)).toBe('https://api.anthropic.com');
		expect(defaultAddress('ollama', defaults)).toBe('http://localhost:11434');
		expect(defaultAddress('openai', defaults)).toBe('');
	});

	it('knows when an address was typed by hand', () => {
		expect(isDefaultAddress(' http://localhost:11434 ', defaults)).toBe(true);
		expect(isDefaultAddress('', defaults)).toBe(true);
		expect(isDefaultAddress('http://nas.lan:8080', defaults)).toBe(false);
	});
});

describe('count', () => {
	it('accepts whole numbers only', () => {
		expect(count(' 500 ')).toBe(500);
		expect(count('0')).toBe(0);
		expect(count('-1')).toBeNull();
		expect(count('1.5')).toBeNull();
		expect(count('')).toBeNull();
	});
});

describe('testLines', () => {
	it('reports models, the reply and the embedding', () => {
		const r = testLines({
			ok: true,
			models: ['a'],
			models_error: null,
			chat: {
				ok: true,
				model: 'a',
				reply: 'OK',
				dimensions: null,
				tokens_in: 3,
				tokens_out: 1,
				duration_ms: 12,
				error: null
			},
			embed: {
				ok: true,
				model: 'e',
				reply: null,
				dimensions: 768,
				tokens_in: 2,
				tokens_out: 0,
				duration_ms: 5,
				error: null
			},
			leaves_home_network: false
		});
		expect(r.ok).toBe(true);
		expect(r.lines).toEqual([
			'Connected.',
			'1 model available',
			'Reply from a: “OK” (12 ms, 4 tokens)',
			'Embedding from e: 768 dimensions (5 ms)'
		]);
	});

	it('shows the errors', () => {
		const r = testLines({
			ok: false,
			models: [],
			models_error: 'the AI provider answered 401: bad key',
			chat: {
				ok: false,
				model: 'm',
				reply: null,
				dimensions: null,
				tokens_in: 0,
				tokens_out: 0,
				duration_ms: 1,
				error: 'the AI provider answered 401: bad key'
			},
			embed: null,
			leaves_home_network: true
		});
		expect(r.ok).toBe(false);
		expect(r.lines[0]).toBe('The test failed.');
		expect(r.lines[1]).toContain('401');
		expect(r.lines[2]).toBe('m: the AI provider answered 401: bad key');
	});
});

// ------------------------------------------------ setup wizard

const thresholds = {
	min_answer_params_b: 3,
	min_generation_tps: 4,
	min_prompt_tps: 44.4,
	ask_prompt_tokens: 2000,
	max_ask_first_token_secs: 45
};

function hw(over: Partial<AiHardware['hardware']> = {}): AiHardware {
	return {
		hardware: {
			arch: 'aarch64',
			cpu: 'Cortex-A76',
			cores: 4,
			ram_mib: 8052,
			memory_limit_mib: null,
			board: 'Raspberry Pi 5 Model B Rev 1.0',
			gpus: [],
			...over
		},
		tier: 'pi',
		reason: 'arm_board',
		recommendations: [
			{
				tier: 'pi',
				features: { ingest: true, embeddings: true, ask: true, smart_import: false },
				ask_pages_only: true,
				models: [],
				any_model: false
			},
			{
				tier: 'mini_pc',
				features: { ingest: true, embeddings: true, ask: true, smart_import: true },
				ask_pages_only: false,
				models: [],
				any_model: false
			}
		],
		thresholds
	};
}

function probe(over: Partial<AiProbeResult> = {}): AiProbeResult {
	return {
		models: [],
		models_error: null,
		model: 'qwen3.5:4b',
		params_b: 4,
		speed: {
			prompt_tokens: 200,
			output_tokens: 40,
			first_token_ms: 300,
			total_ms: 4000,
			prompt_tps: 666.7,
			generation_tps: 9.5,
			cut: null
		},
		error: null,
		warnings: [],
		answers: 'generate',
		thresholds,
		leaves_home_network: false,
		...over
	};
}

describe('hardwareLines', () => {
	it('describes the machine', () => {
		expect(hardwareLines(hw())).toEqual([
			'Raspberry Pi 5 Model B Rev 1.0',
			'Cortex-A76 · 4 cores · aarch64',
			'7.9 GB memory',
			'No graphics card for AI models found.'
		]);
	});

	it('handles unknowns and GPUs', () => {
		const lines = hardwareLines(
			hw({
				board: null,
				cpu: null,
				cores: 0,
				ram_mib: 0,
				gpus: [{ vendor: 'nvidia', name: 'NVIDIA GeForce RTX 3060', vram_mib: null, usable: true }]
			})
		);
		expect(lines).toEqual([
			'Unknown processor · ? · aarch64',
			'Memory unknown',
			'Graphics: NVIDIA GeForce RTX 3060 (usable for AI models)'
		]);
		expect(gigabytes(16 * 1024)).toBe('16.0');
		expect(hardwareLines(hw({ ram_mib: 2048, memory_limit_mib: 2048 }))[2]).toBe(
			'2.0 GB memory (the limit of this container)'
		);
		expect(billions(3.24)).toBe('3.2');
	});

	it('finds the recommendation of a tier', () => {
		expect(recommendationFor(hw(), 'mini_pc')?.ask_pages_only).toBe(false);
		expect(recommendationFor(null, 'pi')).toBeUndefined();
	});
});

describe('probeLines', () => {
	it('says when answers are fine', () => {
		const r = probeLines(probe());
		expect(r.verdict).toBe('ok');
		expect(r.lines).toEqual([
			'qwen3.5:4b: about 4B parameters.',
			'Reads 666.7 tokens a second, writes 9.5 tokens a second (first word after 300 ms).',
			'Fast enough: “Ask” writes answers.'
		]);
	});

	it('warns about small and slow models', () => {
		const r = probeLines(
			probe({ params_b: 2, warnings: ['small_model', 'slow_prompt'], answers: 'pages_only' })
		);
		expect(r.verdict).toBe('warn');
		expect(r.lines.join(' ')).toContain('fewer than 3B parameters');
		expect(r.lines.join(' ')).toContain('(2000 tokens) would take more than 45 s');
		expect(r.lines.at(-1)).toContain('best pages only');
	});

	it('says when a measurement was cut short', () => {
		const r = probeLines(
			probe({
				speed: { ...probe().speed!, generation_tps: 0.8, cut: 'slow_generation' },
				warnings: ['slow_generation'],
				answers: 'pages_only'
			})
		);
		expect(r.lines).toContain('Stopped early: writing was clearly too slow.');
		expect(r.verdict).toBe('warn');
	});

	it('reports a failed measurement once', () => {
		const r = probeLines(
			probe({
				speed: null,
				params_b: null,
				error: 'the AI provider answered 404: model not found',
				warnings: ['size_unknown', 'not_measured'],
				answers: 'unknown'
			})
		);
		expect(r.verdict).toBe('unknown');
		expect(r.lines).toEqual([
			'Could not measure: the AI provider answered 404: model not found',
			'The model size is unknown.',
			'Not measured: decide yourself in the last step.'
		]);
	});
});

describe('pagesOnly', () => {
	const rec = hw().recommendations[1];
	it('follows the probe, then the tier', () => {
		expect(pagesOnly(rec, probe({ answers: 'pages_only' }), true)).toBe(true);
		expect(pagesOnly(hw().recommendations[0], probe(), true)).toBe(false);
		expect(pagesOnly(hw().recommendations[0], probe({ answers: 'unknown' }), true)).toBe(true);
		expect(pagesOnly(rec, null, true)).toBe(false);
		expect(pagesOnly(rec, null, false)).toBe(true);
	});
});

// ---------------------------------------- the wizard's roles and features

function provider(id: number, leaves: boolean): AiProvider {
	return {
		id,
		name: leaves ? 'Cloud' : 'Mini PC',
		kind: leaves ? 'anthropic' : 'openai',
		base_url: leaves ? 'https://api.anthropic.com' : 'http://192.168.1.20:8080',
		options: { effort: null, structured_output: true, insecure_http_allowed: false },
		key_set: leaves,
		leaves_home_network: leaves,
		key_blocked: false,
		created_at: 0,
		updated_at: 0
	};
}

describe('the wizard never leaves stale roles active', () => {
	const settings = {
		roles: {
			chat: { provider_id: 2, model: 'claude-opus-5-5' },
			vision: { provider_id: 2, model: 'claude-opus-5-5' },
			embedding: { provider_id: 1, model: 'old-embed' }
		},
		providers: [provider(1, false), provider(2, true)]
	} as unknown as AiSettings;

	it('lists the roles set on another server, with where they go', () => {
		const o = otherRoles(settings, 1);
		expect(o.map((x) => [x.role, x.model, x.provider?.leaves_home_network])).toEqual([
			['chat', 'claude-opus-5-5', true],
			['vision', 'claude-opus-5-5', true]
		]);
		expect(otherRoles(settings, 2).map((x) => x.role)).toEqual(['embedding']);
	});

	it('clears empty, hidden and not-kept roles; keeps only what the admin keeps', () => {
		const none = { chat: false, vision: false, embedding: false };
		// A cloud chat role and an empty vision role: both cleared by default.
		expect(rolesToSave(1, { chat: '', vision: '', embedding: 'e' }, none, none)).toEqual({
			chat: null,
			vision: null,
			embedding: { provider_id: 1, model: 'e' }
		});
		// A hidden role is cleared even with a model typed earlier.
		expect(
			rolesToSave(
				1,
				{ chat: 'c', vision: 'v', embedding: '' },
				{ chat: false, vision: true, embedding: false },
				none
			)
		).toEqual({ chat: { provider_id: 1, model: 'c' }, vision: null, embedding: null });
		// Kept explicitly: left out, so it stays as it is.
		expect(
			rolesToSave(1, { chat: '', vision: '', embedding: 'e' }, none, {
				chat: true,
				vision: false,
				embedding: false
			})
		).toEqual({ vision: null, embedding: { provider_id: 1, model: 'e' } });
	});

	it('suggests no feature without the model it needs', () => {
		const rec = hw().recommendations[1];
		const keys = Object.keys(rec.features);
		const f = suggestedFeatures(rec, keys, { chat: false, vision: false, embedding: true });
		for (const k of CHAT_FEATURES) if (k in f) expect(f[k], k).toBe(false);
		expect(f.ingest).toBe(false);
		expect(f.embeddings).toBe(true);
		const g = suggestedFeatures(rec, keys, { chat: true, vision: false, embedding: false });
		expect(g).toEqual({ ingest: true, embeddings: false, ask: true, smart_import: true });
		expect(
			suggestedFeatures(rec, keys, { chat: false, vision: true, embedding: false }).ingest
		).toBe(true);
	});
});
