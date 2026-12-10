# ColdSteel

**A local-first, vendor-neutral parametric tube-frame CAD/CAM studio.**

ColdSteel generates a complete CNC-bent tube chassis from a handful of parameters, checks it for
manufacturability, shows it live in a WebGPU 3D viewport, lets a **local LLM** (or any MCP client)
edit it by intent, and exports an **open fabrication and RFQ package** that any tube or sheet shop
can quote. Flat plates can be nested and posted to verified G-code for your own plasma, laser or
mill.

Nothing leaves your machine unless you ask it to. No vendor account is required for anything.

> [!CAUTION]
> ## G-code safety: read this before cutting anything
>
> ColdSteel's CAM output comes from [camlib](https://github.com/stevecad/camlib), which is
> **experimental software, not production ready**. The notice below is camlib's own and applies
> in full to every program ColdSteel exports:
>
> > **camlib is experimental and under active development. Its toolpaths and G-code have not been
> > proven on real machines. Its declared-machine crash check covers nominal paths and
> > caller-supplied physical geometry, not the actual setup or controller execution.**
> >
> > **Review and test ALL G-code THOROUGHLY before running it on any machine:**
> >
> > - simulate the posted file in independent verification software;
> > - check every work offset, tool length and tool number against your setup;
> > - dry-run above the part, then single-block the first run with the rapid and feed overrides
> >   turned down and a hand on feed hold / E-stop.
> >
> > A wrong program can destroy the machine, the tool, the fixture and the part, and can injure or
> > kill. You use camlib entirely at your own risk. It is provided under the MIT license **with no
> > warranty of any kind**.
>
> On top of that, ColdSteel releases programs as an **unverified machine preview**: by default
> (`accept_unchecked_machine: true`) no machine crash model is checked at all. The warning is
> written into every G-code header, shown permanently in the CAM panel, returned by the
> `run_cam_gcode` tool, and shipped as `GCODE_SAFETY_README.txt` in the RFQ bundle. Feeds, pierce
> delays and cut heights are starting points, not settings for your machine.

## Credits

ColdSteel stands on two projects. Please credit them if you build on this.

| Project | What ColdSteel takes from it |
| --- | --- |
| **[Sloth-Kart](https://github.com/slothworks-studio/sloth-kart)** by **Sloth** &lt;sloth@slothworks.studio&gt; | The frame itself. ColdSteel is a fork of Sloth-Kart's parametric go-kart frame generator: the chassis layout, parametric stations, coordinate convention, material presets, flange and cope strategy, and the baseline 64 × 50 in 4130 design are Sloth-Kart's, ported from Python to Rust. The OSH Cut client is ported from Sloth-Kart's `oshcut_mcp.py` and `oshcut_workflow.py`. |
| **[camlib](https://github.com/stevecad/camlib)** (MIT license, © camlib contributors / [STEVEcad](https://stevecad.studio)) | All CAM: sheet nesting, thermal (plasma / laser) and 3-axis mill toolpaths, postprocessors, and decode-and-replay verification of every posted program. Used natively as a Rust crate. Its safety notice above is mandatory reading. |
| **[STEVEcad](https://stevecad.studio)** | Upstream home of `camlib` and planned CAD-drawing / B-rep / FEA / multi-vendor quoting bridge (see [STEVEcad & competitive quoting roadmap](#stevecad--multi-vendor-quoting-roadmap)). |

**[OSH Cut](https://app.oshcut.com/tube-designer/)** is supported as an *optional, opt-in* vendor
adapter (see [OSH Cut adapter](#optional-osh-cut-adapter)). Sloth-Kart was designed natively for
OSH Cut's Tube Designer; ColdSteel keeps that path working but does not depend on it.

Sloth-Kart's repository had no license file in the checkout ColdSteel was forked from. Check
upstream for its terms before redistributing the frame design.

## Philosophy: local-first, zero lock-in

- **The design is yours.** The primary output is the *Open Tube & Sheet Frame* (OTSF) JSON plus
  standard formats: STEP, STL, OBJ, DXF, SVG, CSV and Markdown. No proprietary file is ever the
  source of truth.
- **Quotes are multi-vendor.** The RFQ package describes parts by physical specification (ASTM /
  AMS material, OD × wall, bend radius, YBC bend tables), not by any vendor's catalog ids. Send the
  same zip to as many shops as you like.
- **The AI is local.** Intent chat talks to an OpenAI-compatible server on your own network.
- **Cloud is opt-in, per action.** The only code that contacts a third party is the OSH Cut
  adapter, and only when you click its button or explicitly confirm the tool call.

## Architecture

```
                         ┌──────────────────────────────────────────┐
  Browser (web/)         │            coldsteel-server              │
  React + Three.js       │        Rust · axum · 127.0.0.1:3847      │
  WebGPU viewport        │                                          │
        │  REST /api/*   │  main.rs    routes, exports, static SPA  │
        ├───────────────▶│  state.rs   AppState: config, design,    │
        │  WS /ws        │             scene, DFM, CAM, undo/redo   │
        │◀───────────────│             ── broadcast ──▶ /ws         │
                         │  mcp.rs     13 tools, JSON-RPC 2.0       │
  MCP clients            │  llm.rs     intent chat tool loop        │
  (Claude, Cursor, ...)  │  oshcut.rs  optional vendor adapter      │
        │  POST /mcp     └───────┬───────────────┬──────────────┬───┘
        ├───────────────▶        │               │              │
        │  or stdio              ▼               ▼              ▼
        └─ --stdio-mcp    coldsteel-core    local LLM       OSH Cut MCP
                          (Rust library)    OpenAI API      (opt-in only)
                                 │          $COLDSTEEL_LLM_URL
                                 │          (default 127.0.0.1:8200)
       config ─▶ frame ─▶ geometry (scene) ─▶ dfm ─▶ rfq (exports)
                                 │
                                 └─▶ cam ─▶ camlib (nest · toolpath · post · verify)
```

One design lives in the server. Every change, whether from a slider, the chat, or an external MCP
client, goes through the same validated path: validate `FrameConfig` → rebuild the frame, scene and
DFM report → bump `revision` → broadcast over the WebSocket. Every open browser tab follows along.

| Path | Contents |
| --- | --- |
| `crates/coldsteel-core/` | Frame generator, geometry, DFM, RFQ exports, camlib CAM. No I/O. |
| `crates/coldsteel-server/` | REST, WebSocket, MCP, LLM orchestration, OSH Cut adapter. |
| `web/` | React + Three.js (WebGPU) studio. |
| `docs/CONTRACT.md` | Interface contract between the three. |

## Quickstart

Requirements: Rust 1.88+ and Node 20+. `camlib` is fetched automatically by Cargo from
`https://github.com/stevecad/camlib` (to develop against a local checkout of `camlib`, add a
gitignored `.cargo/config.toml` `[patch."https://github.com/stevecad/camlib.git"]` entry).

```sh
# 1. Build the web studio
cd web && npm install && npm run build && cd ..

# 2. Run the server (serves the studio, the API and MCP)
cargo run --release -p coldsteel-server

# 3. Open http://127.0.0.1:3847
```

For frontend development run `npm run dev` in `web/` and open `http://localhost:5173`; Vite proxies
`/api`, `/ws` and `/mcp` to the server.

```
coldsteel-server [OPTIONS]
    --host <HOST>        Address to bind [default: 127.0.0.1]; non-loopback needs --allow-lan
    --allow-lan          Allow a non-loopback --host such as 0.0.0.0 (no login: trusted networks only)
    --port <PORT>        Port to bind [default: 3847]
    --llm-url <URL>      OpenAI-compatible LLM server [default: $COLDSTEEL_LLM_URL or http://127.0.0.1:8200]
    --allow-llm-host <HOST[:PORT]>
                         Extra LLM host a request may pick with llm_url (repeatable, comma-separated;
                         also $COLDSTEEL_ALLOW_LLM_HOSTS)
    --web-dist <DIR>     Built web studio to serve [default: ./web/dist]
    --stdio-mcp          Speak MCP on stdin/stdout instead of serving HTTP
    --standalone         With --stdio-mcp: keep a private design, never attach to a running server
```

The server has no authentication. It binds to loopback by default and refuses any other address
unless you pass `--allow-lan`. See [Security model](#security-model).

## The frame

Units are **inches, Z-up**: `+X` forward (`X = 0` is the rear axle, `X = wheelbase_length` the
front axle), `+Y` driver's left (`Y = 0` is the centerline), `+Z` up (`Z = 0` is the bottom of the
lower rails). CAM works in millimetres (`1 in = 25.4 mm`, exact).

| Parameter | Default | Range |
| --- | --- | --- |
| `wheelbase_length` | 64.0 | 54 – 80 |
| `wheelbase_width` | 50.0 | 40 – 64 |
| `material` | `4130` | `4130`, `1020_dom`, `a513`, `6061_t6` |
| `include_roll_cage` / `include_sidepods` / `include_belly_pan` | on / on / off | |
| `cockpit_half_width` | 10.0 | 8 – 14 |
| `beltline_height` | 11.5 | 9 – 15 |
| `dash_height` | 18.5 | 15 – 24 (≥ beltline + 4) |
| `roll_cage_height` | 37.5 | 32 – 44 (≥ beltline + 16) |

Beyond parameters you can add custom tubes (straight or bent, with optional bolt-on flanges),
suppress and restore stock tubes, and override flanges. Undo history is 50 steps.

## MCP setup

ColdSteel is an MCP server (protocol `2025-03-26` and `2024-11-05`). Tool calls edit the live design,
so the browser viewport updates as the agent works.

**Streamable HTTP** (server already running):

```sh
claude mcp add --transport http coldsteel http://127.0.0.1:3847/mcp
```

**stdio** (Claude Desktop, Cursor, and other clients that launch a process):

```json
{
  "mcpServers": {
    "coldsteel": {
      "command": "/absolute/path/to/coldsteel/target/release/coldsteel-server",
      "args": ["--stdio-mcp"]
    }
  }
}
```

In stdio mode, if a ColdSteel server is already listening on `--host`/`--port`, calls are forwarded
to it so the agent and your browser share one design. Otherwise (or with `--standalone`) the design
lives in the stdio process. stdout carries only protocol messages; logs go to stderr.

| Tool | What it does |
| --- | --- |
| `get_design_state` | Config, stations, key dimensions, DFM summary, custom and suppressed tubes |
| `update_frame_parameters` | Change any of the 11 frame parameters |
| `add_custom_tube` | Add a straight or CNC-bent tube, with optional end flanges |
| `remove_tube` / `restore_tube` | Delete a custom tube, suppress or restore a stock tube |
| `list_tubes_and_flanges` | Tubes, flanges and covers, filterable by weldment or category |
| `run_dfm_check` | Issues, weights, weldments, YBC / LRA bend schedules |
| `run_cam_gcode` | Nest plates and post camlib-verified G-code (laser, plasma, mill) |
| `get_rfq_summary` | Vendor-neutral BOM and RFQ sheet |
| `export_stevecad_project` | Generate parametric STEVEcad B-rep CAD + ANSI D engineering drawing scripts (`design` or `part`) |
| `undo_change` / `redo_change` / `reset_design` | History |
| `oshcut_review_optional` | Opt-in cloud review; requires `confirm_cloud_upload: true`. MCP clients only: the built-in chat model is never offered it and is refused if it calls it |

`POST /mcp` must be `Content-Type: application/json`, and it rejects requests whose `Origin` is not
a loopback address, so a web page on another site cannot drive the tools. A JSON-RPC batch may hold
at most 16 messages.

## Local LLM setup

The **Chat** tab sends your request to an OpenAI-compatible server (llama.cpp, vLLM, Ollama,
LM Studio, TabbyAPI, ...). The model gets a system prompt grounded in the live design (coordinate
system, stations, materials, current dimensions) and **the MCP tools above, except the cloud
upload**. It runs up to six tool rounds per message, inside one 120-second deadline (45 seconds per
model call); each call appears in the chat and updates the viewport as it lands.

```sh
export COLDSTEEL_LLM_URL=http://127.0.0.1:8200       # or your LAN inference box
cargo run --release -p coldsteel-server -- --llm-url http://localhost:11434
```

The URL can also be changed per session in the chat panel, but only to the configured server, a
loopback address, or a host you allowed at startup:

```sh
cargo run --release -p coldsteel-server -- --allow-llm-host gpu-box.lan --allow-llm-host 10.0.0.5:8000
```

Use a model with real tool calling (OpenAI-style `tool_calls`). A model that only writes calls into
its reply text (`<tool_call>{...}</tool_call>` or fenced JSON) will not change the design: that
text is never executed, because it cannot be told apart from an example or from injected content.
A slow model that needs more than 45 seconds for one call gets a `504`.

```sh
curl http://127.0.0.1:3847/api/llm/models
curl http://127.0.0.1:3847/api/chat -H 'Content-Type: application/json' -d '{
  "model": "Qwen4-35B-A3B",
  "messages": [{"role": "user", "content": "Widen the track to 54 in and add a belly pan"}]
}'
# -> { "reply": "...", "tool_calls": [{ "name", "arguments", "ok", "summary" }], "revision", "model" }
```

The model is as good as the model. Check what it did: every edit is listed and undoable.

## Multi-vendor RFQ guide

1. Design the frame and clear the DFM panel (errors block a clean quote; warnings are judgment calls).
2. Download the **RFQ bundle** (`GET /api/export/zip`). It contains:

   | File | For |
   | --- | --- |
   | `RFQ.md` | Bid-ready sheet: material specs, tolerances, cut list, bend schedule, hardware |
   | `bom.csv` | Bill of materials for spreadsheets and ERP |
   | `frame.otsf.json` | Open Tube & Sheet Frame v1.0: the complete machine-readable design |
   | `frame.step` / `.stl` / `.obj` | 3D CAD (STEP AP214 opens in FreeCAD, Fusion, SolidWorks, Onshape) |
   | `flat_patterns.dxf` | Strict R12 flange and cover flat patterns (`OUTER`, `HOLES`, `ANNOT` layers + 1.000 in calibration bar) |
   | `cope_wraps.svg` | 1:1 printable tube-notching wrap templates |
   | `stevecad/` | Parametric STEVEcad multi-component `Design` (analytic hollow B-rep tubes + solid bolted flanges + 3 ANSI D engineering drawings) |
   | `gcode/` | Your last released CAM program plus its safety readme, if you ran one |
   | `optional/oshcut_design.json` | OSH Cut shorthand, only for materials OSH Cut stocks |

3. Send the same bundle to several shops. A **tube bender** needs `RFQ.md`, the YBC tables and the
   STEP file. A **laser or plasma shop** needs `flat_patterns.dxf` and the BOM. A **manual fab shop**
   can work from the cut list and the cope wrap templates with a notcher and a hand bender.
4. Or cut the plates yourself: the **CAM** tab nests them and posts G-code for GRBL, LinuxCNC
   (QtPlasmaC and mill), Haas NGC and Centroid. Read the safety notice at the top first.

Each format is also available on its own:
`/api/export/{zip|otsf|bom.csv|rfq.md|dxf|wraps.svg|stl|obj|step|oshcut.json|gcode|steve.py|steve.zip}`.

### Optional OSH Cut adapter

If you want OSH Cut's own DFM review or a saved Tube Designer link, the DFM panel has **Review** and
**Publish** buttons (`POST /api/oshcut/review`, `POST /api/oshcut/publish`). These upload the design
to `https://app.oshcut.com/api/mcp`. Publishing is refused if their review reports errors.

Both buttons ask you to confirm, then fetch a one-shot token from `POST /api/oshcut/confirm-token`
and send it as `{ "confirm_token": "..." }`. Without a fresh token the server answers `403` and
sends nothing. The chat model cannot trigger an upload.

`6061_t6` is rejected up front, before anything is sent: ColdSteel has no OSH Cut catalog mapping
for it. Use the open RFQ package for aluminum.

### STEVEcad & multi-vendor quoting roadmap

ColdSteel is designed to sit cleanly alongside **[STEVEcad](https://stevecad.studio)** and pluggable fabrication vendors so you can **make locally or bid competitively across multiple shops**:

1. **Local-first design & in-house CAM (available now):** Parametric tube frame + WebGPU viewport + local LLM / MCP editing + open RFQ bundle + native Rust `camlib` nesting and G-code for your own laser, plasma table, or 3-axis mill.
2. **STEVEcad B-rep CAD & engineering drawing export (available now):** Export any ColdSteel design via `GET /api/export/steve.zip` (multi-component `Design`), `GET /api/export/steve.py` (single-file `Part`), the RFQ `.zip` (`stevecad/`), or the `export_stevecad_project` MCP tool. Emits analytic CadQuery/OpenCascade hollow swept tubes (tangent lines + circular bend arcs), solid bolted flanges, and `steve.drawing.Drawing` ANSI D sheets (`dual_units="mm"`, orthographic + isometric views, BOM, balloons, title blocks, tolerances, and YBC notes) for PDF/SVG/DXF drawings, analytic B-rep STEP, and CalculiX FEA.
3. **Competitive multi-vendor quoting (next):** Fan the same Open Tube & Sheet Frame (OTSF) + STEVEcad drawing/STEP package out to multiple quote channels side by side — local `camlib` self-fab cost estimate, OSH Cut, SendCutSend, RMFG, Noramark (verified U.S. fab shops), and independent local shops — comparing landed cost, lead time, and tolerance capability without vendor lock-in.

## REST and WebSocket API

| Endpoint | |
| --- | --- |
| `GET /api/health` | `{ status, version, llm_url, camlib_enabled }` |
| `GET /api/state` | `{ revision, config, scene, dfm, cam_result, can_undo, can_redo, materials, sheet_groups, sheet_parts, design_name, stations_in }` |
| `POST /api/config` | Replace the `FrameConfig`; returns the new state |
| `POST /api/patch` | Merge a partial `ConfigPatch`; returns the new state |
| `POST /api/undo` · `/api/redo` · `/api/reset` | History (body `{}`); `409` when there is nothing to undo or redo |
| `POST /api/cam/run` | Run a `CamJobConfig`; returns the `CamJobResult` |
| `GET /api/export/{format}` | Downloads, with `Content-Type` and `Content-Disposition` |
| `GET /api/llm/models[?llm_url=]` | Model ids from the LLM server; `403` for a host that is not allowed |
| `POST /api/chat` | `{ model?, messages, llm_url? }` → `{ reply, tool_calls, revision, model }` |
| `POST /api/oshcut/confirm-token` | Needs `X-ColdSteel-Confirm: 1`; → `{ confirm_token, expires_in_s: 60, single_use: true }` |
| `POST /api/oshcut/review` · `/publish` | Opt-in OSH Cut adapter; body `{ confirm_token, update_id? }`, `403` without a fresh token |
| `POST /mcp` | MCP, JSON-RPC 2.0 |
| `GET /ws` | `{ type: "state_updated" \| "cam_updated" \| "chat_tool_call", revision, payload }` |

Every `POST` must carry `Content-Type: application/json`. Errors are `{ "error": "..." }` with
`400` (invalid input), `403` (origin, host, LLM host or confirmation token refused), `409` (not
applicable now), `413` (body over 2 MiB), `415` (not JSON), `422` (unsupported by the vendor
adapter), `502` (LLM or vendor unreachable) or `504` (LLM too slow).

### CAM job safety fields

**Z0 is the underside of the sheet, the table, not the top of the material.** Touch off there. If
you zero on top of the sheet the way many laser, plasma and router setups do, a mill program runs
one sheet thickness into the bed. The setup note in the G-code header says the same.

- `cut_through_spoilboard` (mill, default `false`). Off, the mill floor stops 0.15 mm above Z0 and
  leaves a thin protective skin, so the cutter does not reach the table. Turn it on only with a
  sacrificial spoilboard under the sheet; the program then cuts to Z0. The CAM panel shows it as
  "Cut through to Z0 spoilboard (unchecked = +0.15mm protective skin)".
- `pierce_delay_s` and `pierce_height_mm` (laser, plasma). Every thermal controller ColdSteel posts
  for is fixed-height, so the program contains no pierce dwell and no separate pierce height. The
  defaults are `pierce_delay_s: 0` and `pierce_height_mm` equal to `cut_height_mm`, and a job that
  asks for anything else is rejected with `400` instead of being accepted and not posted.
  QtPlasmaC and Centroid own pierce height and pierce delay in their material tables: set them
  there.

CAM enums are snake_case on the wire: `process` is `laser`, `plasma` or `mill`; `controller` is
`grbl_laser`, `grbl_mill`, `linux_cnc_qt_plasma_c`, `linux_cnc_mill`, `haas_ngc`, `centroid_plasma`
or `centroid_mill`. `sheet_group` is `all`, one of the state's `sheet_groups` (for example
`0.188_a36`), or a plate id from `sheet_parts`. A CAM result is discarded when the plates it cut
change.

## Security model

ColdSteel has no login. What it has instead is a server that only listens on your own machine and
refuses to be driven by anything that is not the studio or a local tool. A web page you happen to
have open in another tab is treated as hostile.

**Where it listens.** The default bind is `127.0.0.1:3847`. `--host 0.0.0.0`, a LAN address or a
host name is refused at startup unless you also pass `--allow-lan`. With `--allow-lan`, everyone who
can reach the port can edit the design and use the LLM proxy. Use it only on a network you trust.

**Who may call it.** Every request to `/api`, `/mcp` and `/ws` is checked before a handler runs:

| Check | Refused with |
| --- | --- |
| `Host` is not `localhost`, `127.0.0.1` or `[::1]` (DNS rebinding). Skipped with `--allow-lan`. | `403` |
| `Origin` is present and is not a loopback origin. With `--allow-lan`, the server's own origin (`Origin` equals `Host`) is accepted too. | `403` |
| `Sec-Fetch-Site: cross-site` on any request; `same-site` on a `POST`. | `403` |
| A `POST` whose `Content-Type` is not `application/json`. | `415` |

The content-type rule is what stops a drive-by `fetch`: `text/plain` and form posts are the only
bodies a browser will send to another origin without asking first, and they are refused. A JSON
post needs a CORS preflight, and the preflight is granted to loopback origins only. The WebSocket
is checked the same way before the upgrade, because CORS does not apply to WebSockets and every
frame carries the whole design. Request bodies are capped at 2 MiB and MCP batches at 16 messages.

Tools that are not browsers (curl, MCP clients, `--stdio-mcp`) send no `Origin` and work as before,
as long as they send `Content-Type: application/json`:

```sh
curl http://127.0.0.1:3847/api/reset -H 'Content-Type: application/json' -d '{}'
```

**Sending a design to the cloud.** The only thing that leaves the machine is the optional OSH Cut
upload, and it takes a click. The **Review** and **Publish** buttons first ask the server for a
confirmation token (`POST /api/oshcut/confirm-token` with the header `X-ColdSteel-Confirm: 1`).
The token works once and expires after 60 seconds. `/api/oshcut/review` and `/api/oshcut/publish`
answer `403` without it. The chat model cannot do this for you: `oshcut_review_optional` is not in
the tool list the model is given, and if the model calls it anyway the call is refused, whatever
arguments it sends. An MCP client you connected yourself can still call it with
`confirm_cloud_upload: true`.

**The LLM proxy.** `llm_url` in a request may only name the server's configured LLM (`--llm-url`,
same host and port), a loopback address, or a host you listed with `--allow-llm-host` /
`COLDSTEEL_ALLOW_LLM_HOSTS`. Anything else is `403`. Link-local and cloud-metadata addresses
(`169.254.0.0/16`, `fe80::/10`), `0.0.0.0` and `::` are refused even if allowlisted, and a host name
is checked again after DNS. The server never follows HTTP redirects. Only structured `tool_calls`
from the model are executed; JSON or `<tool_call>` text in a reply is shown as text and never run.
One chat request has 120 seconds in total and 45 seconds per model call.

What this does not cover: other programs and other users on the same machine can reach a loopback
port, and there is still no authentication. Do not run ColdSteel on a shared host.

## Development

```sh
cargo test --workspace                    # core + server (REST, MCP, exports, CAM, chat, adapter)
cargo clippy --workspace --all-targets
cd web && npm run build                   # type-check + production build
```

Server tests start real servers on ephemeral ports and use scripted stand-ins for the LLM and for
OSH Cut; they never contact either.

## License

The ColdSteel workspace is declared MIT in `Cargo.toml`. camlib is MIT, © camlib contributors.
The frame design derives from Sloth-Kart by Sloth; see [Credits](#credits). ColdSteel is a design
aid, not an engineering sign-off: a vehicle frame that carries a person needs review by someone
qualified to do it.
