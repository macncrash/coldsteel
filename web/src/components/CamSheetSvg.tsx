import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Maximize2 } from "lucide-react";
import type { Pt, SheetModel } from "../cam/normalize";
import { MM_PER_IN } from "../cam/normalize";

interface ViewBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface Props {
  model: SheetModel;
  className?: string;
  /** Highlight a placed part (matches a scene mesh id). */
  highlightId?: string | null;
  onPickPart?: (id: string) => void;
}

function fullView(m: SheetModel): ViewBox {
  const pad = Math.max(m.widthMm, m.heightMm) * 0.04;
  return { x: -pad, y: -pad, w: m.widthMm + pad * 2, h: m.heightMm + pad * 2 };
}

function polyPath(pts: Pt[], H: number): string {
  let d = "";
  for (let i = 0; i < pts.length; i++) d += `${i === 0 ? "M" : "L"}${pts[i][0].toFixed(3)} ${(H - pts[i][1]).toFixed(3)}`;
  return d + "Z";
}

/**
 * Zoomable / pannable 2D view of the nested sheet: sheet edge, placed part outlines with
 * bolt holes, and the camlib toolpath colour-coded by motion kind. Model space is mm with
 * Y up (machine convention); SVG Y is flipped here once, in `H - y`.
 */
export function CamSheetSvg({ model, className, highlightId, onPickPart }: Props) {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const [view, setView] = useState<ViewBox>(() => fullView(model));
  const [show, setShow] = useState({ rapid: true, parts: true, labels: true });
  const [cursor, setCursor] = useState<Pt | null>(null);
  const drag = useRef<{ px: number; py: number; view: ViewBox } | null>(null);
  const H = model.heightMm;

  // Re-frame whenever the sheet itself changes size.
  useEffect(() => {
    setView(fullView(model));
  }, [model.widthMm, model.heightMm]); // eslint-disable-line react-hooks/exhaustive-deps

  const paths = useMemo(() => {
    const acc = { rapid: "", cut: "", lead: "" };
    for (const s of model.segs) {
      acc[s.kind] += `M${s.a[0].toFixed(3)} ${(H - s.a[1]).toFixed(3)}L${s.b[0].toFixed(3)} ${(H - s.b[1]).toFixed(3)}`;
    }
    return acc;
  }, [model.segs, H]);

  const partPaths = useMemo(
    () =>
      model.parts.map((p) => {
        let cx = 0;
        let cy = 0;
        for (const [x, y] of p.outline) {
          cx += x;
          cy += y;
        }
        const n = Math.max(1, p.outline.length);
        return { id: p.id, plateId: p.plateId, meshIds: p.meshIds, name: p.name, d: polyPath(p.outline, H) + p.holes.map((h) => polyPath(h, H)).join(""), cx: cx / n, cy: H - cy / n };
      }),
    [model.parts, H],
  );

  /** Client pixel -> SVG user space, honouring preserveAspectRatio letterboxing. */
  const toUser = useCallback((clientX: number, clientY: number, vb: ViewBox): Pt => {
    const el = svgRef.current;
    if (!el) return [0, 0];
    const r = el.getBoundingClientRect();
    const scale = Math.min(r.width / vb.w, r.height / vb.h) || 1;
    const ox = (r.width - vb.w * scale) / 2;
    const oy = (r.height - vb.h * scale) / 2;
    return [vb.x + (clientX - r.left - ox) / scale, vb.y + (clientY - r.top - oy) / scale];
  }, []);

  // Wheel zoom about the cursor. Needs a non-passive listener to stop page scroll.
  useEffect(() => {
    const el = svgRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      setView((vb) => {
        const factor = Math.exp(Math.max(-1, Math.min(1, e.deltaY / 240)) * 0.6);
        const full = fullView(model);
        const w = Math.max(full.w / 400, Math.min(full.w * 4, vb.w * factor));
        const k = w / vb.w;
        const [ux, uy] = toUser(e.clientX, e.clientY, vb);
        return { x: ux - (ux - vb.x) * k, y: uy - (uy - vb.y) * k, w, h: vb.h * k };
      });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [model, toUser]);

  const onPointerDown = (e: React.PointerEvent<SVGSVGElement>) => {
    if (e.button !== 0 && e.button !== 1) return;
    drag.current = { px: e.clientX, py: e.clientY, view };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const onPointerMove = (e: React.PointerEvent<SVGSVGElement>) => {
    const [ux, uy] = toUser(e.clientX, e.clientY, view);
    setCursor([ux, H - uy]);
    const d = drag.current;
    if (!d) return;
    const r = e.currentTarget.getBoundingClientRect();
    const scale = Math.min(r.width / d.view.w, r.height / d.view.h) || 1;
    setView({ ...d.view, x: d.view.x - (e.clientX - d.px) / scale, y: d.view.y - (e.clientY - d.py) / scale });
  };
  const endDrag = (e: React.PointerEvent<SVGSVGElement>) => {
    drag.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId);
  };

  const fontSize = view.w / 70;
  const pierceR = Math.max(view.w / 380, 0.4);
  const zoomPct = Math.round((fullView(model).w / view.w) * 100);
  const empty = model.parts.length === 0 && model.segs.length === 0;

  return (
    <div className={`sheet ${className ?? ""}`}>
      <svg
        ref={svgRef}
        className="sheet-svg"
        viewBox={`${view.x} ${view.y} ${view.w} ${view.h}`}
        preserveAspectRatio="xMidYMid meet"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onPointerLeave={() => setCursor(null)}
        onDoubleClick={() => setView(fullView(model))}
        role="img"
        aria-label="Nested sheet and toolpath preview"
      >
        <title>Scroll to zoom · drag to pan · double-click to fit</title>
        <defs>
          <pattern id="sheet-grid" width={MM_PER_IN * 6} height={MM_PER_IN * 6} patternUnits="userSpaceOnUse">
            <path d={`M ${MM_PER_IN * 6} 0 L 0 0 0 ${MM_PER_IN * 6}`} fill="none" stroke="#1f2a3d" strokeWidth="1" vectorEffect="non-scaling-stroke" />
          </pattern>
        </defs>
        <rect x={0} y={0} width={model.widthMm} height={model.heightMm} fill="#141c2b" />
        <rect x={0} y={0} width={model.widthMm} height={model.heightMm} fill="url(#sheet-grid)" />
        <rect x={0} y={0} width={model.widthMm} height={model.heightMm} fill="none" stroke="#64748b" strokeWidth="1.5" vectorEffect="non-scaling-stroke" />

        {show.parts &&
          partPaths.map((p) => (
            <path
              key={p.id}
              d={p.d}
              fillRule="evenodd"
              className={`sheet-part ${highlightId != null && (highlightId === p.plateId || p.meshIds.includes(highlightId)) ? "is-hot" : ""} ${onPickPart ? "is-pickable" : ""}`}
              vectorEffect="non-scaling-stroke"
              onClick={onPickPart ? () => onPickPart(p.meshIds[0] ?? p.plateId) : undefined}
            >
              <title>{p.name}</title>
            </path>
          ))}

        {show.rapid && <path d={paths.rapid} className="tp tp-rapid" vectorEffect="non-scaling-stroke" />}
        <path d={paths.cut} className="tp tp-cut-glow" vectorEffect="non-scaling-stroke" />
        <path d={paths.cut} className="tp tp-cut" vectorEffect="non-scaling-stroke" />
        <path d={paths.lead} className="tp tp-lead" vectorEffect="non-scaling-stroke" />
        {model.pierces.map((p, i) => (
          <circle key={i} cx={p[0]} cy={H - p[1]} r={pierceR} className="tp-pierce" />
        ))}

        {show.parts &&
          show.labels &&
          partPaths.map((p) => (
            <text key={p.id} x={p.cx} y={p.cy} fontSize={fontSize} className="sheet-label" textAnchor="middle" dominantBaseline="middle">
              {p.name}
            </text>
          ))}

        {/* machine origin */}
        <g className="sheet-origin">
          <line x1={0} y1={H} x2={Math.min(60, model.widthMm / 8)} y2={H} stroke="#ef4444" strokeWidth="2" vectorEffect="non-scaling-stroke" />
          <line x1={0} y1={H} x2={0} y2={H - Math.min(60, model.heightMm / 8)} stroke="#10b981" strokeWidth="2" vectorEffect="non-scaling-stroke" />
        </g>
      </svg>

      {empty && <div className="sheet-empty">Sheet is empty — no parts were placed.</div>}

      <div className="sheet-hud sheet-hud-tl mono" title={`${model.widthMm.toFixed(1)} × ${model.heightMm.toFixed(1)} mm`}>
        {(model.widthMm / MM_PER_IN).toFixed(1)}″ × {(model.heightMm / MM_PER_IN).toFixed(1)}″
      </div>
      <div className="sheet-hud sheet-hud-bl mono">
        {cursor ? `X ${cursor[0].toFixed(1)} Y ${cursor[1].toFixed(1)} mm · ` : ""}
        {zoomPct}%
      </div>
      <div className="sheet-tools">
        <button type="button" className={`chip ${show.parts ? "is-on" : ""}`} onClick={() => setShow((s) => ({ ...s, parts: !s.parts }))}>
          Parts
        </button>
        <button type="button" className={`chip ${show.labels ? "is-on" : ""}`} onClick={() => setShow((s) => ({ ...s, labels: !s.labels }))}>
          Labels
        </button>
        <button type="button" className={`chip ${show.rapid ? "is-on" : ""}`} onClick={() => setShow((s) => ({ ...s, rapid: !s.rapid }))}>
          Rapids
        </button>
        <button type="button" className="chip" onClick={() => setView(fullView(model))} title="Fit sheet">
          <Maximize2 size={12} />
        </button>
      </div>
      <div className="sheet-legend mono">
        <span><i className="lg lg-cut" />cut</span>
        <span><i className="lg lg-lead" />lead</span>
        <span><i className="lg lg-rapid" />rapid</span>
        <span><i className="lg lg-pierce" />pierce</span>
      </div>
    </div>
  );
}
