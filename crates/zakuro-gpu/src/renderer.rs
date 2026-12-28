pub struct DrawCall<'a> {
    pub indexed: bool,
    pub registers: &'a [u32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RendererKind {
    #[default]
    Software,
    OpenGl,
    Vulkan,
}

impl RendererKind {
    pub fn parse(name: &str) -> Option<RendererKind> {
        match name.to_ascii_lowercase().as_str() {
            "software" | "none" | "null" => Some(RendererKind::Software),
            "opengl" | "gl" => Some(RendererKind::OpenGl),
            "vulkan" | "vk" => Some(RendererKind::Vulkan),
            _ => None,
        }
    }
}

pub trait Renderer {
    fn name(&self) -> &'static str;

    fn draw(&mut self, call: DrawCall<'_>);

    fn upload_shader_code(&mut self, word: u32) {
        let _ = word;
    }

    fn upload_shader_operand_descriptor(&mut self, word: u32) {
        let _ = word;
    }

    fn end_frame(&mut self) {}
}

#[derive(Default)]
pub struct SoftwareRenderer {
    pub draws: u64,
}

impl Renderer for SoftwareRenderer {
    fn name(&self) -> &'static str {
        "software"
    }

    fn draw(&mut self, _call: DrawCall<'_>) {
        self.draws += 1;
    }
}
