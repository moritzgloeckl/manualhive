import { en } from './en';

/** The active strings (English only for now). */
export const t = en;

/** The locale of the active strings (dates, relative times). */
export const locale = 'en';

/**
 * Fills `{name}` placeholders in `template` from `vars`. Unknown placeholders
 * are left as they are.
 */
export function fmt(template: string, vars: Record<string, string | number>): string {
	return template.replace(/\{(\w+)\}/g, (whole, key: string) =>
		key in vars ? String(vars[key]) : whole
	);
}

/** Picks the singular or plural template for `count`. */
export function plural(count: number, one: string, many: string): string {
	return fmt(count === 1 ? one : many, { count });
}
