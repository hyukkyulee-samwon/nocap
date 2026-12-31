import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import MarkdownContent, {
  renderMarkdownLink,
  safeMarkdownUrlTransform,
  splitBlocks,
  type NocapCustomLinkDetail,
} from './components/MarkdownContent';

interface BunMatchers {
  toBe(expected: unknown): void;
  toEqual(expected: unknown): void;
  toContain(expected: string): void;
  not: BunMatchers;
}
interface BunTestApi {
  describe(name: string, fn: () => void): void;
  test(name: string, fn: () => void): void;
  expect(actual: unknown): BunMatchers;
}
// Dynamic specifier keeps `tsc -b` clean without requiring `@types/bun`.
const bunTestModuleId: string = 'bun:test';
const { describe, expect, test } = (await import(/* @vite-ignore */ bunTestModuleId)) as BunTestApi;

describe('MarkdownContent Antigravity readability & soft line breaks', () => {
  test('preserves single soft newlines as <br/> in Korean prose and key-value summaries without trailing <br/>', () => {
    const md = [
      '줄바꿈 가독성 점검 결과입니다.',
      '항목 1: `nocap cook` 정상 작동',
      '`Antigravity` 스타일 인라인 코드 적용',
      '마지막 줄입니다.',
      '',
      '두 번째 문단 첫 줄',
      '두 번째 문단 둘째 줄',
    ].join('\n');

    const html = renderToStaticMarkup(<MarkdownContent text={md} ko />);

    expect(html).toContain('줄바꿈 가독성 점검 결과입니다.<br/>');
    expect(html).toContain('정상 작동<br/>');
    expect(html).toContain('스타일 인라인 코드 적용<br/>');
    expect(html).toContain('마지막 줄입니다.</p>');
    expect(html).toContain('두 번째 문단 첫 줄<br/>');
    expect(html).toContain('두 번째 문단 둘째 줄</p>');
    // Never add bogus trailing <br/> at paragraph boundaries
    expect(html).not.toContain('마지막 줄입니다.<br/>');
    expect(html).not.toContain('두 번째 문단 둘째 줄<br/>');
  });

  test('preserves fenced code block newlines (backticks & tildes) without injecting <br/> tags', () => {
    const md = [
      '```rust',
      'fn main() {',
      '    println!("첫 줄");',
      '    println!("둘째 줄");',
      '}',
      '```',
      '',
      '~~~bash',
      'nocap cook',
      'nocap cook --bar',
      '~~~',
    ].join('\n');

    const html = renderToStaticMarkup(<MarkdownContent text={md} ko />);

    expect(html).toContain('<span>rust</span>');
    expect(html).toContain('<span>bash</span>');
    expect(html).toContain('<span>복사</span>');
    expect(html).toContain('my-3.5 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)]');
    expect(html).toContain('px-3.5 py-1.5 font-mono-num text-[11px]');
    expect(html).toContain('overflow-x-auto px-3.5 py-3 font-mono-num text-[length:max(12px,0.86em)] leading-[1.65]');
    expect(html).toContain('<code>fn main() {\n    println!(&quot;첫 줄&quot;);\n    println!(&quot;둘째 줄&quot;);\n}</code>');
    expect(html).toContain('<code>nocap cook\nnocap cook --bar</code>');
    expect(html).not.toContain('<br/>');
  });

  test('renders borderless Antigravity-style inline code pills and intact lists & blockquotes', () => {
    const md = [
      '명령어 `cargo test --bin nocap` 실행 결과:',
      '',
      '- 첫 번째 리스트 항목',
      '- 두 번째 리스트 항목',
      '  이어지는 세부 설명',
      '',
      '> 인용문 첫 줄',
      '> 인용문 둘째 줄',
    ].join('\n');

    const html = renderToStaticMarkup(<MarkdownContent text={md} ko />);

    expect(html).toContain(
      'class="md-inline-code rounded-[5px] bg-[color-mix(in_srgb,var(--ink)_6.5%,transparent)] px-[0.42em] py-[0.14em] font-mono-num text-[length:max(11.5px,0.875em)] text-[var(--ink)]">cargo test --bin nocap</code>',
    );
    expect(html).not.toContain('rounded border border-[var(--border)]');
    // Tight list items have no bogus trailing <br/>, while multi-line item soft-breaks cleanly
    expect(html).toContain('<li>첫 번째 리스트 항목</li>');
    expect(html).toContain('<li>두 번째 리스트 항목<br/>');
    expect(html).toContain('이어지는 세부 설명</li>');
    expect(html).toContain('<blockquote>\n<p>인용문 첫 줄<br/>\n인용문 둘째 줄</p>\n</blockquote>');
  });

  test('renders GFM tables with my-3.5 wrapper and zero bogus <br/> tags', () => {
    const md = [
      '| 서비스 | 잔여 쿼터 | 상태 |',
      '| --- | --- | --- |',
      '| Codex | `56%` | 정상 |',
      '| Antigravity | `95%` | [열기](https://example.com) |',
    ].join('\n');

    const html = renderToStaticMarkup(<MarkdownContent text={md} ko />);

    expect(html).toContain('<div class="my-3.5 overflow-x-auto rounded-lg border border-[var(--border)]">');
    expect(html).toContain('<th>서비스</th>');
    expect(html).toContain('<td>Codex</td>');
    expect(html).toContain('>56%</code>');
    expect(html).not.toContain('<br/>');
  });

  test('styles standard, conversation, and file links with info tone while preserving sidecar pill and nocap:custom-link events', () => {
    const swarmUrl = 'sidecar://swarm/swarm_board/?auto_open=false';
    const convId = '00000000-0000-4000-8000-000000000006';
    const convUrl = `conversation://${convId}`;
    const fileUrl = 'file:///Users/example/src/main.rs#L42';
    const httpsUrl = 'https://example.com/guide';

    const md = [
      `[Swarm 열기](${swarmUrl})`,
      `[이전 대화](${convUrl})`,
      `[main.rs](${fileUrl})`,
      `[공식 가이드](${httpsUrl})`,
      '[차단 링크](javascript:alert(1))',
    ].join('\n');

    expect(safeMarkdownUrlTransform(swarmUrl)).toBe(swarmUrl);
    expect(safeMarkdownUrlTransform(convUrl)).toBe(convUrl);
    expect(safeMarkdownUrlTransform(fileUrl)).toBe(fileUrl);

    const html = renderToStaticMarkup(<MarkdownContent text={md} ko />);
    // Consecutive links separated by single \n get clean <br/> between them, never inside <a>
    expect(html).toContain(`href="${swarmUrl}"`);
    expect(html).toContain('inline-flex cursor-pointer items-center gap-1 rounded-md border border-[var(--border)]');
    expect(html).toContain('underline decoration-current/35 underline-offset-[3px] text-[var(--tone-info-ink)]');
    expect(html).toContain(`href="${convUrl}"`);
    expect(html).toContain(`href="${fileUrl}"`);
    expect(html).toContain(`title="${fileUrl}"`);
    expect(html).toContain(`href="${httpsUrl}"`);
    expect(html).toContain('<span class="text-[var(--ink-secondary)]">차단 링크</span>');

    // Multiline link label never breaks inline link/pill with <br/>
    const wrappedLinkHtml = renderToStaticMarkup(<MarkdownContent text={`[Swarm\n열기](${swarmUrl})`} ko />);
    expect(wrappedLinkHtml).not.toContain('<br/>');

    // Verify nocap:custom-link CustomEvent dispatch
    const host = new EventTarget();
    const prevWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    Object.defineProperty(globalThis, 'window', { configurable: true, value: host });
    const events: NocapCustomLinkDetail[] = [];
    const onCustomLink = (ev: Event) => events.push((ev as CustomEvent<NocapCustomLinkDetail>).detail);
    host.addEventListener('nocap:custom-link', onCustomLink);
    try {
      for (const href of [swarmUrl, convUrl, fileUrl]) {
        const el = renderMarkdownLink({ href, children: 'Open' }) as React.ReactElement<{
          onClick?: (e: { preventDefault(): void; stopPropagation(): void }) => void;
        }>;
        let prevented = false;
        let stopped = false;
        el.props.onClick?.({
          preventDefault() { prevented = true; },
          stopPropagation() { stopped = true; },
        });
        expect(prevented).toBe(true);
        expect(stopped).toBe(true);
      }
    } finally {
      host.removeEventListener('nocap:custom-link', onCustomLink);
      if (prevWindow) Object.defineProperty(globalThis, 'window', prevWindow);
      else Reflect.deleteProperty(globalThis, 'window');
    }

    expect(events).toEqual([
      { kind: 'swarm', href: swarmUrl },
      { kind: 'conversation', id: convId, href: convUrl },
      { kind: 'file', href: fileUrl },
    ]);
  });

  test('splits >1000 char streaming blocks cleanly across chunk seams, normalizes CRLF, and never splits inside fences or lists', () => {
    const firstSection = '한국어 첫 번째 섹션입니다. 가독성과 줄바꿈을 확인합니다.\n둘째 줄도 자연스럽게 이어집니다. '.repeat(22);
    const fencedSection = [
      '```ts',
      ...Array.from({ length: 35 }, (_, i) => `const line_${i} = "코드 블록 내부 줄 ${i}";`),
      '',
      '한국어처럼_보이지만_코드펜스_내부인_줄();',
      '```',
    ].join('\n');
    const tailSection = '## 요약 섹션\n\n마무리 첫 줄입니다.\n마무리 둘째 줄입니다.';

    const fullLf = `${firstSection}\n\n${fencedSection}\n\n${tailSection}`;
    const fullCrlf = fullLf.replace(/\n/g, '\r\n');

    const lfChunks = splitBlocks(fullLf);
    const crlfChunks = splitBlocks(fullCrlf);

    expect(lfChunks.length > 1).toBe(true);
    expect(crlfChunks).toEqual(lfChunks);

    // Streaming stability: appending more text to the tail keeps finished prefix chunks identical
    const streamedChunks = splitBlocks(`${fullCrlf}\r\n추가 스트리밍 토큰`);
    expect(streamedChunks[0]).toBe(lfChunks[0]);

    // Rendered DOM across chunk seams matches unsplit single-pass rendering (preserving top-level sibling margins)
    const splitHtml = renderToStaticMarkup(<MarkdownContent text={fullCrlf} ko />);
    expect(splitHtml).toContain('<h2>요약 섹션</h2>');
    expect(splitHtml).toContain('마무리 첫 줄입니다.<br/>\n마무리 둘째 줄입니다.');
    expect(splitHtml).toContain('한국어처럼_보이지만_코드펜스_내부인_줄();');
    // Direct top-level block siblings inside a single .md-prose wrapper (no nested wrapper divs collapsing margins)
    expect(splitHtml.startsWith('<div class="md-prose"><p>')).toBe(true);
    expect(splitHtml.endsWith('마무리 둘째 줄입니다.</p></div>')).toBe(true);

    // Long bullet list > 1000 chars never splits mid-list
    const longList = Array.from({ length: 40 }, (_, i) => `- 리스트 항목 ${i}: 충분한 길이의 한국어 설명 텍스트입니다.`).join('\n');
    expect(longList.length > 1000).toBe(true);
    expect(splitBlocks(longList).length).toBe(1);
    const listHtml = renderToStaticMarkup(<MarkdownContent text={longList} ko />);
    expect(listHtml.split('<ul>').length - 1).toBe(1);
  });
});
