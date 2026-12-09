import { useEffect, useMemo, useRef, useState } from "react";
import { Box, Eye, EyeOff, Layers, Maximize, MessageSquare, RotateCcw, Scan, Spline, Trash2, X, CircleDot, PanelRightClose, PanelRightOpen } from "lucide-react";
import type { FrameConfig, RenderMesh, SceneCapture } from "../api/types";
import type { SheetModel } from "../cam/normalize";
import { CamSheetSvg } from "../components/CamSheetSvg";
import { metadataRows, tubeIdOf } from "../util/format";
import { ViewportEngine, type Backend, type ViewOptions, type ViewPreset } from "./engine";

interface Props {
  scene: SceneCapture | null;
  config: FrameConfig | null;
  revision: number | null;
  sheet: SheetModel | null;
  /** Toolpath colour for the 3D overlay: cyan (laser / mill) or orange (plasma). */
  cutColor: number;
  camSheetView: boolean;
  onCamSheetView: (on: boolean) => void;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onSuppress: (mesh: RenderMesh) => void;
  onRestore: (id: string) => void;
  onAskAi: (mesh: RenderMesh) => void;
}

const PRESETS: { id: ViewPreset; label: string; title: string }[] = [
  { id: "iso", label: "ISO", title: "Isometric (front-left, above)" },
  { id: "top", label: "TOP", title: "Plan view, +X up" },
  { id: "side", label: "SIDE", title: "Side elevation, +X to the right" },
  { id: "front", label: "FRONT", title: "Front elevation" },
  { id: "fit", label: "FIT", title: "Fit everything in view" },
];

export function Viewport3D(props: Props) {
  const { scene, config, revision, sheet, cutColor, camSheetView, onCamSheetView, selectedId, onSelect, onSuppress, onRestore, onAskAi } = props;

  const hostRef = useRef<HTMLDivElement | null>(null);
  const engineRef = useRef<ViewportEngine | null>(null);
  const fpsRef = useRef<HTMLSpanElement | null>(null);
  const triRef = useRef<HTMLSpanElement | null>(null);
  const tipRef = useRef<HTMLDivElement | null>(null);

  const [backend, setBackend] = useState<Backend | null>(null);
  const [backendNote, setBackendNote] = useState<string | null>(null);
  const [initError, setInitError] = useState<string | null>(null);
  const [options, setOptions] = useState<ViewOptions>({ tires: true, centerlines: false, xray: false });
  const [hidden, setHidden] = useState<Set<string>>(() => new Set());
  const [hoverId, setHoverId] = useState<string | null>(null);
  const [anchor, setAnchor] = useState<{ id: string; x: number; y: number } | null>(null);
  const [sheetDock, setSheetDock] = useState<"inset" | "wide" | "hidden">("inset");
  /** Snapshot of the inspected part, kept after suppression so it can be restored in place. */
  const [inspected, setInspected] = useState<RenderMesh | null>(null);

  // Latest callbacks for the long-lived engine.
  const cb = useRef({ onSelect });
  cb.current = { onSelect };

  // ---- engine lifecycle
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let cancelled = false;
    let engine: ViewportEngine | null = null;
    ViewportEngine.create(host, {
      onHover: (id, x, y) => {
        setHoverId(id);
        const tip = tipRef.current;
        if (tip && id) {
          const r = host.getBoundingClientRect();
          tip.style.transform = `translate(${Math.round(x - r.left + 14)}px, ${Math.round(y - r.top + 14)}px)`;
        }
      },
      onPick: (id, x, y) => {
        const r = host.getBoundingClientRect();
        setAnchor(id ? { id, x: x - r.left, y: y - r.top } : null);
        cb.current.onSelect(id);
      },
      onStats: ({ fps, triangles }) => {
        if (fpsRef.current) fpsRef.current.textContent = String(fps);
        if (triRef.current) triRef.current.textContent = triangles.toLocaleString();
      },
    })
      .then((e) => {
        if (cancelled) {
          e.dispose();
          return;
        }
        engine = e;
        engineRef.current = e;
        setBackend(e.backend);
        setBackendNote(e.backendNote);
      })
      .catch((err) => !cancelled && setInitError(err instanceof Error ? err.message : String(err)));
    return () => {
      cancelled = true;
      engine?.dispose();
      engineRef.current = null;
    };
  }, []);

  // ---- push React state into the engine (each effect also re-runs once the engine exists)
  useEffect(() => {
    if (scene) engineRef.current?.setScene(scene);
  }, [scene, backend]);

  useEffect(() => {
    engineRef.current?.setOptions(options);
  }, [options, backend, scene]);

  useEffect(() => {
    engineRef.current?.setHiddenWeldments(hidden);
  }, [hidden, backend, scene]);

  useEffect(() => {
    engineRef.current?.setSelection(selectedId);
  }, [selectedId, backend, scene]);

  const show3dSheet = camSheetView && sheet !== null;
  const framedSheet = useRef(false);
  useEffect(() => {
    const engine = engineRef.current;
    if (!engine) return;
    engine.setCamSheet(show3dSheet ? sheet : null, cutColor);
    // Re-frame once each time the sheet appears or disappears, not on every re-nest.
    if (framedSheet.current !== show3dSheet) {
      framedSheet.current = show3dSheet;
      engine.view("fit");
    }
  }, [show3dSheet, sheet, cutColor, backend, scene]);

  // ---- derived
  const meshById = useMemo(() => {
    const map = new Map<string, RenderMesh>();
    for (const m of scene?.meshes ?? []) map.set(m.id, m);
    return map;
  }, [scene]);

  const weldments = useMemo(() => {
    const map = new Map<string, { color: string; count: number }>();
    for (const m of scene?.meshes ?? []) {
      if (m.kind === "tire_ghost" || m.category === "tire" || !m.weldment) continue;
      const cur = map.get(m.weldment);
      if (cur) cur.count += 1;
      else map.set(m.weldment, { color: m.color_hex, count: 1 });
    }
    return [...map.entries()];
  }, [scene]);

  // Keep the inspected snapshot in step with selection and with fresh geometry.
  useEffect(() => {
    if (!selectedId) {
      setInspected(null);
      return;
    }
    const live = meshById.get(selectedId);
    if (live) setInspected(live);
    else setInspected((prev) => (prev && prev.id === selectedId ? prev : null));
  }, [selectedId, meshById]);

  const removedIds = config?.overrides.removed_tube_ids ?? [];
  const customIds = useMemo(() => new Set((config?.overrides.custom_tubes ?? []).map((t) => t.id)), [config]);
  const hoverMesh = hoverId ? meshById.get(hoverId) : undefined;
  const inspectedLive = inspected ? meshById.has(inspected.id) : false;
  const inspectedSuppressed = inspected ? removedIds.includes(tubeIdOf(inspected)) : false;
  const inspectedIsCustom = inspected ? customIds.has(tubeIdOf(inspected)) : false;
  const rows = useMemo(() => metadataRows(inspected?.metadata), [inspected]);

  const toggle = (key: keyof ViewOptions) => setOptions((o) => ({ ...o, [key]: !o[key] }));
  const toggleWeldment = (name: string) =>
    setHidden((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });

  const cardStyle = useMemo(() => {
    const host = hostRef.current;
    // Only a click in the viewport anchors the card; selections made elsewhere (DFM issue,
    // custom-tube list, CAM sheet) dock it top-left, clear of the CAM sheet viewer.
    if (!anchor || !host || anchor.id !== selectedId) return { left: 12, top: 60 };
    const W = 300;
    const H = 320;
    return {
      left: Math.max(8, Math.min(anchor.x + 18, host.clientWidth - W - 8)),
      top: Math.max(56, Math.min(anchor.y - 20, host.clientHeight - H - 8)),
    };
  }, [anchor, selectedId]);

  return (
    <div className="viewport">
      <div ref={hostRef} className="viewport-host" />

      {/* ------------------------------------------------ toolbar */}
      <div className="vp-toolbar">
        <div className="seg">
          {PRESETS.map((p) => (
            <button key={p.id} type="button" className="seg-btn mono" title={p.title} onClick={() => engineRef.current?.view(p.id)}>
              {p.id === "fit" ? <Maximize size={12} /> : null}
              {p.label}
            </button>
          ))}
        </div>
        <div className="seg">
          <button type="button" className={`seg-btn ${options.tires ? "is-on" : ""}`} aria-pressed={options.tires} onClick={() => toggle("tires")} title="Show 19″ × 9″ reference tire ghosts">
            <CircleDot size={13} /> Tires
          </button>
          <button type="button" className={`seg-btn ${options.centerlines ? "is-on" : ""}`} aria-pressed={options.centerlines} onClick={() => toggle("centerlines")} title="Overlay exact tube centerlines incl. bend arcs">
            <Spline size={13} /> Centerlines
          </button>
          <button type="button" className={`seg-btn ${options.xray ? "is-on" : ""}`} aria-pressed={options.xray} onClick={() => toggle("xray")} title="Ghost the removable roll cage">
            <Scan size={13} /> Roll Cage X-Ray
          </button>
          <button
            type="button"
            className={`seg-btn ${camSheetView ? "is-on is-amber" : ""}`}
            aria-pressed={camSheetView}
            onClick={() => onCamSheetView(!camSheetView)}
            title={sheet ? "Show the nested sheet + camlib toolpath" : "Run a CAM job first (CAM tab) to populate the sheet"}
          >
            <Layers size={13} /> CAM Sheet View
          </button>
        </div>
      </div>

      {/* ------------------------------------------------ status badges */}
      <div className="vp-badges mono">
        {backend ? (
          <span className={`badge ${backend === "WebGPU" ? "badge-ok" : "badge-sky"}`} title={backend === "WebGL2" && backendNote ? `WebGL2 fallback: ${backendNote}` : "Renderer backend"}>
            <Box size={11} /> {backend}
          </span>
        ) : (
          <span className="badge">{initError ? "no renderer" : "init…"}</span>
        )}
        <span className="badge">
          <span ref={fpsRef}>–</span> fps
        </span>
        <span className="badge">
          <span ref={triRef}>–</span> tris
        </span>
        <span className="badge badge-amber">rev {revision ?? "–"}</span>
      </div>

      <div className="vp-axes mono">
        <span style={{ color: "#f87171" }}>X fwd</span>
        <span style={{ color: "#4ade80" }}>Y left</span>
        <span style={{ color: "#60a5fa" }}>Z up</span>
        <span className="muted">in · 12″ grid @ Z0</span>
      </div>

      {/* ------------------------------------------------ weldment legend */}
      {weldments.length > 0 && (
        <div className="vp-legend">
          {weldments.map(([name, w]) => {
            const off = hidden.has(name);
            return (
              <button key={name} type="button" className={`legend-row ${off ? "is-off" : ""}`} onClick={() => toggleWeldment(name)} title={off ? "Show weldment" : "Hide weldment"}>
                <i style={{ background: w.color }} />
                <span>{name}</span>
                <span className="mono muted">{w.count}</span>
                {off ? <EyeOff size={12} /> : <Eye size={12} />}
              </button>
            );
          })}
        </div>
      )}

      {/* ------------------------------------------------ hover tip */}
      <div ref={tipRef} className="vp-tip" style={{ display: hoverMesh && hoverMesh.id !== inspected?.id ? "block" : "none" }}>
        {hoverMesh && (
          <>
            <b>{hoverMesh.name}</b>
            <span className="mono muted">{hoverMesh.id}</span>
          </>
        )}
      </div>

      {/* ------------------------------------------------ inspect card */}
      {inspected && (
        <div className="hud-card" style={cardStyle}>
          <div className="hud-head">
            <i style={{ background: inspected.color_hex }} />
            <div className="hud-title">
              <b>{inspected.name}</b>
              <span className="mono">{inspected.id}</span>
            </div>
            <button type="button" className="icon-btn" onClick={() => onSelect(null)} aria-label="Close inspector">
              <X size={14} />
            </button>
          </div>
          <div className="hud-tags">
            <span className="tag">{inspected.kind}</span>
            <span className="tag">{inspected.weldment || "—"}</span>
            {inspected.category && <span className="tag">{inspected.category}</span>}
            {inspectedIsCustom && <span className="tag tag-amber">custom</span>}
            {!inspectedLive && <span className="tag tag-red">suppressed</span>}
          </div>
          {rows.length > 0 ? (
            <dl className="hud-meta mono">
              {rows.map((r) => (
                <div key={r.key}>
                  <dt>{r.label}</dt>
                  <dd>{r.value}</dd>
                </div>
              ))}
            </dl>
          ) : (
            <p className="muted small">No metadata reported for this part.</p>
          )}
          <div className="hud-actions">
            {inspected.kind === "tube" &&
              (inspectedSuppressed ? (
                <button type="button" className="btn btn-sm btn-ok" onClick={() => onRestore(tubeIdOf(inspected))}>
                  <RotateCcw size={13} /> Restore tube
                </button>
              ) : inspectedLive ? (
                <button type="button" className="btn btn-sm btn-danger" onClick={() => onSuppress(inspected)}>
                  <Trash2 size={13} /> {inspectedIsCustom ? "Delete custom tube" : "Suppress tube"}
                </button>
              ) : null)}
            <button type="button" className="btn btn-sm btn-primary" onClick={() => onAskAi(inspected)}>
              <MessageSquare size={13} /> Ask AI
            </button>
          </div>
        </div>
      )}

      {/* ------------------------------------------------ 2D CAM sheet dock */}
      {camSheetView && (
        <div className={`vp-sheet vp-sheet-${sheet ? sheetDock : "inset"}`}>
          <div className="vp-sheet-head">
            <Layers size={13} />
            <span>CAM sheet · camlib toolpath</span>
            {sheet && (
              <span className="mono muted">
                {sheet.parts.length} parts · {(sheet.cutLengthMm / 1000).toFixed(2)} m cut
              </span>
            )}
            <span className="spacer" />
            {sheet && (
              <button type="button" className="icon-btn" title={sheetDock === "wide" ? "Shrink" : "Expand"} onClick={() => setSheetDock((d) => (d === "wide" ? "inset" : "wide"))}>
                {sheetDock === "wide" ? <PanelRightClose size={14} /> : <PanelRightOpen size={14} />}
              </button>
            )}
            {sheet && (
              <button type="button" className="icon-btn" title={sheetDock === "hidden" ? "Show 2D sheet" : "Collapse (keep 3D sheet)"} onClick={() => setSheetDock((d) => (d === "hidden" ? "inset" : "hidden"))}>
                {sheetDock === "hidden" ? <Eye size={14} /> : <EyeOff size={14} />}
              </button>
            )}
            <button type="button" className="icon-btn" title="Close CAM sheet view" onClick={() => onCamSheetView(false)}>
              <X size={14} />
            </button>
          </div>
          {sheet ? (
            sheetDock !== "hidden" && <CamSheetSvg model={sheet} highlightId={selectedId} onPickPart={(id) => meshById.has(id) && onSelect(id)} />
          ) : (
            <p className="vp-sheet-empty">
              No CAM result yet. Open the <b>CAM</b> tab and run <b>Nest &amp; Generate Verified G-Code</b> to see the nested sheet and toolpath here and in 3D.
            </p>
          )}
        </div>
      )}

      {initError && (
        <div className="vp-overlay">
          <b>3D viewport could not start</b>
          <span className="mono">{initError}</span>
        </div>
      )}
      {!initError && !scene && <div className="vp-overlay muted">Waiting for geometry from coldsteel-server…</div>}
    </div>
  );
}
