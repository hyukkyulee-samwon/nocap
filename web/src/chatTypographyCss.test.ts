interface BunExpect {
  toBe(expected: unknown): void;
  toEqual(expected: unknown): void;
  toContain(expected: string): void;
  toBeGreaterThanOrEqual(expected: number): void;
  not: BunExpect;
}

interface BunTestApi {
  test(name: string, fn: () => void): void;
  expect(actual: unknown): BunExpect;
}

const bunTestModuleId: string = 'bun:test';
const { test, expect } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

const fsModuleId: string = 'node:fs';
const { readFileSync } = (await import(/* @vite-ignore */ fsModuleId)) as {
  readFileSync(path: URL, encoding: 'utf8'): string;
};

const css = readFileSync(new URL('./index.css', import.meta.url), 'utf8');

function extractRuleBody(source: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`(?:^|\\n)${escaped}\\s*\\{([^}]*)\\}`, 'm');
  const match = re.exec(source);
  if (!match) {
    throw new Error(`Missing CSS rule for selector: ${selector}`);
  }
  return match[1];
}

function parseVars(body: string): Record<string, string> {
  const vars: Record<string, string> = {};
  for (const match of body.matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)) {
    vars[match[1]] = match[2].trim();
  }
  return vars;
}

function srgbToLinear(channel: number): number {
  const c = channel / 255;
  return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

function relativeLuminance(hex: string): number {
  const clean = hex.replace(/^#/, '');
  if (clean.length !== 6) {
    throw new Error(`Expected 6-digit hex color, got ${hex}`);
  }
  const r = Number.parseInt(clean.slice(0, 2), 16);
  const g = Number.parseInt(clean.slice(2, 4), 16);
  const b = Number.parseInt(clean.slice(4, 6), 16);
  return 0.2126 * srgbToLinear(r) + 0.7152 * srgbToLinear(g) + 0.0722 * srgbToLinear(b);
}

function contrastRatio(fgHex: string, bgHex: string): number {
  const l1 = relativeLuminance(fgHex);
  const l2 = relativeLuminance(bgHex);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

test('light and dark [data-provider-skin] surfaces deliver crisp WCAG AA+ contrast while preserving dashboard root tokens', () => {
  const rootVars = parseVars(extractRuleBody(css, ':root'));
  const darkRootVars = parseVars(extractRuleBody(css, '.dark'));
  const lightChatVars = parseVars(extractRuleBody(css, '[data-provider-skin]'));
  const darkChatVars = parseVars(extractRuleBody(css, '.dark [data-provider-skin]'));

  // Non-chat dashboard root tokens remain untouched
  expect(rootVars['--bg']).toBe('#e7e6df');
  expect(rootVars['--surface']).toBe('#f3f2ec');
  expect(darkRootVars['--bg']).toBe('#121211');
  expect(darkRootVars['--surface']).toBe('#1a1a18');

  // Crisp Antigravity-grade light reading surfaces
  expect(lightChatVars['--chat-canvas']).toBe('#fbfbf9');
  expect(lightChatVars['--chat-header-bg']).toBe('rgba(251, 251, 249, 0.92)');
  expect(lightChatVars['--chat-raised']).toBe('#ffffff');
  expect(lightChatVars['--chat-composer-bg']).toBe('#ffffff');
  expect(lightChatVars['--chat-user-bg']).toBe('#f1f0eb');
  expect(lightChatVars['--chat-user-border']).toBe('#dfded7');
  expect(lightChatVars['--chat-card-bg']).toBe('#f6f5f1');
  expect(lightChatVars['--chat-card-border']).toBe('#e3e2db');
  expect(lightChatVars['--chat-code-bg']).toBe('#f3f2ed');
  expect(lightChatVars['--chat-code-head']).toBe('#eae9e2');
  expect(lightChatVars['--chat-pill-bg']).toBe('#f1f0eb');

  // Balanced dark reading surfaces
  expect(darkChatVars['--chat-canvas']).toBe('#141413');
  expect(darkChatVars['--chat-header-bg']).toBe('rgba(20, 20, 19, 0.92)');
  expect(darkChatVars['--chat-raised']).toBe('#1b1b19');
  expect(darkChatVars['--chat-user-bg']).toBe('#232320');
  expect(darkChatVars['--chat-user-border']).toBe('#34342f');
  expect(darkChatVars['--chat-card-bg']).toBe('#1b1b19');
  expect(darkChatVars['--chat-card-border']).toBe('#2c2c28');
  expect(darkChatVars['--chat-code-bg']).toBe('#10100f');
  expect(darkChatVars['--chat-code-head']).toBe('#191917');

  // Verify WCAG AA+ contrast across light & dark surfaces
  for (const bg of ['#fbfbf9', '#ffffff', '#f1f0eb', '#f6f5f1', '#f3f2ed']) {
    expect(contrastRatio(rootVars['--ink'], bg)).toBeGreaterThanOrEqual(15);
    expect(contrastRatio(rootVars['--ink-secondary'], bg)).toBeGreaterThanOrEqual(7);
    expect(contrastRatio(rootVars['--ink-muted'], bg)).toBeGreaterThanOrEqual(4.5);
  }
  for (const bg of ['#141413', '#1b1b19', '#232320', '#10100f', '#191917']) {
    expect(contrastRatio(darkRootVars['--ink'], bg)).toBeGreaterThanOrEqual(13);
    expect(contrastRatio(darkRootVars['--ink-secondary'], bg)).toBeGreaterThanOrEqual(7);
    expect(contrastRatio(darkRootVars['--ink-muted'], bg)).toBeGreaterThanOrEqual(4.5);
  }
});

test('premier Korean Hangul + Latin font stack and smoothing are configured on [data-provider-skin]', () => {
  const skinBody = extractRuleBody(css, '[data-provider-skin]');
  const vars = parseVars(skinBody);

  for (const token of ['--chat-font', '--chat-prose-font'] as const) {
    expect(vars[token]).toContain('"SF Pro Text"');
    expect(vars[token]).toContain('"Pretendard Variable"');
    expect(vars[token]).toContain('"Pretendard"');
    expect(vars[token]).toContain('"Inter"');
    expect(vars[token]).toContain('"Apple SD Gothic Neo"');
    expect(vars[token]).toContain('"Noto Sans KR"');
  }
  expect(skinBody).toContain('font-kerning: normal');
  expect(skinBody).toContain('-webkit-font-smoothing: antialiased');
});

test('Korean keep-all line breaking, prose rhythm, and soft borderless inline code pills are enforced', () => {
  const mdProse = extractRuleBody(css, '.md-prose');
  expect(mdProse).toContain('word-break: keep-all');
  expect(mdProse).toContain('overflow-wrap: anywhere');
  expect(mdProse).toContain('line-break: strict');
  expect(mdProse).not.toContain('word-break: break-word');

  const userBubble = extractRuleBody(css, '.chat-user-bubble');
  expect(userBubble).toContain('word-break: keep-all');
  expect(userBubble).toContain('overflow-wrap: anywhere');

  const chatProse = extractRuleBody(css, '.chat-prose .md-prose');
  expect(chatProse).toContain('font-family: var(--chat-prose-font)');
  expect(chatProse).toContain('line-height: 1.76');
  expect(chatProse).toContain('letter-spacing: -0.006em');

  // Prose vertical hierarchy
  expect(extractRuleBody(css, '.md-prose p')).toContain('margin: 0.75em 0');
  const headings = extractRuleBody(css, '.md-prose :is(h1, h2, h3, h4, h5, h6)');
  expect(headings).toContain('margin: 1.45em 0 0.5em');
  expect(headings).toContain('font-weight: 650');
  expect(headings).toContain('line-height: 1.38');
  expect(extractRuleBody(css, '.md-prose h1')).toContain('font-size: 1.32em');
  expect(extractRuleBody(css, '.md-prose h2')).toContain('font-size: 1.18em');
  expect(extractRuleBody(css, '.md-prose h3')).toContain('font-size: 1.07em');
  expect(extractRuleBody(css, '.md-prose h4')).toContain('font-size: 1em');

  const lists = extractRuleBody(css, '.md-prose :is(ul, ol)');
  expect(lists).toContain('margin: 0.65em 0');
  expect(lists).toContain('padding-left: 1.45em');
  expect(extractRuleBody(css, '.md-prose li')).toContain('margin: 0.32em 0');
  expect(extractRuleBody(css, '.md-prose li')).toContain('line-height: 1.74');
  expect(extractRuleBody(css, '.md-prose li > p')).toContain('margin: 0.25em 0');
  expect(extractRuleBody(css, '.md-prose li > :is(ul, ol)')).toContain('margin: 0.28em 0 0.35em');
  expect(extractRuleBody(css, '.md-prose li::marker')).toContain('color: var(--ink-muted)');

  const blockquote = extractRuleBody(css, '.md-prose blockquote');
  expect(blockquote).toContain('margin: 0.8em 0');
  expect(blockquote).toContain('padding: 0.35em 0.85em');
  expect(blockquote).toContain('border-left: 3px solid var(--border-strong)');
  expect(blockquote).toContain('background-color: color-mix(in srgb, var(--ink) 2.5%, transparent)');
  expect(blockquote).toContain('border-radius: 0 6px 6px 0');

  // Soft borderless inline code pills
  const inlineCode = extractRuleBody(css, '.md-inline-code,\n.md-prose :not(pre) > code');
  expect(inlineCode).toContain('border: 0');
  expect(inlineCode).toContain('border-radius: 5px');
  expect(inlineCode).toContain('padding: 0.14em 0.42em');
  expect(inlineCode).toContain('font-size: 0.875em');
  expect(inlineCode).toContain('"JetBrains Mono"');
  expect(inlineCode).toContain('background-color: color-mix(in srgb, var(--ink) 6.5%, transparent)');
  expect(inlineCode).toContain('word-break: break-word');

  const darkInlineCode = extractRuleBody(css, '.dark .md-inline-code,\n.dark .md-prose :not(pre) > code');
  expect(darkInlineCode).toContain('background-color: color-mix(in srgb, var(--ink) 11%, transparent)');
});
