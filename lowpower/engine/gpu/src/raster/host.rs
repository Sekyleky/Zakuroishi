use super::{BoundTexture, DepthMap, Screen};
use crate::format::ColorFormat;
use crate::lighting::{Lighting, Tables};
use crate::proctex;
use crate::shader::{ShaderUnit, Vec4, INPUT_REGISTERS};

pub(super) const MISSING: u32 = u32::MAX;
pub(super) const ZERO: u32 = u32::MAX - 1;

pub(super) struct Draw<'a> {
    pub(super) registers: &'a [u32],
    pub(super) target: u32,
    pub(super) format: ColorFormat,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) scissor: [i32; 4],
    pub(super) depth: Option<(u32, u32)>,
    pub(super) depth_map: DepthMap,
    pub(super) geometry: Geometry<'a>,
    pub(super) textures: &'a [Option<BoundTexture>; 3],
    pub(super) lighting: Option<&'a Lighting>,
    pub(super) tables: &'a Tables,
    pub(super) proctex: bool,
    pub(super) proctex_tables: &'a proctex::Tables,
    pub(super) fog: bool,
    pub(super) fog_table: &'a crate::fog::Table,
    pub(super) fragment_state: u64,
    pub(super) stand_in: bool,
    pub(super) skippable: bool,
    pub(super) small: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Geometry<'a> {
    Triangles(&'a [[Screen; 3]]),
    Shaded(&'a Shading<'a>),
}

pub(super) struct Shading<'a> {
    pub(super) unit: &'a ShaderUnit,
    pub(super) inputs: &'a [[Vec4; INPUT_REGISTERS]],
    pub(super) indices: &'a [u32],
    pub(super) semantics: [u32; 24],
    pub(super) viewport: (f32, f32, f32, f32),
    pub(super) cull: u32,
    pub(super) wide: (f32, f32),
    pub(super) fetched: Option<&'a Fetched>,
    pub(super) prepared: Option<(&'a std::sync::Arc<[u8]>, u32)>,
}

#[derive(Clone, Copy)]
pub(super) enum Input {
    Constant(Vec4),
    Array { array: usize, offset: u32, ty: u32, count: u32 },
}

pub(super) struct FetchedArray {
    pub(super) bytes: std::sync::Arc<[u8]>,
    pub(super) stride: u32,
    pub(super) changed: bool,
}

pub(super) struct Fetched {
    pub(super) arrays: Vec<FetchedArray>,
    pub(super) inputs: [Input; INPUT_REGISTERS],
    pub(super) first: u32,
}

#[derive(Clone)]
pub(crate) struct Transfer {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) input_width: u32,
    pub(crate) input_height: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) copy: (u32, u32),
    pub(crate) scale: (u32, u32),
    pub(crate) flip: bool,
    pub(crate) input_linear: bool,
    pub(crate) output_tiled: bool,
    pub(crate) input_format: ColorFormat,
    pub(crate) output_format: ColorFormat,
    pub(crate) column: u32,
}
