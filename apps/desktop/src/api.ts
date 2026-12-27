import { Channel, invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';

export type ToolGroup = 'core' | 'code' | 'document' | 'image';

export interface DesktopConfigDto {
  provider: string;
  model: string;
  endpoint: string;
  apiKeyConfigured: boolean;
  apiKey?: string | null;
  temperature: number;
  timeoutSeconds: number;
  reasoning: boolean;
  maxContextTokens: number;
  maxToolIterations: number;
  ollamaEndpoint: string;
  visionModel: string;
  shell: string;
}

export interface SessionInfo {
  id: string;
  title: string;
}

export interface ChatMessage {
  role: 'system' | 'user' | 'assistant' | 'tool';
  content: string;
  reasoning_content?: string | null;
}

export interface ToolEvent {
  type: 'toolStart' | 'toolOutput' | 'toolComplete';
  tool: string;
  command?: string;
  stream?: string;
  output?: string;
  exitCode?: number;
  success?: boolean;
}

export interface TokenTelemetrySummary {
  total_requests: number;
  total_prompt_tokens: number;
  total_cached_tokens: number;
  total_completion_tokens: number;
  total_tokens: number;
  cache_hit_rate: number;
  estimated_cost_usd: number;
  total_tool_calls: number;
  truncated_tool_calls: number;
  raw_tool_bytes: number;
  emitted_tool_bytes: number;
  bytes_saved_by_truncation: number;
}

export interface SnapshotFileEntry {
  rel_path: string;
  existed_before: boolean;
  backup_rel_path?: string | null;
  sha256_before?: string | null;
}

export interface ShadowSnapshotRecord {
  tx_id: string;
  timestamp_ms: number;
  workspace_root: string;
  tool: string;
  summary: string;
  files: SnapshotFileEntry[];
}

export interface RevertReport {
  tx_id: string;
  restored_files: string[];
  removed_new_files: string[];
}

export interface WorkspaceInspectDto {
  overview: string;
  estimatedTokens: number;
  bytes: number;
}

export type DesktopStreamEvent =
  | { kind: 'text'; delta: string }
  | { kind: 'reasoning'; delta: string }
  | { kind: 'tool'; event: ToolEvent }
  | { kind: 'done'; content: string; model: string; telemetry?: TokenTelemetrySummary | null }
  | { kind: 'error'; message: string };

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export const desktopApi = {
  async getConfig(): Promise<DesktopConfigDto> {
    return invoke<DesktopConfigDto>('get_config');
  },

  async saveConfig(dto: DesktopConfigDto): Promise<DesktopConfigDto> {
    return invoke<DesktopConfigDto>('save_config', { dto });
  },

  async listSessions(): Promise<SessionInfo[]> {
    return invoke<SessionInfo[]>('list_sessions');
  },

  async createSession(workspaceRoot: string): Promise<SessionInfo> {
    return invoke<SessionInfo>('create_session', { workspaceRoot });
  },

  async deleteSession(sessionId: string): Promise<boolean> {
    return invoke<boolean>('delete_session', { sessionId });
  },

  async renameSession(sessionId: string, title: string): Promise<boolean> {
    return invoke<boolean>('rename_session', { sessionId, title });
  },

  async getSessionMessages(sessionId: string): Promise<ChatMessage[]> {
    return invoke<ChatMessage[]>('get_session_messages', { sessionId });
  },

  async getTelemetry(sessionId: string): Promise<TokenTelemetrySummary | null> {
    return invoke<TokenTelemetrySummary | null>('get_telemetry', { sessionId });
  },

  async getEnabledToolsets(): Promise<ToolGroup[]> {
    return invoke<ToolGroup[]>('get_enabled_toolsets');
  },

  async enableToolset(group: ToolGroup | 'all'): Promise<ToolGroup[]> {
    return invoke<ToolGroup[]>('enable_toolset', { group });
  },

  async sendMessage(
    sessionId: string,
    workspaceRoot: string,
    message: string,
    onEvent: (event: DesktopStreamEvent) => void,
  ): Promise<void> {
    const channel = new Channel<DesktopStreamEvent>();
    channel.onmessage = onEvent;
    await invoke<void>('send_message', {
      sessionId,
      workspaceRoot,
      message,
      onEvent: channel,
    });
  },

  async cancelGeneration(): Promise<void> {
    await invoke<void>('cancel_generation');
  },

  async listSnapshots(workspaceRoot: string): Promise<ShadowSnapshotRecord[]> {
    return invoke<ShadowSnapshotRecord[]>('list_snapshots', { workspaceRoot });
  },

  async revertSnapshot(workspaceRoot: string, txId: string): Promise<RevertReport> {
    return invoke<RevertReport>('revert_snapshot', { workspaceRoot, txId });
  },

  async inspectWorkspace(workspaceRoot: string): Promise<WorkspaceInspectDto> {
    return invoke<WorkspaceInspectDto>('inspect_workspace', { workspaceRoot });
  },

  async exportSvgToPng(
    workspaceRoot: string,
    outputRelPath: string,
    svg: string,
    scale = 2.0,
    background?: string,
  ): Promise<string> {
    return invoke<string>('export_svg_to_png', {
      workspaceRoot,
      outputRelPath,
      svg,
      scale,
      background: background ?? null,
    });
  },

  async pickWorkspaceFolder(): Promise<string | null> {
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: '選擇工作區資料夾 (Workspace)',
    });
    return typeof selected === 'string' ? selected : null;
  },

  async pickAttachmentFiles(): Promise<string[]> {
    const selected = await openDialog({
      directory: false,
      multiple: true,
      title: '選擇文件或圖片檔案',
      filters: [
        {
          name: '文件與圖片',
          extensions: ['md', 'pdf', 'docx', 'xlsx', 'pptx', 'csv', 'png', 'jpg', 'jpeg', 'webp', 'svg'],
        },
      ],
    });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  },
};
