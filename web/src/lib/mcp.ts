// Configuration snippets for MCP clients (Manage › AI assistants).

/** Quotes `s` for a POSIX shell (single quotes; a quote inside is closed and escaped). */
export function shellQuote(s: string): string {
	if (/^[A-Za-z0-9_./:=@%+-]+$/.test(s)) return s;
	return `'${s.replace(/'/g, `'\\''`)}'`;
}

/** `claude mcp add` for Claude Code, with the token as a Bearer header. */
export function claudeCodeSnippet(endpoint: string, token: string): string {
	return [
		'claude mcp add --transport http manualhive',
		shellQuote(endpoint),
		'--header',
		shellQuote(`Authorization: Bearer ${token}`)
	].join(' ');
}

/** What a custom connector (Claude Desktop, claude.ai) asks for. */
export function connectorSnippet(endpoint: string, token: string): string {
	return `URL: ${endpoint}\nAPI key (Bearer token): ${token}`;
}

/** What Home Assistant's Model Context Protocol integration asks for. */
export function homeAssistantSnippet(endpoint: string, token: string | null): string {
	return token
		? `Server URL: ${endpoint}\nAccess token: ${token}`
		: `Server URL: ${endpoint}\n(no token: home-network mode)`;
}
