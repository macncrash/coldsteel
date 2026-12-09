# ColdSteel adversarial QA

Independent red-team and fabrication review of the ColdSteel repository.
Read-only. No product code was changed. Evidence is the Rust, TypeScript, and camlib
sources cited below, including the unit tests that lock the current behavior in.
`cargo test` was not re-run for this report.

Reviewer stance: two fab shops should be able to quote and build the frame from the
ZIP alone, and a browser tab on another origin should not be able to drive the
process while `coldsteel-server` is bound to loopback.

## Executive verdict

**FAIL**

The 90° bend math is sound, YBC feed does not double-count setback, plate winding is
forced the right way, camlib and ZIP work are off the async worker, the frontend
disposes geometries on update and unmount, and both upstream projects are credited
honestly. That is not enough to ship.

A page on another origin can change the live design, start CAM, and publish the
frame to OSH Cut, because JSON bodies are accepted with no `Content-Type` check and
only `POST /mcp` looks at `Origin`. `/ws` has no origin check and pushes the full
design snapshot. The RFQ markdown tells a shop to notch "from" a centerline length
whose template zero is not that end, treats every cope as the acute joint, and
advertises tab-and-slot on joints that have no tab geometry. GRBL files are edited
after camlib's decode replay and are still bannered as decode-verified. Local DFM
reports zero warnings on 6061-T6 because the tests require that.

Do not send the ZIP to a shop, and do not leave the server running while browsing,
until the top ten fixes below are in.

## Summary

| ID | Severity | Pillar | One-line failure |
| --- | --- | --- | --- |
| SEC-01 | CRITICAL | Server | Other-origin page can POST state changes and OSH Cut publish; no preflight |
| SEC-02 | HIGH | Server | `/ws` has no Origin check and broadcasts the full snapshot |
| SEC-03 | HIGH | Server / LLM | `llm_url` is an open proxy; the model can set `confirm_cloud_upload` |
| FAB-01 | HIGH | RFQ | Cope template zero is not the cut end the RFQ tells the shop to notch from |
| FAB-02 | HIGH | Geometry | `angle_from_square` is unsigned, so obtuse copes get the acute wrap |
| FAB-03 | HIGH | RFQ | YBC rotation sign, which end is the start, and springback are not in the package |
| FAB-04 | HIGH | RFQ | 142 joints are marked tabbed; no tab, slot, width, or clocking exists |
| FAB-05 | HIGH | RFQ | STEP is an open faceted shell; R12 DXF units are a nonstandard header |
| CAM-01 | HIGH | CAM | GRBL `G43 H1` is commented out after verification; the banner still says verified |
| CAM-02 | HIGH | CAM | Z0 is the table and the floor is Z0; top-of-sheet setup drives through the sheet |
| DFM-01 | HIGH | DFM | 6061-T6 bend-crack and HAZ loss are Info, and tests require 0 warnings |
| FAB-06 | MEDIUM | Geometry | OD–OD fishmouth, silent `sqrt` clamp, 85° clamp, no kerf |
| FAB-07 | MEDIUM | RFQ | Wrap SVG page is 10.5 in wide and clips a large tube |
| GEO-01 | MEDIUM | Geometry | Mesh CLR shrinks when tangents overlap; cut length and weight do not |
| DFM-02 | MEDIUM | DFM | Tire check is a static Y-cylinder; flange corners use half the plate size |
| DFM-03 | MEDIUM | DFM | Interference is straight centerlines only, and end zones are exempt |
| DFM-04 | LOW | DFM | Fastener rows are complete; their weight is hard-coded 0 |
| CAM-03 | MEDIUM | CAM | `pierce_delay_s` and `pierce_height_mm` are accepted and then not posted |
| CAM-04 | MEDIUM | CAM | Mill skips small round holes only; narrow elliptical slots are still cut |
| SRV-01 | MEDIUM | Server | `compile()` runs on the async worker under the state write lock |
| LLM-01 | MEDIUM | LLM | Fallback parser executes tool JSON in assistant prose; chat can run ~30 min |
| FE-01 | LOW | Frontend | WebGPU `PMREMGenerator` and pierce `InstancedMesh` buffers are not disposed |
| FE-02 | LOW | Frontend | Unsuffixed sheet coordinates that fit the inch sheet are scaled ×25.4 |

Checked and not a bug: bend setback, YBC feed accounting, default plate winding,
loopback CORS predicate, `spawn_blocking` for CAM and ZIP, config validation against
NaN and non-positive sheet/kerf/feed, MCP tool errors that do not panic, React text
rendering (no `dangerouslySetInnerHTML`), viewport dispose on unmount, and the
Sloth-Kart / camlib credits.

## What was checked and holds

**Setback and developed length.** `compute_run_path` uses
`T = CLR * tan(min(theta/2, 89°))` (`geometry.rs` 99–131). Developed length is the
sum of trimmed straights plus `CLR * theta` per bend (`geometry.rs` 142, 203–204).
The 90° case in the tests (CLR 3 in, setback 3 in, arc `1.5π`) matches that formula.

**YBC feed does not double-count.** `compute_bend_schedule` (`geometry.rs` 263–322)
accumulates `straight_lengths_in`, which are already `segment − setback_in − setback_out`,
then resets the accumulator after each bend. A 90° program with CLR 3 in feeds 7.0 in
then 4.0 in and finishes with a 7.0 in straight. Rotation is the signed angle between
successive bend-plane normals about the incoming axis (right-hand along the feed),
with values at or below −179.95° folded to +180°. The bug is that this convention is
not written into the RFQ (FAB-03), not that the feed subtracts the setback twice.

**Plate winding.** `plate_to_mm` (`cam.rs` 343–368) forces a positive signed area on
the outer polygon and a negative one on every inner polygon. Roll-cage slots are
built clockwise in `slot_polygon` (`frame.rs` 622–635). That part of the
`FlatPlateSpec` → region path is correct. It is not covered by a camlib `prepare()`
assertion on an elliptical slot (CAM-04).

**Server shape that is already right.** Default bind is `127.0.0.1:3847`. The CORS
predicate allows only `localhost`, `127.0.0.1`, and `::1` (`main.rs` 254–263,
332–338). `POST /mcp` rejects a non-local `Origin` (`main.rs` 265–272). CAM
(`state.rs` 343) and ZIP/STEP export (`main.rs` 165) use `spawn_blocking`.
`validate_config` (`cam.rs` 1350–1384) rejects non-finite, ≤0, and over-max sheet,
kerf, and feed. `execute_tool` (`mcp.rs` 677–702) returns `ok: false` instead of
panicking. OSH Cut export refuses 6061 before any network call. The reqwest client
is a normal redirect-following client (`state.rs` 240–244); that becomes SEC-03.

**Frontend.** `setScene` disposes frame, tire, and centerline geometries before
rebuild (`engine.ts` 280–286). `setCamSheet` disposes the sheet group and converts
millimetres to inches with `1/25.4` (`engine.ts` 432–441). `dispose` cancels the
animation frame, disconnects the `ResizeObserver`, removes pointer listeners,
disposes controls, scene objects, the environment texture, and the renderer
(`engine.ts` 718–736). `Viewport3D` drops an in-flight create and disposes on
unmount, and reads `onSelect` through a ref (`Viewport3D.tsx` 54–97). Chat tool
arguments are rendered as React text. No `dangerouslySetInnerHTML` or `innerHTML`
assignment exists under `web/src`. Reconnect backs off and refreshes an existing
snapshot. These are residuals, not a leak-on-every-frame (FE-01, FE-02).

**Attribution.** `README.md` 13–55 names Sloth-Kart
(`slothworks-studio/sloth-kart`, Sloth, the Python-to-Rust port, the OSH Cut client)
and camlib (`stevecad/camlib`, MIT, experimental, the kill/no-warranty notice quoted
in full). It states that the Sloth-Kart checkout had no license file. `docs/CONTRACT.md`
repeats the credit. G-code headers carry camlib's warning. This pillar passes. The
honesty gaps are the ones in CAM-01, FAB-01, and FAB-04, where the package over-claims
what the bytes contain.

## Detailed findings

### SEC-01 — Cross-origin requests mutate the design and can publish it

- **Severity:** CRITICAL
- **File & line(s):** `crates/coldsteel-server/src/main.rs` 80–86, 108–134, 218–246, 254–272, 332–356
- **Root cause:** `parse_body` treats an empty body as `{}` and does not check
  `Content-Type`. The comment says this is so `curl -d` works without headers.
  CORS (`AllowOrigin` predicate, loopback only) only hides the response from
  foreign script. It does not stop the browser from sending the request. A
  `POST` with `Content-Type: text/plain` is a "simple" request: no preflight.
  `POST /api/config`, `/api/patch`, `/api/undo`, `/api/redo`, `/api/reset`,
  `/api/cam/run`, `/api/chat`, `/api/oshcut/review`, and `/api/oshcut/publish`
  all parse that body. Only `POST /mcp` rejects a non-local `Origin`. There is
  no session, no `Host` allowlist, and no custom header. `/api/oshcut/publish`
  uploads as soon as the body parses; it does not require `confirm_cloud_upload`.
  That flag exists only on the MCP tool (`mcp.rs` 656–661).
- **Impact:** While the server is running, any site the operator has open can
  `fetch("http://127.0.0.1:3847/api/reset", {method:"POST", body:"{}"})` and
  replace the chassis, `POST /api/patch` to move tubes, `POST /api/cam/run` to
  burn CPU in camlib, and `POST /api/oshcut/publish` to upload the design if
  `OSHCUT` credentials are in the environment. The operator sees a WebSocket
  update, not a consent dialog. Binding to `0.0.0.0` (the CLI allows it; the
  tests parse `--host 0.0.0.0`) makes the same routes reachable from the LAN.
- **Concrete fix:** On every state-changing route, reject a missing or non-local
  `Origin` the way `/mcp` already does, and reject any `Content-Type` other than
  `application/json`. Add a non-simple header (or a same-origin token the UI
  sends) so browsers must preflight. Require a separate, non-model confirmation
  for `/api/oshcut/review` and `/api/oshcut/publish`. Keep the default bind on
  loopback and refuse `0.0.0.0` unless a flag the user has to type is set.

### SEC-02 — WebSocket exfiltrates the full design

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-server/src/main.rs` 289–314; `crates/coldsteel-server/src/state.rs` 272–278
- **Root cause:** `ws_upgrade` does not read `Origin`. `broadcast_state` sends
  `snapshot_json` as the `state_updated` payload, not a delta. Browsers attach
  `Origin` on a WebSocket handshake; nothing here checks it. CORS does not apply
  to WebSocket.
- **Impact:** `new WebSocket("ws://127.0.0.1:3847/ws")` from a hostile page
  receives the chassis, BOM, DFM, and CAM result. The page then POSTs that JSON
  to the attacker's host. A lagged client is told to refetch (`payload: null`),
  which is fine for the UI and does not close the leak.
- **Concrete fix:** Reject the upgrade unless `Origin` is local, same rule as
  `is_local_origin`. Do not send the snapshot to a socket that did not present it.

### SEC-03 — `llm_url` is an SSRF sink, and the model authorizes the cloud tool

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-server/src/llm.rs` 32–47, 69–77, 278–324, 372–437; `crates/coldsteel-server/src/mcp.rs` 656–674; `crates/coldsteel-server/src/state.rs` 240–244; `crates/coldsteel-server/src/main.rs` 211–221
- **Root cause:** `normalize_llm_url` allows any `http://` or `https://` host.
  It blocks `file:` and an empty host. It does not block loopback, link-local,
  `169.254.169.254`, or a redirect. `reqwest` follows redirects by default.
  `GET /api/llm/models?llm_url=` and `POST /api/chat` (`llm_url` in the body)
  use that URL from the request. Combined with SEC-01, a page chooses the URL.
  The system prompt (`llm.rs` 148–182) includes the live design summary, and
  tool results include DFM and RFQ text. `parse_fallback_tool_calls` executes
  a known tool if the assistant content contains `<tool_call>`, a fenced JSON
  block, or a bare JSON object. An unclosed `<tool_call>` consumes the rest of
  the message. `oshcut_review_optional` runs when the argument object has
  `confirm_cloud_upload: true`. That boolean is supplied by the model, not by
  a click. Prompt text telling the model to emit that flag is enough.
- **Impact:** Drive-by chat points `llm_url` at an attacker. The server posts
  the design context there and will execute tool calls the attacker returns,
  including `reset_design`, `update_frame_parameters`, `run_cam_gcode`, and a
  confirmed OSH Cut review. A redirect from an allowed-looking host to the
  cloud metadata address is followed. Rounds are capped at 6, so this is not
  an infinite loop. It is still six tool rounds against a host the operator
  did not choose.
- **Concrete fix:** Allow `llm_url` only from server config or a loopback
  settings UI, not from a cross-origin body. Disable redirects
  (`redirect::Policy::none()`). Refuse link-local and metadata addresses, and
  re-check the address after DNS. Delete the fallback parser, or only accept
  OpenAI `tool_calls` on the message. Gate `oshcut_review_optional` on a
  one-shot token minted by a button, and ignore the model's boolean.

### FAB-01 — The notch template's zero is not the end of the cut length

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/rfq.rs` 93–116, 357–359; `crates/coldsteel-core/src/geometry.rs` 203–204, 241–244
- **Root cause:** Developed length runs joint center to joint center (host
  axis). `cope_wrap_curve` computes the cylinder–cylinder height, then
  subtracts the minimum so `z = 0` is the deepest OD–OD point, not the host
  axis. For a square 1.00 in branch on a 1.25 in host the raw minimum is
  0.375 in (`sqrt(R² − r²)`), and the template depth is 0.250 in. The test at
  `rfq.rs` 1407–1422 checks that depth and does not check where zero sits
  relative to the cut end. Section 4 of the RFQ says coped ends are "notched
  from that length" and points at the SVG. The SVG never prints the offset
  from the tube end (the host centerline) back to `z = 0`.
- **Impact:** A shop that cuts the developed length and lays the template's
  zero on the cut end notches 0.375 in too far on every square 1.00-on-1.25
  cope. That is the stock joint (primary 1.25, secondary 1.00). Two shops
  following the sentence literally build tubes that do not meet. The
  perpendicular equal-tube case happens to have a raw minimum of 0, so that
  one joint hides the bug.
- **Concrete fix:** On every cope row, print `notch_datum_offset_in`: the
  distance along the branch from the host centerline to template `z = 0`
  (the pre-shift minimum), the sign ("zero is this far short of the cut
  end"), and a dimension on the SVG from the cut-end line to `z = 0`. Change
  the RFQ sentence so it cannot be read as "start the notch at the end of the
  developed length."

### FAB-02 — Obtuse copes are mirrored onto the acute template

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/frame.rs` 44–52; `crates/coldsteel-core/src/rfq.rs` 99–110
- **Root cause:** `angle_from_square_deg` uses `asin(|dot|)`. A 30° acute
  joint and a 150° obtuse joint both report 30°. `cope_wrap_curve` then sets
  `alpha = 90° − that value` and applies `− r cos(θ) cos(α)`. The cosine term
  is what makes the heel and toe different. Folding the angle through the
  absolute value flips that term relative to the real included angle. The
  regression test only checks that a 45° cope is deeper than a square cope
  and is asymmetric. Both the correct curve and the mirrored curve pass.
- **Impact:** Any obtuse cope, including a custom tube the chat tool will
  happily add, gets a wrap whose high side is on the wrong generator. The
  default kart is mostly square-to-acute secondary-onto-primary, so the stock
  render can look fine while the function is wrong as soon as a joint passes
  90°.
- **Concrete fix:** Store a signed included angle (branch axis relative to
  host axis, with a stated zero at perpendicular and a sign from the cross
  product). Pass that signed angle into the wrap. Test an obtuse joint
  against the analytical point at θ = 0 and θ = π, not against "deeper and
  not symmetric."

### FAB-03 — Two benders can mirror the same YBC table

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/geometry.rs` 270–288; `crates/coldsteel-core/src/rfq.rs` 344–346, 373–399
- **Root cause:** The code's rotation is the right-hand angle of the bend-plane
  normals about the incoming feed, and the start is `points[0]`. The RFQ
  says only "B (R) = plane rotation about the tube axis relative to the
  previous bend" and "C (A) = bend angle," with ±0.5° on C and ±1.0° on B.
  It does not say which end is loaded first, the sign convention, or that C
  is the finished geometric angle with no springback. `xyz_in` exists on the
  schedule struct and is not printed as a start/end callout in section 5.
- **Impact:** Shop A loads the rear point and uses the right-hand rule. Shop B
  loads the front point, or uses the machine builder's opposite B sign. Both
  are consistent with the markdown. The parts are mirrors. ±0.5° on C is
  tighter than 4130 rotary-draw springback, and the package tells the shop
  the number is the angle to hit, not the angle after springback.
- **Concrete fix:** In section 5, state: start at the first XYZ point, feed
  toward the next, positive B is right-hand about the feed direction, C is
  the finished angle and the shop applies its own springback. Print start and
  end XYZ on each program. Put the same sentences in the OTSF bend object.

### FAB-04 — Tab-and-slot is a boolean

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/frame.rs` 1042, 1407–1433, 1831; `crates/coldsteel-core/src/rfq.rs` 123–132, 448–450; `crates/coldsteel-core/src/dfm.rs` 460–470
- **Root cause:** `Joint.tabs` is set when `auto_tabs` is on and the cope is
  within `AUTO_TAB_MAX_DEG` (28.5°) of square. The generator keeps the sidepod
  taper at or under 28° so those copes stay eligible. The default design has
  142 tabbed joints (`frame.rs` test at 1831). OTSF writes `"tabs": true`.
  The RFQ says tab-and-slot "may be used" on eligible copes when the tubes
  are laser cut. No mesh, DXF, wrap, or STEP entity contains a tab width, a
  slot, a clocking angle, or a clearance.
- **Impact:** A laser-tube shop that quotes "self-fixturing, as drawn" has
  nothing to cut. A shop that ignores the sentence and fishmouths from the
  wrap builds a different joint than the one the OTSF flag describes. The
  flag cannot be turned into geometry without a new design.
- **Concrete fix:** Until a tab width, slot width, clock position, and
  clearance are generated and drawn on the wrap, stop emitting `tabs: true`
  and delete the self-fixturing sentence. Keep the 28.5° note as "not
  designed."

### FAB-05 — STEP and DXF will be read as something they are not

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/rfq.rs` 475–478, 591–600, 982–1049
- **Root cause:** Each part is an `OPEN_SHELL` of faceted `FACE_SURFACE`s
  wrapped in `SHELL_BASED_SURFACE_MODEL` / `MANIFOLD_SURFACE_SHAPE_REPRESENTATION`,
  plus a centerline wireframe. There are no closed solids, no tube OD/ID
  analytic surfaces, and no cope as a cut feature. The DXF is `AC1009` (R12)
  with a `$INSUNITS` group 70 = 1. The code comments that this is not R12 and
  that strict readers ignore it. A comment at group 999 says inches. Ellipses
  are 36-gons (sagitta on the order of 0.002 in, inside the ±0.005 in laser
  tolerance). STL and OBJ are triangle meshes in inches. Decorations are
  excluded from STEP, which is correct and easy to miss.
- **Impact:** A shop that opens `frame.step` in a CAM seat gets a surface
  soup, not a solid to shell or to cope. A reader that treats the file as
  millimetres because `$INSUNITS` was skipped scales every plate by 25.4.
  The RFQ table calls the STEP a "3D model, STEP AP214 (faceted surfaces +
  exact centerline wireframe)," which is accurate if anyone reads the
  parenthetical, and still the file a buyer will send to a programmer who
  does not.
- **Concrete fix:** Say in the RFQ, in the STEP header, and in the ZIP
  readme: plates are cut from the DXF; tubes are cut from the YBC table and
  the wraps; STEP and STL are visual. Drop `$INSUNITS` from the R12 file or
  write a version that defines it (R2000 `AC1015`) and set inches there.
  Add a one-line units stamp in model space on layer `ANNOT`.

### CAM-01 — The file that is verified is not the file that is shipped

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/cam.rs` 692–719, 847–868, 1292–1332, 1815–1832
- **Root cause:** camlib posts motion endpoints as work-coordinate tip
  positions. In camlib, `on_motion` writes `curve.end()` (`post.rs` around
  1619–1620) and the travel check documents a decoded point as "a tip
  position, work coordinates" (`post_intent.rs` around 684–686). Gauge length
  is the G43 offset of the spindle gauge line above that tip. ColdSteel's
  machine profile sets `length_activation: "explicit"` and
  `tool_change_position_mode: "preserve_tip"`, so the post emits a `G43 H1`
  block. For both GRBL dialects, `export_program` then rewrites a line whose
  trim equals exactly `G43 H1` into a comment, after camlib has released the
  program. The banner prepended to that edited text still says "posted and
  decode-verified by camlib." The match misses `N10 G43 H1`, `G43 H01`, and
  `G43 H1` with a trailing comment. If the count is not 1, a note is pushed
  and the file is still released. Comment parentheses are forced on even
  though the helper knows the dialect's comment style; GRBL wants parentheses,
  so that part is harmless.
- **Impact:** This is not an automatic 90 mm crash. Laser gauge length is
  `stickout + 80 mm` (`stickout = 0.75 * 15`), plasma is `stickout + 150 mm`,
  and the mill gauge is `stickout + 40 mm`. Those numbers shift the cut only
  if the operator also applies H1 while the block has been removed, or sets
  the work offset to the spindle nose. The GRBL caveat tells them to touch
  off the mounted tool, which matches tip-programmed Z. The failure is that
  the shipped bytes were not the bytes camlib replayed, the banner says they
  were, and a mill user with a normal tool table (H1 = gauge, Z touched off
  the spindle nose) will drive the nose to the tip's Z. LinuxCNC mill is left
  with `G43 H1` in place, which is what the verifier saw.
- **Concrete fix:** Teach the dialect to post no length-comp block for GRBL,
  and run camlib's decode replay on the file that will be saved. If a
  post-edit remains, banner "edited after verification; simulate this file"
  and refuse release when the `G43 H1` count is not exactly one. State the
  touch-off (tip, not gauge) in the first comment, not only in a wrapped caveat.

### CAM-02 — Z0 is the table, and the toolpath cuts to it

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/cam.rs` 893–904, 1601–1693, 1738–1740
- **Root cause:** `stock_spec` sets stock from Z 0 to Z thickness. Mill bores
  and contours use `floor_z_mm: 0`. Holding tabs (`min(thickness/2, 1.5 mm)`,
  triangular, outer profile only) sit on that floor. The setup note says G54
  Z0 is the sheet underside, the table. Hole slugs and polygonal cutouts have
  no tabs; the note says so. There is no spoilboard skin.
- **Impact:** The usual laser, plasma, and router habit is Z0 on the top of
  the material. An operator who does that, despite the comment, runs the mill
  one thickness into the table and runs a thermal cut at `cut_height` below
  the top face. A correct underside setup still has the end mill breaking
  through onto the machine bed, because the floor is the stock minimum.
- **Concrete fix:** Default the mill floor to a small positive skin, or require
  an explicit "spoilboard, cut through" acknowledgement stored in the header.
  Put "Z0 = TOP of sheet" and "Z0 = UNDERSIDE" in the program name and the
  first line, and refuse to release if the UI has not shown that choice.
  Keep the existing "no tabs on holes" sentence.

### DFM-01 — 6061-T6 is reported clean because the test demands it

- **Severity:** HIGH
- **File & line(s):** `crates/coldsteel-core/src/materials.rs` 226–253; `crates/coldsteel-core/src/dfm.rs` 691–701, 1081–1105
- **Root cause:** The 6061 preset uses the alloy in the T6 temper, with primary
  CLR 4.5 in and secondary CLR 3.5 in. Those CLRs are the catalog minimums, so
  `BEND_CLR_BELOW_MIN` cannot fire on a stock frame, and `BEND_CLR_TIGHT`
  (CLR < 2× OD) does not fire either (4.5 > 2.5, 3.5 > 2.0). The only aluminum
  signal is `MATERIAL_NOTE` at severity Info, quoting a fab note that says to
  bend in T4 or O and that the HAZ falls to about T4. `parametric_variants_pass_dfm_cleanly`
  asserts `counts.warning == 0` for `6061_t6`, including with a belly pan.
  The RFQ DFM section prints only non-Info issues, so a clean 6061 quote
  package says "No open errors or warnings."
- **Impact:** T6 tube at these radii cracks or oranges-peels unless it is
  annealed first. The local gate the UI and the LLM both trust says the
  design passes. The OSH Cut adapter correctly refuses 6061 before the
  network, so the cloud path is stricter than the local one. Weights
  themselves track density (aluminum under 60% of the 4130 weight in the
  test); the mass formula is not the bug.
- **Concrete fix:** Emit `BEND_TEMPER` as Warning (or Error) when the preset
  is T6 and any run has a bend. Put the HAZ sentence in the RFQ even when it
  is Info. Delete the assertion that 6061 variants have zero warnings. Offer
  a T4/O preset whose CLR is allowed to differ.

### FAB-06 — Fishmouth is OD-on-OD, and bad inputs are flattened

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/rfq.rs` 99–116, 349
- **Root cause:** The curve uses branch OD/2 and host OD/2. Wall thickness
  never enters. `under.max(0.0)` clamps the square root when the branch is
  larger than the host, which yields a silently flat generator. `alpha` is
  clamped by `angle_from_square` at 85°, so a joint past that is drawn as 85°
  with no error. The stated fit-up gap is 0.030 in (`rfq.rs` 349) and is not
  applied as kerf or as a radial clearance on the template. The stock frame
  copes 1.00 onto 1.25, so the square-root clamp is not hit on the default
  kart. It is hit as soon as someone copes a primary onto a secondary, which
  `add_custom_tube` allows.
- **Impact:** A 0.120–0.125 in wall does not seat on an OD-only notch; the ID
  strikes the host first. A branch larger than its host gets a template that
  looks like a number and is not the intersection. An 86° joint is drawn as
  85° and still exported.
- **Concrete fix:** Refuse `branch_od > host_od` and angles outside the
  formula's range instead of clamping. Offset the curve by wall (or publish
  both an OD and an ID curve) and by half the 0.030 in gap. DFM-error any
  cope that took a clamp.

### FAB-07 — A wide wrap falls off the page

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/rfq.rs` 724–765
- **Root cause:** Page width is fixed at 10.5 in. A template whose
  circumference exceeds the content width is placed at the left margin and
  drawn past `viewBox`. Height grows with the rows. Width does not. The test
  only checks that the default package contains `width="10.5in"`.
- **Impact:** Custom or large-OD tubes produce an SVG that clips the notch.
  A 1:1 print of a clipped wrap is a short template.
- **Concrete fix:** Grow the page width to the widest template, or wrap a
  long template onto a second row of strips with a match-line. Test a 4 in
  OD cope and assert every sample's `s` lies inside the viewBox.

### GEO-01 — The picture and the cut length diverge when bends do not fit

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/geometry.rs` 143–204, 289–296
- **Root cause:** If the two setbacks on a segment exceed 98% of its length,
  the mesh uses a reduced setback and a reduced CLR (`r_eff = t_eff / tan(half)`).
  `BendGeom.arc_length_in` and `developed_length_in` stay on the nominal CLR
  and the nominal setbacks. Straights may be negative. `compute_bend_schedule`
  exports those nominal numbers. DFM does raise `BEND_TANGENT_OVERLAP` and
  `BEND_MIN_STRAIGHT` (`dfm.rs` 358–390), so the gate is not silent. The
  schedule and the weight are still computed from the nominal, possibly
  negative, length. `tube_weight_lb` does not clamp the length at zero.
- **Impact:** The viewport shows a shortened bend. The YBC table and the BOM
  weight describe the bend that did not fit. A negative straight becomes a
  negative feed and can pull the part weight the wrong way. An exporter that
  only checks `dfm.ok` is saved; one that prints the schedule anyway is not.
- **Concrete fix:** If a straight would go negative, do not emit a schedule.
  Use one CLR for both the mesh and the table. Refuse the design in
  `build_frame` when tangents overlap, instead of drawing a different tube
  than the one in the BOM.

### DFM-02 — Tire clearance is a static bounding cylinder

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/dfm.rs` 26–29, 168–177, 474–548
- **Root cause:** Each tire is a finite cylinder along Y. A steered tire uses
  one larger cylinder, `radius = r cos σ + half_width sin σ` and
  `half_width = half_width cos σ + r sin σ`, at `STEER_SWEEP_DEG` = 30. That
  is a bounding volume of the steered pose, not a swept patch, and it has no
  bump, droop, or camber. Sampling walks the bent polyline at about 1 in,
  so the outer fiber of a bend can be a chord-sagitta closer than the sample.
  Flanges are tested from the plate center minus `size/2`, so a square
  flange's corner (`size/2 * √2`) can enter the envelope without a hit.
  The default frame is built so `min_tire_clearance_in >= 1.0` and
  `counts.warning == 0` (`dfm.rs` 1021–1045). The check is real, and the
  passing score is also a property the generator was tuned to.
- **Impact:** False confidence on bump and on flange corners. False alarms
  are possible on steer, because the bounding cylinder is fatter than the
  tire at any one angle. A 1 in sample step can miss a clash smaller than
  the sagitta.
- **Concrete fix:** Test flange corners, sample the arc (not only the
  polyline chord) at the outer fiber, and label the steer volume as a
  bound. Add a vertical bump case. Stop treating "zero warnings on the
  default" as the definition of a correct envelope.

### DFM-03 — Mid-span clash detection skips the bends

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/dfm.rs` 591–639
- **Root cause:** The interference pass compares straight tube segments
  (`start`/`end`), skips any pair that shares an endpoint, and only warns
  when the closest point is outside an end zone of `(OD sum)/2 + 0.5 in` on
  both segments. Bent arcs are not segments in this loop. A tube through the
  middle of a bend, or a clash inside the end zone that is not a designed
  node, is invisible.
- **Impact:** False negatives on the geometry most likely to clash after a
  custom tube or a parameter edit. Shared-endpoint skips are reasonable for
  nodes. The arc gap is not.
- **Concrete fix:** Run the same distance test on the tessellated centerline
  from `compute_run_path`, including arc samples, and only exempt a
  neighborhood of a joint that the design actually declares.

### DFM-04 — Hardware weight is zero

- **Severity:** LOW
- **File & line(s):** `crates/coldsteel-core/src/dfm.rs` 875–922
- **Root cause:** Bolt, nut, and washer rows carry quantity, thread, Grade 8,
  zinc, and a length rounded up from grip. `unit_weight_lb` and `weight_lb`
  are `0.0`. The BOM test checks counts (84 of 5/16-18, 16 of 3/8-16) and
  not mass.
- **Impact:** Quoted chassis weight is light by the fastener kit. The
  fastener description itself is enough to buy the bolts. This is a weight
  error, not a missing spec.
- **Concrete fix:** Add a pounds-per-piece table for the four sizes, or label
  the total "tube and sheet only, fasteners excluded."

### CAM-03 — Pierce settings are accepted and then discarded

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/cam.rs` 1361–1372, 1574–1588, 1711–1718
- **Root cause:** `pierce_delay_s` must be finite and in `0..=1000`, and
  `pierce_height_mm` must be positive for thermal jobs. The manifest then
  hard-codes `pierce_delay_s: 0.0` and `height_mode: "fixed"`. A note says
  the controller owns pierce height and delay. GRBL laser additionally
  refuses a dwell under M4, which the caveat explains. The UI can still show
  the numbers the user typed.
- **Impact:** An operator who sets a 0.6 s pierce and a pierce height, sees
  them accepted, and runs the file gets neither. On a machine that does not
  own those settings, the torch starts moving at cut height with no dwell.
- **Concrete fix:** If the dialect cannot post them, reject a non-zero delay
  and a pierce height different from cut height, and show that as an error
  before release. Do not store the unused numbers on the job as if they
  were in the program.

### CAM-04 — Small round holes are skipped; narrow slots are not

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-core/src/cam.rs` 1629–1641, 1659–1693; `crates/coldsteel-core/src/frame.rs` 613–635, 1657–1720
- **Root cause:** A round hole whose diameter is less than `tool + 0.2 mm` is
  recorded in `skipped_holes` and not bored. Polygonal cutouts, including the
  36-point elliptical tube slots, go into the profile region with no minimum
  width check. `slot_polygon` builds the ellipse with minor radius
  `(OD + clearance) / 2` and major `minor / max(cos(tilt), 0.2)`, so a steep
  tilt is silently capped at about 78° and the slot is fatter than the true
  section. `canonical_slot_angle` folds the in-plane angle into 0..=45°
  before the polygon is built. That fold matches the square plate's symmetry,
  so the stock flanges are fine. A non-square plate would not be.
- **Impact:** A slot narrower than the end mill is still handed to camlib,
  which will refuse or gouge depending on the region. The 0.2 cosine floor
  cuts the wrong hole on a very tilted tube and does not say so. There is no
  test that runs an elliptical slot through camlib's prepare step.
- **Concrete fix:** Measure the minor axis of every cutout and skip or reject
  it under the same rule as round holes. Remove the 0.2 floor and error when
  `cos(tilt)` is below a stated limit. Add one mill job whose plate is a
  roll-cage flange and assert the slot is an interior CW loop the tool can enter.

### SRV-01 — Frame rebuild blocks the async worker, and quantity is uncapped

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-server/src/state.rs` 282–296, 306–329, 337–345; `crates/coldsteel-core/src/cam.rs` 1413–1418
- **Root cause:** `set_config`, `undo`, and `redo` take `std::sync::RwLock`
  and call `compile()` before dropping the guard. The lock is not held across
  `.await` (the future still compiles), but `compile()` is synchronous
  geometry, DFM, and scene work on a Tokio worker, and every other request
  waits on the same lock. CAM and ZIP do use `spawn_blocking`. Plate
  `quantity` is a `u32`. Zero is skipped. There is no upper bound.
  `validate_config` does not see quantity. A job with a huge quantity is
  nested inside the blocking pool until memory runs out. MCP batches run
  tools one after another with no count cap inside the default body limit.
- **Impact:** One `POST /api/patch` or one chat tool stalls `/api/state`,
  `/ws` sends, and other mutations for the whole rebuild. A hostile or
  accidental quantity (SEC-01 makes that remote) pins a blocking thread and
  allocates the nest.
- **Concrete fix:** `spawn_blocking` for `compile`, and do not hold the write
  lock during it. Cap quantity (for example 10_000 per plate) in
  `validate_config` and in `plate_to_mm`. Cap MCP `tools/call` batch length.

### LLM-01 — The fallback parser and the timeouts

- **Severity:** MEDIUM
- **File & line(s):** `crates/coldsteel-server/src/llm.rs` 15–20, 254–324, 408–471
- **Root cause:** If the model returns no native `tool_calls`, any JSON object
  in the assistant text whose `name` is a real tool is executed. User messages
  are not parsed as tools, which is the right cut. The model is still free to
  echo a tool call the user described, and a local model that "shows an
  example" will run it. `MAX_TOOL_ROUNDS` is 6, so the loop terminates, then
  one more completion is requested with `tool_choice: none`. Each completion
  waits up to 300 s. A stuck upstream is about 30 minutes of occupied server
  time per chat, and SEC-01 lets another origin start it. Tool results are
  truncated at 12_000 characters, which can split a JSON string the model
  then misreads. That is a quality bug, not code execution.
- **Impact:** Prompt injection against the local model becomes a design edit
  and, with SEC-03, a cloud upload. A hung LLM pins the chat task. Truncation
  can make the model repeat a bad edit.
- **Concrete fix:** See SEC-03 for the parser. Bound the whole chat with one
  deadline (for example 60 s), not 300 s per round. Return a structured
  "truncated" flag instead of a cut JSON string.

### FE-01 — Two GPU leftovers

- **Severity:** LOW
- **File & line(s):** `web/src/viewport/engine.ts` 129–138, 152–157, 164–171, 433–435, 512–521, 718–736
- **Root cause:** The WebGL path disposes its `PMREMGenerator`. The WebGPU
  path creates one, builds the room environment, and does not dispose the
  generator. `disposeObject` disposes `geometry` and `material` on every
  mesh. It does not call `InstancedMesh.dispose`, and the pierce dots store
  positions on `instanceMatrix`, which is not part of the geometry. That
  buffer is rebuilt on every `setCamSheet`. `dispose()` does not call
  `forceContextLoss`. Scene geometries and the environment texture are
  released. The animation frame and the resize observer are released.
- **Impact:** One PMREM leak per viewport creation, and a small instance
  buffer leak per CAM update. This is not a leak of the frame meshes. A long
  session that re-runs CAM will grow, slowly.
- **Concrete fix:** `pmrem.dispose()` on the WebGPU path after `fromScene`,
  matching the WebGL path. In `disposeObject`, if the object is an
  `InstancedMesh`, dispose `instanceMatrix` (and `instanceColor` if set).
  Call `forceContextLoss()` after `renderer.dispose()` on unmount.

### FE-02 — Unsuffixed sheet numbers can be read as inches

- **Severity:** LOW
- **File & line(s):** `web/src/cam/normalize.ts` 111–137
- **Root cause:** `pick` prefers `_mm`, then an unsuffixed key, then `_in`.
  Unsuffixed coordinates go through `guessScale`: if they fit inside the
  sheet measured in inches, they are multiplied by 25.4. The server's happy
  path sends `outer_mm` and `holes_mm`, so the guess does not run. A small
  millimetre part that happens to fit in the inch-sized sheet, arriving
  without a suffix, is drawn about two feet across.
- **Impact:** Latent. The 3D overlay path that uses `SheetModel` after this
  normalize step is the one that would show the wrong scale. The explicit
  millimetre fields used today are scaled once, correctly, in `setCamSheet`.
- **Concrete fix:** Do not guess. If a payload has no `_mm` or `_in` suffix,
  refuse to draw it and show an error. The 2D SVG viewer should use the same
  rule.

## Top 10 fixes before any local use

1. **SEC-01.** Reject non-local `Origin` on every mutating route. Accept only
   `application/json`. Require a user-minted token for OSH Cut publish and
   review. The model's `confirm_cloud_upload` boolean does not count.
2. **SEC-02.** Apply the same origin check to the WebSocket upgrade. Do not
   broadcast the snapshot to any other socket.
3. **SEC-03.** Take `llm_url` from server config only. Disable redirects.
   Refuse link-local and metadata targets. Delete the assistant-text tool parser.
4. **FAB-01.** Print, on every cope, the distance from the developed-length
   end (host centerline) to template `z = 0`, and dimension it on the SVG.
   Rewrite the "notched from that length" sentence.
5. **FAB-02.** Replace `asin(|dot|)` with a signed included angle and test an
   obtuse joint against the analytical heel and toe.
6. **FAB-03.** Write the YBC sign convention, the start point, and "C is the
   finished angle; springback is the shop's" into the RFQ and the OTSF.
7. **FAB-04.** Remove `tabs: true` and the self-fixturing sentence until a
   tab and a slot are actually drawn.
8. **FAB-05.** Label STEP and STL as visual meshes. Make the DXF's inch unit
   something a strict R12 reader cannot miss, or move to a DXF version that
   defines `$INSUNITS`.
9. **CAM-01.** Post GRBL without `G43`, then verify the file that is saved.
   Change the banner so it cannot say "decode-verified" of a file that was
   edited afterwards. State tip touch-off in the first line.
10. **CAM-02 and DFM-01.** Make Z0 (top vs underside) an explicit release
    choice, and leave a spoilboard skin unless the user asks to cut through.
    Raise 6061-T6 bending to a warning. Stop asserting that the aluminum
    frame has zero warnings.

## Residual risk after those ten

`spawn_blocking` for `compile()` (SRV-01), a quantity cap (SRV-01), pierce
settings that are either posted or rejected (CAM-03), ID-aware fishmouths
(FAB-06), and disposing the WebGPU PMREM and the pierce instance buffer
(FE-01) are the next tier. None of them repair a wrong cope or a drive-by
publish. The bend-setback formula does not need a change.

## Method

Files read for this report include `geometry.rs`, `frame.rs`, `dfm.rs`,
`materials.rs`, `rfq.rs`, `cam.rs`, `coldsteel-server` `main.rs`, `state.rs`,
`llm.rs`, `mcp.rs`, `engine.ts`, `Viewport3D.tsx`, `cam/normalize.ts`,
`README.md`, `docs/CONTRACT.md`, and the camlib post, stream, and
post-intent sources that decide whether a posted Z word is a tip coordinate.
Line numbers refer to that tree as inspected. No server was started and no
G-code was posted during this pass; CAM-01's tip-versus-gauge conclusion is
from camlib's post and travel comments, not from a dumped program.
