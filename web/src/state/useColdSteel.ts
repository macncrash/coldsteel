import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, connectLive, errorMessage, looksLikeCamResult, looksLikeState, type WsStatus } from "../api/client";
import type { AppState, CamJobConfig, CamJobResult, FrameConfig, Health, Json } from "../api/types";
import { normalizeConfig } from "../api/types";

const CONFIG_DEBOUNCE_MS = 160;

export interface Toast {
  id: number;
  tone: "error" | "info" | "ok";
  text: string;
}

export interface ColdSteelStore {
  state: AppState | null;
  health: Health | null;
  wsStatus: WsStatus;
  /** Set while the initial state has not loaded (server down / still starting). */
  loadError: string | null;
  /** A config edit is debouncing or in flight. */
  syncing: boolean;
  camRunning: boolean;
  camError: string | null;
  toasts: Toast[];
  /** Optimistically edit the FrameConfig; sent as a debounced `POST /api/config`. */
  updateConfig: (mutate: (cfg: FrameConfig) => FrameConfig) => void;
  undo: () => void;
  redo: () => void;
  reset: () => void;
  runCam: (cfg: CamJobConfig) => Promise<CamJobResult | null>;
  refresh: () => Promise<void>;
  /** Subscribe to live `chat_tool_call` WebSocket events. Returns an unsubscribe fn. */
  onToolCall: (listener: (payload: Json, revision: number | undefined) => void) => () => void;
  toast: (tone: Toast["tone"], text: string) => void;
  dismissToast: (id: number) => void;
}

export function useColdSteel(): ColdSteelStore {
  const [state, setState] = useState<AppState | null>(null);
  const [health, setHealth] = useState<Health | null>(null);
  const [wsStatus, setWsStatus] = useState<WsStatus>("connecting");
  const [loadError, setLoadError] = useState<string | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [camRunning, setCamRunning] = useState(false);
  const [camError, setCamError] = useState<string | null>(null);
  const [toasts, setToasts] = useState<Toast[]>([]);

  const stateRef = useRef<AppState | null>(null);
  const editTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const editSeq = useRef(0); // bumped on every local edit
  const ackSeq = useRef(0); // last edit sequence the server has answered
  const toastId = useRef(0);
  const toolListeners = useRef(new Set<(payload: Json, revision: number | undefined) => void>());
  const refreshInFlight = useRef<Promise<void> | null>(null);

  const dismissToast = useCallback((id: number) => setToasts((t) => t.filter((x) => x.id !== id)), []);
  const toast = useCallback(
    (tone: Toast["tone"], text: string) => {
      const id = ++toastId.current;
      setToasts((t) => [...t.slice(-3), { id, tone, text }]);
      setTimeout(() => dismissToast(id), tone === "error" ? 9000 : 4000);
    },
    [dismissToast],
  );

  const hasLocalEdit = () => editSeq.current !== ackSeq.current;

  /** Merge a server snapshot. `force` bypasses the stale-revision guard (own responses, reconnects). */
  const applyServer = useCallback((next: AppState, force: boolean) => {
    const cur = stateRef.current;
    if (!force && cur && typeof next.revision === "number" && next.revision < cur.revision) return;
    // Never yank a slider out from under the user: keep their un-acked config on top.
    const merged: AppState = cur && hasLocalEdit() ? { ...next, config: cur.config } : next;
    stateRef.current = merged;
    setState(merged);
    setLoadError(null);
  }, []);

  const refresh = useCallback(async () => {
    if (refreshInFlight.current) return refreshInFlight.current;
    const p = (async () => {
      try {
        applyServer(await api.state(), true);
      } catch (err) {
        if (!stateRef.current) setLoadError(errorMessage(err));
      } finally {
        refreshInFlight.current = null;
      }
    })();
    refreshInFlight.current = p;
    return p;
  }, [applyServer]);

  // Initial load, with retry while the Rust server is still coming up.
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const tick = async () => {
      if (cancelled) return;
      if (!stateRef.current) await refresh();
      api
        .health()
        .then((h) => !cancelled && setHealth(h))
        .catch(() => !cancelled && setHealth(null));
      if (!cancelled) timer = setTimeout(tick, stateRef.current ? 30_000 : 2500);
    };
    void tick();
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [refresh]);

  // Live sync.
  useEffect(() => {
    const sock = connectLive(
      (ev) => {
        if (ev.type === "state_updated") {
          if (looksLikeState(ev.payload)) {
            const s = ev.payload as unknown as AppState;
            applyServer({ ...s, config: normalizeConfig(s.config), cam_result: s.cam_result ?? null, revision: s.revision ?? ev.revision ?? 0 }, false);
          } else {
            void refresh();
          }
        } else if (ev.type === "cam_updated") {
          const cur = stateRef.current;
          if (cur && looksLikeCamResult(ev.payload)) {
            const merged = { ...cur, cam_result: ev.payload as unknown as CamJobResult };
            stateRef.current = merged;
            setState(merged);
          } else {
            void refresh();
          }
        } else if (ev.type === "chat_tool_call") {
          for (const l of toolListeners.current) l(ev.payload ?? null, ev.revision);
        }
      },
      (status) => {
        setWsStatus(status);
        // Anything may have happened while we were disconnected.
        if (status === "open" && stateRef.current) void refresh();
      },
    );
    return () => sock.close();
  }, [applyServer, refresh]);

  const flushConfig = useCallback(async () => {
    editTimer.current = null;
    const cur = stateRef.current;
    if (!cur) return;
    const seq = editSeq.current;
    try {
      const next = await api.setConfig(cur.config);
      if (seq === editSeq.current) {
        ackSeq.current = seq;
        setSyncing(false);
        applyServer(next, true);
      }
      // else: a newer edit is queued; its response will supersede this one.
    } catch (err) {
      if (seq !== editSeq.current) return;
      ackSeq.current = seq;
      setSyncing(false);
      toast("error", `Config rejected: ${errorMessage(err)}`);
      // Roll back to whatever the server actually holds.
      refreshInFlight.current = null;
      await refresh();
    }
  }, [applyServer, refresh, toast]);

  const updateConfig = useCallback(
    (mutate: (cfg: FrameConfig) => FrameConfig) => {
      const cur = stateRef.current;
      if (!cur) return;
      const nextCfg = mutate(cur.config);
      if (nextCfg === cur.config) return;
      const merged = { ...cur, config: nextCfg };
      stateRef.current = merged;
      setState(merged);
      editSeq.current += 1;
      setSyncing(true);
      if (editTimer.current) clearTimeout(editTimer.current);
      editTimer.current = setTimeout(() => void flushConfig(), CONFIG_DEBOUNCE_MS);
    },
    [flushConfig],
  );

  const historyOp = useCallback(
    (op: "undo" | "redo" | "reset") => {
      // Drop any un-sent slider edit: the history operation wins.
      if (editTimer.current) {
        clearTimeout(editTimer.current);
        editTimer.current = null;
      }
      ackSeq.current = editSeq.current;
      setSyncing(false);
      api[op]()
        .then((res) => {
          if (looksLikeState(res)) applyServer({ ...res, config: normalizeConfig(res.config), cam_result: res.cam_result ?? null }, true);
          else {
            refreshInFlight.current = null;
            return refresh();
          }
        })
        .catch((err) => toast("error", `${op} failed: ${errorMessage(err)}`));
    },
    [applyServer, refresh, toast],
  );

  const runCam = useCallback(
    async (cfg: CamJobConfig) => {
      setCamRunning(true);
      setCamError(null);
      try {
        const result = await api.camRun(cfg);
        const cur = stateRef.current;
        if (cur && looksLikeCamResult(result)) {
          const merged = { ...cur, cam_result: result };
          stateRef.current = merged;
          setState(merged);
        }
        return result;
      } catch (err) {
        setCamError(errorMessage(err));
        return null;
      } finally {
        setCamRunning(false);
      }
    },
    [],
  );

  const onToolCall = useCallback((listener: (payload: Json, revision: number | undefined) => void) => {
    toolListeners.current.add(listener);
    return () => {
      toolListeners.current.delete(listener);
    };
  }, []);

  const undo = useCallback(() => historyOp("undo"), [historyOp]);
  const redo = useCallback(() => historyOp("redo"), [historyOp]);
  const reset = useCallback(() => historyOp("reset"), [historyOp]);

  return useMemo(
    () => ({ state, health, wsStatus, loadError, syncing, camRunning, camError, toasts, updateConfig, undo, redo, reset, runCam, refresh, onToolCall, toast, dismissToast }),
    [state, health, wsStatus, loadError, syncing, camRunning, camError, toasts, updateConfig, undo, redo, reset, runCam, refresh, onToolCall, toast, dismissToast],
  );
}
