import mermaid from 'mermaid';

export interface MermaidRenderCallbacks {
  onExportPng: (svg: string, suggestedName: string) => Promise<void>;
  onAskAiFix: (code: string, errorMessage: string) => void;
  onNotify: (message: string) => void;
}

let renderCounter = 0;

/**
 * Initialize offline bundled mermaid.js with strict XSS protection (`securityLevel: 'strict'`).
 */
export function initMermaid(theme: 'dark' | 'light'): void {
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    theme: theme === 'dark' ? 'dark' : 'default',
    fontFamily: 'system-ui, "Microsoft JhengHei", "PingFang TC", sans-serif',
    flowchart: { useMaxWidth: false, htmlLabels: true },
    sequence: { useMaxWidth: false },
  });
}

function decodeBase64Utf8(b64: string): string {
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}

/**
 * Render all pending `.mermaid-block` placeholders inside `container`.
 * Call ONLY after LLM streaming completes to guarantee zero flicker and zero half-syntax errors.
 */
export async function renderMermaidBlocks(
  container: HTMLElement,
  callbacks: MermaidRenderCallbacks,
): Promise<void> {
  const blocks = container.querySelectorAll<HTMLElement>('.mermaid-block[data-status="pending"]');

  for (const block of blocks) {
    block.dataset.status = 'rendering';
    const encoded = block.dataset.codeB64 ?? '';
    const code = encoded ? decodeBase64Utf8(encoded) : '';
    const stage = block.querySelector<HTMLElement>('.mermaid-stage');
    const toolbar = block.querySelector<HTMLElement>('.mermaid-toolbar');
    if (!stage || !toolbar) continue;

    try {
      await mermaid.parse(code);
      const id = `ferrite-mermaid-${++renderCounter}`;
      const { svg } = await mermaid.render(id, code);
      block.dataset.status = 'rendered';
      stage.innerHTML = '';

      const canvas = document.createElement('div');
      canvas.className = 'mermaid-canvas';
      canvas.innerHTML = svg;
      stage.appendChild(canvas);

      // Interactive Pan & Zoom state
      let scale = 1;
      let tx = 0;
      let ty = 0;
      let dragging = false;
      let startX = 0;
      let startY = 0;

      const applyTransform = () => {
        canvas.style.transform = `translate(${tx}px, ${ty}px) scale(${scale})`;
      };

      stage.addEventListener('wheel', (e: WheelEvent) => {
        if (!e.ctrlKey && Math.abs(e.deltaY) < 4) return;
        e.preventDefault();
        const factor = e.deltaY < 0 ? 1.12 : 0.89;
        scale = Math.min(4, Math.max(0.35, scale * factor));
        applyTransform();
      });

      stage.addEventListener('mousedown', (e: MouseEvent) => {
        dragging = true;
        startX = e.clientX - tx;
        startY = e.clientY - ty;
        stage.classList.add('dragging');
      });

      window.addEventListener('mousemove', (e: MouseEvent) => {
        if (!dragging) return;
        tx = e.clientX - startX;
        ty = e.clientY - startY;
        applyTransform();
      });

      window.addEventListener('mouseup', () => {
        if (!dragging) return;
        dragging = false;
        stage.classList.remove('dragging');
      });

      // Wire toolbar actions
      toolbar.innerHTML = `
        <span class="mermaid-badge">Mermaid 圖表</span>
        <div class="mermaid-actions">
          <button type="button" class="btn-mini" data-act="zoom-in" title="放大">+</button>
          <button type="button" class="btn-mini" data-act="zoom-out" title="縮小">−</button>
          <button type="button" class="btn-mini" data-act="reset" title="重設視圖">重設</button>
          <button type="button" class="btn-mini" data-act="copy" title="複製語法">複製語法</button>
          <button type="button" class="btn-mini" data-act="svg" title="下載 SVG">匯出 SVG</button>
          <button type="button" class="btn-mini btn-accent" data-act="png" title="透過 Rust resvg 匯出 2x 高解析 PNG 至工作區">匯出 PNG</button>
        </div>
      `;

      toolbar.addEventListener('click', async (ev: Event) => {
        const target = (ev.target as HTMLElement).closest<HTMLButtonElement>('button[data-act]');
        if (!target) return;
        const act = target.dataset.act;
        if (act === 'zoom-in') {
          scale = Math.min(4, scale * 1.2);
          applyTransform();
        } else if (act === 'zoom-out') {
          scale = Math.max(0.35, scale / 1.2);
          applyTransform();
        } else if (act === 'reset') {
          scale = 1;
          tx = 0;
          ty = 0;
          applyTransform();
        } else if (act === 'copy') {
          await navigator.clipboard.writeText(code);
          callbacks.onNotify('已複製 Mermaid 語法');
        } else if (act === 'svg') {
          const blob = new Blob([svg], { type: 'image/svg+xml;charset=utf-8' });
          const url = URL.createObjectURL(blob);
          const a = document.createElement('a');
          a.href = url;
          a.download = `ferrite-diagram-${renderCounter}.svg`;
          a.click();
          URL.revokeObjectURL(url);
          callbacks.onNotify('已匯出 SVG 圖檔');
        } else if (act === 'png') {
          await callbacks.onExportPng(svg, `diagrams/diagram-${Date.now()}.png`);
        }
      });
    } catch (err) {
      block.dataset.status = 'error';
      const errMsg = err instanceof Error ? err.message : String(err);
      toolbar.innerHTML = `
        <span class="mermaid-badge mermaid-badge-err">Mermaid 語法錯誤</span>
        <div class="mermaid-actions">
          <button type="button" class="btn-mini btn-accent" data-act="fix">請 AI 修正語法</button>
        </div>
      `;
      stage.innerHTML = '';
      const errEl = document.createElement('div');
      errEl.className = 'mermaid-error-box';
      errEl.textContent = errMsg;
      const pre = document.createElement('pre');
      pre.className = 'mermaid-fallback-code';
      pre.textContent = code;
      stage.appendChild(errEl);
      stage.appendChild(pre);

      toolbar.querySelector<HTMLButtonElement>('button[data-act="fix"]')?.addEventListener('click', () => {
        callbacks.onAskAiFix(code, errMsg);
      });
    }
  }
}
