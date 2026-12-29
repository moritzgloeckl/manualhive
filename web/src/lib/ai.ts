// Helpers for Manage › AI: pure functions, unit-tested.

import type {
	AiHardware,
	AiProbeResult,
	AiProvider,
	AiProviderKind,
	AiRecommendation,
	AiRole,
	AiRoleModel,
	AiSettings,
	AiTestResult,
	AiTier
} from './api/types';
import { fmt, plural, t } from './i18n';

export const KINDS: AiProviderKind[] = ['ollama', 'openai', 'anthropic'];

/** The address a new provider of `kind` starts with. */
export function defaultAddress(kind: AiProviderKind, defaults: AiSettings['defaults']): string {
	switch (kind) {
		case 'anthropic':
			return defaults.anthropic_url;
		case 'ollama':
			return defaults.ollama_url;
		default:
			return '';
	}
}

/** Whether `address` is one of the defaults (so a kind change may replace it). */
export function isDefaultAddress(address: string, defaults: AiSettings['defaults']): boolean {
	const a = address.trim();
	return a === '' || a === defaults.anthropic_url || a === defaults.ollama_url;
}

/** A whole number ≥ 0 from a form field, or null when it is not one. */
export function count(raw: string): number | null {
	const s = raw.trim();
	if (!/^\d{1,13}$/.test(s)) return null;
	return Number(s);
}

/** The lines a connection test shows, first the verdict. */
export function testLines(r: AiTestResult): { ok: boolean; lines: string[] } {
	const lines: string[] = [r.ok ? t.ai.testOk : t.ai.testFailed];
	if (r.models_error) lines.push(fmt(t.ai.testNoModels, { error: r.models_error }));
	else lines.push(plural(r.models.length, t.ai.testModelsOne, t.ai.testModels));
	for (const tried of [r.chat, r.embed]) {
		if (!tried) continue;
		if (!tried.ok) {
			lines.push(fmt(t.ai.testError, { model: tried.model, error: tried.error ?? '' }));
		} else if (tried.dimensions != null) {
			lines.push(
				fmt(t.ai.testEmbed, {
					model: tried.model,
					dimensions: tried.dimensions,
					ms: tried.duration_ms
				})
			);
		} else {
			lines.push(
				fmt(t.ai.testReply, {
					model: tried.model,
					reply: tried.reply ?? '',
					ms: tried.duration_ms,
					tokens: tried.tokens_in + tried.tokens_out
				})
			);
		}
	}
	return { ok: r.ok, lines };
}

// ------------------------------------------------ setup wizard

export const TIERS: AiTier[] = ['pi', 'mini_pc', 'gpu'];

/** Memory in GB with one decimal (from MiB). */
export function gigabytes(mib: number): string {
	return (Math.round((mib / 1024) * 10) / 10).toFixed(1);
}

/** The lines describing the detected machine. */
export function hardwareLines(hw: AiHardware): string[] {
	const w = t.ai.wizard;
	const h = hw.hardware;
	const lines: string[] = [];
	if (h.board) lines.push(h.board);
	lines.push(
		fmt(w.cpuLine, {
			cpu: h.cpu ?? w.unknownCpu,
			cores: h.cores > 0 ? plural(h.cores, w.coresOne, w.cores) : '?',
			arch: h.arch
		})
	);
	lines.push(
		h.ram_mib <= 0
			? w.unknownMemory
			: h.memory_limit_mib != null && h.memory_limit_mib === h.ram_mib
				? fmt(w.memoryLimit, { gb: gigabytes(h.ram_mib) })
				: fmt(w.memory, { gb: gigabytes(h.ram_mib) })
	);
	const gpus = h.gpus.filter((g) => g.vendor !== 'other');
	if (gpus.length === 0 || !gpus.some((g) => g.usable)) lines.push(w.noGpu);
	for (const g of gpus) {
		const name = g.name ?? g.vendor.toUpperCase();
		const vram = g.vram_mib ? ` · ${fmt(w.memory, { gb: gigabytes(g.vram_mib) })}` : '';
		lines.push(`${fmt(w.gpu, { name })}${vram} (${g.usable ? w.gpuUsable : w.gpuNotUsable})`);
	}
	return lines;
}

/** The recommendation for `tier` (the server sends one per tier). */
export function recommendationFor(
	hw: AiHardware | null,
	tier: AiTier
): AiRecommendation | undefined {
	return hw?.recommendations.find((r) => r.tier === tier);
}

/** Display size of a parameter count in billions (one decimal at most). */
export function billions(b: number): string {
	return String(Math.round(b * 10) / 10);
}

/** What a probe found: the verdict and the lines to show. */
export function probeLines(r: AiProbeResult): {
	verdict: 'ok' | 'warn' | 'unknown';
	lines: string[];
} {
	const w = t.ai.wizard;
	const lines: string[] = [];
	if (r.model && r.params_b != null) {
		lines.push(fmt(w.sizeKnown, { model: r.model, b: billions(r.params_b) }));
	}
	if (r.speed) {
		lines.push(
			r.speed.generation_tps != null
				? fmt(w.speedLine, {
						prompt: r.speed.prompt_tps,
						gen: r.speed.generation_tps,
						first: r.speed.first_token_ms
					})
				: fmt(w.speedNoGen, { prompt: r.speed.prompt_tps, first: r.speed.first_token_ms })
		);
		if (r.speed.cut) lines.push(w.cut[r.speed.cut]);
	} else if (r.error) {
		lines.push(fmt(w.measureFailed, { error: r.error }));
	}
	const th = r.thresholds;
	for (const warning of r.warnings) {
		if (warning === 'not_measured' && r.error) continue;
		lines.push(
			fmt(w.warnings[warning], {
				params: th.min_answer_params_b,
				tokens: th.ask_prompt_tokens,
				secs: th.max_ask_first_token_secs,
				tps: th.min_generation_tps
			})
		);
	}
	lines.push(
		r.answers === 'generate'
			? w.answersGenerate
			: r.answers === 'pages_only'
				? w.answersPagesOnly
				: w.answersUnknown
	);
	const verdict =
		r.answers === 'unknown'
			? 'unknown'
			: r.answers === 'pages_only' || r.warnings.includes('small_model')
				? 'warn'
				: 'ok';
	return { verdict, lines };
}

/**
 * Whether "Ask" should show pages only: the probe's verdict when there is
 * one, else the tier's suggestion (also when there is no text model).
 */
export function pagesOnly(
	rec: AiRecommendation | undefined,
	probe: AiProbeResult | null,
	hasChatModel: boolean
): boolean {
	if (!hasChatModel) return true;
	if (probe && probe.answers !== 'unknown') return probe.answers === 'pages_only';
	return rec?.ask_pages_only ?? false;
}

export const ROLES: AiRole[] = ['chat', 'vision', 'embedding'];

/** Features that need a text model. */
export const CHAT_FEATURES = ['ask', 'smart_import', 'extraction', 'cheat_sheets'];

/** A role currently set on a provider other than the one the wizard uses. */
export interface OtherRole {
	role: AiRole;
	model: string;
	provider: AiProvider | undefined;
}

/** The roles set on another provider than `providerId` (shown with keep or clear). */
export function otherRoles(settings: AiSettings, providerId: number | undefined): OtherRole[] {
	const out: OtherRole[] = [];
	for (const role of ROLES) {
		const r = settings.roles[role];
		if (!r || r.provider_id === providerId) continue;
		out.push({
			role,
			model: r.model,
			provider: settings.providers.find((p) => p.id === r.provider_id)
		});
	}
	return out;
}

/**
 * The roles the wizard saves: a kept role (on another provider) is left
 * as it is; a role with a model is set to the chosen provider; every other
 * role (empty or hidden) is cleared, so no earlier choice stays active.
 */
export function rolesToSave(
	providerId: number,
	models: Record<AiRole, string>,
	hidden: Record<AiRole, boolean>,
	keep: Record<AiRole, boolean>
): Partial<Record<AiRole, AiRoleModel | null>> {
	const roles: Partial<Record<AiRole, AiRoleModel | null>> = {};
	for (const role of ROLES) {
		if (keep[role]) continue;
		const m = models[role].trim();
		roles[role] = m && !hidden[role] ? { provider_id: providerId, model: m } : null;
	}
	return roles;
}

/**
 * The features the wizard suggests: the tier's, minus those without the
 * model they need (`has`: which roles will have a model after saving).
 */
export function suggestedFeatures(
	rec: AiRecommendation | undefined,
	keys: string[],
	has: Record<AiRole, boolean>
): Record<string, boolean> {
	const f: Record<string, boolean> = {};
	for (const k of keys) {
		let on = rec?.features[k] ?? false;
		if (k === 'embeddings' && !has.embedding) on = false;
		if (CHAT_FEATURES.includes(k) && !has.chat) on = false;
		if (k === 'ingest' && !has.chat && !has.vision) on = false;
		f[k] = on;
	}
	return f;
}
