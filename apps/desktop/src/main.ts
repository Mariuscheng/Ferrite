import './styles.css';
import {
  ChatMessage,
  DesktopConfigDto,
  DesktopStreamEvent,
  SessionInfo,
  ShadowSnapshotRecord,
  TokenTelemetrySummary,
  ToolEvent,
  ToolGroup,
  desktopApi,
  isTauriRuntime,
} from './api';
import { renderMarkdownHtml } from './markdown';
import { initMermaid, renderMermaidBlocks } from './mermaid-renderer';

interface UiMessage extends ChatMessage {
  streaming?: boolean;
  toolEvents?: ToolEvent[];
}

interface AppStateModel {
  theme: 'dark' | 'light';
  workspaceRoot: string;
  config: DesktopConfigDto | null;
  sessions: SessionInfo[];
  activeSessionId: string | null;
  messages: UiMessage[];
  telemetry: TokenTelemetrySummary | null;
  snapshots: ShadowSnapshotRecord[];
  enabledToolsets: Set<ToolGroup>;
  attachments: string[];
  isGenerating: boolean;
  showInspector: boolean;
  showSettings: boolean;
}

const state: AppStateModel = {
  theme: 'dark',
  workspaceRoot: '.',
  config: null,
  sessions: [],
  activeSessionId: null,
  messages: [],
  telemetry: null,
  snapshots: [],
  enabledToolsets: new Set<ToolGroup>(['core', 'code']),
  attachments: [],
  isGenerating: false,
  showInspector: true,
  showSettings: false,
};

let toastTimer: number | null = null;

function showToast(msg: string): void {
  document.querySelector('.toast')?.remove();
  const el = document.createElement('div');
  el.className = 'toast';
  el.textContent = msg;
  document.body.appendChild(el);
  if (toastTimer) window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => el.remove(), 3200);
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function formatTime(ms: number): string {
  const d = new Date(ms);
  return d.toLocaleTimeString('zh-TW', { hour12: false });
}

async function hydrateInitialState(): Promise<void> {
  initMermaid(state.theme);

  if (!isTauriRuntime()) {
    // Clean browser preview mode for `npm run dev` outside Tauri
    state.config = {
      provider: 'deepseek',
      model: 'deepseek-chat',
      endpoint: 'https://api.deepseek.com',
      apiKeyConfigured: false,
      temperature: 0.3,
      timeoutSeconds: 120,
      reasoning: false,
      maxContextTokens: 128000,
      maxToolIterations: 25,
      ollamaEndpoint: 'http://localhost:11434',
      visionModel: 'qwen2.5vl',
      shell: '',
    };
    state.messages = [
      {
        role: 'assistant',
        content:
          '歡迎使用 **Ferrite v2**（本機 AI Harness）！以下是離線 `mermaid.js` 渲染示範：\n\n```mermaid\nflowchart LR\n  A["DeepSeek 主力"] --> B["Token Governor"]\n  C["Ollama 本地 VLM"] --> B\n  B --> D["Code / PDF / Office / 本地修圖"]\n```',
      },
    ];
    renderApp();
    return;
  }

  try {
    const [cfg, sessions, toolsets] = await Promise.all([
      desktopApi.getConfig(),
      desktopApi.listSessions(),
      desktopApi.getEnabledToolsets(),
    ]);
    state.config = cfg;
    state.sessions = sessions;
    state.enabledToolsets = new Set(toolsets);

    if (sessions.length > 0) {
      await selectSession(sessions[sessions.length - 1].id);
    } else {
      const created = await desktopApi.createSession(state.workspaceRoot);
      state.sessions = [created];
      state.activeSessionId = created.id;
    }
    await refreshSnapshots();
  } catch (err) {
    showToast(`初始化失敗：${err instanceof Error ? err.message : String(err)}`);
  }

  renderApp();
}

async function selectSession(sessionId: string): Promise<void> {
  state.activeSessionId = sessionId;
  if (!isTauriRuntime()) {
    renderApp();
    return;
  }
  const [msgs, tel] = await Promise.all([
    desktopApi.getSessionMessages(sessionId),
    desktopApi.getTelemetry(sessionId),
  ]);
  state.messages = msgs.map((m) => ({ ...m }));
  state.telemetry = tel;
  renderApp();
}

async function refreshSnapshots(): Promise<void> {
  if (!isTauriRuntime()) return;
  try {
    state.snapshots = await desktopApi.listSnapshots(state.workspaceRoot);
  } catch {
    state.snapshots = [];
  }
}

async function handleSendMessage(overridePrompt?: string): Promise<void> {
  const input = document.querySelector<HTMLTextAreaElement>('#composer-input');
  const raw = (overridePrompt ?? input?.value ?? '').trim();
  if (!raw || state.isGenerating) return;

  const attachmentPrefix =
    state.attachments.length > 0
      ? `[附加檔案]\n${state.attachments.map((p) => `- ${p}`).join('\n')}\n\n`
      : '';
  const finalPrompt = `${attachmentPrefix}${raw}`;

  if (input && !overridePrompt) input.value = '';
  state.attachments = [];

  state.messages.push({ role: 'user', content: finalPrompt });
  const assistantMsg: UiMessage = {
    role: 'assistant',
    content: '',
    reasoning_content: '',
    streaming: true,
    toolEvents: [],
  };
  state.messages.push(assistantMsg);
  state.isGenerating = true;
  renderApp();

  if (!isTauriRuntime()) {
    assistantMsg.streaming = false;
    assistantMsg.content = '（目前為瀏覽器預覽模式，請以 `tauri dev` 或 Windows 安裝版執行本機核心。）';
    state.isGenerating = false;
    renderApp();
    return;
  }

  try {
    if (!state.activeSessionId) {
      const created = await desktopApi.createSession(state.workspaceRoot);
      state.sessions.push(created);
      state.activeSessionId = created.id;
    }

    await desktopApi.sendMessage(
      state.activeSessionId,
      state.workspaceRoot,
      finalPrompt,
      (ev: DesktopStreamEvent) => {
        if (ev.kind === 'text') {
          assistantMsg.content += ev.delta;
          renderMessagesOnly();
        } else if (ev.kind === 'reasoning') {
          assistantMsg.reasoning_content = (assistantMsg.reasoning_content ?? '') + ev.delta;
          renderMessagesOnly();
        } else if (ev.kind === 'tool') {
          assistantMsg.toolEvents = [...(assistantMsg.toolEvents ?? []), ev.event];
          renderMessagesOnly();
        } else if (ev.kind === 'done') {
          if (!assistantMsg.content && ev.content) {
            assistantMsg.content = ev.content;
          }
          assistantMsg.streaming = false;
          if (ev.telemetry) {
            state.telemetry = ev.telemetry;
          }
        } else if (ev.kind === 'error') {
          assistantMsg.streaming = false;
          assistantMsg.content += `\n\n> ⚠️ 錯誤：${ev.message}`;
        }
      },
    );
  } catch (err) {
    assistantMsg.streaming = false;
    assistantMsg.content += `\n\n> ⚠️ ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    assistantMsg.streaming = false;
    state.isGenerating = false;
    await refreshSnapshots();
    renderApp();
  }
}

async function handleExportMermaidPng(svg: string, suggestedRelPath: string): Promise<void> {
  if (!isTauriRuntime()) {
    showToast('匯出 PNG 至工作區需於 Tauri 桌面版執行');
    return;
  }
  try {
    const bg = state.theme === 'dark' ? '#0b1120' : '#ffffff';
    const msg = await desktopApi.exportSvgToPng(
      state.workspaceRoot,
      suggestedRelPath,
      svg,
      2.0,
      bg,
    );
    showToast(msg);
    await refreshSnapshots();
    renderInspectorOnly();
  } catch (err) {
    showToast(`PNG 匯出失敗：${err instanceof Error ? err.message : String(err)}`);
  }
}

function hydrateMermaidInMessages(): void {
  const container = document.querySelector<HTMLElement>('#messages-container');
  if (!container) return;
  void renderMermaidBlocks(container, {
    onExportPng: handleExportMermaidPng,
    onAskAiFix: (code, errorMessage) => {
      const fixPrompt = `以下 Mermaid 圖表語法渲染失敗：\n錯誤訊息：${errorMessage}\n\n\`\`\`mermaid\n${code}\n\`\`\`\n請修正為合法的 Mermaid 語法並重新輸出。`;
      void handleSendMessage(fixPrompt);
    },
    onNotify: showToast,
  });
}

function renderMessagesHtml(): string {
  if (state.messages.length === 0) {
    return `
      <div class="empty-state">
        <h2>Ferrite v2 — 本機低 Token AI Harness</h2>
        <p>支援程式碼 AST 導覽、PDF / DOCX / XLSX / PPTX 結構化改寫、純 Rust 本地修圖、離線 Mermaid 圖表與 DeepSeek + Ollama 雙模型協作。</p>
        <div class="quick-chips">
          <button class="btn" data-quick="請用 repo_map 分析目前工作區架構並畫一張 Mermaid 架構圖">畫工作區架構圖</button>
          <button class="btn" data-quick="請啟用 document 工具並檢視工作區內的文件">處理文件 (PDF/Office)</button>
          <button class="btn" data-quick="請啟用 image 工具並協助我批次處理圖片">本地修圖 Pipeline</button>
        </div>
      </div>
    `;
  }

  return state.messages
    .map((m) => {
      const roleClass = m.role === 'user' ? 'msg-user' : 'msg-assistant';
      const roleLabel = m.role === 'user' ? '你' : 'Ferrite';
      const reasoningHtml = m.reasoning_content
        ? `<details class="reasoning-box"><summary>思考過程 (Reasoning)</summary><pre class="mermaid-fallback-code">${escapeHtml(m.reasoning_content)}</pre></details>`
        : '';

      const toolsHtml =
        m.toolEvents && m.toolEvents.length > 0
          ? `<div class="tool-chips">${m.toolEvents
              .filter((e) => e.type === 'toolStart' || e.type === 'toolComplete')
              .map(
                (e) =>
                  `<span class="tool-chip ${e.success ? 'ok' : ''}">${escapeHtml(e.tool)}${
                    e.type === 'toolComplete' ? (e.success ? ' ✓' : ' ✗') : ' …'
                  }</span>`,
              )
              .join('')}</div>`
          : '';

      const bodyHtml = renderMarkdownHtml(m.content || (m.streaming ? '生成中…' : ''), Boolean(m.streaming));
      return `
        <div class="msg ${roleClass}">
          <div class="msg-role">${roleLabel}</div>
          ${reasoningHtml}
          ${toolsHtml}
          <div class="msg-body">${bodyHtml}</div>
        </div>
      `;
    })
    .join('');
}

function renderInspectorHtml(): string {
  const t = state.telemetry;
  const hitPct = t ? Math.round(t.cache_hit_rate * 100) : 0;
  const savedKb = t ? (t.bytes_saved_by_truncation / 1024).toFixed(1) : '0.0';
  const cost = t ? t.estimated_cost_usd.toFixed(4) : '0.0000';

  const snapshotsHtml =
    state.snapshots.length === 0
      ? '<div class="snapshot-meta">目前工作區尚無 Shadow Snapshot 紀錄。修改程式碼、文件或圖片時會自動備份於 AppData。</div>'
      : state.snapshots
          .slice(0, 12)
          .map(
            (s) => `
          <div class="snapshot-item">
            <div class="snapshot-head">
              <strong>${escapeHtml(s.tool)}</strong>
              <button class="btn-mini btn-danger" data-revert="${escapeHtml(s.tx_id)}">一鍵還原</button>
            </div>
            <div>${escapeHtml(s.summary)}</div>
            <div class="snapshot-meta">${formatTime(s.timestamp_ms)} · ${s.files.length} 個檔案</div>
          </div>
        `,
          )
          .join('');

  return `
    <div class="panel-card">
      <div class="panel-title">
        <span>Token Economy</span>
        <span>${state.config?.provider ?? 'deepseek'}</span>
      </div>
      <div class="metric-grid">
        <div class="metric">
          <div class="metric-label">總 Input Tokens</div>
          <div class="metric-val">${(t?.total_prompt_tokens ?? 0).toLocaleString()}</div>
        </div>
        <div class="metric">
          <div class="metric-label">Cache 命中率</div>
          <div class="metric-val good">${hitPct}%</div>
        </div>
        <div class="metric">
          <div class="metric-label">估算費用 (USD)</div>
          <div class="metric-val">$${cost}</div>
        </div>
        <div class="metric">
          <div class="metric-label">截斷省下</div>
          <div class="metric-val good">${savedKb} KB</div>
        </div>
      </div>
      <div class="cache-bar" title="DeepSeek Context Cache Hit Rate: ${hitPct}%">
        <div class="cache-bar-fill" style="width: ${hitPct}%"></div>
      </div>
    </div>

    <div class="panel-card">
      <div class="panel-title">
        <span>Shadow Snapshots</span>
        <button class="btn-mini" id="btn-refresh-snaps">重新整理</button>
      </div>
      ${snapshotsHtml}
    </div>
  `;
}

function renderSettingsModalHtml(): string {
  if (!state.showSettings || !state.config) return '';
  const c = state.config;
  return `
    <div class="modal-backdrop" id="settings-backdrop">
      <div class="modal-card">
        <h3>Ferrite 本機設定（金鑰存於 Windows 憑證管理員）</h3>
        <form id="settings-form" class="form-grid">
          <div class="form-field">
            <label>主力 Provider</label>
            <select name="provider">
              <option value="deepseek" ${c.provider === 'deepseek' ? 'selected' : ''}>DeepSeek（推薦）</option>
              <option value="ollama" ${c.provider === 'ollama' ? 'selected' : ''}>Ollama（全本機 $0）</option>
              <option value="openai" ${c.provider === 'openai' ? 'selected' : ''}>OpenAI</option>
              <option value="anthropic" ${c.provider === 'anthropic' ? 'selected' : ''}>Anthropic</option>
            </select>
          </div>
          <div class="form-field">
            <label>主力模型</label>
            <input name="model" value="${escapeHtml(c.model)}" />
          </div>
          <div class="form-field full">
            <label>API Endpoint</label>
            <input name="endpoint" value="${escapeHtml(c.endpoint)}" />
          </div>
          <div class="form-field full">
            <label>API Key（留空保留既有金鑰；儲存時寫入系統 Keychain）</label>
            <input name="apiKey" type="password" placeholder="${c.apiKeyConfigured ? '已安全設定於系統憑證（輸入新值以更新）' : '輸入 API Key'}" />
          </div>
          <div class="form-field">
            <label>本機 Ollama Endpoint（視覺橋接）</label>
            <input name="ollamaEndpoint" value="${escapeHtml(c.ollamaEndpoint)}" />
          </div>
          <div class="form-field">
            <label>本機視覺模型（Ollama VLM）</label>
            <input name="visionModel" value="${escapeHtml(c.visionModel)}" />
          </div>
          <div class="form-field">
            <label>溫度 (0-2)</label>
            <input name="temperature" type="number" step="0.1" min="0" max="2" value="${c.temperature}" />
          </div>
          <div class="form-field">
            <label>Context Token 預算</label>
            <input name="maxContextTokens" type="number" step="1000" min="4096" value="${c.maxContextTokens}" />
          </div>
          <div class="form-field full">
            <label>
              <input name="reasoning" type="checkbox" ${c.reasoning ? 'checked' : ''} />
              啟用 Reasoning 思考模式
            </label>
          </div>
          <div class="modal-actions form-field full" style="flex-direction: row;">
            <button type="button" class="btn" id="btn-close-settings">取消</button>
            <button type="submit" class="btn btn-primary">儲存設定</button>
          </div>
        </form>
      </div>
    </div>
  `;
}

function renderMessagesOnly(): void {
  const container = document.querySelector<HTMLElement>('#messages-container');
  if (!container) return;
  container.innerHTML = renderMessagesHtml();
  container.scrollTop = container.scrollHeight;
  if (!state.isGenerating) {
    hydrateMermaidInMessages();
  }
}

function renderInspectorOnly(): void {
  const el = document.querySelector<HTMLElement>('#inspector-panel');
  if (!el) return;
  el.innerHTML = renderInspectorHtml();
  bindInspectorEvents();
}

function bindInspectorEvents(): void {
  document.querySelector('#btn-refresh-snaps')?.addEventListener('click', async () => {
    await refreshSnapshots();
    renderInspectorOnly();
  });

  document.querySelectorAll<HTMLButtonElement>('button[data-revert]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const txId = btn.dataset.revert;
      if (!txId) return;
      try {
        const rep = await desktopApi.revertSnapshot(state.workspaceRoot, txId);
        showToast(
          `已還原 ${rep.restored_files.length} 檔、移除 ${rep.removed_new_files.length} 新檔`,
        );
        await refreshSnapshots();
        renderInspectorOnly();
      } catch (err) {
        showToast(`還原失敗：${err instanceof Error ? err.message : String(err)}`);
      }
    });
  });
}

function renderApp(): void {
  const root = document.querySelector<HTMLElement>('#app');
  if (!root) return;

  document.documentElement.dataset.theme = state.theme;

  const toolGroups: Array<{ id: ToolGroup; label: string }> = [
    { id: 'core', label: 'Core' },
    { id: 'code', label: 'Code' },
    { id: 'document', label: 'Document' },
    { id: 'image', label: 'Image' },
  ];

  root.innerHTML = `
    <div class="shell">
      <header class="topbar">
        <div style="display:flex;align-items:center;gap:12px;">
          <div class="brand">
            <span class="brand-dot"></span>
            <span>Ferrite v2</span>
          </div>
          <button class="workspace-pill" id="btn-pick-ws" title="切換工作區資料夾">
            <span>📁</span>
            <span class="workspace-path">${escapeHtml(state.workspaceRoot)}</span>
          </button>
        </div>

        <div class="topbar-right">
          <div class="toolset-pills" title="Lazy Tool Groups：按需啟用以節省 Schema Token">
            ${toolGroups
              .map(
                (g) =>
                  `<button class="pill ${state.enabledToolsets.has(g.id) ? 'active' : ''}" data-group="${g.id}">${g.label}</button>`,
              )
              .join('')}
          </div>
          <button class="btn" id="btn-theme">${state.theme === 'dark' ? '☀️ 淺色' : '🌙 深色'}</button>
          <button class="btn" id="btn-toggle-inspector">儀表板</button>
          <button class="btn" id="btn-open-settings">⚙ 設定</button>
        </div>
      </header>

      <div class="body-grid ${state.showInspector ? '' : 'inspector-hidden'}">
        <aside class="sidebar">
          <div class="sidebar-header">
            <strong>對話紀錄</strong>
            <button class="btn-mini btn-accent" id="btn-new-session">+ 新對話</button>
          </div>
          <div class="session-list">
            ${state.sessions
              .map(
                (s) => `
              <div class="session-item ${s.id === state.activeSessionId ? 'active' : ''}" data-session="${escapeHtml(s.id)}">
                <span class="session-title">${escapeHtml(s.title)}</span>
                <button class="session-del" data-del-session="${escapeHtml(s.id)}" title="刪除對話">✕</button>
              </div>
            `,
              )
              .join('')}
          </div>
        </aside>

        <main class="stage">
          <section class="messages" id="messages-container">
            ${renderMessagesHtml()}
          </section>

          <footer class="composer-wrap">
            <div class="composer-box">
              ${
                state.attachments.length > 0
                  ? `<div class="attachments-row">${state.attachments
                      .map(
                        (a, i) =>
                          `<span class="attachment-tag">${escapeHtml(a)} <button class="btn-mini" data-rm-att="${i}">✕</button></span>`,
                      )
                      .join('')}</div>`
                  : ''
              }
              <div class="composer-input-row">
                <button class="btn" id="btn-attach" title="附加文件或圖片">📎</button>
                <textarea id="composer-input" class="composer-textarea" placeholder="輸入任務（支援程式碼、PDF/Office 文件、本地修圖與 Mermaid 圖表）… Enter 送出，Shift+Enter 換行"></textarea>
                ${
                  state.isGenerating
                    ? '<button class="btn btn-danger" id="btn-stop">⏹ 停止</button>'
                    : '<button class="btn btn-primary" id="btn-send">送出</button>'
                }
              </div>
            </div>
          </footer>
        </main>

        <aside class="inspector" id="inspector-panel">
          ${renderInspectorHtml()}
        </aside>
      </div>
    </div>
    ${renderSettingsModalHtml()}
  `;

  // Bind topbar events
  document.querySelector('#btn-pick-ws')?.addEventListener('click', async () => {
    if (!isTauriRuntime()) return;
    const picked = await desktopApi.pickWorkspaceFolder();
    if (picked) {
      state.workspaceRoot = picked;
      const created = await desktopApi.createSession(picked);
      state.sessions.push(created);
      state.activeSessionId = created.id;
      state.messages = [];
      await refreshSnapshots();
      renderApp();
    }
  });

  document.querySelectorAll<HTMLButtonElement>('button[data-group]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const grp = btn.dataset.group as ToolGroup;
      if (grp === 'core') return;
      if (isTauriRuntime()) {
        const enabled = await desktopApi.enableToolset(grp);
        state.enabledToolsets = new Set(enabled);
      } else {
        state.enabledToolsets.add(grp);
      }
      showToast(`已啟用 ${grp} 工具群組`);
      renderApp();
    });
  });

  document.querySelector('#btn-theme')?.addEventListener('click', () => {
    state.theme = state.theme === 'dark' ? 'light' : 'dark';
    initMermaid(state.theme);
    renderApp();
  });

  document.querySelector('#btn-toggle-inspector')?.addEventListener('click', () => {
    state.showInspector = !state.showInspector;
    renderApp();
  });

  document.querySelector('#btn-open-settings')?.addEventListener('click', () => {
    state.showSettings = true;
    renderApp();
  });

  // Bind sidebar events
  document.querySelector('#btn-new-session')?.addEventListener('click', async () => {
    if (!isTauriRuntime()) {
      state.messages = [];
      renderApp();
      return;
    }
    const created = await desktopApi.createSession(state.workspaceRoot);
    state.sessions.push(created);
    await selectSession(created.id);
  });

  document.querySelectorAll<HTMLElement>('.session-item').forEach((item) => {
    item.addEventListener('click', async (ev: Event) => {
      if ((ev.target as HTMLElement).closest('.session-del')) return;
      const sid = item.dataset.session;
      if (sid) await selectSession(sid);
    });
  });

  document.querySelectorAll<HTMLButtonElement>('.session-del').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const sid = btn.dataset.delSession;
      if (!sid) return;
      if (isTauriRuntime()) {
        await desktopApi.deleteSession(sid);
      }
      state.sessions = state.sessions.filter((s) => s.id !== sid);
      if (state.activeSessionId === sid) {
        state.activeSessionId = state.sessions[0]?.id ?? null;
        state.messages = [];
      }
      renderApp();
    });
  });

  // Bind quick prompt chips
  document.querySelectorAll<HTMLButtonElement>('button[data-quick]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const q = btn.dataset.quick;
      if (q) void handleSendMessage(q);
    });
  });

  // Bind composer events
  document.querySelector('#btn-attach')?.addEventListener('click', async () => {
    if (!isTauriRuntime()) return;
    const files = await desktopApi.pickAttachmentFiles();
    if (files.length > 0) {
      state.attachments = [...state.attachments, ...files];
      renderApp();
    }
  });

  document.querySelectorAll<HTMLButtonElement>('button[data-rm-att]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const idx = Number(btn.dataset.rmAtt);
      state.attachments.splice(idx, 1);
      renderApp();
    });
  });

  document.querySelector('#btn-send')?.addEventListener('click', () => {
    void handleSendMessage();
  });

  document.querySelector('#btn-stop')?.addEventListener('click', () => {
    if (isTauriRuntime()) {
      void desktopApi.cancelGeneration();
    }
  });

  document.querySelector<HTMLTextAreaElement>('#composer-input')?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      void handleSendMessage();
    }
  });

  // Bind inspector & settings modal
  bindInspectorEvents();

  document.querySelector('#btn-close-settings')?.addEventListener('click', () => {
    state.showSettings = false;
    renderApp();
  });

  document.querySelector('#settings-form')?.addEventListener('submit', async (ev: Event) => {
    ev.preventDefault();
    if (!state.config) return;
    const fd = new FormData(ev.currentTarget as HTMLFormElement);
    const dto: DesktopConfigDto = {
      ...state.config,
      provider: String(fd.get('provider') ?? 'deepseek'),
      model: String(fd.get('model') ?? 'deepseek-chat'),
      endpoint: String(fd.get('endpoint') ?? 'https://api.deepseek.com'),
      apiKey: String(fd.get('apiKey') ?? '') || null,
      ollamaEndpoint: String(fd.get('ollamaEndpoint') ?? 'http://localhost:11434'),
      visionModel: String(fd.get('visionModel') ?? 'qwen2.5vl'),
      temperature: Number(fd.get('temperature') ?? 0.3),
      maxContextTokens: Number(fd.get('maxContextTokens') ?? 128000),
      reasoning: fd.get('reasoning') === 'on',
    };

    try {
      if (isTauriRuntime()) {
        state.config = await desktopApi.saveConfig(dto);
      } else {
        state.config = dto;
      }
      state.showSettings = false;
      showToast('設定已儲存（API Key 已存入系統憑證管理員）');
      renderApp();
    } catch (err) {
      showToast(`設定儲存失敗：${err instanceof Error ? err.message : String(err)}`);
    }
  });

  if (!state.isGenerating) {
    hydrateMermaidInMessages();
  }
}

void hydrateInitialState();
