import type { AgentErrorCode, AgentErrorPayload } from './dto';
import type { AdapterInfo, RuntimeOptions, SweepReport } from './binding';

export type { AdapterInfo, RuntimeOptions, SweepReport } from './binding';
export * from './dto';

export class PigcodeAgentError extends Error {
  readonly code: AgentErrorCode;
  readonly retryable: boolean;
  readonly sessionNotFound: boolean;
  readonly nativeSessionId: string | null;
  readonly protocolCode: number | null;
  constructor(payload: AgentErrorPayload, options?: ErrorOptions);
}

export function toPigcodeAgentError(err: unknown): unknown;

export function captureLoginShellPath(): Promise<string | null>;
export function sweepOrphanedProcesses(profileDir: string, graceMs?: number): Promise<SweepReport>;

export class AgentRuntime {
  constructor(options: RuntimeOptions);
  listAdapters(): AdapterInfo[];
  detect(adapterId: string, configJson: string): Promise<string>;
  listModels(adapterId: string, configJson: string, passive?: boolean): Promise<string>;
  invalidateModelCache(adapterId: string, configJson?: string | null): void;
  listCommands(adapterId: string, configJson: string): Promise<string>;
  createSession(
    adapterId: string,
    requestJson: string,
    onInteraction: (requestJson: string) => void,
  ): Promise<AgentSession>;
  resolveInteraction(requestId: string, responseJson: string): boolean;
  shutdown(graceMs?: number): Promise<void>;
}

export class AgentSession {
  readonly sessionId: string;
  readonly adapterId: string;
  readonly nativeSessionId: string | null;
  readonly liveOnly: boolean;
  send(requestJson: string, onEvent: (eventJson: string) => void): Promise<string>;
  interrupt(runId: string): Promise<void>;
  steer(requestJson: string): Promise<boolean>;
  compact(requestJson: string, onEvent: (eventJson: string) => void): Promise<string>;
  dispose(): Promise<void>;
}
