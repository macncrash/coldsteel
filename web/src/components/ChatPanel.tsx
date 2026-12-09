import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, Bot, Check, ChevronDown, ChevronRight, Cpu, RefreshCw, Send, Server, Square, Trash2, User, Wrench, X } from "lucide-react";
import { api, DEFAULT_LLM_URL, errorMessage } from "../api/client";
import type { ChatMessage, Json } from "../api/types";
import { isObj } from "../util/format";

interface Props {
  /** Text pushed in from elsewhere (viewport "Ask AI"); `nonce` changes on every push. */
  draft: { text: string; nonce: number } | null;
  defaultLlmUrl: string | null;
  onToolCall: (listener: (payload: Json, revision: number | undefined) => void) => () => void;
  /** Called after a chat turn so the app can make sure it holds the post-mutation state. */
  onTurnComplete: () => void;
}

const PREFERRED_MODELS = ["DeepSeek-V4.1-Flash-1017-BLACKFOLD", "GLM-5.3-Flash-EXL3", "Qwen4-35B-A3B"];

const STARTERS = [
  'Stretch wheelbase to 72" and switch to 1020 DOM',
  "Add a rear tow hook loop on the tail bulkhead",
  "Remove roll cage and add belly pan",
  "Nest all flanges and generate GRBL laser G-code",
  "Run a DFM check and summarize the worst issues",
  "Give me a vendor-neutral RFQ summary",
];

const LS_URL = "coldsteel.llm_url";
const LS_MODEL = "coldsteel.llm_model";

interface ToolCallView {
  name: string;
  args: Json;
  result: Json | undefined;
  ok: boolean | null;
}

type Item =
  | { kind: "user"; id: number; text: string }
  | { kind: "assistant"; id: number; text: string; tools: ToolCallView[]; revision: number | null }
  | { kind: "error"; id: number; text: string }
  | { kind: "mcp"; id: number; tool: ToolCallView; revision: number | null };

function maybeParse(v: Json | undefined): Json {
  if (typeof v !== "string") return v ?? null;
  const t = v.trim();
  if (!t.startsWith("{") && !t.startsWith("[")) return v;
  try {
    return JSON.parse(t) as Json;
  } catch {
    return v;
  }
}

/** Reads a tool-call record in ColdSteel, MCP, or OpenAI `function` shape. */
function normalizeToolCall(v: Json): ToolCallView {
  if (!isObj(v)) return { name: typeof v === "string" ? v : "tool", args: null, result: undefined, ok: null };
  const fn = isObj(v.function) ? v.function : null;
  const name = v.name ?? v.tool ?? v.tool_name ?? fn?.name;
  const args = maybeParse(v.arguments ?? v.args ?? v.input ?? v.params ?? fn?.arguments);
  const result = v.result ?? v.output ?? v.summary ?? v.response;
  let ok: boolean | null = null;
  if (typeof v.ok === "boolean") ok = v.ok;
  else if (typeof v.success === "boolean") ok = v.success;
  else if (v.is_error === true || (v.error !== undefined && v.error !== null)) ok = false;
  return {
    name: typeof name === "string" && name ? name : "tool",
    args,
    result: result === undefined ? (v.error ?? undefined) : maybeParse(result),
    ok,
  };
}

function argSummary(args: Json): string {
  if (!isObj(args)) return typeof args === "string" ? args : "";
  const parts: string[] = [];
  for (const [k, val] of Object.entries(args)) {
    if (val === null) continue;
    let s: string;
    if (typeof val === "string") s = val.length > 28 ? `${val.slice(0, 27)}…` : val;
    else if (typeof val === "number" || typeof val === "boolean") s = String(val);
    else if (Array.isArray(val)) s = `[${val.length}]`;
    else s = "{…}";
    parts.push(`${k}=${s}`);
  }
  return parts.join("  ");
}

function parseModels(body: unknown): string[] {
  const src = Array.isArray(body) ? body : body && typeof body === "object" ? ((body as Record<string, unknown>).data ?? (body as Record<string, unknown>).models) : null;
  if (!Array.isArray(src)) return [];
  const ids: string[] = [];
  for (const m of src) {
    if (typeof m === "string") ids.push(m);
    else if (m && typeof m === "object") {
      const id = (m as Record<string, unknown>).id ?? (m as Record<string, unknown>).name;
      if (typeof id === "string") ids.push(id);
    }
  }
  // Known-good ColdSteel models first, then whatever else the cluster serves.
  const rank = (id: string) => {
    const i = PREFERRED_MODELS.indexOf(id);
    return i === -1 ? PREFERRED_MODELS.length : i;
  };
  return [...new Set(ids)].sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
}

function ToolPill({ tool, live }: { tool: ToolCallView; live?: boolean }) {
  const [open, setOpen] = useState(false);
  const summary = argSummary(tool.args);
  return (
    <div className={`pill ${tool.ok === false ? "pill-err" : ""} ${live ? "pill-live" : ""}`}>
      <button type="button" className="pill-head" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        {tool.ok === false ? <X size={12} /> : live ? <span className="spinner" /> : <Check size={12} />}
        <Wrench size={12} />
        <span className="pill-name mono">{tool.name}</span>
        {summary && <span className="pill-args mono">{summary}</span>}
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
      </button>
      {open && (
        <div className="pill-body mono">
          <div className="pill-label">arguments</div>
          <pre>{tool.args === null ? "(none)" : JSON.stringify(tool.args, null, 2)}</pre>
          {tool.result !== undefined && (
            <>
              <div className="pill-label">result</div>
              <pre>{typeof tool.result === "string" ? tool.result : JSON.stringify(tool.result, null, 2)}</pre>
            </>
          )}
        </div>
      )}
    </div>
  );
}

export function ChatPanel({ draft, defaultLlmUrl, onToolCall, onTurnComplete }: Props) {
  const [llmUrl, setLlmUrl] = useState(() => localStorage.getItem(LS_URL) ?? "");
  const [urlDraft, setUrlDraft] = useState(() => localStorage.getItem(LS_URL) ?? "");
  const [models, setModels] = useState<string[]>([]);
  const [modelsState, setModelsState] = useState<"loading" | "ok" | "error">("loading");
  const [modelsError, setModelsError] = useState<string | null>(null);
  const [model, setModel] = useState(() => localStorage.getItem(LS_MODEL) ?? "");
  const [items, setItems] = useState<Item[]>([]);
  const [input, setInput] = useState("");
  const [pending, setPending] = useState(false);
  const [liveTools, setLiveTools] = useState<ToolCallView[]>([]);
  const [showCluster, setShowCluster] = useState(false);

  const nextId = useRef(1);
  const pendingRef = useRef(false);
  const abortRef = useRef<AbortController | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);

  // User's saved URL > server's configured COLDSTEEL_LLM_URL > documented default.
  const effectiveUrl = llmUrl || defaultLlmUrl || DEFAULT_LLM_URL;
  useEffect(() => {
    if (!llmUrl) setUrlDraft(defaultLlmUrl || DEFAULT_LLM_URL);
  }, [defaultLlmUrl, llmUrl]);

  const loadModels = useCallback(async (url: string) => {
    setModelsState("loading");
    setModelsError(null);
    try {
      const list = parseModels(await api.llmModels(url));
      if (list.length === 0) throw new Error("cluster returned no models");
      setModels(list);
      setModelsState("ok");
      setModel((cur) => (cur && list.includes(cur) ? cur : list[0]));
    } catch (err) {
      // Keep the known ColdSteel models selectable so a request can still be attempted.
      setModels(PREFERRED_MODELS);
      setModelsState("error");
      setModelsError(errorMessage(err));
      setModel((cur) => cur || PREFERRED_MODELS[0]);
    }
  }, []);

  useEffect(() => {
    void loadModels(effectiveUrl);
  }, [effectiveUrl, loadModels]);

  useEffect(() => {
    if (model) localStorage.setItem(LS_MODEL, model);
  }, [model]);

  // Live tool calls: ours while a turn is pending, otherwise an external MCP client's.
  useEffect(
    () =>
      onToolCall((payload, revision) => {
        const tool = normalizeToolCall(payload);
        if (pendingRef.current) setLiveTools((t) => [...t, tool]);
        else setItems((it) => [...it, { kind: "mcp", id: nextId.current++, tool, revision: revision ?? null }]);
      }),
    [onToolCall],
  );

  useEffect(() => {
    if (!draft) return;
    setInput(draft.text);
    inputRef.current?.focus();
  }, [draft]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [items, liveTools, pending]);

  const applyUrl = () => {
    const v = urlDraft.trim().replace(/\/+$/, "");
    if (!v) return;
    localStorage.setItem(LS_URL, v);
    if (v === effectiveUrl) void loadModels(v);
    setLlmUrl(v);
  };

  const send = async (text: string) => {
    const content = text.trim();
    if (!content || pendingRef.current || !model) return;
    const history: ChatMessage[] = [];
    for (const it of items) {
      if (it.kind === "user") history.push({ role: "user", content: it.text });
      else if (it.kind === "assistant" && it.text) history.push({ role: "assistant", content: it.text });
    }
    history.push({ role: "user", content });

    setItems((it) => [...it, { kind: "user", id: nextId.current++, text: content }]);
    setInput("");
    setLiveTools([]);
    setPending(true);
    pendingRef.current = true;
    const ctl = new AbortController();
    abortRef.current = ctl;
    try {
      const res = await api.chat(model, history, effectiveUrl, ctl.signal);
      const tools = Array.isArray(res.tool_calls) ? res.tool_calls.map(normalizeToolCall) : [];
      setItems((it) => [...it, { kind: "assistant", id: nextId.current++, text: typeof res.reply === "string" ? res.reply : "", tools, revision: typeof res.revision === "number" ? res.revision : null }]);
    } catch (err) {
      const aborted = err instanceof DOMException && err.name === "AbortError";
      setItems((it) => [
        ...it,
        {
          kind: "error",
          id: nextId.current++,
          text: aborted ? "Stopped waiting for the reply. Tool calls the model already made stay applied — use Undo to roll them back." : errorMessage(err),
        },
      ]);
    } finally {
      pendingRef.current = false;
      abortRef.current = null;
      setPending(false);
      setLiveTools([]);
      onTurnComplete();
    }
  };

  return (
    <div className="chat">
      <div className="chat-config">
        <div className="chat-model">
          <Cpu size={14} />
          <select value={model} onChange={(e) => setModel(e.target.value)} aria-label="Local LLM model">
            {models.length === 0 && <option value="">loading models…</option>}
            {models.map((m) => (
              <option key={m} value={m}>
                {m}
              </option>
            ))}
          </select>
          <button type="button" className="icon-btn" onClick={() => void loadModels(effectiveUrl)} title="Refresh model list" aria-label="Refresh model list">
            <RefreshCw size={14} className={modelsState === "loading" ? "spin" : ""} />
          </button>
          <button type="button" className={`icon-btn ${showCluster ? "is-on" : ""}`} onClick={() => setShowCluster((s) => !s)} title="LLM cluster URL" aria-label="LLM cluster settings" aria-expanded={showCluster}>
            <Server size={14} />
          </button>
        </div>
        {(showCluster || modelsState === "error") && (
          <div className="chat-cluster">
            <label className="mono" htmlFor="llm-url">
              cluster
            </label>
            <input
              id="llm-url"
              className="mono"
              type="url"
              value={urlDraft}
              spellCheck={false}
              placeholder={DEFAULT_LLM_URL}
              onChange={(e) => setUrlDraft(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && applyUrl()}
            />
            <button type="button" className="btn btn-sm" onClick={applyUrl}>
              Connect
            </button>
          </div>
        )}
        {modelsState === "error" && (
          <p className="warn-text">
            <AlertTriangle size={12} /> Couldn't list models from <span className="mono">{effectiveUrl}</span> ({modelsError}). Showing the known ColdSteel defaults.
          </p>
        )}
      </div>

      <div className="chat-scroll" ref={scrollRef}>
        {items.length === 0 && !pending && (
          <div className="chat-empty">
            <Bot size={22} />
            <p>
              Describe the change you want. The local model drives ColdSteel's MCP tools, and every mutation shows up here as a tool-call pill and live on the canvas.
            </p>
            <div className="starters">
              {STARTERS.map((s) => (
                <button key={s} type="button" className="starter" onClick={() => void send(s)} disabled={!model}>
                  {s}
                </button>
              ))}
            </div>
          </div>
        )}

        {items.map((it) => {
          if (it.kind === "user")
            return (
              <div key={it.id} className="msg msg-user">
                <User size={14} />
                <div className="bubble">{it.text}</div>
              </div>
            );
          if (it.kind === "assistant")
            return (
              <div key={it.id} className="msg msg-ai">
                <Bot size={14} />
                <div className="bubble">
                  {it.tools.length > 0 && (
                    <div className="pills">
                      {it.tools.map((t, i) => (
                        <ToolPill key={i} tool={t} />
                      ))}
                    </div>
                  )}
                  {it.text ? <div className="bubble-text">{it.text}</div> : <div className="muted small">(no text reply)</div>}
                  {it.revision !== null && <div className="bubble-foot mono">design rev {it.revision}</div>}
                </div>
              </div>
            );
          if (it.kind === "mcp")
            return (
              <div key={it.id} className="msg msg-mcp">
                <Server size={14} />
                <div className="bubble">
                  <div className="bubble-foot mono">external MCP client{it.revision !== null ? ` · rev ${it.revision}` : ""}</div>
                  <ToolPill tool={it.tool} />
                </div>
              </div>
            );
          return (
            <div key={it.id} className="msg msg-err">
              <AlertTriangle size={14} />
              <div className="bubble">{it.text}</div>
            </div>
          );
        })}

        {pending && (
          <div className="msg msg-ai">
            <Bot size={14} />
            <div className="bubble">
              {liveTools.length > 0 && (
                <div className="pills">
                  {liveTools.map((t, i) => (
                    <ToolPill key={i} tool={t} live={i === liveTools.length - 1} />
                  ))}
                </div>
              )}
              <div className="thinking mono">
                <span className="spinner" /> {model} is working…
              </div>
            </div>
          </div>
        )}
      </div>

      {items.length > 0 && (
        <div className="starters starters-row">
          {STARTERS.slice(0, 4).map((s) => (
            <button key={s} type="button" className="starter" onClick={() => setInput(s)} disabled={pending}>
              {s}
            </button>
          ))}
        </div>
      )}

      <form
        className="chat-input"
        onSubmit={(e) => {
          e.preventDefault();
          void send(input);
        }}
      >
        <textarea
          ref={inputRef}
          rows={2}
          value={input}
          placeholder='e.g. "Stretch the wheelbase to 72 inches and re-run DFM"'
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void send(input);
            }
          }}
        />
        <div className="chat-input-btns">
          {pending ? (
            <button type="button" className="btn btn-danger" onClick={() => abortRef.current?.abort()} title="Stop waiting for this reply">
              <Square size={14} />
            </button>
          ) : (
            <button type="submit" className="btn btn-primary" disabled={!input.trim() || !model} title="Send (Enter)">
              <Send size={14} />
            </button>
          )}
          <button type="button" className="icon-btn" onClick={() => setItems([])} disabled={pending || items.length === 0} title="Clear conversation" aria-label="Clear conversation">
            <Trash2 size={14} />
          </button>
        </div>
      </form>
    </div>
  );
}
