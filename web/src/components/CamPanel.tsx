import { useMemo, useState } from "react";
import { AlertOctagon, Check, Copy, Download, Flame, Play, ShieldAlert, ShieldCheck, Zap, Drill } from "lucide-react";
import { saveBlob } from "../api/client";
import type { CamJobConfig, CamJobResult, CamProcess, ControllerDialect, SheetPartInfo } from "../api/types";
import { MM_PER_IN, unplacedNames, type SheetModel } from "../cam/normalize";
import { fmtNum, slugify } from "../util/format";
import { CamSheetSvg } from "./CamSheetSvg";

interface Props {
  config: CamJobConfig;
  onConfig: (cfg: CamJobConfig) => void;
  result: CamJobResult | null;
  sheet: SheetModel | null;
  running: boolean;
  error: string | null;
  camlibEnabled: boolean | null;
  designName: string;
  /** Sheet groups of the live design (`/api/state` `sheet_groups`), e.g. `0.188_a36`. */
  sheetGroups: string[];
  /** Flat plates of the live design (`/api/state` `sheet_parts`), offered as single-part jobs. */
  sheetParts: SheetPartInfo[];
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onRun: () => void;
}

const CONTROLLERS: { id: ControllerDialect; label: string; process: CamProcess; ext: "nc" | "gcode" }[] = [
  { id: "grbl_laser", label: "GRBL 1.1h Laser", process: "laser", ext: "gcode" },
  { id: "grbl_mill", label: "GRBL 1.1h Mill", process: "mill", ext: "gcode" },
  { id: "linux_cnc_qt_plasma_c", label: "LinuxCNC QtPlasmaC", process: "plasma", ext: "nc" },
  { id: "linux_cnc_mill", label: "LinuxCNC Mill", process: "mill", ext: "nc" },
  { id: "haas_ngc", label: "Haas NGC", process: "mill", ext: "nc" },
  { id: "centroid_plasma", label: "Centroid Plasma", process: "plasma", ext: "nc" },
  { id: "centroid_mill", label: "Centroid Mill", process: "mill", ext: "nc" },
];

/**
 * Starting points per process.
 *
 * Laser and plasma: every controller ColdSteel posts for is fixed-height, so the program
 * carries no pierce dwell and no separate pierce height. `pierce_delay_s` is 0 and
 * `pierce_height_mm` equals `cut_height_mm`; the server rejects anything else rather than
 * accept a number it would not post.
 *
 * Mill: `cut_through_spoilboard` is off, which leaves a +0.15 mm skin above Z0.
 */
const PROCESS_DEFAULTS: Record<
  CamProcess,
  Pick<CamJobConfig, "controller" | "kerf_mm" | "feed_mm_min" | "pierce_delay_s" | "cut_height_mm" | "pierce_height_mm" | "cut_through_spoilboard">
> = {
  laser: { controller: "grbl_laser", kerf_mm: 0.25, feed_mm_min: 1500, pierce_delay_s: 0, cut_height_mm: 1.0, pierce_height_mm: 1.0, cut_through_spoilboard: false },
  plasma: { controller: "linux_cnc_qt_plasma_c", kerf_mm: 1.5, feed_mm_min: 2500, pierce_delay_s: 0, cut_height_mm: 1.5, pierce_height_mm: 1.5, cut_through_spoilboard: false },
  mill: { controller: "grbl_mill", kerf_mm: 6.35, feed_mm_min: 600, pierce_delay_s: 0, cut_height_mm: 0, pierce_height_mm: 5, cut_through_spoilboard: false },
};

export const DEFAULT_CAM_CONFIG: CamJobConfig = {
  process: "laser",
  ...PROCESS_DEFAULTS.laser,
  sheet_width_in: 48,
  sheet_height_in: 48,
  part_spacing_mm: 6,
  edge_margin_mm: 12,
  sheet_group: "all",
  accept_unchecked_machine: true,
};

const STATIC_SAFETY =
  "camlib output is EXPERIMENTAL. Generated G-code has been decode-and-replay verified against the toolpath, not against your machine. Dry-run above the sheet, confirm units, work offsets, feeds and torch/laser/spindle behaviour, and keep a hand on the e-stop before cutting.";

const PROCESS_LABELS: Record<CamProcess, string> = { laser: "Laser", plasma: "Plasma", mill: "3-Axis Mill" };

/** `"0.188_a36"` -> `0.188″ A36`. */
function sheetGroupLabel(group: string): string {
  const m = /^(\d*\.?\d+)_(.+)$/.exec(group);
  return m ? `${m[1]}″ ${m[2].toUpperCase()}` : group;
}

const SHEETS = [
  { id: "48x48", label: '48" × 48"', w: 48, h: 48 },
  { id: "48x96", label: '48" × 96"', w: 48, h: 96 },
];

function Num(props: { label: string; value: number; onChange: (v: number) => void; step?: number; min?: number; unit?: string; title?: string }) {
  const [text, setText] = useState<string | null>(null);
  return (
    <label className="field field-compact" title={props.title}>
      <span className="field-top">
        <span>{props.label}</span>
        {props.unit && <span className="mono muted">{props.unit}</span>}
      </span>
      <input
        className="mono"
        type="number"
        inputMode="decimal"
        step={props.step ?? "any"}
        min={props.min ?? 0}
        value={text ?? String(props.value)}
        onChange={(e) => {
          setText(e.target.value);
          const v = Number(e.target.value);
          if (e.target.value.trim() !== "" && Number.isFinite(v) && v >= (props.min ?? 0)) props.onChange(v);
        }}
        onBlur={() => setText(null)}
      />
    </label>
  );
}

export function CamPanel({ config, onConfig, result, sheet, running, error, camlibEnabled, designName, sheetGroups, sheetParts, selectedId, onSelect, onRun }: Props) {
  const [copied, setCopied] = useState(false);
  const patch = (p: Partial<CamJobConfig>) => onConfig({ ...config, ...p });

  const sheetPreset = SHEETS.find((s) => s.w === config.sheet_width_in && s.h === config.sheet_height_in)?.id ?? "custom";
  const [customSheet, setCustomSheet] = useState(false);
  const controllers = CONTROLLERS.filter((c) => c.process === config.process);
  const controller = CONTROLLERS.find((c) => c.id === config.controller);
  const isMill = config.process === "mill";
  const controllerLabel = controller?.label ?? config.controller;
  // A group or plate that no longer exists in the design (material / geometry changed) is
  // still shown, flagged, so the select never silently displays a different value.
  const groupKnown = config.sheet_group === "all" || sheetGroups.includes(config.sheet_group) || sheetParts.some((p) => p.id === config.sheet_group);

  const gcode = result?.gcode ?? null;
  const preview = useMemo(() => {
    if (!gcode) return null;
    const lines = gcode.split("\n");
    const MAX = 1500;
    return { text: lines.length > MAX ? lines.slice(0, MAX).join("\n") : gcode, truncated: Math.max(0, lines.length - MAX), total: lines.length };
  }, [gcode]);

  const unplaced = result ? unplacedNames(result) : [];
  const safety = result?.safety_warning?.trim();
  const utilization = result ? (result.nest_utilization <= 1 ? result.nest_utilization * 100 : result.nest_utilization) : null;
  const hasFindings = result ? (Array.isArray(result.findings) ? result.findings.length > 0 : result.findings !== null && typeof result.findings === "object" && Object.keys(result.findings).length > 0) : false;

  const copy = async () => {
    if (!gcode) return;
    try {
      await navigator.clipboard.writeText(gcode);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    } catch {
      setCopied(false);
    }
  };

  const download = (ext: "nc" | "gcode") => {
    if (!gcode) return;
    saveBlob(new Blob([gcode], { type: "text/plain;charset=utf-8" }), `${slugify(designName) || "coldsteel"}_${config.process.toLowerCase()}_${config.sheet_group === "all" ? "nest" : slugify(config.sheet_group)}.${ext}`);
  };

  return (
    <div className="panel-body">
      {/* The safety banner is unconditional: it shows before, during and after every run. */}
      <div className="safety" role="alert">
        <ShieldAlert size={18} />
        <div>
          <b>camlib safety notice — experimental G-code</b>
          <p>{safety || STATIC_SAFETY}</p>
          {safety && <p className="safety-sub">{STATIC_SAFETY}</p>}
        </div>
      </div>

      <section className="group">
        <h3>Process</h3>
        <div className="seg seg-fill">
          {(["laser", "plasma", "mill"] as const).map((p) => (
            <button key={p} type="button" className={`seg-btn ${config.process === p ? "is-on" : ""}`} aria-pressed={config.process === p} onClick={() => config.process !== p && patch({ process: p, ...PROCESS_DEFAULTS[p] })}>
              {p === "laser" ? <Zap size={13} /> : p === "plasma" ? <Flame size={13} /> : <Drill size={13} />}
              {PROCESS_LABELS[p]}
            </button>
          ))}
        </div>
        <label className="field">
          <span className="field-top">
            <span>Controller dialect</span>
            <span className="field-val mono">{controllerLabel}</span>
          </span>
          <select value={config.controller} onChange={(e) => patch({ controller: e.target.value as ControllerDialect })}>
            {controllers.map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
              </option>
            ))}
          </select>
        </label>
      </section>

      <section className="group">
        <h3>Sheet &amp; Nest</h3>
        <div className="seg seg-fill">
          {SHEETS.map((s) => (
            <button
              key={s.id}
              type="button"
              className={`seg-btn mono ${!customSheet && sheetPreset === s.id ? "is-on" : ""}`}
              onClick={() => {
                setCustomSheet(false);
                patch({ sheet_width_in: s.w, sheet_height_in: s.h });
              }}
            >
              {s.label}
            </button>
          ))}
          <button type="button" className={`seg-btn ${customSheet || sheetPreset === "custom" ? "is-on" : ""}`} onClick={() => setCustomSheet(true)}>
            Custom
          </button>
        </div>
        {(customSheet || sheetPreset === "custom") && (
          <div className="row2">
            <Num label="Sheet width (X)" unit="in" min={1} step={1} value={config.sheet_width_in} onChange={(v) => patch({ sheet_width_in: v })} />
            <Num label="Sheet height (Y)" unit="in" min={1} step={1} value={config.sheet_height_in} onChange={(v) => patch({ sheet_height_in: v })} />
          </div>
        )}
        <div className="row3">
          <Num label={isMill ? "Tool Ø" : "Kerf"} unit="mm" step={0.05} min={0.01} value={config.kerf_mm} onChange={(v) => patch({ kerf_mm: v })} title={isMill ? "End mill diameter (sent as kerf_mm)" : "Kerf width; toolpaths are offset by half"} />
          <Num label="Part spacing" unit="mm" step={0.5} value={config.part_spacing_mm} onChange={(v) => patch({ part_spacing_mm: v })} />
          <Num label="Edge margin" unit="mm" step={0.5} value={config.edge_margin_mm} onChange={(v) => patch({ edge_margin_mm: v })} />
        </div>
        {isMill ? (
          <div className="row3">
            <Num label="Feed rate" unit="mm/min" step={50} min={1} value={config.feed_mm_min} onChange={(v) => patch({ feed_mm_min: v })} />
            <Num label="Pierce delay" unit="s" step={0.1} value={config.pierce_delay_s} onChange={(v) => patch({ pierce_delay_s: v })} />
            <Num label="Pierce height" unit="mm" step={0.1} value={config.pierce_height_mm} onChange={(v) => patch({ pierce_height_mm: v })} />
          </div>
        ) : (
          <>
            <div className="row3">
              <Num label="Feed rate" unit="mm/min" step={50} min={1} value={config.feed_mm_min} onChange={(v) => patch({ feed_mm_min: v })} />
              <label className="field field-compact" title="Fixed-height controller: no pierce dwell is posted">
                <span className="field-top">
                  <span>Pierce delay</span>
                  <span className="mono muted">s</span>
                </span>
                <input className="mono" type="text" value="0" readOnly disabled />
              </label>
              <label className="field field-compact" title="Fixed-height controller: the pierce height is the cut height">
                <span className="field-top">
                  <span>Pierce height</span>
                  <span className="mono muted">mm</span>
                </span>
                <input className="mono" type="text" value={String(config.cut_height_mm)} readOnly disabled />
              </label>
            </div>
            <p className="hint">
              Fixed-height {PROCESS_LABELS[config.process].toLowerCase()} controller: this program posts no pierce dwell and no separate pierce height, so pierce delay is 0 and pierce height
              follows cut height. QtPlasmaC and Centroid own pierce height and pierce delay in their material tables; set them there.
            </p>
          </>
        )}
        <div className="row2">
          <Num
            label="Cut height"
            unit="mm"
            step={0.1}
            min={-100}
            value={config.cut_height_mm}
            onChange={(v) => patch(isMill ? { cut_height_mm: v } : { cut_height_mm: v, pierce_height_mm: v, pierce_delay_s: 0 })}
          />
          <label className="field field-compact">
            <span className="field-top">
              <span>Sheet group</span>
            </span>
            <select value={config.sheet_group} onChange={(e) => patch({ sheet_group: e.target.value })}>
              <option value="all">All sheet parts</option>
              {sheetGroups.length > 0 && (
                <optgroup label="Sheet stock">
                  {sheetGroups.map((g) => (
                    <option key={g} value={g}>
                      {sheetGroupLabel(g)} ({sheetParts.filter((p) => p.sheet_group === g).reduce((n, p) => n + p.quantity, 0)} parts)
                    </option>
                  ))}
                </optgroup>
              )}
              {sheetParts.length > 0 && (
                <optgroup label="Single plate">
                  {sheetParts.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.id} · {p.name}
                      {p.quantity > 1 ? ` ×${p.quantity}` : ""}
                    </option>
                  ))}
                </optgroup>
              )}
              {!groupKnown && <option value={config.sheet_group}>{config.sheet_group} (not in this design)</option>}
            </select>
          </label>
        </div>
        {isMill && (
          <label className="check">
            <input type="checkbox" checked={config.cut_through_spoilboard === true} onChange={(e) => patch({ cut_through_spoilboard: e.target.checked })} />
            <span>
              Cut through to Z0 spoilboard (unchecked = +0.15mm protective skin){" "}
              <small>G54 Z0 is the sheet underside (the table), not the top of the sheet. Check this only with a sacrificial spoilboard under the sheet.</small>
            </span>
          </label>
        )}
        <label className="check">
          <input type="checkbox" checked={config.accept_unchecked_machine} onChange={(e) => patch({ accept_unchecked_machine: e.target.checked })} />
          <span>
            Accept unchecked machine profile <small>local preview; the warning above is written into the G-code header</small>
          </span>
        </label>
      </section>

      <button type="button" className="btn btn-amber btn-block btn-lg" onClick={onRun} disabled={running || camlibEnabled === false}>
        {running ? <span className="spinner" /> : <Play size={16} />}
        <span>
          {running ? "Nesting & verifying…" : "Nest & Generate Verified G-Code"}
          <small className="mono">camlib · POST /api/cam/run</small>
        </span>
      </button>
      {camlibEnabled === false && <p className="error-text">This coldsteel-server build reports camlib as disabled, so CAM jobs can't run.</p>}
      {error && (
        <p className="error-text">
          <AlertOctagon size={13} /> CAM job failed: {error}
        </p>
      )}

      {result && (
        <>
          <section className="group">
            <div className="group-head">
              <h3>Result</h3>
              <span className="spacer" />
              {result.released ? (
                <span className="tag tag-ok">
                  <ShieldCheck size={11} /> verified · released
                </span>
              ) : (
                <span className="tag tag-red">
                  <AlertOctagon size={11} /> NOT RELEASED
                </span>
              )}
            </div>
            {!result.released && <p className="error-text">camlib withheld this program: verification did not pass. Read the findings below; no G-code should be run from this job.</p>}
            <div className="stats">
              <div className="stat">
                <span className="stat-label">Nest utilization</span>
                <span className="stat-value mono">
                  {utilization !== null ? fmtNum(utilization, 1) : "—"}
                  <small>%</small>
                </span>
                <span className="meter">
                  <i style={{ width: `${Math.max(0, Math.min(100, utilization ?? 0))}%` }} />
                </span>
              </div>
              <div className="stat">
                <span className="stat-label">Min part clearance</span>
                <span className="stat-value mono">
                  {result.min_part_distance_mm !== null && result.min_part_distance_mm !== undefined ? fmtNum(result.min_part_distance_mm, 2) : "—"}
                  <small> mm</small>
                </span>
                <span className="stat-sub">{result.min_part_distance_mm != null ? `verified · ${fmtNum(result.min_part_distance_mm / MM_PER_IN, 3)}″` : "single part / n.a."}</span>
              </div>
              <div className="stat">
                <span className="stat-label">Placed / unplaced</span>
                <span className="stat-value mono">
                  {result.placed_parts?.length ?? 0} / <span className={unplaced.length > 0 ? "c-err" : ""}>{unplaced.length}</span>
                </span>
              </div>
              <div className="stat">
                <span className="stat-label">Program</span>
                <span className="stat-value mono">
                  {(result.lines ?? 0).toLocaleString()}
                  <small> lines</small>
                </span>
                <span className="stat-sub">{(result.motions ?? 0).toLocaleString()} motions{sheet ? ` · ${(sheet.cutLengthMm / 1000).toFixed(2)} m cut` : ""}</span>
              </div>
            </div>
            {unplaced.length > 0 && (
              <p className="warn-text">
                Did not fit on this sheet: <span className="mono">{unplaced.join(", ")}</span>. Use a larger sheet or run them as a second job.
              </p>
            )}
            {hasFindings && (
              <details open={!result.released}>
                <summary>camlib findings</summary>
                <pre className="code mono">{JSON.stringify(result.findings, null, 2)}</pre>
              </details>
            )}
          </section>

          {sheet && (
            <section className="group">
              <div className="group-head">
                <h3>Nest &amp; Toolpath</h3>
                <span className="mono muted">
                  {sheet.parts.length} outlines · {sheet.segs.length.toLocaleString()} moves · {sheet.pierces.length} pierces
                </span>
              </div>
              {sheet.errors.map((msg) => (
                <p key={msg} className="error-text">
                  <AlertOctagon size={13} /> {msg}
                </p>
              ))}
              <CamSheetSvg model={sheet} className="sheet-panel" highlightId={selectedId} onPickPart={(id) => onSelect(id)} />
            </section>
          )}

          <section className="group">
            <div className="group-head">
              <h3>G-code</h3>
              <span className="spacer" />
              <button type="button" className="btn btn-sm" onClick={() => void copy()} disabled={!gcode}>
                {copied ? <Check size={12} /> : <Copy size={12} />} {copied ? "Copied" : "Copy"}
              </button>
              <button type="button" className={`btn btn-sm ${controller?.ext === "nc" ? "btn-primary" : ""}`} onClick={() => download("nc")} disabled={!gcode}>
                <Download size={12} /> .nc
              </button>
              <button type="button" className={`btn btn-sm ${controller?.ext === "gcode" ? "btn-primary" : ""}`} onClick={() => download("gcode")} disabled={!gcode}>
                <Download size={12} /> .gcode
              </button>
            </div>
            {preview ? (
              <>
                <pre className="code gcode mono" tabIndex={0}>
                  {preview.text}
                </pre>
                {preview.truncated > 0 && (
                  <p className="hint">
                    Preview shows the first 1,500 of {preview.total.toLocaleString()} lines. Copy and download include the whole program.
                  </p>
                )}
              </>
            ) : (
              <p className="hint">No G-code was returned for this job.</p>
            )}
          </section>
        </>
      )}
    </div>
  );
}
