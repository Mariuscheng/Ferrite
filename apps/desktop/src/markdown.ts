import DOMPurify from 'dompurify';
import { Marked } from 'marked';

function encodeBase64Utf8(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const b of bytes) {
    binary += String.fromCharCode(b);
  }
  return btoa(binary);
}

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/**
 * Render Markdown to sanitized HTML.
 *
 * When `streaming` is true, ` ```mermaid ` blocks stay as clean code previews
 * (preventing flicker and partial-syntax errors); once streaming ends, they emit
 * `.mermaid-block[data-status="pending"]` placeholders hydrated by `renderMermaidBlocks()`.
 */
export function renderMarkdownHtml(markdown: string, streaming: boolean): string {
  const parser = new Marked({
    gfm: true,
    breaks: true,
    renderer: {
      code({ text, lang }: { text: string; lang?: string }) {
        const normalizedLang = (lang ?? '').trim().toLowerCase();
        if (normalizedLang === 'mermaid') {
          if (streaming) {
            return `
              <div class="mermaid-streaming-placeholder">
                <div class="mermaid-toolbar">
                  <span class="mermaid-badge">Mermaid 圖表（串流完成後自動渲染…）</span>
                </div>
                <pre class="mermaid-fallback-code"><code>${escapeHtml(text)}</code></pre>
              </div>
            `;
          }
          const b64 = encodeBase64Utf8(text);
          return `
            <div class="mermaid-block" data-status="pending" data-code-b64="${b64}">
              <div class="mermaid-toolbar">
                <span class="mermaid-badge">Mermaid 渲染中…</span>
              </div>
              <div class="mermaid-stage"></div>
            </div>
          `;
        }
        const label = normalizedLang ? `<div class="code-lang">${escapeHtml(normalizedLang)}</div>` : '';
        return `<div class="code-block">${label}<pre><code>${escapeHtml(text)}</code></pre></div>`;
      },
    },
  });

  const rawHtml = parser.parse(markdown) as string;
  return DOMPurify.sanitize(rawHtml, {
    ADD_ATTR: ['data-status', 'data-code-b64'],
  });
}
