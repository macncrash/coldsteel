// Imperative Three.js engine behind <Viewport3D>. It renders exactly what Rust captured:
// every RenderMesh's positions / normals / indices go straight into a BufferGeometry, in
// inches, Z-up — no client-side re-modelling, so on-screen coordinates match the
// engineering readouts 1:1.

import * as THREE from "three";
import { OrbitControls } from "three/addons/controls/OrbitControls.js";
import { RoomEnvironment } from "three/addons/environments/RoomEnvironment.js";
import type { Json, JsonObject, RenderMesh, SceneCapture } from "../api/types";
import { MM_PER_IN, type Pt, type SheetModel } from "../cam/normalize";

export type Backend = "WebGPU" | "WebGL2";
export type ViewPreset = "iso" | "top" | "side" | "front" | "fit";

export interface ViewOptions {
  tires: boolean;
  centerlines: boolean;
  xray: boolean;
}

export interface EngineStats {
  fps: number;
  triangles: number;
}

export interface EngineCallbacks {
  onHover: (id: string | null, clientX: number, clientY: number) => void;
  onPick: (id: string | null, clientX: number, clientY: number) => void;
  onStats: (stats: EngineStats) => void;
}

/** The slice of the renderer API shared by WebGPURenderer and WebGLRenderer. */
interface RendererLike {
  domElement: HTMLCanvasElement;
  toneMapping: THREE.ToneMapping;
  toneMappingExposure: number;
  setPixelRatio(ratio: number): void;
  setSize(width: number, height: number, updateStyle?: boolean): void;
  setClearColor(color: THREE.ColorRepresentation, alpha?: number): void;
  render(scene: THREE.Scene, camera: THREE.Camera): unknown;
  dispose(): void;
  /** WebGLRenderer only: drop the GL context immediately. */
  forceContextLoss?(): void;
}

interface RendererBundle {
  renderer: RendererLike;
  backend: Backend;
  /** Why WebGPU was not used, when it was not. */
  note: string | null;
  environment: THREE.Texture | null;
}

const COLORS = {
  background: 0x0b0f17,
  hover: 0x38bdf8,
  select: 0xf59e0b,
  centerline: 0xfbbf24,
  gridMajor: 0x334155,
  gridMinor: 0x1a2332,
};

const CATEGORY_FALLBACK: Record<string, number> = {
  primary: 0x8fa3b8,
  secondary: 0x64748b,
  roll_cage: 0xf59e0b,
  sidepod: 0x38bdf8,
  mount: 0xa78bfa,
  flange: 0x10b981,
  cover: 0x475569,
  tire: 0x1f2937,
};

interface Surface {
  metalness: number;
  roughness: number;
}

/** Steel / chromoly PBR response per category, so weldments read apart at a glance. */
const SURFACES: Record<string, Surface> = {
  primary: { metalness: 0.86, roughness: 0.36 },
  secondary: { metalness: 0.82, roughness: 0.44 },
  roll_cage: { metalness: 0.9, roughness: 0.28 },
  sidepod: { metalness: 0.72, roughness: 0.5 },
  mount: { metalness: 0.88, roughness: 0.42 },
  flange: { metalness: 0.92, roughness: 0.5 },
  cover: { metalness: 0.65, roughness: 0.62 },
};

interface Entry {
  mesh: THREE.Mesh<THREE.BufferGeometry, THREE.MeshStandardMaterial>;
  data: RenderMesh;
  baseColor: THREE.Color;
  isRollCage: boolean;
  triangles: number;
}

function parseColor(hex: string | undefined, category: string): THREE.Color {
  if (typeof hex === "string" && /^#?[0-9a-fA-F]{6}$/.test(hex.trim())) {
    const h = hex.trim();
    return new THREE.Color(h.startsWith("#") ? h : `#${h}`);
  }
  return new THREE.Color(CATEGORY_FALLBACK[category] ?? 0x94a3b8);
}

function isVec3(v: unknown): v is [number, number, number] {
  return Array.isArray(v) && v.length >= 3 && v.every((n) => typeof n === "number" && Number.isFinite(n));
}

function num(v: Json | undefined): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

async function createRenderer(): Promise<RendererBundle> {
  let note: string | null = null;
  const gpu = (navigator as Navigator & { gpu?: { requestAdapter(): Promise<unknown> } }).gpu;

  if (gpu) {
    let candidate: { dispose(): void } | null = null;
    try {
      const adapter = await gpu.requestAdapter();
      if (!adapter) throw new Error("no WebGPU adapter available");
      // Separate chunk: WebGL-only browsers never download the WebGPU build.
      const webgpu = await import("three/webgpu");
      const renderer = new webgpu.WebGPURenderer({ antialias: true });
      candidate = renderer;
      await renderer.init();
      const backend = renderer.backend as unknown as { isWebGPUBackend?: boolean };
      if (!backend.isWebGPUBackend) throw new Error("WebGPU device request failed");

      let environment: THREE.Texture | null = null;
      try {
        const pmrem = new webgpu.PMREMGenerator(renderer);
        const room = new RoomEnvironment();
        // The renderer is already initialised above, so the synchronous path is valid.
        environment = pmrem.fromScene(room, 0.04).texture as unknown as THREE.Texture;
        // The texture outlives the generator; its render targets and blur materials do not
        // need to. Same as the WebGL path below.
        pmrem.dispose();
      } catch (err) {
        console.warn("[coldsteel] WebGPU environment map unavailable; using direct lighting only", err);
      }
      return { renderer: renderer as unknown as RendererLike, backend: "WebGPU", note: null, environment };
    } catch (err) {
      note = err instanceof Error ? err.message : String(err);
      console.warn("[coldsteel] WebGPU init failed, falling back to WebGL2:", err);
      try {
        candidate?.dispose();
      } catch {
        /* a half-initialised renderer may refuse to dispose */
      }
    }
  } else {
    note = "navigator.gpu is not available in this browser";
  }

  const renderer = new THREE.WebGLRenderer({ antialias: true });
  let environment: THREE.Texture | null = null;
  try {
    const pmrem = new THREE.PMREMGenerator(renderer);
    environment = pmrem.fromScene(new RoomEnvironment(), 0.04).texture;
    pmrem.dispose();
  } catch (err) {
    console.warn("[coldsteel] environment map unavailable", err);
  }
  return { renderer: renderer as unknown as RendererLike, backend: "WebGL2", note, environment };
}

function disposeObject(root: THREE.Object3D): void {
  root.traverse((obj) => {
    const o = obj as THREE.Mesh;
    o.geometry?.dispose?.();
    const m = o.material as THREE.Material | THREE.Material[] | undefined;
    if (Array.isArray(m)) m.forEach((x) => x.dispose());
    else m?.dispose?.();
    // Per-instance transforms and colours live on the mesh, not on its geometry.
    // InstancedMesh.dispose() fires the event that frees those GPU buffers (and the
    // morph texture, if any).
    if (obj instanceof THREE.InstancedMesh) obj.dispose();
  });
}

export class ViewportEngine {
  readonly backend: Backend;
  readonly backendNote: string | null;

  private readonly renderer: RendererLike;
  private readonly scene = new THREE.Scene();
  private readonly camera = new THREE.PerspectiveCamera(38, 1, 0.5, 6000);
  private readonly controls: OrbitControls;
  private readonly raycaster = new THREE.Raycaster();

  private readonly frameGroup = new THREE.Group();
  private readonly tireGroup = new THREE.Group();
  private readonly centerlineGroup = new THREE.Group();
  private readonly sheetGroup = new THREE.Group();
  private readonly helperGroup = new THREE.Group();

  private entries: Entry[] = [];
  private byId = new Map<string, Entry>();
  private tireTriangles = 0;
  private bounds = new THREE.Box3(new THREE.Vector3(-10, -30, 0), new THREE.Vector3(80, 30, 40));
  private sheetBounds: THREE.Box3 | null = null;
  private options: ViewOptions = { tires: true, centerlines: false, xray: false };
  private hiddenWeldments = new Set<string>();
  private hoverId: string | null = null;
  private selectedId: string | null = null;
  private hasFramed = false;

  private raf = 0;
  private disposed = false;
  private readonly resizeObserver: ResizeObserver;
  private pointer: { x: number; y: number; dirty: boolean; inside: boolean } = { x: 0, y: 0, dirty: false, inside: false };
  private down: { x: number; y: number } | null = null;
  private tween: { fromPos: THREE.Vector3; toPos: THREE.Vector3; fromTarget: THREE.Vector3; toTarget: THREE.Vector3; t0: number; ms: number } | null = null;
  private frames = 0;
  private statsAt = performance.now();

  static async create(container: HTMLElement, callbacks: EngineCallbacks): Promise<ViewportEngine> {
    const bundle = await createRenderer();
    return new ViewportEngine(container, bundle, callbacks);
  }

  private constructor(
    private readonly container: HTMLElement,
    bundle: RendererBundle,
    private readonly callbacks: EngineCallbacks,
  ) {
    this.renderer = bundle.renderer;
    this.backend = bundle.backend;
    this.backendNote = bundle.note;

    const r = this.renderer;
    r.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    r.setClearColor(COLORS.background, 1);
    r.toneMapping = THREE.ACESFilmicToneMapping;
    r.toneMappingExposure = 1.05;
    r.domElement.classList.add("viewport-canvas");
    container.appendChild(r.domElement);

    // ColdSteel / Sloth-Kart convention: +X forward, +Y driver's left, +Z up.
    this.camera.up.set(0, 0, 1);
    this.camera.position.set(140, 110, 80);

    this.scene.background = new THREE.Color(COLORS.background);
    if (bundle.environment) {
      this.scene.environment = bundle.environment;
      this.scene.environmentIntensity = 0.85;
    }
    this.scene.add(new THREE.HemisphereLight(0xdbeafe, 0x0b1220, bundle.environment ? 0.45 : 1.3));
    const key = new THREE.DirectionalLight(0xffffff, bundle.environment ? 1.6 : 2.6);
    key.position.set(90, 70, 160);
    const fill = new THREE.DirectionalLight(0x7dd3fc, bundle.environment ? 0.5 : 1.1);
    fill.position.set(-80, -120, 60);
    const rim = new THREE.DirectionalLight(0xfcd34d, bundle.environment ? 0.3 : 0.6);
    rim.position.set(-40, 90, -30);
    this.scene.add(key, fill, rim);

    this.scene.add(this.helperGroup, this.frameGroup, this.tireGroup, this.centerlineGroup, this.sheetGroup);
    this.centerlineGroup.visible = false;
    this.sheetGroup.visible = false;

    this.controls = new OrbitControls(this.camera, r.domElement);
    this.controls.enableDamping = true;
    this.controls.dampingFactor = 0.12;
    this.controls.screenSpacePanning = true;
    this.controls.minDistance = 4;
    this.controls.maxDistance = 2500;
    this.controls.target.set(32, 0, 14);
    this.controls.addEventListener("start", () => {
      this.tween = null;
    });

    const el = r.domElement;
    el.addEventListener("pointermove", this.onPointerMove);
    el.addEventListener("pointerdown", this.onPointerDown);
    el.addEventListener("pointerup", this.onPointerUp);
    el.addEventListener("pointerleave", this.onPointerLeave);

    this.resizeObserver = new ResizeObserver(() => this.resize());
    this.resizeObserver.observe(container);
    this.resize();
    this.rebuildHelpers();
    this.raf = requestAnimationFrame(this.animate);
  }

  // ------------------------------------------------------------------ scene

  setScene(capture: SceneCapture): void {
    // Tear down the previous revision completely; geometry is cheap to rebuild and this
    // guarantees the canvas never shows a mesh Rust no longer reports.
    for (const g of [this.frameGroup, this.tireGroup, this.centerlineGroup]) {
      disposeObject(g);
      g.clear();
    }
    this.entries = [];
    this.byId.clear();
    this.tireTriangles = 0;

    let tireMeshes = 0;
    for (const data of capture.meshes ?? []) {
      const geometry = this.buildGeometry(data);
      if (!geometry) continue;
      const triangles = (geometry.index ? geometry.index.count : geometry.attributes.position.count) / 3;

      if (data.kind === "tire_ghost" || data.category === "tire") {
        this.addTire(geometry, parseColor(data.color_hex, "tire"));
        this.tireTriangles += triangles;
        tireMeshes += 1;
        continue;
      }

      const baseColor = parseColor(data.color_hex, data.category);
      const surface = SURFACES[data.category] ?? SURFACES.primary;
      const material = new THREE.MeshStandardMaterial({
        color: baseColor,
        metalness: surface.metalness,
        roughness: surface.roughness,
        // Rust-side winding is not part of the contract; never cull a face because of it.
        side: THREE.DoubleSide,
      });
      const mesh = new THREE.Mesh(geometry, material);
      mesh.name = data.id;
      const entry: Entry = {
        mesh,
        data,
        baseColor,
        isRollCage: data.category === "roll_cage" || /roll\s*cage/i.test(data.weldment ?? ""),
        triangles,
      };
      this.entries.push(entry);
      this.byId.set(data.id, entry);
      this.frameGroup.add(mesh);
      this.applyAppearance(entry);
    }

    // If Rust sent tire descriptors but no tire meshes, draw reference cylinders from them.
    if (tireMeshes === 0) {
      for (const t of capture.tire_ghosts ?? []) this.addTireFromDescriptor(t);
    }

    this.buildCenterlines(capture.centerlines ?? []);

    const box = new THREE.Box3();
    if (isVec3(capture.bounds_min) && isVec3(capture.bounds_max) && capture.bounds_max[0] > capture.bounds_min[0]) {
      box.set(new THREE.Vector3(...capture.bounds_min), new THREE.Vector3(...capture.bounds_max));
    } else {
      box.setFromObject(this.frameGroup);
    }
    if (!box.isEmpty()) this.bounds = box;
    this.rebuildHelpers();
    this.applyVisibility();

    if (!this.hasFramed && this.entries.length > 0) {
      this.hasFramed = true;
      this.view("iso", false);
    }
  }

  private buildGeometry(data: RenderMesh): THREE.BufferGeometry | null {
    const positions = data.positions;
    if (!Array.isArray(positions) || positions.length < 9 || positions.length % 3 !== 0) return null;
    const geometry = new THREE.BufferGeometry();
    geometry.setAttribute("position", new THREE.BufferAttribute(new Float32Array(positions), 3));
    const vertexCount = positions.length / 3;
    if (Array.isArray(data.indices) && data.indices.length >= 3) {
      geometry.setIndex(new THREE.BufferAttribute(vertexCount > 65535 ? new Uint32Array(data.indices) : new Uint16Array(data.indices), 1));
    }
    if (Array.isArray(data.normals) && data.normals.length === positions.length) {
      geometry.setAttribute("normal", new THREE.BufferAttribute(new Float32Array(data.normals), 3));
    } else {
      geometry.computeVertexNormals();
    }
    geometry.computeBoundingSphere();
    return geometry;
  }

  private addTire(geometry: THREE.BufferGeometry, color: THREE.Color): void {
    const solid = new THREE.Mesh(
      geometry,
      new THREE.MeshStandardMaterial({ color, metalness: 0, roughness: 0.95, transparent: true, opacity: 0.22, depthWrite: false, side: THREE.DoubleSide }),
    );
    solid.renderOrder = 2;
    const wire = new THREE.LineSegments(new THREE.EdgesGeometry(geometry, 24), new THREE.LineBasicMaterial({ color: 0x64748b, transparent: true, opacity: 0.55 }));
    this.tireGroup.add(solid, wire);
  }

  private addTireFromDescriptor(t: JsonObject): void {
    const center = t.center ?? t.position ?? t.center_in;
    if (!isVec3(center)) return;
    const od = num(t.od) ?? num(t.od_in) ?? num(t.diameter) ?? num(t.diameter_in) ?? 19;
    const width = num(t.width) ?? num(t.width_in) ?? 9;
    // CylinderGeometry's axis is +Y, which is already the axle direction.
    const geometry = new THREE.CylinderGeometry(od / 2, od / 2, width, 40, 1, false);
    geometry.translate(center[0], center[1], center[2]);
    this.tireTriangles += (geometry.index?.count ?? 0) / 3;
    this.addTire(geometry, new THREE.Color(CATEGORY_FALLBACK.tire));
  }

  private buildCenterlines(runs: JsonObject[]): void {
    const material = new THREE.LineBasicMaterial({ color: COLORS.centerline, depthTest: false, transparent: true, opacity: 0.95 });
    for (const run of runs) {
      const raw = run.points ?? run.polyline ?? run.samples ?? run.pts;
      if (!Array.isArray(raw)) continue;
      const pts: THREE.Vector3[] = [];
      for (const p of raw) if (isVec3(p)) pts.push(new THREE.Vector3(p[0], p[1], p[2]));
      if (pts.length < 2) continue;
      const line = new THREE.Line(new THREE.BufferGeometry().setFromPoints(pts), material);
      line.renderOrder = 10;
      line.userData.weldment = typeof run.weldment === "string" ? run.weldment : null;
      this.centerlineGroup.add(line);
    }
  }

  private rebuildHelpers(): void {
    disposeObject(this.helperGroup);
    this.helperGroup.clear();
    const size = this.bounds.getSize(new THREE.Vector3());
    const center = this.bounds.getCenter(new THREE.Vector3());
    // 12" major / 6" minor cells, sized to the frame and snapped so lines land on whole feet.
    const span = Math.max(120, Math.ceil((Math.max(size.x, size.y) * 2.2) / 24) * 24);
    const minor = new THREE.GridHelper(span, span / 6, COLORS.gridMinor, COLORS.gridMinor);
    const major = new THREE.GridHelper(span, span / 12, COLORS.gridMajor, COLORS.gridMajor);
    for (const grid of [minor, major]) {
      grid.rotation.x = Math.PI / 2; // GridHelper is X-Z; the shop floor is X-Y at Z = 0
      grid.position.set(Math.round(center.x / 12) * 12, Math.round(center.y / 12) * 12, 0);
      const m = grid.material as THREE.Material;
      m.transparent = true;
      m.opacity = grid === major ? 0.9 : 0.6;
      m.depthWrite = false;
      this.helperGroup.add(grid);
    }
    const axes = new THREE.AxesHelper(Math.max(10, Math.min(size.x, 80) * 0.2));
    (axes.material as THREE.Material).depthTest = false;
    axes.renderOrder = 20;
    this.helperGroup.add(axes);
  }

  // ---------------------------------------------------------------- CAM sheet

  /** Lay the nested sheet + toolpath flat on the floor beside the frame (mm -> inches). */
  setCamSheet(model: SheetModel | null, cutColor: number): void {
    disposeObject(this.sheetGroup);
    this.sheetGroup.clear();
    this.sheetBounds = null;
    if (!model) {
      this.sheetGroup.visible = false;
      return;
    }
    const s = 1 / MM_PER_IN;
    const w = model.widthMm * s;
    const h = model.heightMm * s;
    const origin = new THREE.Vector3(this.bounds.min.x, this.bounds.min.y - 14 - h, 0.02);
    this.sheetGroup.position.copy(origin);
    this.sheetGroup.visible = true;
    this.sheetBounds = new THREE.Box3(origin.clone(), new THREE.Vector3(origin.x + w, origin.y + h, 1));

    const plate = new THREE.Mesh(
      new THREE.PlaneGeometry(w, h),
      new THREE.MeshStandardMaterial({ color: 0x1b2536, metalness: 0.7, roughness: 0.55, side: THREE.DoubleSide }),
    );
    plate.position.set(w / 2, h / 2, 0);
    this.sheetGroup.add(plate);

    // Closed THREE.Line rather than LineLoop: WebGPURenderer does not draw LineLoop.
    const edge = new THREE.Line(
      new THREE.BufferGeometry().setFromPoints([new THREE.Vector3(0, 0, 0.01), new THREE.Vector3(w, 0, 0.01), new THREE.Vector3(w, h, 0.01), new THREE.Vector3(0, h, 0.01), new THREE.Vector3(0, 0, 0.01)]),
      new THREE.LineBasicMaterial({ color: 0x94a3b8 }),
    );
    this.sheetGroup.add(edge);

    // Placed parts: filled plate faces with real holes, plus crisp outlines.
    const outlineVerts: number[] = [];
    const pushLoop = (pts: Pt[], z: number) => {
      for (let i = 0; i < pts.length; i++) {
        const a = pts[i];
        const b = pts[(i + 1) % pts.length];
        outlineVerts.push(a[0] * s, a[1] * s, z, b[0] * s, b[1] * s, z);
      }
    };
    const partMaterial = new THREE.MeshStandardMaterial({ color: 0x5b6b82, metalness: 0.85, roughness: 0.45, side: THREE.DoubleSide });
    for (const part of model.parts) {
      pushLoop(part.outline, 0.04);
      for (const hole of part.holes) pushLoop(hole, 0.04);
      try {
        const shape = new THREE.Shape(part.outline.map(([x, y]) => new THREE.Vector2(x * s, y * s)));
        for (const hole of part.holes) shape.holes.push(new THREE.Path(hole.map(([x, y]) => new THREE.Vector2(x * s, y * s))));
        const face = new THREE.Mesh(new THREE.ShapeGeometry(shape), partMaterial);
        face.position.z = 0.03;
        this.sheetGroup.add(face);
      } catch {
        /* a degenerate outline still gets its wire loop */
      }
    }
    if (outlineVerts.length > 0) {
      const g = new THREE.BufferGeometry();
      g.setAttribute("position", new THREE.Float32BufferAttribute(outlineVerts, 3));
      this.sheetGroup.add(new THREE.LineSegments(g, new THREE.LineBasicMaterial({ color: 0xe2e8f0 })));
    }

    // Toolpath, one draw call per motion kind.
    const buckets: Record<"rapid" | "cut" | "lead", number[]> = { rapid: [], cut: [], lead: [] };
    const zOf = { rapid: 0.35, cut: 0.07, lead: 0.07 };
    for (const seg of model.segs) {
      const z = zOf[seg.kind];
      buckets[seg.kind].push(seg.a[0] * s, seg.a[1] * s, z, seg.b[0] * s, seg.b[1] * s, z);
    }
    const addLines = (verts: number[], material: THREE.Material, dashed: boolean) => {
      if (verts.length === 0) return;
      const g = new THREE.BufferGeometry();
      g.setAttribute("position", new THREE.Float32BufferAttribute(verts, 3));
      const lines = new THREE.LineSegments(g, material);
      if (dashed) lines.computeLineDistances();
      lines.renderOrder = 5;
      this.sheetGroup.add(lines);
    };
    addLines(buckets.rapid, new THREE.LineDashedMaterial({ color: 0x64748b, dashSize: 0.5, gapSize: 0.35, transparent: true, opacity: 0.85 }), true);
    addLines(buckets.cut, new THREE.LineBasicMaterial({ color: cutColor }), false);
    addLines(buckets.lead, new THREE.LineBasicMaterial({ color: 0x10b981 }), false);

    if (model.pierces.length > 0) {
      const dots = new THREE.InstancedMesh(new THREE.CircleGeometry(0.09, 12), new THREE.MeshBasicMaterial({ color: 0xef4444, side: THREE.DoubleSide }), model.pierces.length);
      const m = new THREE.Matrix4();
      model.pierces.forEach((p, i) => {
        m.makeTranslation(p[0] * s, p[1] * s, 0.09);
        dots.setMatrixAt(i, m);
      });
      dots.instanceMatrix.needsUpdate = true;
      dots.renderOrder = 6;
      this.sheetGroup.add(dots);
    }
  }

  // --------------------------------------------------------------- appearance

  setOptions(options: ViewOptions): void {
    const xrayChanged = options.xray !== this.options.xray;
    this.options = options;
    if (xrayChanged) for (const e of this.entries) if (e.isRollCage) this.applyAppearance(e);
    this.applyVisibility();
  }

  setHiddenWeldments(hidden: Set<string>): void {
    this.hiddenWeldments = hidden;
    this.applyVisibility();
  }

  setSelection(id: string | null): void {
    if (id === this.selectedId) return;
    const prev = this.selectedId ? this.byId.get(this.selectedId) : undefined;
    this.selectedId = id;
    if (prev) this.applyAppearance(prev);
    const next = id ? this.byId.get(id) : undefined;
    if (next) this.applyAppearance(next);
  }

  private setHover(id: string | null): void {
    if (id === this.hoverId) return;
    const prev = this.hoverId ? this.byId.get(this.hoverId) : undefined;
    this.hoverId = id;
    if (prev) this.applyAppearance(prev);
    const next = id ? this.byId.get(id) : undefined;
    if (next) this.applyAppearance(next);
    this.renderer.domElement.style.cursor = id ? "pointer" : "";
  }

  private applyAppearance(e: Entry): void {
    const m = e.mesh.material;
    const selected = e.data.id === this.selectedId;
    const hovered = e.data.id === this.hoverId;
    m.color.copy(e.baseColor);
    if (selected) {
      m.emissive.setHex(COLORS.select);
      m.emissiveIntensity = 0.6;
    } else if (hovered) {
      m.emissive.setHex(COLORS.hover);
      m.emissiveIntensity = 0.4;
    } else {
      m.emissive.setHex(0x000000);
      m.emissiveIntensity = 0;
    }
    // X-ray ghosts the cage so the main chassis underneath stays readable; a selected or
    // hovered cage tube pops back to solid so it can still be inspected.
    const ghost = this.options.xray && e.isRollCage && !selected && !hovered;
    if (m.transparent !== ghost) {
      m.transparent = ghost;
      m.depthWrite = !ghost;
      m.needsUpdate = true;
    }
    m.opacity = ghost ? 0.16 : 1;
    e.mesh.renderOrder = ghost ? 3 : 0;
  }

  private applyVisibility(): void {
    for (const e of this.entries) e.mesh.visible = !this.hiddenWeldments.has(e.data.weldment);
    this.tireGroup.visible = this.options.tires;
    this.centerlineGroup.visible = this.options.centerlines;
    for (const line of this.centerlineGroup.children) {
      const w = line.userData.weldment as string | null;
      line.visible = !w || !this.hiddenWeldments.has(w);
    }
  }

  // ------------------------------------------------------------------ camera

  view(preset: ViewPreset, animate = true): void {
    const box = this.bounds.clone();
    if (this.sheetGroup.visible && this.sheetBounds) box.union(this.sheetBounds);
    const center = box.getCenter(new THREE.Vector3());
    const size = box.getSize(new THREE.Vector3());
    const radius = Math.max(size.length() / 2, 6);
    const vFov = THREE.MathUtils.degToRad(this.camera.fov);
    const hFov = 2 * Math.atan(Math.tan(vFov / 2) * this.camera.aspect);
    const distance = (radius / Math.sin(Math.min(vFov, hFov) / 2)) * 1.08;

    let dir: THREE.Vector3;
    switch (preset) {
      case "top":
        // A hair off vertical keeps OrbitControls well-defined and puts +X (forward) up-screen.
        dir = new THREE.Vector3(-0.0015, 0, 1);
        break;
      case "side":
        dir = new THREE.Vector3(0, -1, 0.0015); // from the driver's right: +X reads left-to-right
        break;
      case "front":
        dir = new THREE.Vector3(1, 0, 0.0015); // standing ahead of the nose, looking back
        break;
      case "fit":
        dir = this.camera.position.clone().sub(this.controls.target);
        if (dir.lengthSq() < 1e-6) dir.set(1, 0.9, 0.6);
        break;
      default:
        dir = new THREE.Vector3(1, 0.9, 0.62);
    }
    dir.normalize();
    const toPos = center.clone().addScaledVector(dir, distance);

    if (!animate) {
      this.tween = null;
      this.camera.position.copy(toPos);
      this.controls.target.copy(center);
      this.controls.update();
      return;
    }
    this.tween = { fromPos: this.camera.position.clone(), toPos, fromTarget: this.controls.target.clone(), toTarget: center, t0: performance.now(), ms: 420 };
  }

  // ------------------------------------------------------------------- input

  private onPointerMove = (e: PointerEvent): void => {
    this.pointer = { x: e.clientX, y: e.clientY, dirty: true, inside: true };
  };

  private onPointerDown = (e: PointerEvent): void => {
    this.down = { x: e.clientX, y: e.clientY };
  };

  private onPointerUp = (e: PointerEvent): void => {
    const d = this.down;
    this.down = null;
    if (!d || e.button !== 0) return;
    // A drag is an orbit, not a pick.
    if (Math.hypot(e.clientX - d.x, e.clientY - d.y) > 5) return;
    this.callbacks.onPick(this.pickAt(e.clientX, e.clientY), e.clientX, e.clientY);
  };

  private onPointerLeave = (): void => {
    this.pointer.inside = false;
    this.pointer.dirty = false;
    this.setHover(null);
    this.callbacks.onHover(null, 0, 0);
  };

  private pickAt(clientX: number, clientY: number): string | null {
    const rect = this.renderer.domElement.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) return null;
    const ndc = new THREE.Vector2(((clientX - rect.left) / rect.width) * 2 - 1, -((clientY - rect.top) / rect.height) * 2 + 1);
    this.raycaster.setFromCamera(ndc, this.camera);
    const targets = this.entries.filter((e) => e.mesh.visible).map((e) => e.mesh);
    const hits = this.raycaster.intersectObjects(targets, false);
    return hits.length > 0 ? hits[0].object.name : null;
  }

  // -------------------------------------------------------------------- loop

  private resize(): void {
    const w = Math.max(1, this.container.clientWidth);
    const h = Math.max(1, this.container.clientHeight);
    this.renderer.setSize(w, h, false);
    this.camera.aspect = w / h;
    this.camera.updateProjectionMatrix();
  }

  private animate = (now: number): void => {
    if (this.disposed) return;
    this.raf = requestAnimationFrame(this.animate);

    if (this.tween) {
      const t = Math.min(1, (now - this.tween.t0) / this.tween.ms);
      const k = t * t * (3 - 2 * t);
      this.camera.position.lerpVectors(this.tween.fromPos, this.tween.toPos, k);
      this.controls.target.lerpVectors(this.tween.fromTarget, this.tween.toTarget, k);
      if (t >= 1) this.tween = null;
    }
    this.controls.update();

    // Hover raycast at most once per frame, and never while orbiting.
    if (this.pointer.dirty && this.pointer.inside && !this.down) {
      this.pointer.dirty = false;
      const id = this.pickAt(this.pointer.x, this.pointer.y);
      this.setHover(id);
      this.callbacks.onHover(id, this.pointer.x, this.pointer.y);
    }

    this.renderer.render(this.scene, this.camera);

    this.frames += 1;
    if (now - this.statsAt >= 500) {
      let triangles = this.options.tires ? this.tireTriangles : 0;
      for (const e of this.entries) if (e.mesh.visible) triangles += e.triangles;
      this.callbacks.onStats({ fps: Math.round((this.frames * 1000) / (now - this.statsAt)), triangles: Math.round(triangles) });
      this.frames = 0;
      this.statsAt = now;
    }
  };

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    cancelAnimationFrame(this.raf);
    this.resizeObserver.disconnect();
    const el = this.renderer.domElement;
    el.removeEventListener("pointermove", this.onPointerMove);
    el.removeEventListener("pointerdown", this.onPointerDown);
    el.removeEventListener("pointerup", this.onPointerUp);
    el.removeEventListener("pointerleave", this.onPointerLeave);
    this.controls.dispose();
    disposeObject(this.scene);
    this.scene.environment?.dispose();
    try {
      this.renderer.dispose();
    } catch {
      /* ignore */
    }
    try {
      // WebGL only: release the context now. Browsers cap live contexts (about 16) and
      // otherwise keep this one until the canvas is garbage collected. The WebGPU
      // renderer has no such method and frees its device in dispose().
      this.renderer.forceContextLoss?.();
    } catch {
      /* ignore */
    }
    el.remove();
  }
}
