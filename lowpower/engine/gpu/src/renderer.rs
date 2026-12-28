pub struct DrawCall<'a> {
    pub indexed: bool,
    pub registers: &'a [u32],
}

pub trait Renderer {
    fn name(&self) -> &'static str;

    fn draw(&mut self, call: DrawCall<'_>);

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
