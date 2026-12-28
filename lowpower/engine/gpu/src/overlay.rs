#[derive(Default)]
pub struct Overlay {
    pub textures: Vec<OverlayTexture>,
    pub meshes: Vec<OverlayMesh>,
    pub free: Vec<u64>,
    pub whole: bool,
    pub bottom: bool,
}

pub fn fitted([left, top, width, height]: [i32; 4]) -> (f32, f32, f32) {
    let scale = (width as f32 / 640.0).min(height as f32 / 480.0);
    (left as f32 + (width as f32 - 640.0 * scale) / 2.0, top as f32 + (height as f32 - 480.0 * scale) / 2.0, scale)
}

pub struct OverlayTexture {
    pub id: u64,
    pub offset: Option<[u32; 2]>,
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
    pub linear: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OverlayVertex {
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

pub struct OverlayMesh {
    pub texture: u64,
    pub clip: [u32; 4],
    pub vertices: Vec<OverlayVertex>,
    pub indices: Vec<u32>,
}
