import { describe, expect, it } from 'vitest';
import { claudeCodeSnippet, connectorSnippet, homeAssistantSnippet, shellQuote } from './mcp';

describe('MCP snippets', () => {
	it('quotes for the shell only when needed', () => {
		expect(shellQuote('http://hive.local:8080/mcp')).toBe('http://hive.local:8080/mcp');
		expect(shellQuote('Authorization: Bearer x')).toBe(`'Authorization: Bearer x'`);
		expect(shellQuote(`it's`)).toBe(`'it'\\''s'`);
	});

	it('builds the Claude Code command with a Bearer header', () => {
		expect(claudeCodeSnippet('https://hive.example/mcp', 'mht_abc')).toBe(
			`claude mcp add --transport http manualhive https://hive.example/mcp --header 'Authorization: Bearer mht_abc'`
		);
	});

	it('lists the address and the key for connectors and Home Assistant', () => {
		expect(connectorSnippet('https://h/mcp', 'mht_1')).toContain('API key (Bearer token): mht_1');
		expect(homeAssistantSnippet('http://h/mcp', null)).toContain('home-network mode');
		expect(homeAssistantSnippet('http://h/mcp', 'mht_2')).toContain('Access token: mht_2');
	});
});
