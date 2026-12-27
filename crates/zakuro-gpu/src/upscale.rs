//! a game's own textures at two or four times their size, for those no texture pack has
//! a picture for. made on a thread of their own and drawn the way a pack's
//! pictures are, the texture itself drawing until one is ready.

use std::sync::Arc;

use wide::f32x4;

use crate::pack::{Level, Picture};
use crate::raster::Wrap;
use crate::texture::TextureFormat;

/// how textures are drawn upscaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum TextureUpscale {
    #[default]
    Off,
    /// a cubic, rounder than the GPU's filter and no sharper than the texture.
    Smooth,
    /// a kernel drawn out along the edges, which come out sharp and without
    /// steps.
    Crisp,
    /// crisp, then doubled once more by the cubic, for small textures.
    Crisp4x,
}

/// the largest texture upscaled, in texels, so a picture is 11 MiB at most.
const LARGEST: u32 = 1024 * 512;

/// the largest made four times as large, for the same 11 MiB, larger ones
/// being doubled once.
const LARGEST_4X: u32 = 512 * 256;

/// the largest sheet of text redrawn eight times as large, for 11 MiB.
const LARGEST_8X: u32 = 256 * 128;

/// whether a texture of the format and size can be a picture worth it:
/// neither a pair of numbers a texel, nor too small, thin or large.
pub(crate) fn worth(format: TextureFormat, width: u32, height: u32) -> bool {
    let (short, long) = (width.min(height), width.max(height));
    !matches!(format, TextureFormat::Hilo8 | TextureFormat::Unknown(_)) && short >= 16 && long / short < 16 && width * height <= LARGEST
}

/// the largest sheet of text redrawn, for 21 MiB.
const LARGEST_TEXT: u32 = 1024 * 1024;

/// whether a texture can be a sheet of text worth redrawing: a game's letters
/// are its alpha, or its light. formats that pictures and models come in too
/// are taken only without smaller sizes, which text is not given. nor is it
/// ever mirrored.
pub(crate) fn text(format: TextureFormat, width: u32, height: u32, levels: u32, wraps: [Wrap; 2]) -> bool {
    use TextureFormat::*;
    let letters = match format {
        A4 | A8 | La4 | La8 | L4 => true,
        L8 | Rgba4 | Rgba5551 | Rgba8 | Etc1A4 => levels == 1,
        Rgb8 | Rgb565 | Etc1 | Hilo8 | Unknown(_) => false,
    };
    let (short, long) = (width.min(height), width.max(height));
    letters && short >= 16 && long / short < 32 && width * height <= LARGEST_TEXT && !wraps.contains(&Wrap::MirroredRepeat)
}

/// what became of a texture that could be text.
struct Note {
    /// address, format and size.
    of: (u32, TextureFormat, u32, u32),
    outcome: &'static str,
    /// which of its contents that was, counted from 1, when last logged.
    content: u32,
    /// how many of them were judged, drawn by the GPU, and dropped before
    /// that as the texture had changed.
    judged: u32,
    used: u32,
    dropped: u32,
}

/// what became of each, and how many there were of each outcome past those.
#[derive(Default)]
struct Notes {
    textures: Vec<Note>,
    lines: usize,
    more: Vec<(&'static str, u32)>,
}

static NOTES: std::sync::Mutex<Notes> = std::sync::Mutex::new(Notes { textures: Vec::new(), lines: 0, more: Vec::new() });

/// how many lines about textures the log gets.
const LINES: usize = 300;

/// lets go of the outlines kept and what is written down about textures, for
/// another game or with the option turned.
pub(crate) fn forget_text() {
    crate::redraw::forget();
    if let Ok(mut notes) = NOTES.lock() {
        *notes = Notes::default();
    }
}

impl Notes {
    fn of(&mut self, of: (u32, TextureFormat, u32, u32)) -> Option<&mut Note> {
        self.textures.iter_mut().find(|note| note.of == of)
    }

    /// the line to log about a texture's content, when its outcome is not
    /// the one before or its contents have doubled, or how many there were of
    /// each outcome once the lines are used up, each time those have doubled.
    fn line(&mut self, of: (u32, TextureFormat, u32, u32), content: u32, (outcome, value): crate::redraw::Refused) -> Option<String> {
        let mut was = "";
        let used_up = self.lines >= LINES;
        if let Some(note) = self.of(of) {
            note.judged += 1;
            if note.outcome == outcome && content < note.content.saturating_mul(2) {
                return None;
            }
            was = std::mem::replace(&mut note.outcome, outcome);
            note.content = content;
        } else if !used_up {
            self.textures.push(Note { of, outcome, content, judged: 1, used: 0, dropped: 0 });
        }
        if used_up {
            match self.more.iter_mut().find(|(name, _)| *name == outcome) {
                Some((_, count)) => *count += 1,
                None => self.more.push((outcome, 1)),
            }
            let all: u32 = self.more.iter().map(|(_, count)| count).sum();
            return all.is_power_of_two().then(|| format!("{all} more, {:?}", self.more));
        }
        self.lines += 1;
        let (address, format, width, height) = of;
        let note = self.of(of)?;
        let was = if was.is_empty() || was == outcome { String::new() } else { format!(", was {was}") };
        Some(format!(
            "{width}x{height} {format:?} at {address:08x}, content {content}: {outcome} {value:.3}{was}, {} judged, {} used, {} dropped",
            note.judged, note.used, note.dropped
        ))
    }
}

/// writes down that a texture that could be text is written over and over,
/// and the longest pause in that, in command lists.
pub(crate) fn note_changing((address, format, width, height, levels): (u32, TextureFormat, u32, u32, u32), contents: u32, pause: u64) {
    if text(format, width, height, levels, [Wrap::ClampToEdge; 2]) {
        log::info!("redraw text: {width}x{height} {format:?} at {address:08x}, content {contents}: changing, for {pause} lists the same at most");
    }
}

/// a texture to upscale.
pub(crate) struct Job {
    /// its texels, those of its smaller sizes following.
    pub(crate) texels: Arc<[[u8; 4]]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) levels: u32,
    /// how it goes on past its edges, across and down.
    pub(crate) wraps: [Wrap; 2],
    /// whether its alpha is how solid its colors are, which are then
    /// blended by it. colors added as they are have it in them already.
    pub(crate) straight: bool,
    pub(crate) filter: TextureUpscale,
    /// whether the game draws it filtered rather than its texels as squares.
    pub(crate) linear: bool,
    /// its format and address, when it is to be drawn from its outlines if
    /// it is a sheet of text, and upscaled by filter if not.
    pub(crate) redraw: Option<(TextureFormat, u32)>,
    /// which of the contents its texture had this is, from 1.
    pub(crate) content: u32,
    /// whether it was text before more was written on it.
    pub(crate) known: bool,
    /// whether it was redrawn as text, once it has run.
    pub(crate) redrawn: std::sync::atomic::AtomicBool,
}

impl Job {
    /// writes down what became of it as text, its shape and the test it
    /// failed and nothing of its picture.
    fn note(&self, refused: Option<crate::redraw::Refused>) {
        let Some((format, address)) = self.redraw else { return };
        self.redrawn.store(refused.is_none(), std::sync::atomic::Ordering::Relaxed);
        let of = (address, format, self.width, self.height);
        let line = NOTES.lock().ok().and_then(|mut notes| notes.line(of, self.content, refused.unwrap_or(("redrawn", 0.0))));
        if let Some(line) = line {
            let [s, t] = self.wraps;
            log::info!("redraw text: {line}, {s:?}/{t:?}, {}", if self.linear { "filtered" } else { "unfiltered" });
        }
    }

    fn count(&self, add: impl FnMut(&mut Note)) {
        let Some((format, address)) = self.redraw else { return };
        if let Ok(mut notes) = NOTES.lock() {
            notes.of((address, format, self.width, self.height)).into_iter().for_each(add);
        }
    }

    /// the GPU draws it.
    pub(crate) fn note_used(&self) {
        self.count(|note| note.used += 1);
    }

    /// its texture changed before it was run.
    pub(crate) fn note_dropped(&self) {
        self.count(|note| note.dropped += 1);
    }

    /// how many times as wide and high as the texture it is upscaled.
    pub(crate) fn times(&self) -> u32 {
        if self.filter == TextureUpscale::Crisp4x && self.width * self.height <= LARGEST_4X { 4 } else { 2 }
    }

    /// how many times as wide and high it is redrawn as text.
    fn redrawn_times(&self) -> u32 {
        match self.width * self.height {
            texels if texels <= LARGEST_8X => 8,
            texels if texels <= LARGEST_4X => 4,
            _ => 2,
        }
    }

    /// the bytes of the picture it makes, at most.
    pub(crate) fn bytes(&self) -> u64 {
        let times = if self.redraw.is_some() { self.redrawn_times() } else { self.times() };
        let finer: u64 = (1..=times.ilog2()).map(|by| 1 << (2 * by)).sum();
        (self.width as u64 * self.height as u64 * finer + self.texels.len() as u64) * 4
    }

    /// the texture upscaled and then the sizes it has itself, so
    /// from a distance it looks as it did. none when it has no edge in it, a
    /// gradient or one color, which the GPU's filter does as well.
    pub(crate) fn run(&self) -> Option<Picture> {
        let (width, height) = (self.width as usize, self.height as usize);
        let largest = &self.texels[..width * height];
        if !has_edges(largest, width) {
            self.note(Some(("flat", 0.0)));
            return None;
        }
        let mut texels = Vec::with_capacity(self.bytes() as usize);
        let redrawn = self.redraw.is_some().then(|| {
            let redrawn = crate::redraw::redraw(largest, width, height, self.redrawn_times() as usize, self.known);
            self.note(redrawn.as_ref().err().copied());
            redrawn.ok()
        });
        let times = if let Some(mut finer) = redrawn.flatten() {
            let times = self.redrawn_times();
            // then each half of it, down to twice the texture's size
            for by in (1..=times.ilog2()).rev() {
                texels.extend_from_slice(finer.as_flattened());
                if by > 1 {
                    finer = halved(&finer, width << by);
                }
            }
            times
        } else if self.filter == TextureUpscale::Off || self.width * self.height > LARGEST {
            // a sheet too large for the filters, which was no text
            return None;
        } else {
            let times = self.times();
            let twice = doubled(largest, width, height, self.wraps, self.straight, self.filter);
            if times == 4 {
                // the cubic, a second crisp pass outlining what the first sharpened
                let four = doubled(&twice, width * 2, height * 2, self.wraps, self.straight, TextureUpscale::Smooth);
                texels.extend_from_slice(four.as_flattened());
            }
            texels.extend_from_slice(twice.as_flattened());
            times
        };
        texels.extend_from_slice(self.texels.as_flattened());
        let upscaled = (1..=times.ilog2()).rev().map(|by| (self.width << by, self.height << by));
        let own = (0..self.levels).map(|level| (self.width >> level, self.height >> level));
        let mut offset = 0;
        let levels = upscaled
            .chain(own)
            .map(|(width, height)| {
                let level = Level { offset, width, height };
                offset += (width * height) as usize * 4;
                level
            })
            .collect();
        Some(Picture { width: self.width * times, height: self.height * times, texels, levels })
    }
}

/// a picture at half its size, colors weighed by their alpha.
fn halved(texels: &[[u8; 4]], width: usize) -> Vec<[u8; 4]> {
    let height = texels.len() / width;
    let mut out = Vec::with_capacity(texels.len() / 4);
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let four = [y * width + x, y * width + x + 1, (y + 1) * width + x, (y + 1) * width + x + 1].map(|i| texels[i]);
            let alpha: u32 = four.iter().map(|texel| texel[3] as u32).sum();
            out.push(std::array::from_fn(|c| {
                let sum: u32 = four.iter().map(|texel| texel[c] as u32 * if c < 3 && alpha > 0 { texel[3] as u32 } else { 1 }).sum();
                let by = if c < 3 && alpha > 0 { alpha } else { 4 };
                ((sum + by / 2) / by) as u8
            }));
        }
    }
    out
}

/// runs a texture's upscaling on the one thread they have, which gives way
/// to the game's, or false when there is none.
pub(crate) fn spawn(job: impl FnOnce() + Send + 'static) -> bool {
    static UPSCALER: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    let pool = UPSCALER.get_or_init(|| {
        rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "texture upscale".into()).start_handler(|_| { crate::threads::any_core(); give_way() }).build().ok()
    });
    pool.as_ref().map(|pool| pool.spawn_fifo(job)).is_some()
}

/// lowers the thread's priority to Android's background level.
fn give_way() {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, priority: i32) -> i32;
        }
        // SAFETY: a plain call, 0 and 0 being the calling thread
        unsafe { setpriority(0, 0, 10) };
    }
}

/// whether two texels side by side are further apart than the steps of a
/// gradient in 4 bits.
fn has_edges(texels: &[[u8; 4]], width: usize) -> bool {
    let apart = |a: &[u8; 4], b: &[u8; 4]| a.iter().zip(b).fold(0, |most, (a, b)| most.max(a.abs_diff(*b))) > 17;
    texels.chunks_exact(width).any(|row| row.windows(2).any(|pair| apart(&pair[0], &pair[1]))) || texels.iter().zip(&texels[width..]).any(|(a, b)| apart(a, b))
}

/// what alpha counts as beyond itself, so that colors blend where all of
/// them are clear, as a texture's alpha need not be how solid it is.
const CLEAR: f32 = 1.0 / 65536.0;

/// a number for each of the sixteen texels around a new one, by rows.
type Around = [f32x4; 4];

/// how far each of them lies from it, x and y.
type Away = [Around; 2];

fn around(number: impl Fn(usize) -> f32) -> Around {
    std::array::from_fn(|row| f32x4::from(std::array::from_fn(|i| number(row * 4 + i))))
}

/// a texture at twice its size, by rows. each new texel lies a quarter off
/// an old one's middle, and comes from the sixteen around it, straight
/// colors weighed by their alpha, as a clear texel's color is often
/// anything, and is kept between the four nearest, so that nothing glows.
fn doubled(texels: &[[u8; 4]], width: usize, height: usize, wraps: [Wrap; 2], straight: bool, filter: TextureUpscale) -> Vec<[u8; 4]> {
    // two texels more on every side, as the texture goes on there
    let across = width + 4;
    let at = |wrap: Wrap, i: usize, size: usize| wrap.apply(i as i32 - 2, size as u32) as usize;
    let columns: Vec<usize> = (0..across).map(|x| at(wraps[0], x, width)).collect();
    let texels_around: Vec<[u8; 4]> =
        (0..height + 4).map(|y| at(wraps[1], y, height) * width).flat_map(|row| columns.iter().map(move |x| texels[row + x])).collect();
    let weighed: Vec<f32x4> = texels_around
        .iter()
        .map(|&[r, g, b, a]| {
            let a = a as f32 / 255.0 + CLEAR;
            let share = if straight { a } else { 1.0 };
            f32x4::from([r as f32 * share, g as f32 * share, b as f32 * share, a])
        })
        .collect();
    let light: Vec<f32> = weighed.iter().map(|&texel| (texel * f32x4::from([0.299 / 255.0, 0.587 / 255.0, 0.114 / 255.0, 1.0])).reduce_add()).collect();

    let quarters = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];
    let places = quarters.map(|(x, y)| move |i: usize| ((i % 4) as f32 - 1.0 - x, (i / 4) as f32 - 1.0 - y));
    let away: [Away; 4] = places.map(|place| [around(|i| place(i).0), around(|i| place(i).1)]);
    // at an edge of the alpha the colors weigh by nearness alone, falling
    // off fast, which reaches past where the alpha ends
    let near = places.map(|place| around(|i| (-2.0 * (place(i).0 * place(i).0 + place(i).1 * place(i).1)).exp()));
    let cubic = places.map(|place| around(|i| catmull_rom(place(i).0) * catmull_rom(place(i).1)));

    let mut out = vec![[0; 4]; width * height * 4];
    // every four old texels in a square have four new ones between them,
    // some of those off the texture at its edges
    for y in 0..=height {
        for x in 0..=width {
            let corner = y * across + x;
            let rows: [&[[u8; 4]]; 4] = std::array::from_fn(|row| &texels_around[corner + row * across..][..4]);
            let middle = rows[1][1];
            let flat = rows.iter().all(|row| *row == [middle; 4]);
            let one_alpha = flat || rows.iter().all(|row| row.iter().all(|texel| texel[3] == middle[3]));
            let taps: [&[f32x4]; 4] = std::array::from_fn(|row| &weighed[corner + row * across..][..4]);
            let nearest = [taps[1][1], taps[1][2], taps[2][1], taps[2][2]];
            let least = nearest[0].fast_min(nearest[1]).fast_min(nearest[2].fast_min(nearest[3]));
            let most = nearest[0].fast_max(nearest[1]).fast_max(nearest[2].fast_max(nearest[3]));
            let edge = (!flat && filter != TextureUpscale::Smooth).then(|| Slopes::around(&light, corner, across));
            // how much of the kernel along the edge against the cubic: where
            // the light changes every way, as in noise, it would draw worms
            let (sure, along) = edge.as_ref().map_or((0.0, 0.0), |edge| {
                let sure = edge.sureness();
                let t = ((sure - 0.6) / 0.35).clamp(0.0, 1.0);
                (sure, t * t * (3.0 - 2.0 * t))
            });
            for (quarter, &(fx, fy)) in quarters.iter().enumerate() {
                let (left, top) = (2 * x + (fx > 0.5) as usize, 2 * y + (fy > 0.5) as usize);
                if left == 0 || top == 0 || left > 2 * width || top > 2 * height {
                    continue;
                }
                let texel = &mut out[(top - 1) * width * 2 + left - 1];
                if flat {
                    *texel = middle;
                    continue;
                }
                let mut kept = if along < 1.0 { blend(&taps, &cubic[quarter]) } else { f32x4::ZERO };
                if let Some(edge) = edge.as_ref().filter(|_| along > 0.0) {
                    let drawn_out = blend(&taps, &edge.weights(&away[quarter], (fx, fy)));
                    kept += (drawn_out - kept) * f32x4::splat(along);
                }
                let mut kept = kept.fast_max(least).fast_min(most);
                if edge.is_some() {
                    kept = tightened(kept, least, most, sure * sure);
                }
                let [_, _, _, alpha] = kept.to_array();
                let color = if one_alpha || !straight { kept } else { blend(&taps, &near[quarter]) };
                let [r, g, b, a] = color.to_array();
                let a = if straight { a } else { 1.0 };
                let byte = |value: f32| (value + 0.5) as u8;
                *texel = [byte(r / a), byte(g / a), byte(b / a), byte((alpha - CLEAR) * 255.0)];
            }
        }
    }
    out
}

/// the texels around by their weights, over what those come to.
fn blend(taps: &[&[f32x4]; 4], weights: &Around) -> f32x4 {
    let mut sum = f32x4::ZERO;
    for (taps, weights) in taps.iter().zip(weights) {
        for (tap, weight) in taps.iter().zip(weights.to_array()) {
            sum += *tap * f32x4::splat(weight);
        }
    }
    sum / f32x4::splat((weights[0] + weights[1] + weights[2] + weights[3]).reduce_add())
}

/// a new texel moved towards the nearer side of the edge it lies on, never
/// past either, for more contrast without halos.
fn tightened(kept: f32x4, least: f32x4, most: f32x4, by: f32) -> f32x4 {
    let span = (most - least).fast_max(f32x4::splat(CLEAR));
    let t = (kept - least) / span;
    let curve = t * t * (f32x4::splat(3.0) - t * f32x4::splat(2.0));
    least + (t + (curve - t) * f32x4::splat(by)) * span
}

fn catmull_rom(x: f32) -> f32 {
    let x = x.abs();
    match x {
        x if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
        x if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
        _ => 0.0,
    }
}

/// how the light changes at the four texels in the middle of sixteen, its
/// change across squared, down squared and the two multiplied.
struct Slopes([[f32; 3]; 4]);

impl Slopes {
    fn around(light: &[f32], corner: usize, across: usize) -> Slopes {
        Slopes([(1, 1), (2, 1), (1, 2), (2, 2)].map(|(x, y)| {
            let at = corner + y * across + x;
            let (over, down) = (light[at + 1] - light[at - 1], light[at + across] - light[at - across]);
            [over * over, down * down, over * down]
        }))
    }

    /// 0 where the light changes every way alike, 1 where only one way.
    fn sureness(&self) -> f32 {
        let [xx, yy, xy]: [f32; 3] = std::array::from_fn(|i| self.0.iter().map(|slopes| slopes[i]).sum::<f32>() / 4.0);
        ((xx - yy) * (xx - yy) + 4.0 * xy * xy).sqrt() / (xx + yy + 0.002)
    }

    /// each texel's weight for a new one: present.frag's upscaler, drawn
    /// further out along the edge and narrower across it, without the corners.
    fn weights(&self, [away_x, away_y]: &Away, (fx, fy): (f32, f32)) -> Around {
        let shares = [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy];
        let [xx, yy, xy]: [f32; 3] = std::array::from_fn(|i| self.0.iter().zip(shares).map(|(slopes, share)| slopes[i] * share).sum());
        let apart = xx - yy;
        let root = (apart * apart + 4.0 * xy * xy).sqrt();
        let (x, y) = if apart >= 0.0 { (apart + root, 2.0 * xy) } else { (2.0 * xy, root - apart) };
        let length = (x * x + y * y).sqrt();
        let (x, y) = if length > 1e-9 { (x / length, y / length) } else { (1.0, 0.0) };
        let edge = root / (xx + yy + 0.002);
        let (narrow, long) = (1.0 + 0.3 * edge, 1.0 / (1.0 + 1.2 * edge));
        let ends = f32x4::from([0.0, 1.0, 1.0, 0.0]);
        std::array::from_fn(|row| {
            let over = (away_x[row] * x + away_y[row] * y) * narrow;
            let along = (away_y[row] * x - away_x[row] * y) * long;
            let square = over * over + along * along;
            let window = (f32x4::ONE - square * 0.25).fast_max(f32x4::ZERO);
            let weights = (f32x4::ONE - square) * window * window * window;
            if row == 0 || row == 3 { weights * ends } else { weights }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILTERS: [TextureUpscale; 2] = [TextureUpscale::Smooth, TextureUpscale::Crisp];
    const ALL: [TextureUpscale; 3] = [TextureUpscale::Smooth, TextureUpscale::Crisp, TextureUpscale::Crisp4x];

    fn drawn(size: usize, texel: impl Fn(usize, usize) -> [u8; 4]) -> Vec<[u8; 4]> {
        (0..size * size).map(|i| texel(i % size, i / size)).collect()
    }

    fn run(texels: &[[u8; 4]], size: u32, wrap: Wrap, filter: TextureUpscale) -> Option<Picture> {
        Job { texels: texels.into(), width: size, height: size, levels: 1, wraps: [wrap; 2], straight: true, filter, linear: true, redraw: None, content: 1, known: false, redrawn: Default::default() }.run()
    }

    #[test]
    fn outcomes_are_logged_as_they_change_and_counted_past_the_lines() {
        let mut notes = Notes::default();
        let of = |address| (address, TextureFormat::A4, 64, 64);
        assert!(notes.line(of(0), 1, ("islands", 2.0)).unwrap().contains("content 1: islands 2.000, 1 judged"));
        assert!(notes.line(of(0), 1, ("islands", 1.0)).is_none(), "nothing new");
        notes.of(of(0)).unwrap().dropped += 1;
        let line = notes.line(of(0), 3, ("redrawn", 0.0)).unwrap();
        assert!(line.contains("was islands, 3 judged, 0 used, 1 dropped"), "{line}");
        assert!(notes.line(of(0), 5, ("redrawn", 0.0)).is_none() && notes.line(of(0), 6, ("redrawn", 0.0)).is_some());
        for address in 1..LINES as u32 - 2 {
            notes.line(of(address), 1, ("thick", 0.6));
        }
        let more: Vec<String> = (0..8).filter_map(|i| notes.line(of(1000 + i), 1, ("soft", 0.2))).collect();
        assert_eq!(more.len(), 4, "at 1, 2, 4 and 8");
        assert_eq!(more[3], "8 more, [(\"soft\", 8)]");
    }

    #[test]
    fn one_color_and_gradients_are_left_alone() {
        for filter in FILTERS {
            assert!(run(&drawn(32, |_, _| [9, 80, 200, 255]), 32, Wrap::Repeat, filter).is_none());
            assert!(run(&drawn(32, |x, y| [(x * 8) as u8, (y * 8) as u8, 0, 255]), 32, Wrap::ClampToEdge, filter).is_none());
            // the filter itself keeps every color and alpha exact
            for color in [[0, 0, 0, 0], [255, 255, 255, 255], [9, 80, 200, 255], [255, 1, 128, 1], [17, 99, 3, 0]] {
                assert!(doubled(&[color; 256], 16, 16, [Wrap::Repeat; 2], true, filter).iter().all(|&texel| texel == color));
                // with an edge elsewhere, and where only the alpha changes
                let edge = drawn(16, |x, _| if x < 8 { color } else { [color[0], color[1], color[2], 255 - color[3]] });
                let out = doubled(&edge, 16, 16, [Wrap::ClampToEdge; 2], true, filter);
                assert!(out.iter().all(|texel| (0..3).all(|i| texel[i].abs_diff(color[i]) <= 1)), "{filter:?} {color:?}");
            }
        }
    }

    /// a step stays where it was, no wider, and between its two sides.
    #[test]
    fn an_edge_stays_an_edge() {
        for filter in FILTERS {
            let out = doubled(&drawn(16, |x, _| if x < 8 { [30, 30, 30, 255] } else { [200, 200, 200, 255] }), 16, 16, [Wrap::ClampToEdge; 2], true, filter);
            for row in out.chunks(32) {
                assert!(row[..15].iter().all(|texel| texel[0] == 30) && row[17..].iter().all(|texel| texel[0] == 200), "{filter:?} {row:?}");
                assert!(row[15][0] < 80 && row[16][0] > 150, "{filter:?} {:?}", &row[14..18]);
            }
        }
    }

    /// a texture that repeats goes on over its border as it does inside, so
    /// moved on by some texels it comes out moved on by twice as many.
    #[test]
    fn a_tiling_texture_shows_no_seam() {
        let noise = |x: usize, y: usize| ((x * 7919 + y * 104_729) * 2_654_435_761 >> 12) as u8;
        let tile = |by: usize| drawn(16, |x, y| [noise((x + by) % 16, y), noise(y, (x + by) % 16), 90, 255 - noise(x + by & 15, 3) / 2]);
        for filter in FILTERS {
            let (still, moved) = (doubled(&tile(0), 16, 16, [Wrap::Repeat; 2], true, filter), doubled(&tile(5), 16, 16, [Wrap::Repeat; 2], true, filter));
            for y in 0..32 {
                for x in 0..32 {
                    let (a, b) = (still[y * 32 + (x + 10) % 32], moved[y * 32 + x]);
                    assert_eq!(a, b, "{filter:?} at {x}, {y}");
                }
            }
            // clamped, the far side stays out of it
            let sides = drawn(16, |x, _| if x < 8 { [0, 0, 0, 255] } else { [255, 255, 255, 255] });
            let clamped = doubled(&sides, 16, 16, [Wrap::ClampToEdge; 2], true, filter);
            assert!(clamped.chunks(32).all(|row| row[0][0] == 0 && row[31][0] == 255));
            let repeated = doubled(&sides, 16, 16, [Wrap::Repeat; 2], true, filter);
            // crisp leaves a straight edge with no texel in between
            assert!(filter == TextureUpscale::Crisp || repeated.chunks(32).all(|row| row[0][0] > 0 && row[31][0] < 255));
            // mirrored, the edge texel comes twice, as clamped
            assert!(doubled(&sides, 16, 16, [Wrap::MirroredRepeat; 2], true, filter) == clamped);
        }
    }

    /// a cut-out red leaf on clear black or clear white keeps its red right
    /// over its edge, as far as the GPU's filter then reaches.
    #[test]
    fn a_cut_out_has_no_fringe() {
        for clear in [[0, 0, 0, 0], [255, 255, 255, 0]] {
            let leaf = drawn(32, |x, y| if (x as i32 - 16).pow(2) + (y as i32 - 13).pow(2) < 90 { [210, 40, 30, 255] } else { clear });
            for filter in FILTERS {
                let out = doubled(&leaf, 32, 32, [Wrap::ClampToEdge; 2], true, filter);
                let solid = |x: usize, y: usize| out[y * 64 + x][3] > 0;
                for y in 1..63 {
                    for x in 1..63 {
                        if (0..9).any(|i| solid(x + i % 3 - 1, y + i / 3 - 1)) {
                            let [r, g, b, _] = out[y * 64 + x];
                            assert!(r.abs_diff(210) <= 12 && g.abs_diff(40) <= 12 && b.abs_diff(30) <= 12, "{filter:?} on {clear:?} at {x}, {y}: {:?}", out[y * 64 + x]);
                        }
                    }
                }
                assert!(out.iter().any(|texel| texel[3] > 0 && texel[3] < 255));
                // colors added as they are fade with the alpha, or they would glow
                if clear[0] == 0 {
                    let added = doubled(&leaf, 32, 32, [Wrap::ClampToEdge; 2], false, filter);
                    assert!(added.iter().all(|&[r, _, _, a]| (r as f32 - 210.0 / 255.0 * a as f32).abs() <= 1.5), "{filter:?}");
                }
            }
        }
    }

    /// the texture's own sizes follow the one twice as large, as they were.
    #[test]
    fn a_picture_holds_the_textures_own_sizes() {
        let texels: Vec<[u8; 4]> = (0..32 * 16 + 16 * 8).map(|i| [(i * 37) as u8, (i * 11) as u8, i as u8, 255]).collect();
        let job = Job { texels: texels.clone().into(), width: 32, height: 16, levels: 2, wraps: [Wrap::Repeat; 2], straight: true, filter: TextureUpscale::Crisp, linear: true, redraw: None, content: 1, known: false, redrawn: Default::default() };
        let picture = job.run().unwrap();
        assert_eq!((picture.width, picture.height, picture.texels.len() as u64), (64, 32, job.bytes()));
        let sizes: Vec<_> = picture.levels.iter().map(|level| (level.offset, level.width, level.height)).collect();
        assert_eq!(sizes, [(0, 64, 32), (64 * 32 * 4, 32, 16), ((64 * 32 + 32 * 16) * 4, 16, 8)]);
        assert!(&picture.texels[64 * 32 * 4..] == texels.as_flattened());
    }

    #[test]
    fn four_times_holds_every_size_and_larger_textures_are_doubled() {
        let edge = |x: usize, y: usize| if x * 2 > y + 17 { [210, 40, 30, 255] } else { [0, 0, 0, 0] };
        let job = |size: u32, levels: u32| {
            let texels: Vec<[u8; 4]> = (0..levels).flat_map(|level| drawn((size >> level) as usize, edge)).collect();
            Job { texels: texels.into(), width: size, height: size, levels, wraps: [Wrap::ClampToEdge; 2], straight: true, filter: TextureUpscale::Crisp4x, linear: true, redraw: None, content: 1, known: false, redrawn: Default::default() }
        };
        let small = job(32, 2);
        let picture = small.run().unwrap();
        assert_eq!((picture.width, picture.height, picture.texels.len() as u64), (128, 128, small.bytes()));
        let sizes: Vec<_> = picture.levels.iter().map(|level| (level.offset, level.width)).collect();
        assert_eq!(sizes, [(0, 128), (128 * 128 * 4, 64), ((128 * 128 + 64 * 64) * 4, 32), ((128 * 128 + 64 * 64 + 32 * 32) * 4, 16)]);
        // no fringe on a cut-out four times as large either
        let (four, _) = picture.texels[..128 * 128 * 4].as_chunks::<4>();
        assert!(four.iter().filter(|texel| texel[3] > 0).all(|&[r, g, b, _]| r.abs_diff(210) <= 12 && g.abs_diff(40) <= 12 && b.abs_diff(30) <= 12));
        assert_eq!((job(256, 1).times(), job(512, 1).times()), (4, 2));
        let large = job(512, 1);
        let picture = large.run().unwrap();
        assert_eq!((picture.width, picture.texels.len() as u64), (1024, large.bytes()));
    }

    #[test]
    fn redrawn_text_holds_every_size_and_other_textures_are_left_to_the_filter() {
        // rings, as o's, their cover in alpha
        let ring = |x: usize, y: usize| {
            let off = [(7.0, 7.0, 3.5), (23.0, 9.0, 4.5), (14.0, 22.0, 6.0)].map(|(a, b, r): (f32, f32, f32)| ((x as f32 - a).hypot(y as f32 - b) - r).abs());
            let off = off.into_iter().fold(f32::MAX, f32::min);
            [0, 0, 0, ((1.75 - off).clamp(0.0, 1.0) * 255.0) as u8]
        };
        let job = |texels: Vec<[u8; 4]>, filter| Job { texels: texels.into(), width: 32, height: 32, levels: 1, wraps: [Wrap::ClampToEdge; 2], straight: true, filter, linear: true, redraw: Some((TextureFormat::A4, 0)), content: 1, known: false, redrawn: Default::default() };
        let text = job(drawn(32, ring), TextureUpscale::Off);
        let picture = text.run().unwrap();
        assert_eq!((picture.width, picture.texels.len() as u64), (256, text.bytes()));
        assert_eq!(picture.levels.iter().map(|level| level.width).collect::<Vec<_>>(), [256, 128, 64, 32]);
        // a soft light is no text: nothing with upscaling off, else the filter's
        let light = drawn(32, |x, y| [0, 0, 0, (255.0 - (x as f32 - 15.5).hypot(y as f32 - 15.5) * 24.0).max(0.0) as u8]);
        assert!(job(light.clone(), TextureUpscale::Off).run().is_none());
        assert_eq!(job(light, TextureUpscale::Crisp).run().map(|picture| picture.width), Some(64));
    }

    #[test]
    fn lookup_tables_strips_and_large_textures_are_not_worth_it() {
        let rgba = |width, height| worth(TextureFormat::Rgba8, width, height);
        assert!(rgba(16, 16) && rgba(128, 32) && rgba(1024, 512));
        assert!(!rgba(8, 8) && !rgba(256, 8) && !rgba(256, 16) && !rgba(1024, 1024));
        assert!(!worth(TextureFormat::Hilo8, 64, 64));
    }

    /// how long a texture takes, run by hand.
    #[test]
    #[ignore]
    fn time_upscaling() {
        let busy = drawn(256, |x, y| [(x * y) as u8, (x * 31 ^ y * 17) as u8, (x + y * 3) as u8, if x * y & 64 == 0 { 255 } else { 60 }]);
        let drawing = drawn(256, |x, y| if (x / 16 + y / 16) % 2 == 0 || x % 16 + y % 16 < 12 { [200, 60, 60, 255] } else { [20, 20, 90, 255] });
        for filter in ALL {
            for (name, texels) in [("noise", &busy), ("shapes", &drawing)] {
                for size in [64, 128, 256] {
                    let cut: Arc<[[u8; 4]]> = drawn(size, |x, y| texels[y * 256 + x]).into();
                    let job = Job { texels: cut, width: size as u32, height: size as u32, levels: 1, wraps: [Wrap::Repeat; 2], straight: true, filter, linear: true, redraw: None, content: 1, known: false, redrawn: Default::default() };
                    let start = std::time::Instant::now();
                    for _ in 0..20 {
                        std::hint::black_box(job.run());
                    }
                    println!("{filter:?} {name} {size}: {:.2} ms, {} KiB", start.elapsed().as_secs_f64() * 50.0, job.bytes() / 1024);
                }
            }
        }
    }
}
