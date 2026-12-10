import type {
  AppState,
  CamJobConfig,
  CamJobResult,
  ChatMessage,
  ChatResponse,
  ExportFormat,
  FrameConfig,
  Health,
  Json,
  WsEvent,
} from "./types";
import { normalizeConfig } from "./types";

export const DEFAULT_LLM_URL = "http://127.0.0.1:8200";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly body?: unknown,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

/**
 * Every POST is sent as `application/json` with a JSON body (`{}` when there is nothing
 * to say). The server refuses any other content type with 415: JSON is not a CORS
 * "simple" type, so a page on another origin cannot POST here without a preflight that
 * the server denies.
 */
async function request<T>(
  method: "GET" | "POST",
  path: string,
  body?: unknown,
  signal?: AbortSignal,
  extraHeaders?: Record<string, string>,
): Promise<T> {
  let res: Response;
  try {
    const isPost = method === "POST";
    res = await fetch(path, {
      method,
      signal,
      headers: isPost ? { "Content-Type": "application/json", ...extraHeaders } : extraHeaders,
      body: isPost ? JSON.stringify(body === undefined ? {} : body) : undefined,
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(`coldsteel-server unreachable (${method} ${path})`, 0);
  }
  const text = await res.text();
  let parsed: unknown = undefined;
  if (text.length > 0) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = text;
    }
  }
  if (!res.ok) {
    throw new ApiError(describeError(parsed) ?? `${method} ${path} failed with HTTP ${res.status}`, res.status, parsed);
  }
  return parsed as T;
}

function describeError(body: unknown): string | null {
  if (typeof body === "string") return body.trim().slice(0, 400) || null;
  if (body && typeof body === "object") {
    const o = body as Record<string, unknown>;
    for (const key of ["error", "message", "detail"]) {
      const v = o[key];
      if (typeof v === "string" && v) return v;
      if (v && typeof v === "object" && typeof (v as Record<string, unknown>).message === "string") {
        return (v as Record<string, string>).message;
      }
    }
  }
  return null;
}

export function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  return String(err);
}

function fixState(s: AppState): AppState {
  return { ...s, config: normalizeConfig(s.config), cam_result: s.cam_result ?? null };
}

/** True when a JSON value looks like a full `/api/state` body. */
export function looksLikeState(v: unknown): v is AppState {
  if (!v || typeof v !== "object") return false;
  const o = v as Record<string, unknown>;
  return typeof o.config === "object" && o.config !== null && typeof o.scene === "object" && o.scene !== null && typeof o.dfm === "object" && o.dfm !== null;
}

export function looksLikeCamResult(v: unknown): v is CamJobResult {
  if (!v || typeof v !== "object") return false;
  const o = v as Record<string, unknown>;
  return Array.isArray(o.toolpath_segments) && typeof o.sheet_width_mm === "number";
}

/**
 * Ask the server for a one-shot cloud-upload token. Call this only from the handler of
 * the user's own click on an OSH Cut button: the token is what tells the server a person,
 * not the LLM or another page, asked for the upload. It is valid once, for 60 seconds.
 */
async function oshcutConfirmToken(): Promise<string> {
  const res = await request<{ confirm_token?: unknown }>("POST", "/api/oshcut/confirm-token", {}, undefined, { "X-ColdSteel-Confirm": "1" });
  if (typeof res?.confirm_token !== "string" || !res.confirm_token) {
    throw new ApiError("coldsteel-server did not return an OSH Cut confirmation token", 0, res);
  }
  return res.confirm_token;
}

export const api = {
  health: () => request<Health>("GET", "/api/health"),
  state: async () => fixState(await request<AppState>("GET", "/api/state")),
  setConfig: async (cfg: FrameConfig, signal?: AbortSignal) => fixState(await request<AppState>("POST", "/api/config", cfg, signal)),
  patch: async (patch: Record<string, Json>) => fixState(await request<AppState>("POST", "/api/patch", patch)),
  undo: () => request<unknown>("POST", "/api/undo", {}),
  redo: () => request<unknown>("POST", "/api/redo", {}),
  reset: () => request<unknown>("POST", "/api/reset", {}),
  camRun: (cfg: CamJobConfig) => request<CamJobResult>("POST", "/api/cam/run", cfg),
  llmModels: (llmUrl: string) => request<unknown>("GET", `/api/llm/models?llm_url=${encodeURIComponent(llmUrl)}`),
  chat: (model: string, messages: ChatMessage[], llmUrl: string, signal?: AbortSignal) =>
    request<ChatResponse>("POST", "/api/chat", { model, messages, llm_url: llmUrl }, signal),
  /** Upload the design to OSH Cut for review. Only call from the user's click. */
  oshcutReview: async () => request<Json>("POST", "/api/oshcut/review", { confirm_token: await oshcutConfirmToken() }),
  /** Publish the design to OSH Cut Tube Designer. Only call from the user's click. */
  oshcutPublish: async () => request<Json>("POST", "/api/oshcut/publish", { confirm_token: await oshcutConfirmToken() }),
};

export function exportUrl(format: ExportFormat): string {
  return `/api/export/${format}`;
}

const EXPORT_FALLBACK_NAMES: Record<ExportFormat, string> = {
  zip: "rfq-bundle.zip",
  otsf: "frame.otsf.json",
  "bom.csv": "bom.csv",
  "rfq.md": "rfq.md",
  dxf: "flanges.dxf",
  "wraps.svg": "cope-wraps.svg",
  stl: "frame.stl",
  obj: "frame.obj",
  step: "frame.step",
  "oshcut.json": "oshcut.json",
  gcode: "nest.nc",
  "steve.py": "stevecad.py",
  "steve.zip": "stevecad_design.zip",
};

/**
 * Download an export through fetch so that server-side failures (e.g. G-code requested
 * before a CAM run) surface as a readable error instead of a saved error page.
 */
export async function downloadExport(format: ExportFormat, designName: string): Promise<string> {
  let res: Response;
  try {
    res = await fetch(exportUrl(format));
  } catch {
    throw new ApiError("coldsteel-server unreachable", 0);
  }
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    let parsed: unknown = text;
    try {
      parsed = JSON.parse(text);
    } catch {
      /* plain text error */
    }
    throw new ApiError(describeError(parsed) ?? `Export failed with HTTP ${res.status}`, res.status, parsed);
  }
  const blob = await res.blob();
  const disposition = res.headers.get("Content-Disposition") ?? "";
  const match = /filename\*?=(?:UTF-8'')?"?([^";]+)"?/i.exec(disposition);
  const slug = designName.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "") || "coldsteel";
  const filename = match ? decodeURIComponent(match[1]) : `${slug}-${EXPORT_FALLBACK_NAMES[format]}`;
  saveBlob(blob, filename);
  return filename;
}

export function saveBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

// ------------------------------------------------------------------ WebSocket

export type WsStatus = "connecting" | "open" | "closed";

export interface LiveSocket {
  close(): void;
}

/**
 * Auto-reconnecting `/ws` subscription. Whenever the LLM chat or an external MCP
 * client (Claude, Cursor, Antigravity) mutates the design the server broadcasts
 * `{ type, revision, payload }` and every open studio tab follows along.
 */
export function connectLive(onEvent: (ev: WsEvent) => void, onStatus: (s: WsStatus) => void): LiveSocket {
  let ws: WebSocket | null = null;
  let closed = false;
  let attempt = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const open = () => {
    if (closed) return;
    onStatus("connecting");
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    let sock: WebSocket;
    try {
      sock = new WebSocket(`${proto}//${window.location.host}/ws`);
    } catch {
      schedule();
      return;
    }
    ws = sock;
    sock.onopen = () => {
      attempt = 0;
      onStatus("open");
    };
    sock.onmessage = (msg) => {
      if (typeof msg.data !== "string") return;
      try {
        const ev = JSON.parse(msg.data) as WsEvent;
        if (ev && typeof ev === "object" && typeof ev.type === "string") onEvent(ev);
      } catch {
        /* ignore non-JSON frames (pings etc.) */
      }
    };
    sock.onclose = () => {
      if (ws === sock) ws = null;
      if (closed) return;
      onStatus("closed");
      schedule();
    };
    sock.onerror = () => sock.close();
  };

  const schedule = () => {
    if (closed || timer) return;
    const delay = Math.min(8000, 500 * 2 ** Math.min(attempt, 4));
    attempt += 1;
    timer = setTimeout(() => {
      timer = null;
      open();
    }, delay);
  };

  open();

  return {
    close() {
      closed = true;
      if (timer) clearTimeout(timer);
      ws?.close();
    },
  };
}
