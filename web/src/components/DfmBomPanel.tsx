import { useMemo, useState } from "react";
import { AlertTriangle, CheckCircle2, CloudUpload, Download, ExternalLink, FileArchive, Info, PackageCheck, ShieldCheck, XCircle } from "lucide-react";
import { api, downloadExport, errorMessage } from "../api/client";
import type { DfmReport, ExportFormat, Json, JsonObject } from "../api/types";
import { fmtNum, fmtValue, isObj, prettyKey } from "../util/format";

interface Props {
  dfm: DfmReport;
  designName: string;
  hasCam: boolean;
  /** Ids of meshes currently in the scene, to make issues clickable. */
  meshIds: Set<string>;
  onSelect: (id: string | null) => void;
}

const EXPORTS: { format: ExportFormat; label: string; title: string }[] = [
  { format: "otsf", label: "OTSF JSON", title: "Open Tube & Sheet Frame JSON v1.0" },
  { format: "bom.csv", label: "BOM CSV", title: "Bill of materials / cut list" },
  { format: "rfq.md", label: "RFQ Markdown", title: "Bid-ready RFQ sheet" },
  { format: "dxf", label: "Flanges DXF", title: "Strict R12 2D flat patterns (OUTER / HOLES / ANNOT layers)" },
  { format: "wraps.svg", label: "Cope Wraps SVG", title: "1:1 printable tube-notching wrap templates" },
  { format: "steve.zip", label: "STEVEcad Design .zip", title: "Multi-component STEVEcad B-rep CAD + ANSI D engineering drawings" },
  { format: "steve.py", label: "STEVEcad Part .py", title: "Single-file STEVEcad B-rep + drawing script" },
  { format: "step", label: "STEP AP214", title: "Visual faceted STEP + centerline wireframe" },
  { format: "stl", label: "STL", title: "ASCII STL mesh" },
  { format: "obj", label: "OBJ", title: "Wavefront OBJ mesh" },
  { format: "oshcut.json", label: "OSH Cut JSON", title: "Optional OSH Cut Tube Designer shorthand" },
];

type Severity = "error" | "warning" | "info";

function severityOf(issue: JsonObject): Severity {
  const s = String(issue.severity ?? issue.level ?? "info").toLowerCase();
  if (s.startsWith("err")) return "error";
  if (s.startsWith("warn")) return "warning";
  return "info";
}

function collectStrings(v: Json, out: string[]): void {
  if (typeof v === "string") out.push(v);
  else if (Array.isArray(v)) v.forEach((x) => collectStrings(x, out));
  else if (isObj(v)) Object.values(v).forEach((x) => collectStrings(x, out));
}

/** Columns = every key that holds a scalar (or short numeric array) in at least one row. */
function columnsOf(rows: JsonObject[], skip: string[] = []): string[] {
  const cols: string[] = [];
  for (const row of rows) {
    for (const [k, v] of Object.entries(row)) {
      if (cols.includes(k) || skip.includes(k)) continue;
      const scalar = v === null || typeof v !== "object" || (Array.isArray(v) && v.length <= 6 && v.every((x) => typeof x === "number" || typeof x === "string"));
      if (scalar) cols.push(k);
    }
  }
  return cols;
}

function DataTable({ rows, skip, onRow }: { rows: JsonObject[]; skip?: string[]; onRow?: (row: JsonObject) => void }) {
  const cols = useMemo(() => columnsOf(rows, skip), [rows, skip]);
  if (rows.length === 0 || cols.length === 0) return <p className="hint">Nothing reported.</p>;
  return (
    <div className="table-wrap">
      <table className="table mono">
        <thead>
          <tr>
            {cols.map((c) => {
              const { label, unit } = prettyKey(c);
              return (
                <th key={c}>
                  {label}
                  {unit && <small>{unit.trim()}</small>}
                </th>
              );
            })}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, i) => (
            <tr key={i} className={onRow ? "is-click" : ""} onClick={onRow ? () => onRow(row) : undefined}>
              {cols.map((c) => {
                const v = row[c];
                return <td key={c} className={typeof v === "number" ? "num" : ""}>{v === undefined ? "" : typeof v === "number" ? fmtNum(v, 3) : fmtValue(c, v)}</td>;
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Stat({ label, value, unit }: { label: string; value: string; unit?: string }) {
  return (
    <div className="stat">
      <span className="stat-label">{label}</span>
      <span className="stat-value mono">
        {value}
        {unit && <small>{unit}</small>}
      </span>
    </div>
  );
}

function findEditorUrl(v: Json, depth = 0): string | null {
  if (depth > 6 || v === null || typeof v !== "object") return null;
  if (Array.isArray(v)) {
    for (const x of v) {
      const r = findEditorUrl(x, depth + 1);
      if (r) return r;
    }
    return null;
  }
  for (const key of ["editorUrl", "editor_url", "url"]) {
    const u = v[key];
    if (typeof u === "string" && /^https?:\/\//i.test(u)) return u;
  }
  for (const x of Object.values(v)) {
    const r = findEditorUrl(x, depth + 1);
    if (r) return r;
  }
  return null;
}

export function DfmBomPanel({ dfm, designName, hasCam, meshIds, onSelect }: Props) {
  const [filter, setFilter] = useState<Severity | "all">("all");
  const [busy, setBusy] = useState<string | null>(null);
  const [exportMsg, setExportMsg] = useState<{ tone: "ok" | "error"; text: string } | null>(null);
  const [osh, setOsh] = useState<{ op: "review" | "publish"; result?: Json; error?: string } | null>(null);
  const [oshBusy, setOshBusy] = useState<"review" | "publish" | null>(null);

  const counts = dfm.counts ?? { error: 0, warning: 0, info: 0 };
  const status = counts.error > 0 ? "ERRORS" : counts.warning > 0 ? "WARNINGS" : "PASS";
  const issues = dfm.issues ?? [];
  const shown = filter === "all" ? issues : issues.filter((i) => severityOf(i) === filter);
  const size = dfm.bounds_in?.size;

  const doExport = async (format: ExportFormat) => {
    setBusy(format);
    setExportMsg(null);
    try {
      const name = await downloadExport(format, designName);
      setExportMsg({ tone: "ok", text: `Saved ${name}` });
    } catch (err) {
      setExportMsg({ tone: "error", text: errorMessage(err) });
    } finally {
      setBusy(null);
    }
  };

  const runOsh = async (op: "review" | "publish") => {
    setOshBusy(op);
    setOsh(null);
    try {
      setOsh({ op, result: await (op === "review" ? api.oshcutReview() : api.oshcutPublish()) });
    } catch (err) {
      setOsh({ op, error: errorMessage(err) });
    } finally {
      setOshBusy(null);
    }
  };

  const pickFromRow = (row: JsonObject) => {
    const strings: string[] = [];
    collectStrings(row, strings);
    const hit = strings.find((s) => meshIds.has(s));
    if (hit) onSelect(hit);
  };

  const oshUrl = osh?.result !== undefined ? findEditorUrl(osh.result) : null;
  const oshSummary = osh?.result !== undefined && isObj(osh.result) ? Object.entries(osh.result).filter(([, v]) => v === null || typeof v !== "object") : [];

  return (
    <div className="panel-body">
      {/* ------------------------------------------------ DFM status */}
      <section className="group">
        <div className={`dfm-banner dfm-${status.toLowerCase()}`}>
          {status === "PASS" ? <CheckCircle2 size={20} /> : status === "WARNINGS" ? <AlertTriangle size={20} /> : <XCircle size={20} />}
          <div>
            <b className="mono">{status}</b>
            <span>Local open DFM · no cloud round-trip</span>
          </div>
          <div className="dfm-counts mono">
            <span className="c-err">{counts.error} err</span>
            <span className="c-warn">{counts.warning} warn</span>
            <span className="c-info">{counts.info} info</span>
          </div>
        </div>
        <div className="stats">
          <Stat label="Total weight" value={fmtNum(dfm.total_weight_lb, 1)} unit=" lb" />
          <Stat label="Tube stock" value={fmtNum(dfm.total_stock_length_in / 12, 1)} unit={` ft (${fmtNum(dfm.total_stock_length_in, 0)}″)`} />
          <Stat label="Bounding box" value={size ? `${fmtNum(size[0], 1)} × ${fmtNum(size[1], 1)} × ${fmtNum(size[2], 1)}` : "—"} unit="″" />
          <Stat label="Tubes / bent runs" value={`${dfm.tube_count} / ${dfm.bent_run_count}`} />
          <Stat label="Flanges / covers" value={`${dfm.flange_count} / ${dfm.cover_count}`} />
          <Stat label="Unique BOM lines" value={String(dfm.unique_bom_lines)} />
        </div>
      </section>

      {/* ------------------------------------------------ export */}
      <section className="group export">
        <div className="group-head">
          <h3>Multi-Vendor Export</h3>
          <span className="tag tag-ok">
            <ShieldCheck size={11} /> zero lock-in
          </span>
        </div>
        <button type="button" className="btn btn-primary btn-block" onClick={() => void doExport("zip")} disabled={busy !== null}>
          {busy === "zip" ? <span className="spinner" /> : <FileArchive size={16} />}
          <span>
            Full Multi-Vendor RFQ Bundle (.ZIP)
            <small>OTSF JSON · BOM CSV · RFQ Markdown · DXF · Cope Wraps · STEP · STL · G-code</small>
          </span>
        </button>
        <div className="export-grid">
          {EXPORTS.map((e) => (
            <button key={e.format} type="button" className="btn btn-sm" title={e.title} onClick={() => void doExport(e.format)} disabled={busy !== null}>
              {busy === e.format ? <span className="spinner" /> : <Download size={12} />} {e.label}
            </button>
          ))}
        </div>
        {!hasCam && <p className="hint">G-code joins the bundle once a CAM job has been run (CAM tab).</p>}
        {exportMsg && <p className={exportMsg.tone === "ok" ? "ok-text" : "error-text"}>{exportMsg.text}</p>}
      </section>

      {/* ------------------------------------------------ issues */}
      <section className="group">
        <div className="group-head">
          <h3>DFM Issues</h3>
          <span className="mono muted">{issues.length}</span>
          <span className="spacer" />
          <div className="seg seg-sm">
            {(["all", "error", "warning", "info"] as const).map((f) => (
              <button key={f} type="button" className={`seg-btn ${filter === f ? "is-on" : ""}`} onClick={() => setFilter(f)}>
                {f}
              </button>
            ))}
          </div>
        </div>
        {shown.length === 0 ? (
          <p className="hint">{issues.length === 0 ? "No issues — every check passed." : "Nothing at this severity."}</p>
        ) : (
          <ul className="issues">
            {shown.map((issue, i) => {
              const sev = severityOf(issue);
              const strings: string[] = [];
              collectStrings(issue, strings);
              const ids = [...new Set(strings.filter((s) => meshIds.has(s)))];
              const code = issue.code ?? issue.check ?? issue.rule ?? issue.kind;
              const message = issue.message ?? issue.detail ?? issue.description ?? JSON.stringify(issue);
              const suggestion = issue.suggestion ?? issue.fix ?? issue.hint;
              return (
                <li key={i} className={`issue issue-${sev}`}>
                  <button type="button" className="issue-main" disabled={ids.length === 0} onClick={() => onSelect(ids[0])} title={ids.length > 0 ? "Highlight in viewport" : undefined}>
                    {sev === "error" ? <XCircle size={14} /> : sev === "warning" ? <AlertTriangle size={14} /> : <Info size={14} />}
                    <span>
                      {typeof code === "string" && <b className="mono">{code}</b>}
                      {String(message)}
                      {typeof suggestion === "string" && <em>{suggestion}</em>}
                    </span>
                  </button>
                  {ids.length > 0 && (
                    <div className="issue-ids">
                      {ids.slice(0, 6).map((id) => (
                        <button key={id} type="button" className="tag tag-link mono" onClick={() => onSelect(id)}>
                          {id}
                        </button>
                      ))}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      {/* ------------------------------------------------ weldments */}
      <section className="group">
        <div className="group-head">
          <h3>Weldments</h3>
          <span className="mono muted">{dfm.weldments?.length ?? 0}</span>
        </div>
        <DataTable rows={dfm.weldments ?? []} />
      </section>

      {/* ------------------------------------------------ bend schedules */}
      <section className="group">
        <div className="group-head">
          <h3>CNC Bend Schedule</h3>
          <span className="mono muted">YBC / LRA · {dfm.bend_schedules?.length ?? 0} runs</span>
        </div>
        {(dfm.bend_schedules ?? []).length === 0 && <p className="hint">No bent runs in this design.</p>}
        {(dfm.bend_schedules ?? []).map((sched, i) => {
          const nested = Object.entries(sched).find(([, v]) => Array.isArray(v) && v.length > 0 && v.every(isObj)) as [string, JsonObject[]] | undefined;
          const header = Object.entries(sched).filter(([k, v]) => k !== nested?.[0] && v !== null && (typeof v !== "object" || (Array.isArray(v) && v.every((x) => typeof x === "number"))));
          const title = sched.name ?? sched.tube_name ?? sched.tube_id ?? sched.id ?? `Run ${i + 1}`;
          return (
            <div key={i} className="sched">
              <button type="button" className="sched-head" onClick={() => pickFromRow(sched)}>
                <b>{String(title)}</b>
                <span className="mono">
                  {header
                    .filter(([k]) => !["name", "tube_name"].includes(k))
                    .map(([k, v]) => `${prettyKey(k).label} ${fmtValue(k, v)}`)
                    .join("  ·  ")}
                </span>
              </button>
              {nested && <DataTable rows={nested[1]} />}
            </div>
          );
        })}
      </section>

      {/* ------------------------------------------------ OSH Cut */}
      <section className="group osh">
        <div className="group-head">
          <h3>OSH Cut Cloud Bridge</h3>
        </div>
        <p className="osh-label">
          <PackageCheck size={12} /> <em>Optional Vendor Adapter — Zero Lock-In</em>
        </p>
        <p className="hint">
          Opt-in only. These two buttons send this design to <span className="mono">app.oshcut.com</span>. Everything above works fully offline and exports to any shop.
        </p>
        <div className="row2">
          <button type="button" className="btn btn-sm" disabled={oshBusy !== null}
            onClick={() => window.confirm("Send this design to OSH Cut for a cloud DFM review? The geometry is uploaded to app.oshcut.com.") && void runOsh("review")}
          >
            {oshBusy === "review" ? <span className="spinner" /> : <ShieldCheck size={13} />} Run cloud DFM review
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={oshBusy !== null}
            onClick={() => window.confirm("Publish this design to OSH Cut Tube Designer? The geometry is uploaded to app.oshcut.com.") && void runOsh("publish")}
          >
            {oshBusy === "publish" ? <span className="spinner" /> : <CloudUpload size={13} />} Publish to Tube Designer
          </button>
        </div>
        {osh?.error && <p className="error-text">OSH Cut {osh.op} failed: {osh.error}</p>}
        {osh?.result !== undefined && (
          <div className="osh-result">
            {oshUrl && (
              <a className="btn btn-sm btn-primary" href={oshUrl} target="_blank" rel="noreferrer noopener">
                <ExternalLink size={13} /> Open in OSH Cut editor
              </a>
            )}
            {oshSummary.length > 0 && (
              <dl className="hud-meta mono">
                {oshSummary.map(([k, v]) => (
                  <div key={k}>
                    <dt>{prettyKey(k).label}</dt>
                    <dd>{fmtValue(k, v)}</dd>
                  </div>
                ))}
              </dl>
            )}
            <details>
              <summary>Raw {osh.op} response</summary>
              <pre className="code mono">{typeof osh.result === "string" ? osh.result : JSON.stringify(osh.result, null, 2)}</pre>
            </details>
          </div>
        )}
      </section>
    </div>
  );
}
