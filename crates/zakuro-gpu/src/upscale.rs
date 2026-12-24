//! a game's own textures at twice their size, for those no texture pack has
//! a picture for. made on a thread of their own and drawn the way a pack's
//! pictures are, the texture itself drawing until one is ready.

use std::sync::Arc;

use wide::f32x4;

use crate::pack::{Level, Picture};
use crate::raster::Wrap;
use crate::texture::TextureFormat;

/// how textures are drawn at twice their size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum TextureUpscale {
    #[default]
    Off,
    /// a cubic, rounder than the GPU's filter and no sharper than the texture.
    Smooth,
    /// a kernel drawn out along the edges, which come out sharp and without
    /// steps.
    Crisp,
}

/// the largest texture upscaled, in texels, so a picture is 11 MiB at most.
const LARGEST: u32 = 1024 * 512;

/// whether a texture of the format and size can be a picture worth it:
/// neither a pair of numbers a texel, nor too small, thin or large.
pub(crate) fn worth(format: TextureFormat, width: u32, height: u32) -> bool {
    let (short, long) = (width.min(height), width.max(height));
    !matches!(format, TextureFormat::Hilo8 | TextureFormat::Unknown(_)) && short >= 16 && long / short < 16 && width * height <= LARGEST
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
}

impl Job {
    /// the bytes of the picture it makes.
    pub(crate) fn bytes(&self) -> u64 {
        (self.width as u64 * self.height as u64 * 4 + self.texels.len() as u64) * 4
    }

    /// the texture at twice its size and then the sizes it has itself, so
    /// from a distance it looks as it did. none when it has no edge in it, a
    /// gradient or one color, which the GPU's filter does as well.
    pub(crate) fn run(&self) -> Option<Picture> {
        let (width, height) = (self.width as usize, self.height as usize);
        let largest = &self.texels[..width * height];
        if !has_edges(largest, width) {
            return None;
        }
        let mut texels = Vec::with_capacity(self.bytes() as usize);
        texels.extend_from_slice(doubled(largest, width, height, self.wraps, self.straight, self.filter).as_flattened());
        let mut levels = vec![Level { offset: 0, width: self.width * 2, height: self.height * 2 }];
        for level in 0..self.levels {
            let offset = levels.last().map_or(0, |last: &Level| last.offset + (last.width * last.height) as usize * 4);
            levels.push(Level { offset, width: self.width >> level, height: self.height >> level });
        }
        texels.extend_from_slice(self.texels.as_flattened());
        Some(Picture { width: self.width * 2, height: self.height * 2, texels, levels })
    }
}

/// runs a texture's upscaling on the one thread they have, which gives way
/// to the game's, or false when there is none.
pub(crate) fn spawn(job: impl FnOnce() + Send + 'static) -> bool {
    static UPSCALER: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    let pool = UPSCALER.get_or_init(|| {
        rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "texture upscale".into()).start_handler(|_| give_way()).build().ok()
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
            let edge = (!flat && filter == TextureUpscale::Crisp).then(|| Slopes::around(&light, corner, across));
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
                let weights = edge.as_ref().map_or(cubic[quarter], |edge| edge.weights(&away[quarter], (fx, fy)));
                let kept = blend(&taps, &weights).fast_max(least).fast_min(most);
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

    /// each texel's weight for a new one: present.frag's upscaler, drawn
    /// out along the edge and narrow across it, without the corners.
    fn weights(&self, [away_x, away_y]: &Away, (fx, fy): (f32, f32)) -> Around {
        let shares = [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy];
        let [xx, yy, xy]: [f32; 3] = std::array::from_fn(|i| self.0.iter().zip(shares).map(|(slopes, share)| slopes[i] * share).sum());
        let apart = xx - yy;
        let root = (apart * apart + 4.0 * xy * xy).sqrt();
        let (x, y) = if apart >= 0.0 { (apart + root, 2.0 * xy) } else { (2.0 * xy, root - apart) };
        let length = (x * x + y * y).sqrt();
        let (x, y) = if length > 1e-9 { (x / length, y / length) } else { (1.0, 0.0) };
        let edge = root / (xx + yy + 0.002);
        let (narrow, long) = (1.0 + 0.2 * edge, 1.0 / (1.0 + 0.6 * edge));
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

    fn drawn(size: usize, texel: impl Fn(usize, usize) -> [u8; 4]) -> Vec<[u8; 4]> {
        (0..size * size).map(|i| texel(i % size, i / size)).collect()
    }

    fn run(texels: &[[u8; 4]], size: u32, wrap: Wrap, filter: TextureUpscale) -> Option<Picture> {
        Job { texels: texels.into(), width: size, height: size, levels: 1, wraps: [wrap; 2], straight: true, filter }.run()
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
        let job = Job { texels: texels.clone().into(), width: 32, height: 16, levels: 2, wraps: [Wrap::Repeat; 2], straight: true, filter: TextureUpscale::Crisp };
        let picture = job.run().unwrap();
        assert_eq!((picture.width, picture.height, picture.texels.len() as u64), (64, 32, job.bytes()));
        let sizes: Vec<_> = picture.levels.iter().map(|level| (level.offset, level.width, level.height)).collect();
        assert_eq!(sizes, [(0, 64, 32), (64 * 32 * 4, 32, 16), ((64 * 32 + 32 * 16) * 4, 16, 8)]);
        assert!(&picture.texels[64 * 32 * 4..] == texels.as_flattened());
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
        for filter in FILTERS {
            for (name, texels) in [("noise", &busy), ("shapes", &drawing)] {
                let start = std::time::Instant::now();
                for _ in 0..20 {
                    std::hint::black_box(doubled(texels, 256, 256, [Wrap::Repeat; 2], true, filter));
                }
                println!("{filter:?} {name}: {:.1} ms", start.elapsed().as_secs_f64() * 50.0);
            }
        }
    }
}
