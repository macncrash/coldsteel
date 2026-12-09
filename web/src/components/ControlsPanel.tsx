import { useMemo, useState } from "react";
import { ChevronDown, ChevronRight, Plus, Redo2, RotateCcw, Trash2, Undo2, Crosshair, RefreshCcw } from "lucide-react";
import type { CustomTube, FrameConfig, Json, OverrideKey, TubeTier, Vec3 } from "../api/types";
import { MATERIAL_LABELS, isObj, slugify } from "../util/format";

interface Props {
  config: FrameConfig;
  materials: Json;
  canUndo: boolean;
  canRedo: boolean;
  syncing: boolean;
  updateConfig: (mutate: (cfg: FrameConfig) => FrameConfig) => void;
  onUndo: () => void;
  onRedo: () => void;
  onReset: () => void;
  onSelect: (id: string | null) => void;
}

const MATERIAL_KEYS = ["4130", "1020_dom", "a513", "6061_t6"];

const OVERRIDES: { key: OverrideKey; label: string; min: number; max: number; def: number }[] = [
  { key: "cockpit_half_width", label: "Cockpit Half-Width", min: 8, max: 14, def: 10 },
  { key: "beltline_height", label: "Beltline Height", min: 9, max: 15, def: 11.5 },
  { key: "roll_cage_height", label: "Roll Cage Height", min: 32, max: 44, def: 37.5 },
  { key: "dash_height", label: "Dash Height", min: 15, max: 24, def: 18.5 },
];

const WELDMENTS = ["Custom Accessory", "Main Chassis", "Removable Roll Cage", "Sidepods"];

/** Accepts the server's `materials` as an array of records/strings or a keyed map. */
function materialOptions(materials: Json, current: string): { key: string; label: string }[] {
  const out = new Map<string, string>();
  const add = (key: unknown, label?: unknown) => {
    if (typeof key !== "string" || !key) return;
    out.set(key, typeof label === "string" && label ? label : (MATERIAL_LABELS[key] ?? key));
  };
  if (Array.isArray(materials)) {
    for (const m of materials) {
      if (typeof m === "string") add(m);
      else if (isObj(m)) add(m.key ?? m.id ?? m.preset ?? m.code, m.label ?? m.name ?? m.display_name);
    }
  } else if (isObj(materials)) {
    for (const [key, m] of Object.entries(materials)) add(key, isObj(m) ? (m.label ?? m.name ?? m.display_name) : undefined);
  }
  if (out.size === 0) for (const k of MATERIAL_KEYS) add(k);
  if (!out.has(current)) add(current);
  return [...out.entries()].map(([key, label]) => ({ key, label }));
}

function Slider(props: { label: string; value: number; min: number; max: number; step: number; unit: string; onChange: (v: number) => void; hint?: string }) {
  const { label, value, min, max, step, unit, onChange, hint } = props;
  const [text, setText] = useState<string | null>(null);
  const commit = (raw: string) => {
    setText(null);
    const v = Number(raw);
    if (raw.trim() === "" || !Number.isFinite(v)) return;
    onChange(Math.min(max, Math.max(min, v)));
  };
  return (
    <label className="field">
      <span className="field-top">
        <span>{label}</span>
        <span className="field-val mono">
          <input
            className="num-inline"
            type="number"
            inputMode="decimal"
            min={min}
            max={max}
            step={step}
            value={text ?? String(value)}
            onChange={(e) => setText(e.target.value)}
            onBlur={(e) => commit(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
            aria-label={`${label} value`}
          />
          {unit}
        </span>
      </span>
      <input type="range" min={min} max={max} step={step} value={value} onChange={(e) => onChange(Number(e.target.value))} />
      <span className="field-range mono">
        <span>
          {min}
          {unit}
        </span>
        {hint && <span>{hint}</span>}
        <span>
          {max}
          {unit}
        </span>
      </span>
    </label>
  );
}

function Toggle(props: { label: string; sub?: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <label className="toggle">
      <input type="checkbox" checked={props.checked} onChange={(e) => props.onChange(e.target.checked)} />
      <span className="toggle-track" aria-hidden="true">
        <span className="toggle-thumb" />
      </span>
      <span className="toggle-text">
        <span>{props.label}</span>
        {props.sub && <small>{props.sub}</small>}
      </span>
    </label>
  );
}

function Vec3Input(props: { label: string; value: [string, string, string]; onChange: (v: [string, string, string]) => void }) {
  return (
    <div className="vec3">
      <span className="vec3-label">{props.label}</span>
      {(["X", "Y", "Z"] as const).map((axis, i) => (
        <label key={axis} className="vec3-cell mono">
          <span>{axis}</span>
          <input
            type="number"
            step="0.25"
            value={props.value[i]}
            onChange={(e) => {
              const next = [...props.value] as [string, string, string];
              next[i] = e.target.value;
              props.onChange(next);
            }}
            aria-label={`${props.label} ${axis} (in)`}
          />
        </label>
      ))}
    </div>
  );
}

type Triple = [string, string, string];
const parseTriple = (t: Triple): Vec3 | null => {
  const v = t.map((s) => (s.trim() === "" ? NaN : Number(s)));
  return v.every(Number.isFinite) ? (v as Vec3) : null;
};

export function ControlsPanel({ config, materials, canUndo, canRedo, syncing, updateConfig, onUndo, onRedo, onReset, onSelect }: Props) {
  const [advanced, setAdvanced] = useState(false);
  const [tubeForm, setTubeForm] = useState(false);
  const [name, setName] = useState("Rear Tow Hook Loop");
  const [weldment, setWeldment] = useState(WELDMENTS[0]);
  const [tier, setTier] = useState<TubeTier>("Secondary");
  const [start, setStart] = useState<Triple>(["-4", "-4", "8"]);
  const [end, setEnd] = useState<Triple>(["-4", "4", "8"]);
  const [bends, setBends] = useState<Triple[]>([]);
  const [formError, setFormError] = useState<string | null>(null);

  const matOptions = useMemo(() => materialOptions(materials, config.material), [materials, config.material]);
  const ov = config.overrides;

  const set = <K extends keyof FrameConfig>(key: K, value: FrameConfig[K]) => updateConfig((c) => (c[key] === value ? c : { ...c, [key]: value }));
  const setOverride = (key: OverrideKey, value: number | null) => updateConfig((c) => ({ ...c, overrides: { ...c.overrides, [key]: value } }));

  const addTube = () => {
    const a = parseTriple(start);
    const b = parseTriple(end);
    const mids = bends.map(parseTriple);
    if (!name.trim()) return setFormError("Give the tube a name.");
    if (!a || !b || mids.some((m) => m === null)) return setFormError("Every coordinate needs a number (inches).");
    const points = [a, ...(mids as Vec3[]), b];
    for (let i = 1; i < points.length; i++) {
      if (Math.hypot(points[i][0] - points[i - 1][0], points[i][1] - points[i - 1][1], points[i][2] - points[i - 1][2]) < 0.25) {
        return setFormError(`Points ${i} and ${i + 1} are closer than 0.25″ — that segment has no length.`);
      }
    }
    const taken = new Set(ov.custom_tubes.map((t) => t.id));
    const base = `custom_${slugify(name) || "tube"}`;
    let id = base;
    for (let n = 2; taken.has(id); n++) id = `${base}_${n}`;
    const tube: CustomTube = { id, name: name.trim(), points, tier, weldment, flange_start: null, flange_end: null };
    updateConfig((c) => ({ ...c, overrides: { ...c.overrides, custom_tubes: [...c.overrides.custom_tubes, tube] } }));
    setFormError(null);
    setTubeForm(false);
  };

  const removeCustom = (id: string) => updateConfig((c) => ({ ...c, overrides: { ...c.overrides, custom_tubes: c.overrides.custom_tubes.filter((t) => t.id !== id) } }));
  const restore = (id: string) => updateConfig((c) => ({ ...c, overrides: { ...c.overrides, removed_tube_ids: c.overrides.removed_tube_ids.filter((x) => x !== id) } }));

  return (
    <div className="panel-body">
      <div className="toolbar">
        <button type="button" className="btn btn-sm" onClick={onUndo} disabled={!canUndo} title="Undo">
          <Undo2 size={14} /> Undo
        </button>
        <button type="button" className="btn btn-sm" onClick={onRedo} disabled={!canRedo} title="Redo">
          <Redo2 size={14} /> Redo
        </button>
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => window.confirm("Reset to the baseline Sloth-Kart 64×50 4130 frame? Custom tubes and overrides are cleared (Undo brings them back).") && onReset()}
          title="Reset to baseline 64×50 4130"
        >
          <RefreshCcw size={14} /> Reset
        </button>
        <span className="spacer" />
        <span className={`sync mono ${syncing ? "is-busy" : ""}`}>{syncing ? "syncing…" : "in sync"}</span>
      </div>

      <section className="group">
        <h3>Design</h3>
        <label className="field">
          <span className="field-top">
            <span>Name</span>
          </span>
          <input type="text" value={config.name} onChange={(e) => set("name", e.target.value)} spellCheck={false} />
        </label>
      </section>

      <section className="group">
        <h3>Envelope</h3>
        <Slider label="Wheelbase Length" value={config.wheelbase_length} min={54} max={80} step={0.5} unit="″" hint="axle ⇄ axle (X)" onChange={(v) => set("wheelbase_length", v)} />
        <Slider label="Track Width" value={config.wheelbase_width} min={40} max={64} step={0.5} unit="″" hint="tire ⇄ tire (Y)" onChange={(v) => set("wheelbase_width", v)} />
        <label className="field">
          <span className="field-top">
            <span>Material Preset</span>
            <span className="field-val mono">{config.material}</span>
          </span>
          <select value={config.material} onChange={(e) => set("material", e.target.value)}>
            {matOptions.map((m) => (
              <option key={m.key} value={m.key}>
                {m.label}
              </option>
            ))}
          </select>
        </label>
      </section>

      <section className="group">
        <h3>Assemblies</h3>
        <Toggle label="Removable 6-Point Roll Cage" sub="bolt-on flanged weldment" checked={config.include_roll_cage} onChange={(v) => set("include_roll_cage", v)} />
        <Toggle label="Closed-Wheel Sidepods" sub="nerf / side-impact structure" checked={config.include_sidepods} onChange={(v) => set("include_sidepods", v)} />
        <Toggle label={'0.120" Belly Pan'} sub="sheet cover, nests in CAM" checked={config.include_belly_pan} onChange={(v) => set("include_belly_pan", v)} />
      </section>

      <section className="group">
        <button type="button" className="accordion" onClick={() => setAdvanced((a) => !a)} aria-expanded={advanced}>
          {advanced ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <h3>Advanced Geometry Overrides</h3>
          <span className="mono muted">{OVERRIDES.filter((o) => ov[o.key] !== null).length || "none"} set</span>
        </button>
        {advanced &&
          OVERRIDES.map((o) => {
            const overridden = ov[o.key] !== null;
            return (
              <div key={o.key} className="override">
                <Slider label={o.label} value={ov[o.key] ?? o.def} min={o.min} max={o.max} step={0.25} unit="″" hint={overridden ? "override" : `default ${o.def}″`} onChange={(v) => setOverride(o.key, v)} />
                <button type="button" className="icon-btn" disabled={!overridden} onClick={() => setOverride(o.key, null)} title={`Back to default (${o.def}″)`} aria-label={`Reset ${o.label} to default`}>
                  <RotateCcw size={13} />
                </button>
              </div>
            );
          })}
      </section>

      <section className="group">
        <div className="group-head">
          <h3>Custom Tubes</h3>
          <span className="mono muted">{ov.custom_tubes.length}</span>
          <span className="spacer" />
          <button type="button" className="btn btn-sm" onClick={() => setTubeForm((f) => !f)}>
            <Plus size={13} /> {tubeForm ? "Cancel" : "Add tube"}
          </button>
        </div>

        {tubeForm && (
          <div className="tube-form">
            <label className="field">
              <span className="field-top">
                <span>Name</span>
              </span>
              <input type="text" value={name} onChange={(e) => setName(e.target.value)} />
            </label>
            <div className="row2">
              <label className="field">
                <span className="field-top">
                  <span>Weldment</span>
                </span>
                <select value={weldment} onChange={(e) => setWeldment(e.target.value)}>
                  {WELDMENTS.map((w) => (
                    <option key={w}>{w}</option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span className="field-top">
                  <span>Tier</span>
                </span>
                <select value={tier} onChange={(e) => setTier(e.target.value as TubeTier)}>
                  <option value="Primary">Primary</option>
                  <option value="Secondary">Secondary</option>
                </select>
              </label>
            </div>
            <Vec3Input label="Start" value={start} onChange={setStart} />
            {bends.map((b, i) => (
              <div key={i} className="bend-row">
                <Vec3Input label={`Bend ${i + 1}`} value={b} onChange={(v) => setBends((arr) => arr.map((x, j) => (j === i ? v : x)))} />
                <button type="button" className="icon-btn" onClick={() => setBends((arr) => arr.filter((_, j) => j !== i))} aria-label={`Remove bend ${i + 1}`}>
                  <Trash2 size={13} />
                </button>
              </div>
            ))}
            <Vec3Input label="End" value={end} onChange={setEnd} />
            <p className="hint">Inches, Z-up: X forward from the rear axle, Y to driver's left, Z up from the rail bottoms. Each bend point becomes a rotary-draw bend.</p>
            {formError && <p className="error-text">{formError}</p>}
            <div className="row2">
              <button type="button" className="btn btn-sm" onClick={() => setBends((arr) => [...arr, ["0", "0", "0"]])}>
                <Plus size={13} /> Bend point
              </button>
              <button type="button" className="btn btn-sm btn-primary" onClick={addTube}>
                Add to frame
              </button>
            </div>
          </div>
        )}

        {ov.custom_tubes.length === 0 && !tubeForm && <p className="hint">None yet. Add one here, or ask the AI — e.g. “add a rear tow hook loop”.</p>}
        <ul className="list">
          {ov.custom_tubes.map((t) => (
            <li key={t.id}>
              <button type="button" className="list-main" onClick={() => onSelect(t.id)} title="Inspect in viewport">
                <Crosshair size={12} />
                <span>{t.name}</span>
                <small className="mono">
                  {t.points.length - 2 > 0 ? `${t.points.length - 2} bend${t.points.length - 2 > 1 ? "s" : ""}` : "straight"} · {t.weldment}
                </small>
              </button>
              <button type="button" className="icon-btn" onClick={() => removeCustom(t.id)} aria-label={`Delete ${t.name}`} title="Delete custom tube">
                <Trash2 size={13} />
              </button>
            </li>
          ))}
        </ul>
      </section>

      {ov.removed_tube_ids.length > 0 && (
        <section className="group">
          <div className="group-head">
            <h3>Suppressed Stock Tubes</h3>
            <span className="mono muted">{ov.removed_tube_ids.length}</span>
          </div>
          <ul className="list">
            {ov.removed_tube_ids.map((id) => (
              <li key={id}>
                <span className="list-main mono">{id}</span>
                <button type="button" className="btn btn-sm btn-ok" onClick={() => restore(id)}>
                  <RotateCcw size={12} /> Restore
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
