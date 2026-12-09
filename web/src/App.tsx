import { useCallback, useEffect, useMemo, useState, type CSSProperties } from "react";
import { Activity, ClipboardList, Cog, MessageSquare, PanelLeftClose, PanelLeftOpen, Radio, SlidersHorizontal, X } from "lucide-react";
import type { CamJobConfig, RenderMesh } from "./api/types";
import { buildSheetModel } from "./cam/normalize";
import { CamPanel, DEFAULT_CAM_CONFIG } from "./components/CamPanel";
import { ChatPanel } from "./components/ChatPanel";
import { ControlsPanel } from "./components/ControlsPanel";
import { DfmBomPanel } from "./components/DfmBomPanel";
import { useColdSteel } from "./state/useColdSteel";
import { tubeIdOf } from "./util/format";
import { Viewport3D } from "./viewport/Viewport3D";

type Tab = "chat" | "dfm" | "cam";

const CUT_COLORS: Record<CamJobConfig["process"], { hex: number; css: string }> = {
  laser: { hex: 0x22d3ee, css: "#22d3ee" },
  mill: { hex: 0x22d3ee, css: "#22d3ee" },
  plasma: { hex: 0xfb923c, css: "#fb923c" },
};

export function App() {
  const store = useColdSteel();
  const { state, health, wsStatus, updateConfig, refresh } = store;

  const [tab, setTab] = useState<Tab>("chat");
  const [leftOpen, setLeftOpen] = useState(true);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [camSheetView, setCamSheetView] = useState(false);
  const [camConfig, setCamConfig] = useState<CamJobConfig>(DEFAULT_CAM_CONFIG);
  const [chatDraft, setChatDraft] = useState<{ text: string; nonce: number } | null>(null);

  const cam = state?.cam_result ?? null;
  const sheet = useMemo(() => (cam ? buildSheetModel(cam, state?.scene.meshes ?? []) : null), [cam, state?.scene]);
  const cut = CUT_COLORS[camConfig.process];

  const meshIds = useMemo(() => new Set((state?.scene.meshes ?? []).map((m) => m.id)), [state?.scene]);

  const openTab = useCallback((next: Tab) => {
    setTab(next);
    // The CAM tab and the CAM sheet view travel together.
    if (next === "cam") setCamSheetView(true);
  }, []);

  // A CAM result arriving from anywhere (this tab, the chat, an external MCP client)
  // while the CAM tab is open should be visible straight away.
  useEffect(() => {
    if (cam && tab === "cam") setCamSheetView(true);
  }, [cam, tab]);

  const suppress = useCallback(
    (mesh: RenderMesh) => {
      const id = tubeIdOf(mesh);
      updateConfig((c) => {
        const o = c.overrides;
        if (o.custom_tubes.some((t) => t.id === id)) return { ...c, overrides: { ...o, custom_tubes: o.custom_tubes.filter((t) => t.id !== id) } };
        if (o.removed_tube_ids.includes(id)) return c;
        return { ...c, overrides: { ...o, removed_tube_ids: [...o.removed_tube_ids, id] } };
      });
    },
    [updateConfig],
  );

  const restore = useCallback(
    (id: string) => updateConfig((c) => ({ ...c, overrides: { ...c.overrides, removed_tube_ids: c.overrides.removed_tube_ids.filter((x) => x !== id) } })),
    [updateConfig],
  );

  const askAi = useCallback((mesh: RenderMesh) => {
    setChatDraft({ text: `About the ${mesh.kind} "${mesh.name}" (id ${mesh.id}, ${mesh.weldment}): `, nonce: Date.now() });
    setTab("chat");
  }, []);

  const runCam = useCallback(() => {
    setCamSheetView(true);
    void store.runCam(camConfig);
  }, [store, camConfig]);

  const dfm = state?.dfm;
  const dfmStatus = dfm ? (dfm.counts.error > 0 ? "err" : dfm.counts.warning > 0 ? "warn" : "ok") : null;

  return (
    <div className={`app ${leftOpen ? "" : "left-closed"}`} style={{ "--cut": cut.css } as CSSProperties}>
      <header className="topbar">
        <button type="button" className="icon-btn" onClick={() => setLeftOpen((o) => !o)} title={leftOpen ? "Hide parametric controls" : "Show parametric controls"} aria-label="Toggle controls panel">
          {leftOpen ? <PanelLeftClose size={16} /> : <PanelLeftOpen size={16} />}
        </button>
        <div className="brand">
          <svg viewBox="0 0 32 32" width="22" height="22" aria-hidden="true">
            <path d="M5 24 L16 5 L27 24 Z" fill="none" stroke="#38bdf8" strokeWidth="3" strokeLinejoin="round" />
            <path d="M10.5 24 L16 14.5 L21.5 24" fill="none" stroke="#64748b" strokeWidth="2" strokeLinejoin="round" />
            <circle cx="16" cy="24" r="2.6" fill="#f59e0b" />
          </svg>
          <span className="brand-name">
            Cold<b>Steel</b>
          </span>
          <span className="brand-sub">parametric tube-frame CAD/CAM</span>
        </div>
        {state && (
          <div className="design mono" title="Current design">
            <span className="design-name">{state.config.name || state.design_name}</span>
            <span>
              {state.config.wheelbase_length}″ × {state.config.wheelbase_width}″
            </span>
            <span>{state.config.material}</span>
            {dfm && <span>{dfm.total_weight_lb.toFixed(1)} lb</span>}
          </div>
        )}
        <span className="spacer" />
        <div className="status mono">
          <span className={`dot-pill ${wsStatus === "open" ? "is-ok" : wsStatus === "connecting" ? "is-warn" : "is-err"}`} title="Live WebSocket sync: chat and external MCP edits appear without reload">
            <Radio size={12} /> {wsStatus === "open" ? "live" : wsStatus === "connecting" ? "connecting" : "offline"}
          </span>
          <span className={`dot-pill ${health ? (health.camlib_enabled ? "is-ok" : "is-warn") : "is-err"}`} title={health ? `coldsteel-server ${health.version} · LLM ${health.llm_url}` : "coldsteel-server not reachable"}>
            <Activity size={12} /> {health ? `server ${health.version}${health.camlib_enabled ? " · camlib" : " · no camlib"}` : "server down"}
          </span>
          <span className="dot-pill">rev {state?.revision ?? "–"}</span>
        </div>
      </header>

      <aside className="left" aria-label="Parametric controls" hidden={!leftOpen}>
        <div className="panel-title">
          <SlidersHorizontal size={14} /> Parametric Controls
        </div>
        {state ? (
          <ControlsPanel
            config={state.config}
            materials={state.materials}
            canUndo={state.can_undo}
            canRedo={state.can_redo}
            syncing={store.syncing}
            updateConfig={updateConfig}
            onUndo={store.undo}
            onRedo={store.redo}
            onReset={store.reset}
            onSelect={setSelectedId}
          />
        ) : (
          <Waiting error={store.loadError} />
        )}
      </aside>

      <main className="center">
        <Viewport3D
          scene={state?.scene ?? null}
          config={state?.config ?? null}
          revision={state?.revision ?? null}
          sheet={sheet}
          cutColor={cut.hex}
          camSheetView={camSheetView}
          onCamSheetView={setCamSheetView}
          selectedId={selectedId}
          onSelect={setSelectedId}
          onSuppress={suppress}
          onRestore={restore}
          onAskAi={askAi}
        />
      </main>

      <aside className="right" aria-label="Chat, DFM and CAM">
        <div className="tabs" role="tablist">
          <button type="button" role="tab" aria-selected={tab === "chat"} className={tab === "chat" ? "is-on" : ""} onClick={() => openTab("chat")}>
            <MessageSquare size={14} /> AI Chat
          </button>
          <button type="button" role="tab" aria-selected={tab === "dfm"} className={tab === "dfm" ? "is-on" : ""} onClick={() => openTab("dfm")}>
            <ClipboardList size={14} /> DFM · BOM · RFQ
            {dfmStatus && <i className={`tab-dot tab-dot-${dfmStatus}`} />}
          </button>
          <button type="button" role="tab" aria-selected={tab === "cam"} className={tab === "cam" ? "is-on" : ""} onClick={() => openTab("cam")}>
            <Cog size={14} /> CAM
            {cam && <i className={`tab-dot tab-dot-${cam.released ? "ok" : "err"}`} />}
          </button>
        </div>

        {/* Panels stay mounted so chat history and form state survive tab switches. */}
        <div className="tab-pane" hidden={tab !== "chat"}>
          <ChatPanel draft={chatDraft} defaultLlmUrl={health?.llm_url ?? null} onToolCall={store.onToolCall} onTurnComplete={() => void refresh()} />
        </div>
        <div className="tab-pane" hidden={tab !== "dfm"}>
          {state ? <DfmBomPanel dfm={state.dfm} designName={state.config.name || state.design_name} hasCam={cam !== null} meshIds={meshIds} onSelect={setSelectedId} /> : <Waiting error={store.loadError} />}
        </div>
        <div className="tab-pane" hidden={tab !== "cam"}>
          <CamPanel
            config={camConfig}
            onConfig={setCamConfig}
            result={cam}
            sheet={sheet}
            running={store.camRunning}
            error={store.camError}
            camlibEnabled={health ? health.camlib_enabled : null}
            designName={state?.config.name || state?.design_name || "coldsteel"}
            sheetGroups={state?.sheet_groups ?? []}
            sheetParts={state?.sheet_parts ?? []}
            selectedId={selectedId}
            onSelect={setSelectedId}
            onRun={runCam}
          />
        </div>
      </aside>

      <div className="toasts" aria-live="polite">
        {store.toasts.map((t) => (
          <div key={t.id} className={`toast toast-${t.tone}`}>
            <span>{t.text}</span>
            <button type="button" className="icon-btn" onClick={() => store.dismissToast(t.id)} aria-label="Dismiss">
              <X size={13} />
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}

function Waiting({ error }: { error: string | null }) {
  return (
    <div className="waiting">
      <span className="spinner" />
      <b>Connecting to coldsteel-server…</b>
      <p className="mono">{error ?? "GET /api/state"}</p>
      <p className="hint">
        Start it with <span className="mono">cargo run -p coldsteel-server</span> (default <span className="mono">127.0.0.1:3847</span>). This page retries on its own.
      </p>
    </div>
  );
}
