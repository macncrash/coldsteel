//! ColdSteel core: local-first, vendor-neutral parametric tube-frame CAD / DFM / RFQ / CAM.
//!
//! Forked from Sloth-Kart's parametric frame generator; see `docs/CONTRACT.md`.

pub mod plate;
pub mod config;
pub mod materials;
pub mod frame;
pub mod geometry;
pub mod dfm;
pub mod rfq;
pub mod cam;
pub mod steve;

pub use config::{ConfigPatch, CustomTube, DesignOverrides, FlangeOverride, FlangeSpec, FrameConfig, TubeTier};
pub use dfm::{analyze_dfm, DfmReport};
pub use frame::{build_frame, FrameDesign};
pub use geometry::{compile_scene, SceneCapture};
pub use materials::MaterialPreset;
pub use plate::{FlatPlateSpec, PlateHole};
pub use steve::{export_steve_project, export_steve_project_zip, export_steve_single_file, SteveProject};
