//! Shared 2D flat-plate representation bridging frame fabrication parts and `camlib` CAM.
//! All dimensions in inches in `FlatPlateSpec` (converted explicitly to mm inside `cam.rs`).

use serde::{Deserialize, Serialize};

/// A circular hole inside a 2D flat plate (inches, local plate coordinates).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlateHole {
    pub x_in: f64,
    pub y_in: f64,
    pub diameter_in: f64,
    pub label: String,
}

/// A 2D flat-pattern steel part (welded flange, gusset, or belly pan cover) ready for DXF & CAM.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FlatPlateSpec {
    pub id: String,
    pub name: String,
    pub weldment: String,
    pub material_spec: String,
    pub thickness_in: f64,
    pub quantity: u32,
    /// Outer closed polygon vertices in local 2D inches (counter-clockwise).
    pub outer_polygon_in: Vec<[f64; 2]>,
    /// Circular bolt holes & center bore / tab slots.
    pub holes: Vec<PlateHole>,
    /// Optional inner rectangular/polygonal cutouts (e.g., tab slots or tube-pass bores).
    #[serde(default)]
    pub inner_polygons_in: Vec<Vec<[f64; 2]>>,
    /// Sheet group key, e.g. "0.188_a36" or "0.120_a36".
    pub sheet_group: String,
}
