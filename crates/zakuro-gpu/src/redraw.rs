//! a game's text, its letters traced as outlines from their pixels and drawn
//! again at a finer size. only sheets of thin shapes on nothing, standing
//! apart as letters do, are taken for text, and an outline that strays from
//! its pixels is not used. backgrounds that tile are left alone.

/// which test a texture failed, and what it measured there.
pub(crate) type Refused = (&'static str, f32);

/// a coverage from 0 to 1 for each texel.
struct Island {
    size: [usize; 2],
    texels: usize,
    /// what those cover in all.
    ink: f32,
    /// whether it touches the texture's edge.
    edges: bool,
}

struct Field {
    values: Vec<f32>,
    width: usize,
    height: usize,
}

impl Field {
    /// the value at a texel, the edge going on past it.
    fn at(&self, x: isize, y: isize) -> f32 {
        let (x, y) = (x.clamp(0, self.width as isize - 1), y.clamp(0, self.height as isize - 1));
        self.values[y as usize * self.width + x as usize]
    }

    /// what pick leaves of the values around each texel, those up to reach
    /// away across and down.
    fn around(&self, reach: usize, pick: impl Fn(f32, f32) -> f32) -> Vec<f32> {
        // the texels one array lies over another by, both ways
        let lay = |out: &mut [f32], from: &[f32], by: usize| {
            let Some(over) = out.len().checked_sub(by) else { return };
            out.iter_mut().zip(&from[by..]).for_each(|(out, &value)| *out = pick(*out, value));
            out[by..].iter_mut().zip(&from[..over]).for_each(|(out, &value)| *out = pick(*out, value));
        };
        let mut across = self.values.clone();
        for (out, row) in across.chunks_exact_mut(self.width).zip(self.values.chunks_exact(self.width)) {
            (1..=reach).for_each(|by| lay(out, row, by));
        }
        let mut out = across.clone();
        (1..=reach).for_each(|by| lay(&mut out, &across, by * self.width));
        out
    }

    /// whether it looks like writing: mostly nothing, strokes that are thin
    /// and full in places, and grey only along their edges. smoke, shadows,
    /// gradients, dither and filled shapes are not.
    fn is_text(&self) -> Result<(), Refused> {
        // the quickest first, as most textures are filled
        let share = |count: usize, of: usize| count as f32 / of.max(1) as f32;
        let clear = share(self.values.iter().filter(|&&value| value <= 0.1).count(), self.values.len());
        if clear < 0.2 {
            return Err(("filled", clear));
        }
        let (least, most, core) = (self.around(1, f32::min), self.around(1, f32::max), self.around(2, f32::min));
        let (mut inked, mut solid, mut soft, mut thick, mut checkered) = (0, 0, 0, 0, 0);
        for y in 0..self.height {
            for x in 0..self.width {
                let value = self.at(x as isize, y as isize);
                let right_down = [(1, 0), (0, 1), (1, 1)].map(|(dx, dy)| self.at((x + dx) as isize, (y + dy) as isize) > 0.5);
                checkered += (right_down == [value <= 0.5, value <= 0.5, value > 0.5]) as usize;
                if value <= 0.2 {
                    continue;
                }
                inked += 1;
                solid += (value >= 0.75) as usize;
                let at = y * self.width + x;
                soft += (value < 0.8 && most[at] - least[at] < 0.5) as usize;
                thick += (core[at] > 0.5) as usize;
            }
        }
        for (name, value, refused) in [
            ("few", inked as f32, inked < 24),
            ("faint", share(solid, inked), solid * 10 < inked),
            ("soft", share(soft, inked), soft * 10 > inked),
            ("thick", share(thick, inked), thick * 2 > inked),
            ("dither", share(checkered, inked), checkered * 10 > inked * 3),
        ] {
            if refused {
                return Err((name, value));
            }
        }
        Ok(())
    }

    /// whether all along its edges the tones are dark, as with a border.
    fn rimmed(&self, tones: &[f32]) -> bool {
        let least = self.around(1, f32::min);
        let (mut rim, mut dark) = (0, 0);
        for ((tone, value), least) in tones.iter().zip(&self.values).zip(least) {
            let edge = *value > 0.5 && least < 0.2;
            rim += edge as usize;
            dark += (edge && *tone < 0.4) as usize;
        }
        dark * 10 > rim * 9
    }

    /// what the highest values around come to for half of them.
    fn peaks(&self) -> f32 {
        let most = self.around(1, f32::max);
        let mut peaks: Vec<f32> = self.values.iter().zip(most).filter(|(value, most)| **value > 0.5 && **value >= *most).map(|(value, _)| *value).collect();
        peaks.sort_unstable_by(f32::total_cmp);
        peaks.get(peaks.len() / 2).copied().unwrap_or(1.0)
    }

    /// whether it goes no further than a border does from the letters in it,
    /// as a button or a picture does.
    fn keeps_to(&self, letters: &Field) -> Result<(), Refused> {
        let most = letters.around(BORDER, f32::max);
        let inked = self.values.iter().filter(|value| **value > 0.5).count();
        let far = self.values.iter().zip(most).filter(|(value, most)| **value > 0.5 && *most <= 0.5).count();
        let share = far as f32 / inked.max(1) as f32;
        if share > 0.1 { Err(("plate", share)) } else { Ok(()) }
    }

    /// narrows edges blurred over more than the texel they run through, as an
    /// outline has none, where they are half covered staying put.
    fn sharpen(&mut self) {
        // from clear to covered or back in a row or column, how much of that
        // lies in between
        let (mut edges, mut between) = (0, 0.0);
        let mut follow = |line: &mut dyn Iterator<Item = f32>| {
            // the side it left, and what came since
            let (mut left, mut since) = (None, 0.0);
            for value in line {
                let side = if value < 0.08 { Some(false) } else if value > 0.92 { Some(true) } else { None };
                if side.is_none() {
                    since += value * (1.0 - value);
                    continue;
                }
                if left.is_some() && left != side {
                    edges += 1;
                    between += since;
                }
                (left, since) = (side, 0.0);
            }
        };
        self.values.chunks_exact(self.width).for_each(|row| follow(&mut row.iter().copied()));
        (0..self.width).for_each(|x| follow(&mut self.values[x..].iter().step_by(self.width).copied()));
        let soft = between / edges.max(1) as f32;
        if soft > 1.35 * SHARP_EDGE {
            let by = (soft / SHARP_EDGE).min(2.5);
            self.values.iter_mut().for_each(|value| *value = ((*value - 0.5) * by + 0.5).clamp(0.0, 1.0));
        }
    }

    /// what stands apart from the rest with nothing at all between, each cut
    /// out on its own, and where its corner was.
    fn pieces(&self) -> Vec<(Field, [f32; 2])> {
        // clear texels around each, but where it goes on past the edge
        const CLEAR: usize = 3;
        let mut left: Vec<bool> = self.values.iter().map(|&value| value > 0.0).collect();
        let (mut pieces, mut texels) = (Vec::new(), Vec::new());
        for start in 0..left.len() {
            if !std::mem::take(&mut left[start]) {
                continue;
            }
            texels.clear();
            texels.push(start);
            let (mut low, mut high, mut next) = ([self.width, self.height], [0, 0], 0);
            while let Some(&at) = texels.get(next) {
                next += 1;
                let (x, y) = (at % self.width, at / self.width);
                (low, high) = ([low[0].min(x), low[1].min(y)], [high[0].max(x), high[1].max(y)]);
                for y in y.saturating_sub(1)..(y + 2).min(self.height) {
                    for x in x.saturating_sub(1)..(x + 2).min(self.width) {
                        if std::mem::take(&mut left[y * self.width + x]) {
                            texels.push(y * self.width + x);
                        }
                    }
                }
            }
            let size = [self.width, self.height];
            let before = low.map(|low| if low == 0 { 0 } else { CLEAR });
            let [width, height] = [0, 1].map(|axis| before[axis] + high[axis] + 1 - low[axis] + if high[axis] + 1 == size[axis] { 0 } else { CLEAR });
            let mut piece = Field { values: vec![0.0; width * height], width, height };
            for &at in &texels {
                let (x, y) = (at % self.width + before[0] - low[0], at / self.width + before[1] - low[1]);
                piece.values[y * width + x] = self.values[at];
            }
            pieces.push((piece, [0, 1].map(|axis| low[axis] as f32 - before[axis] as f32)));
        }
        pieces
    }

    /// its separate shapes, texels touching at a side or corner being one.
    fn islands(&self) -> Vec<Island> {
        let (width, height) = (self.width, self.height);
        let mut left: Vec<bool> = self.values.iter().map(|&value| value > 0.35).collect();
        let (mut islands, mut stack) = (Vec::new(), Vec::new());
        for start in 0..left.len() {
            if !std::mem::take(&mut left[start]) {
                continue;
            }
            stack.push(start);
            let (mut low, mut high, mut texels, mut ink) = ([width, height], [0, 0], 0, 0.0);
            while let Some(at) = stack.pop() {
                let (x, y) = (at % width, at / width);
                ink += self.values[at];
                (low, high, texels) = ([low[0].min(x), low[1].min(y)], [high[0].max(x), high[1].max(y)], texels + 1);
                for y in y.saturating_sub(1)..(y + 2).min(height) {
                    for x in x.saturating_sub(1)..(x + 2).min(width) {
                        if std::mem::take(&mut left[y * width + x]) {
                            stack.push(y * width + x);
                        }
                    }
                }
            }
            // a lone texel or two is a speck
            if texels > 2 {
                let edges = low[0] == 0 || low[1] == 0 || high[0] == width - 1 || high[1] == height - 1;
                islands.push(Island { size: [high[0] - low[0] + 1, high[1] - low[1] + 1], texels, ink, edges });
            }
        }
        islands
    }

    /// whether its shapes stand as a sheet's letters do. stripes, grids and
    /// waves run into the edges or across it, dots, checks and bricks are
    /// the same shape over and over or solid blobs, and one picture is one
    /// or two shapes.
    fn has_letters(&self) -> Result<(), Refused> {
        let islands = self.islands();
        let all: usize = islands.iter().map(|island| island.texels).sum();
        let share = |of: &dyn Fn(&Island) -> bool| islands.iter().filter(|island| of(island)).map(|island| island.texels).sum::<usize>() as f32 / all.max(1) as f32;
        if islands.len() < 3 {
            return Err(("islands", islands.len() as f32));
        }
        // letters keep off the sheet's edges, a tight line of them aside
        let edges = share(&|island| island.edges);
        if edges > 0.35 {
            return Err(("edges", edges));
        }
        let long = |length: usize, of: usize| length > 32 && length * 2 > of;
        let lines = share(&|island| long(island.size[0], self.width) || long(island.size[1], self.height));
        if lines > 0.3 {
            return Err(("lines", lines));
        }
        // filled and no longer than wide, which strokes and most letters are not
        let blobs = share(&|island| {
            let [across, down] = island.size;
            island.ink >= (across as f32 - 0.7) * (down as f32 - 0.7) * FULL && across.max(down) < 3 * across.min(down)
        });
        if blobs > 0.7 {
            return Err(("blobs", blobs));
        }
        // the most of one shape, among enough whole ones to tell
        let islands: Vec<Island> = islands.into_iter().filter(|island| !island.edges).collect();
        let alike = |a: &Island, b: &Island| (0..2).all(|i| a.size[i].abs_diff(b.size[i]) <= 1) && a.texels.abs_diff(b.texels) <= a.texels / 10 + 1;
        let step = islands.len().div_ceil(16);
        let same = islands.iter().step_by(step).map(|one| islands.iter().filter(|other| alike(one, other)).count()).max().unwrap_or(0);
        let repeats = same as f32 / islands.len() as f32;
        if islands.len() >= 8 && repeats > 0.7 {
            return Err(("repeats", repeats));
        }
        // dots that grow across are the very same down each column
        let twins = |one: &Island| islands.iter().filter(|other| other.size == one.size && other.texels == one.texels).count();
        let sampled = islands.len().div_ceil(step);
        let columns = islands.iter().step_by(step).filter(|one| twins(one) > 3).count();
        if islands.len() >= 4 && columns * 10 > sampled * 7 {
            return Err(("columns", columns as f32 / sampled as f32));
        }
        // lettering this small comes out garbled. the tallest third of the
        // shapes speaks for the size, whatever share of dots, accents and
        // small letters there is besides
        let mut heights: Vec<usize> = islands.iter().map(|island| island.size[1]).collect();
        heights.sort_unstable_by(|a, b| b.cmp(a));
        heights.truncate(heights.len().div_ceil(3));
        let tall = heights.iter().sum::<usize>() as f32 / heights.len() as f32;
        if tall < SMALL {
            return Err(("small", tall));
        }
        Ok(())
    }

    /// the value between texels, a cubic through them, x and y in texels
    /// with whole numbers at their middles.
    fn between(&self, x: f32, y: f32) -> f32 {
        let weights = |t: f32| {
            let (t2, t3) = (t * t, t * t * t);
                [-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0, -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2]
        };
        let (left, top) = (x.floor(), y.floor());
        let (across, down) = (weights(x - left), weights(y - top));
        let mut sum = 0.0;
        for (j, down) in down.into_iter().enumerate() {
            for (i, across) in across.into_iter().enumerate() {
                sum += self.at(left as isize + i as isize - 1, top as isize + j as isize - 1) * across * down;
            }
        }
        sum
    }

    /// the closed lines around what is covered, in texels from the top left
    /// corner, the covered side always on the same hand.
    fn outlines(&self) -> Vec<Vec<[f32; 2]>> {
        // samples half a texel apart, two past every side, the outermost
        // ones uncovered so that every line closes
        const PAST: usize = 4;
        let (across, down) = (self.width * 2 + 2 * PAST, self.height * 2 + 2 * PAST);
        let place = |i: usize| (i as f32 - PAST as f32 + 0.5) / 2.0 - 0.5;
        let mut values = vec![0.0f32; across * down];
        // nothing within reach is the common case in a sheet of letters
        let within = |i: usize, size: usize| (i as isize / 2 - 4).clamp(0, size as isize - 1) as usize..(i as isize / 2).clamp(0, size as isize - 1) as usize + 1;
        for j in 1..down - 1 {
            let mut any = vec![false; self.width];
            for y in within(j, self.height) {
                any.iter_mut().zip(&self.values[y * self.width..]).for_each(|(any, value)| *any |= *value != 0.0);
            }
            for i in (1..across - 1).filter(|&i| any[within(i, self.width)].contains(&true)) {
                values[j * across + i] = self.between(place(i), place(j));
            }
        }
        // the line runs where it is half covered, but strokes too thin for
        // that stand out from both sides, and gaps lie below both
        let mut samples = vec![-0.5f32; across * down];
        const FAR: usize = 3;
        for j in FAR..down - FAR {
            for i in FAR..across - FAR {
                let at = j * across + i;
                let value = values[at];
                let (mut above, mut below) = (0.0f32, 0.0f32);
                if value > 0.08 && value < 0.95 {
                    for by in [FAR, FAR * across, 2 * across + 2, 2 * across - 2] {
                        let (a, b) = (values[at - by], values[at + by]);
                        above = above.max(value - a.max(b));
                        below = below.max(a.min(b) - value);
                    }
                }
                samples[at] = value - 0.5 + THIN * (above - below);
            }
        }
        // a line crosses the edges between samples that differ, each edge
        // named by its sample and whether it goes down from it
        const NONE: u32 = u32::MAX;
        let mut next = vec![NONE; across * down * 2];
        for j in 0..down - 1 {
            for i in 0..across - 1 {
                let at = j * across + i;
                let corners = [samples[at], samples[at + 1], samples[at + across + 1], samples[at + across]];
                let inside = corners.map(|value| value > 0.0);
                if inside == [inside[0]; 4] {
                    continue;
                }
                // the square's edges clockwise from the top
                let edges = [at * 2, (at + 1) * 2 + 1, (at + across) * 2, at * 2 + 1];
                // a line enters where going clockwise goes into cover
                let enters = |side: usize| !inside[side] && inside[(side + 1) % 4];
                let leaves = |side: usize| inside[side] && !inside[(side + 1) % 4];
                let joined = corners.iter().sum::<f32>() > -0.001;
                for side in (0..4).filter(|&side| enters(side)) {
                    // of two ways out, the one that keeps diagonal cover joined
                    let turns = if joined { [3, 2, 1] } else { [1, 2, 3] };
                    let out = turns.into_iter().map(|turn| (side + turn) % 4).find(|&out| leaves(out));
                    if let Some(out) = out {
                        next[edges[side]] = edges[out] as u32;
                    }
                }
            }
        }
        let point = |edge: usize| {
            let (at, goes_down) = (edge / 2, edge % 2);
            let other = at + if goes_down == 1 { across } else { 1 };
            let t = samples[at] / (samples[at] - samples[other]);
            let (x, y) = (place(at % across) + 0.5, place(at / across) + 0.5);
            if goes_down == 1 { [x, y + t / 2.0] } else { [x + t / 2.0, y] }
        };
        let mut lines = Vec::new();
        for start in 0..next.len() {
            let mut edge = start;
            let mut line = Vec::new();
            while next[edge] != NONE {
                line.push(point(edge));
                edge = std::mem::replace(&mut next[edge], NONE) as usize;
            }
            if line.len() > 2 {
                lines.push(line);
            }
        }
        lines
    }

    /// how much of each texel the closed lines cover, in a sheet times as
    /// large.
    fn covered(&self, lines: &[Vec<[f32; 2]>], times: usize) -> Field {
        let (width, height) = (self.width * times, self.height * times);
        // what each texel adds to the cover of it and all to its right
        let mut adds = vec![0.0f32; (width + 1) * height];
        for line in lines {
            for (i, &from) in line.iter().enumerate() {
                let to = line[(i + 1) % line.len()];
                add_edge(&mut adds, width, from.map(|v| v * times as f32), to.map(|v| v * times as f32));
            }
        }
        let mut values = Vec::with_capacity(width * height);
        for row in adds.chunks_exact(width + 1) {
            let mut sum = 0.0;
            values.extend(row[..width].iter().map(|add| {
                sum += add;
                sum.abs().min(1.0)
            }));
        }
        Field { values, width, height }
    }

    /// drawn times as large, each piece on its own, so that a letter comes
    /// out the same whatever stands beside it, and is traced only once.
    fn drawn(&self, times: usize) -> Field {
        let mut lines = Lines::new();
        for (mut piece, corner) in self.pieces() {
            piece.sharpen();
            let mut hash = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&(times, piece.width), &mut hash);
            piece.values.iter().for_each(|value| std::hash::Hash::hash(&value.to_bits(), &mut hash));
            let key = std::hash::Hasher::finish(&hash);
            let known = TRACED.lock().ok().and_then(|traced| traced.get(&key).cloned());
            let traced = known.unwrap_or_else(|| {
                let traced = std::sync::Arc::new(piece.traced(times));
                if let Ok(mut all) = TRACED.lock() {
                    if all.len() >= MOST_TRACED {
                        all.clear();
                    }
                    all.insert(key, traced.clone());
                }
                traced
            });
            lines.extend(traced.iter().map(|line| line.iter().map(|point| [point[0] + corner[0], point[1] + corner[1]]).collect()));
        }
        self.covered(&lines, times)
    }

    /// the outlines to draw times as large. each is moved to where it covers
    /// what its texels say, then put down as few straight sides with corners
    /// rounded between them, and those moved the same way.
    fn traced(&self, times: usize) -> Lines {
        let mut lines = self.outlines();
        let mut covers = vec![0.0; self.values.len()];
        for line in &lines {
            Patch::around(line, self).add(line, &mut covers, self.width, 1.0);
        }
        // twice each, as what one covers leaves less for those by it
        for _ in 0..2 {
            for line in &mut lines {
                let patch = Patch::without(line, self, &mut covers);
                (0..4).for_each(|_| flow(line, &patch));
                patch.add(line, &mut covers, self.width, 1.0);
            }
        }
        let mut shapes: Vec<Shape> = lines.iter().map(|line| Shape::around(line)).collect();
        for simpler in [true, false] {
            for (line, shape) in lines.iter_mut().zip(&mut shapes) {
                let patch = Patch::without(line, self, &mut covers);
                shape.fit(&patch);
                if simpler {
                    shape.simplify(&patch);
                    shape.level();
                } else {
                    shape.fit(&patch);
                }
                *line = shape.line(1);
                patch.add(line, &mut covers, self.width, 1.0);
            }
        }
        shapes.iter().map(|shape| shape.line(times)).collect()
    }

    /// whether a drawing of this, times as large, still has its pixels'
    /// cover: the same weight, and few texels far off.
    fn kept_by(&self, drawn: &Field, times: usize) -> Result<(), Refused> {
        let (mut inked, mut off, mut before, mut after) = (0, 0, 0.0, 0.0);
        for y in 0..self.height {
            for x in 0..self.width {
                let sum: f32 = (0..times * times).map(|i| drawn.values[(y * times + i / times) * drawn.width + x * times + i % times]).sum();
                let (was, is) = (self.values[y * self.width + x], sum / (times * times) as f32);
                if was > 0.2 || is > 0.2 {
                    inked += 1;
                    off += ((was - is).abs() > 0.4) as usize;
                }
                before += was;
                after += is;
            }
        }
        let (strayed, weight) = (off as f32 / inked.max(1) as f32, (after - before) / f32::max(before, 1.0));
        match (off * 100 > inked * 3, weight.abs() > 0.05) {
            (true, _) => Err(("strays", strayed)),
            (_, true) => Err(("weight", weight)),
            _ => Ok(()),
        }
    }
}

/// closed lines around what is covered.
type Lines = Vec<Vec<[f32; 2]>>;

/// the outlines of the pieces traced before, by what they were traced from,
/// as sheets are written on and written again with the same letters.
static TRACED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<Lines>>>> = std::sync::LazyLock::new(Default::default);

/// how many of them are kept, a kilobyte or so each.
const MOST_TRACED: usize = 4096;

/// lets go of the outlines kept.
pub(crate) fn forget() {
    if let Ok(mut traced) = TRACED.lock() {
        *traced = Default::default();
    }
}

/// how much of the box around it a shape covers that is no letter.
const FULL: f32 = 0.7;

/// how much lies between clear and covered along a row or column where a
/// sharp edge crosses it, at all angles alike.
const SHARP_EDGE: f32 = 0.2;

/// how wide a border around letters is at most, in texels.
const BORDER: usize = 4;

/// how tall in texels the tallest shapes of a sheet are at the least for it
/// to be drawn, which fonts of 13 texels and up reach.
const SMALL: f32 = 8.0;

/// how much more of a thin stroke or gap is kept than its texels show.
const THIN: f32 = 3.75;

/// how far apart the points are that sides are looked for in, in texels.
const STEP: f32 = 0.35;

/// what a straight side costs, and one across or down, against the square of
/// how far the line is off it, along its length, and what it costs to leave a
/// texel's length out at a corner.
const SIDE: f32 = 0.018;
const LEVEL: f32 = 0.0072;
const LEFT: f32 = 0.03;

/// what a corner costs against the square of what texels miss, and how far
/// the line turns there, to the third, up to where it is sharp.
const CORNER: f32 = 0.015;
const BEND: f32 = 0.01;
const SHARP: f32 = 2.0;

/// a turn sharper than letters have but at a stroke's end cut wrong.
const POINTED: f32 = 1.8;

/// how far from a corner its rounding starts unless its texels say more.
const ROUND: f32 = 0.28;

/// how far off across or down a side is that is meant to be so.
const NEARLY: f32 = 0.06;

/// how much corners and roundings hold on to where they are.
const HOLD: f32 = 0.016;
const HOLD_ROUND: f32 = 0.005;

fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn cross(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

fn long(a: [f32; 2]) -> f32 {
    dot(a, a).sqrt()
}

/// how far a line turns that goes one way and then another.
fn turn(a: [f32; 2], b: [f32; 2]) -> f32 {
    cross(a, b).atan2(dot(a, b))
}

/// from one point to another, by how much of the way.
fn mix(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// the texels around one outline, and what is left of each for it to cover
/// by those of the other outlines.
struct Patch {
    corner: [usize; 2],
    width: usize,
    left: Vec<f32>,
}

impl Patch {
    fn around(line: &[[f32; 2]], sheet: &Field) -> Self {
        let size = [sheet.width, sheet.height];
        let (mut low, mut high) = ([f32::MAX; 2], [0.0f32; 2]);
        for point in line {
            low = [0, 1].map(|axis| low[axis].min(point[axis]));
            high = [0, 1].map(|axis| high[axis].max(point[axis]));
        }
        let corner = [0, 1].map(|axis| ((low[axis] - 1.5).max(0.0) as usize).min(size[axis] - 1));
        let [width, height] = [0, 1].map(|axis| (high[axis] + 2.5).min(size[axis] as f32) as usize - corner[axis]);
        Patch { corner, width: width.max(1), left: vec![0.0; width.max(1) * height.max(1)] }
    }

    /// takes one outline out of what all cover, and what that leaves.
    fn without(line: &[[f32; 2]], sheet: &Field, covers: &mut [f32]) -> Self {
        let mut patch = Self::around(line, sheet);
        patch.add(line, covers, sheet.width, -1.0);
        for (y, row) in patch.left.chunks_exact_mut(patch.width).enumerate() {
            let at = (patch.corner[1] + y) * sheet.width + patch.corner[0];
            for (x, left) in row.iter_mut().enumerate() {
                *left = sheet.values[at + x] - covers[at + x];
            }
        }
        patch
    }

    /// what the line covers of each texel.
    fn covered(&self, line: impl DoubleEndedIterator<Item = [f32; 2]> + Clone) -> Vec<f32> {
        let height = self.left.len() / self.width;
        let mut adds = vec![0.0; (self.width + 1) * height];
        let corner = self.corner.map(|v| v as f32);
        let mut from = line.clone().next_back().map_or(corner, |last| sub(last, corner));
        for to in line {
            let to = sub(to, corner);
            add_edge(&mut adds, self.width, from, to);
            from = to;
        }
        for row in adds.chunks_exact_mut(self.width + 1) {
            let mut sum = 0.0;
            for value in row {
                sum += *value;
                *value = sum;
            }
        }
        adds
    }

    /// adds what the line covers, by times, to what all do.
    fn add(&self, line: &[[f32; 2]], covers: &mut [f32], width: usize, times: f32) {
        for (y, row) in self.covered(line.iter().copied()).chunks_exact(self.width + 1).enumerate() {
            let at = (self.corner[1] + y) * width + self.corner[0];
            (0..self.width).for_each(|x| covers[at + x] += row[x] * times);
        }
    }

    /// what is missing in each texel under the line, less than nothing
    /// where it covers too much.
    fn missing(&self, line: impl DoubleEndedIterator<Item = [f32; 2]> + Clone) -> Vec<f32> {
        let covered = self.covered(line);
        let rows = self.left.chunks_exact(self.width).zip(covered.chunks_exact(self.width + 1));
        let mut missing = Vec::with_capacity(self.left.len());
        rows.for_each(|(left, covered)| missing.extend(left.iter().zip(covered).map(|(left, covered)| left - covered)));
        missing
    }

    fn texel(&self, point: [f32; 2]) -> Option<usize> {
        let [x, y] = [0, 1].map(|axis| point[axis] - self.corner[axis] as f32);
        let texel = y as usize * self.width + x as usize;
        (x >= 0.0 && y >= 0.0 && x < self.width as f32 && texel < self.left.len()).then_some(texel)
    }
}

/// moves a line out where its texels miss cover and in where they have too
/// much, and evens it a little.
fn flow(line: &mut [[f32; 2]], patch: &Patch) {
    let points = line.len();
    let missing = patch.missing(line.iter().copied());
    let (first, mut before) = (line[0], line[points - 1]);
    for i in 0..points {
        let (here, after) = (line[i], if i + 1 < points { line[i + 1] } else { first });
        let along = sub(after, before);
        // the clear side is clockwise of the way along
        let out = 0.96 * patch.texel(here).map_or(0.0, |texel| missing[texel]) / long(along).max(0.001);
        let even = mix(here, mix(before, after, 0.5), 0.3);
        line[i] = [even[0] - out * along[1], even[1] + out * along[0]];
        before = here;
    }
}

/// a straight side of an outline, over the points of its line from one to
/// before another.
struct Side {
    points: [usize; 2],
    middle: [f32; 2],
    way: [f32; 2],
    /// which of x and y stays the same along it.
    level: Option<usize>,
}

/// the fewest straight sides that keep to a closed line of points a step
/// apart, those exactly across or down coming cheaper. points where it goes
/// round a corner may be left out.
fn sides(points: &[[f32; 2]], step: f32) -> Vec<Side> {
    // points left out at one corner
    let most = (1.2 / step) as usize;
    let count = points.len();
    let mut sums = vec![[0.0f32; 5]];
    for point in points {
        let [x, y] = sub(*point, points[0]);
        let last = sums[sums.len() - 1];
        sums.push(std::array::from_fn(|i| last[i] + [x, y, x * x, x * y, y * y][i]));
    }
    let spread = |from: usize, to: usize| {
        let [x, y, xx, xy, yy] = std::array::from_fn(|i| sums[to][i] - sums[from][i]);
        let n = (to - from) as f32;
        ([x / n, y / n], [xx - x * x / n, xy - x * y / n, yy - y * y / n])
    };
    // the least cost up to each point, and the start of the side there and
    // the end of the one before
    let mut best = vec![(f32::MAX, 0, 0); count + 1];
    best[0].0 = 0.0;
    for from in 0..count - 1 {
        let (cost, before) = (0..=most.min(from)).map(|left| (best[from - left].0 + left as f32 * step * LEFT, from - left)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
        if cost == f32::MAX {
            continue;
        }
        for to in from + 2..=count {
            let (_, [xx, xy, yy]) = spread(from, to);
            let off = ((xx + yy) / 2.0 - long([(xx - yy) / 2.0, xy])).max(0.0) * step;
            if off > 0.4 {
                break;
            }
            let cost = cost + (off + SIDE).min(xx.min(yy) * step + LEVEL);
            if cost < best[to].0 {
                best[to] = (cost, from, before);
            }
        }
    }
    let mut sides = Vec::new();
    let mut to = count;
    while to > 0 && best[to].0 < f32::MAX {
        let (_, from, before) = best[to];
        let (middle, [xx, xy, yy]) = spread(from, to);
        let off = (xx + yy) / 2.0 - long([(xx - yy) / 2.0, xy]);
        let level = (xx.min(yy) * step + LEVEL <= off * step + SIDE).then_some((yy < xx) as usize);
        let (sin, cos) = (0.5 * (2.0 * xy).atan2(xx - yy)).sin_cos();
        let way = level.map_or([cos, sin], |level| if level == 1 { [1.0, 0.0] } else { [0.0, 1.0] });
        let back = dot(way, sub(points[to - 1], points[from])) < 0.0;
        let middle = [middle[0] + points[0][0], middle[1] + points[0][1]];
        sides.push(Side { points: [from, to], middle, way: if back { way.map(|v| -v) } else { way }, level });
        to = before;
    }
    sides.reverse();
    sides
}

/// a point of the drawn line: which corner it is by, what it takes of the
/// places of the one before, that one and the one after, and which way it
/// goes as that corner is rounded more.
struct Spot {
    at: [f32; 2],
    corner: usize,
    shares: [f32; 3],
    rounds: [f32; 2],
}

/// an outline as straight sides, its corners rounded from hardly to so far
/// that they meet halfway along the sides, as in a bowl.
#[derive(Clone)]
struct Shape {
    /// the x and y of corners, those of a side across or down shared.
    places: Vec<f32>,
    corners: Vec<[usize; 2]>,
    /// how far from each corner its rounding starts, where the line does not
    /// turn so little that it is a curve.
    round: Vec<f32>,
}

impl Shape {
    fn around(line: &[[f32; 2]]) -> Self {
        // points evenly apart, starting where it is straightest
        let count = line.len();
        let lengths: Vec<f32> = (0..count).map(|i| long(sub(line[(i + 1) % count], line[i]))).collect();
        let length: f32 = lengths.iter().sum();
        let points = ((length / STEP) as usize).max(8);
        let step = length / points as f32;
        let (mut even, mut past, mut next) = (Vec::with_capacity(points), 0.0, 0.0);
        for (i, &long) in lengths.iter().enumerate() {
            while next <= past + long && even.len() < points {
                even.push(mix(line[i], line[(i + 1) % count], (next - past) / long.max(1e-6)));
                next += step;
            }
            past += long;
        }
        let points = even.len();
        let far = (points / 8).clamp(1, 8);
        let turns: Vec<f32> = (0..points)
            .map(|i| turn(sub(even[i], even[(i + points - far) % points]), sub(even[(i + far) % points], even[i])).abs())
            .collect();
        let start = (0..points).min_by(|&a, &b| turns[a].total_cmp(&turns[b])).unwrap_or(0);
        even.rotate_left(start);

        let mut shape = Shape { places: Vec::new(), corners: Vec::new(), round: Vec::new() };
        let mut sides = sides(&even, step);
        // the side it starts on is the last one too
        if let [first, .., last] = &mut sides[..] {
            if turn(last.way, first.way).abs() < 0.1 {
                let share = (last.points[1] - last.points[0]) as f32 / (last.points[1] - last.points[0] + first.points[1]) as f32;
                last.middle = mix(first.middle, last.middle, share);
                last.points[1] = first.points[1];
                last.level = last.level.or(first.level);
                if last.level == first.level {
                    last.way = first.way;
                }
                sides.remove(0);
            }
        }
        let mut ends = vec![[0; 2]; sides.len()];
        for (i, side) in sides.iter().enumerate() {
            let next = (i + 1) % sides.len();
            let other = &sides[next];
            let onto = |side: &Side, point: [f32; 2]| {
                let t = dot(sub(point, side.middle), side.way);
                [0, 1].map(|axis| side.middle[axis] + side.way[axis] * t)
            };
            let (end, begin) = (onto(side, even[side.points[1] - 1]), onto(other, even[other.points[0]]));
            let middle = mix(end, begin, 0.5);
            ends[i][1] = shape.corners.len();
            let pointed = turn(side.way, other.way).abs() > POINTED;
            if let Some(meet) = meet(side.middle, side.way, other.middle, other.way).filter(|&meet| !pointed && long(sub(meet, middle)) < 0.8) {
                shape.add(meet);
            } else if !pointed && side.level.is_none() && other.level.is_none() && long(sub(end, begin)) < 0.8 {
                shape.add(middle);
            } else {
                shape.add(end);
                shape.add(begin);
            }
            ends[next][0] = shape.corners.len() - 1;
        }
        if shape.corners.len() < 3 {
            // too small for sides
            shape = Shape { places: Vec::new(), corners: Vec::new(), round: Vec::new() };
            even.iter().step_by(2).for_each(|&point| shape.add(point));
            return shape;
        }
        for (side, [from, to]) in sides.iter().zip(ends) {
            if let Some(level) = side.level {
                shape.corners[to][level] = shape.corners[from][level];
            }
        }
        shape
    }

    fn add(&mut self, corner: [f32; 2]) {
        self.corners.push([self.places.len(), self.places.len() + 1]);
        self.places.extend(corner);
        self.round.push(ROUND);
    }

    /// a corner's place, counted on past the last.
    fn corner(&self, i: usize) -> [f32; 2] {
        self.corners[i % self.corners.len()].map(|place| self.places[place])
    }

    /// a corner, and the ones before and after it.
    fn near(&self, i: usize) -> [[f32; 2]; 3] {
        [self.corners.len() - 1, 0, 1].map(|by| self.corner(i + by))
    }

    /// the line, in pieces fine enough to draw it times as large.
    fn spots(&self, times: usize) -> Vec<Spot> {
        let mut spots = Vec::with_capacity(self.corners.len() * 5);
        for corner in 0..self.corners.len() {
            let [before, at, next] = self.near(corner);
            let (a, b) = (sub(before, at), sub(next, at));
            let (long_a, long_b) = (long(a).max(1e-3), long(b).max(1e-3));
            let turn = turn(sub(at, before), b).abs();
            // a curve takes up to half of each side, and a corner as much of
            // both as it is round
            let most = [(long_a / 2.0).min(0.64 * long_b), (long_b / 2.0).min(0.64 * long_a)];
            let curve = ((1.2 - turn) / 0.4).clamp(0.0, 1.0);
            let round = self.round[corner];
            let [from, to] = most.map(|most| round.min(most) + (most - round.min(most)) * curve);
            let rounds = most.map(|most| if round < most { 1.0 - curve } else { 0.0 });
            let pieces = if times == 1 { 2 + (from + to > 0.8) as usize } else { ((turn * 3.0 * (times as f32).sqrt()) as usize).clamp(2, 24) };
            for i in 0..=pieces {
                let t = i as f32 / pieces as f32;
                let (s, e) = ((1.0 - t) * (1.0 - t), t * t);
                let shares = [s * from / long_a, 1.0 - s * from / long_a - e * to / long_b, e * to / long_b];
                spots.push(Spot {
                    at: [0, 1].map(|axis| at[axis] + a[axis] * shares[0] + b[axis] * shares[2]),
                    corner,
                    shares,
                    rounds: [0, 1].map(|axis| a[axis] / long_a * s * rounds[0] + b[axis] / long_b * e * rounds[1]),
                });
            }
        }
        spots
    }

    fn line(&self, times: usize) -> Vec<[f32; 2]> {
        self.spots(times).iter().map(|spot| spot.at).collect()
    }

    /// moves the corners, and rounds them more or less, to cover what is
    /// missing, by least squares.
    fn fit(&mut self, patch: &Patch) {
        let spots = self.spots(1);
        let missing = patch.missing(spots.iter().map(|spot| spot.at));
        let corners = self.corners.len();
        let places = self.places.len();
        // a column of the matrix for each place, then each rounding
        let count = places + corners;
        // how each texel's cover goes with each of them
        let mut rows: Vec<f32> = Vec::with_capacity(count * 64);
        let mut texels: Vec<usize> = Vec::new();
        let mut row_of = vec![usize::MAX; missing.len()];
        for (i, from) in spots.iter().enumerate() {
            let to = &spots[(i + 1) % spots.len()];
            let along = sub(to.at, from.at);
            let pieces = (long(along) * 2.0) as usize + 1;
            let out = [-along[1] / pieces as f32, along[0] / pieces as f32];
            // what each place takes of a move out, at either end
            let parts = [from, to].map(|spot| {
                let mut parts = [(places + spot.corner, dot(spot.rounds, out)); 7];
                for k in 0..3 {
                    let corner = self.corners[(spot.corner + corners + k - 1) % corners];
                    (0..2).for_each(|axis| parts[k * 2 + axis] = (corner[axis], spot.shares[k] * out[axis]));
                }
                parts
            });
            for piece in 0..pieces {
                let t = (piece as f32 + 0.5) / pieces as f32;
                let Some(texel) = patch.texel(mix(from.at, to.at, t)) else { continue };
                if row_of[texel] == usize::MAX {
                    row_of[texel] = texels.len();
                    texels.push(texel);
                    rows.resize(rows.len() + count, 0.0);
                }
                let row = &mut rows[row_of[texel] * count..][..count];
                for (parts, share) in [(&parts[0], 1.0 - t), (&parts[1], t)] {
                    for &(column, part) in parts {
                        row[column] += share * part;
                    }
                }
            }
        }
        let mut matrix = vec![0.0f32; count * count];
        let mut toward = vec![0.0f32; count];
        let mut used = Vec::with_capacity(count);
        for (row, &texel) in rows.chunks_exact(count).zip(&texels) {
            used.clear();
            used.extend((0..count).filter(|&i| row[i] != 0.0));
            for (i, &a) in used.iter().enumerate() {
                toward[a] += row[a] * missing[texel];
                // the half below the middle is all that is read
                used[..=i].iter().for_each(|&b| matrix[a * count + b] += row[a] * row[b]);
            }
        }
        (0..places).for_each(|i| matrix[i * count + i] += HOLD);
        for (i, round) in self.round.iter().enumerate() {
            let i = places + i;
            matrix[i * count + i] += HOLD_ROUND;
            toward[i] += HOLD_ROUND * (ROUND - round);
        }
        // curves bend as evenly as that allows
        for i in 0..corners {
            let [before, here, next] = self.near(i);
            let (a, b) = (sub(here, before), sub(next, here));
            let (long_a, long_b) = (long(a).max(0.1), long(b).max(0.1));
            let turn = turn(a, b);
            let weight = BEND * 1.5 * turn.abs();
            if turn * turn * weight > BEND * SHARP {
                continue;
            }
            // how the turn goes with the place of each of the three
            let from = [-a[1] / (long_a * long_a), a[0] / (long_a * long_a)];
            let to = [-b[1] / (long_b * long_b), b[0] / (long_b * long_b)];
            let mut row = [(usize::MAX, 0.0f32); 6];
            let ways = [from, [-from[0] - to[0], -from[1] - to[1]], to];
            for (k, way) in ways.into_iter().enumerate() {
                let corner = self.corners[(i + corners + k - 1) % corners];
                for axis in 0..2 {
                    let index = corner[axis];
                    // two may share a place
                    let entry = (0..6).find(|&e| row[e].0 == index).unwrap_or(k * 2 + axis);
                    row[entry] = (index, row[entry].1 + way[axis]);
                }
            }
            for &(a, value) in row.iter().filter(|entry| entry.0 != usize::MAX) {
                toward[a] -= value * turn * weight;
                for &(b, other) in row.iter().filter(|entry| entry.0 != usize::MAX) {
                    matrix[a * count + b] += value * other * weight;
                }
            }
        }
        solve(&mut matrix, &mut toward);
        self.places.iter_mut().zip(&toward).for_each(|(place, by)| *place += by.clamp(-0.4, 0.4));
        self.round.iter_mut().zip(&toward[places..]).for_each(|(round, by)| *round = (*round + by).clamp(0.1, 4.0));
    }


    /// how badly it covers its texels, and how far it is from simple: each
    /// corner costs, and more the further the line turns there.
    fn cost(&self, patch: &Patch) -> f32 {
        let off: f32 = patch.missing(self.spots(1).iter().map(|spot| spot.at)).iter().map(|v| v * v).sum();
        let bends = (0..self.corners.len()).map(|i| {
            let [before, here, next] = self.near(i);
            let turn = turn(sub(here, before), sub(next, here)).abs();
            turn.powi(3).min(SHARP) + 4.0 * (turn - POINTED).max(0.0)
        });
        off + CORNER * self.corners.len() as f32 + BEND * bends.sum::<f32>()
    }

    /// does with fewer corners where that covers the texels about as well.
    fn simplify(&mut self, patch: &Patch) {
        let mut cost = self.cost(patch);
        // corners looked at since something near them changed
        let mut done = vec![false; self.corners.len()];
        while let Some(i) = done.iter().position(|done| !done) {
            done[i] = true;
            let count = self.corners.len();
            if count < 5 {
                break;
            }
            let [before, here, next] = self.near(i);
            let after = self.corner(i + 2);
            let mut tries = Vec::new();
            // without this corner, where it stands out little
            if cross(sub(here, before), sub(next, here)).abs() < 1.0 {
                tries.push(self.without(i));
            }
            // or cut flat, where it is the tip of a stroke's end
            let axis = ((next[0] - before[0]).abs() > (next[1] - before[1]).abs()) as usize;
            let (tall, wide) = (here[axis] - (before[axis] + next[axis]) / 2.0, long(sub(next, before)));
            if tall.abs() > 0.3 && (before[axis] - next[axis]).abs() < tall.abs() && wide < 4.0 && tall.abs() < 2.0 {
                let mut other = self.without(i);
                let (from, to) = (self.corners[(i + 1) % count][axis], self.corners[(i + count - 1) % count][axis]);
                other.share(from, to, axis);
                other.places[to] = here[axis] - tall / 2.0;
                tries.push(other);
            }
            // or without the short side after it, those around it going on
            // until they meet
            if long(sub(next, here)) < 1.2 {
                let near = |meet: &[f32; 2]| long(sub(*meet, mix(here, next, 0.5))) < 1.5;
                if let Some(meet) = meet(before, sub(here, before), after, sub(after, next)).filter(near) {
                    let mut other = self.without((i + 1) % count);
                    // what the one taken away shared with the one after, this
                    // one does now
                    let (gone, past) = (self.corners[(i + 1) % count], self.corners[(i + 2) % count]);
                    let own = self.corners[i];
                    for axis in 0..2 {
                        if gone[axis] == past[axis] && own[axis] != gone[axis] {
                            other.share(own[axis], gone[axis], axis);
                        }
                        let place = if gone[axis] == past[axis] { gone[axis] } else { own[axis] };
                        other.places[place] = meet[axis];
                    }
                    tries.push(other);
                }
            }
            for other in tries {
                let its = other.cost(patch);
                if its < cost {
                    (*self, cost) = (other, its);
                    let count = self.corners.len();
                    done.truncate(count);
                    (0..5).for_each(|by| done[(i + count - 2 + by) % count] = false);
                }
            }
        }
    }

    /// makes sides that are nearly across or down exactly so.
    fn level(&mut self) {
        for i in 0..self.corners.len() {
            let [_, here, next] = self.near(i);
            let side = sub(next, here).map(f32::abs);
            let axis = (side[1] < side[0]) as usize;
            if side[axis] < NEARLY * side[1 - axis] {
                let [from, to] = [i, (i + 1) % self.corners.len()].map(|corner| self.corners[corner][axis]);
                self.share(from, to, axis);
                self.places[to] = (here[axis] + next[axis]) / 2.0;
            }
        }
    }

    /// has corners at one x or y go by another.
    fn share(&mut self, from: usize, to: usize, axis: usize) {
        self.corners.iter_mut().filter(|corner| corner[axis] == from).for_each(|corner| corner[axis] = to);
    }

    fn without(&self, corner: usize) -> Self {
        let mut other = self.clone();
        other.corners.remove(corner);
        other.round.remove(corner);
        other
    }
}

/// where two lines through a point each meet, if they do not run alike.
fn meet(a: [f32; 2], way_a: [f32; 2], b: [f32; 2], way_b: [f32; 2]) -> Option<[f32; 2]> {
    let turn = cross(way_a, way_b);
    let t = cross(sub(b, a), way_b) / turn;
    (turn.abs() > 0.15 * long(way_a) * long(way_b)).then(|| [a[0] + way_a[0] * t, a[1] + way_a[1] * t])
}

/// the sum of two rows' products, eight at a time.
fn product(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; 8];
    let (a, b) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f32 = a.remainder().iter().zip(b.remainder()).map(|(a, b)| a * b).sum();
    for (a, b) in a.zip(b) {
        (0..8).for_each(|i| sums[i] += a[i] * b[i]);
    }
    sums.iter().sum::<f32>() + rest
}

/// what to change by for a matrix of least squares, its lower half, in place
/// of what it is to come to.
fn solve(matrix: &mut [f32], toward: &mut [f32]) {
    let count = toward.len();
    for i in 0..count {
        let (above, row) = matrix.split_at_mut(i * count);
        for j in 0..i {
            let other = &above[j * count..][..=j];
            row[j] = (row[j] - product(&row[..j], &other[..j])) / other[j];
        }
        row[i] = (row[i] - product(&row[..i], &row[..i])).max(1e-6).sqrt();
        toward[i] = (toward[i] - product(&row[..i], &toward[..i])) / row[i];
    }
    for i in (0..count).rev() {
        let row = &matrix[i * count..][..=i];
        let by = toward[i] / row[i];
        toward[i] = by;
        toward[..i].iter_mut().zip(row).for_each(|(toward, value)| *toward -= value * by);
    }
}

/// adds what one straight piece of an outline covers to the right of it.
fn add_edge(adds: &mut [f32], width: usize, from: [f32; 2], to: [f32; 2]) {
    if from[1] == to[1] {
        return;
    }
    let (down, [top, bottom]) = if from[1] < to[1] { (1.0, [from, to]) } else { (-1.0, [to, from]) };
    let slope = (bottom[0] - top[0]) / (bottom[1] - top[1]);
    let most = width as f32 - 0.001;
    let across = |y: f32| (top[0] + (y - top[1]) * slope).max(0.0).min(most);
    let mut y = top[1].max(0.0);
    let mut x = across(y);
    // cut where it goes from one row into the next, and one column
    for row in adds.chunks_exact_mut(width + 1).skip(y as usize) {
        let next = bottom[1].min((y as u32 + 1) as f32);
        if next <= y {
            break;
        }
        let (high, end) = (down * (next - y), across(next));
        let (mut left, right) = if x < end { (x, end) } else { (end, x) };
        let mut column = left as u32;
        while right > (column + 1) as f32 {
            let past = (column + 1) as f32;
            add(row, column, high * (past - left) / (right - x.min(end)), (left + past) / 2.0);
            (left, column) = (past, column + 1);
        }
        let share = if left > x.min(end) { high * (right - left) / (right - x.min(end)) } else { high };
        add(row, column, share, (left + right) / 2.0);
        (x, y) = (end, next);
    }
    fn add(row: &mut [f32], column: u32, share: f32, middle: f32) {
        let clear = middle - column as f32;
        row[column as usize] += share * (1.0 - clear);
        row[column as usize + 1] += share * clear;
    }
}

/// the one or two colors the letters are in, as the first and what leads
/// from it to the second, the lighter. every color that shows lies on the
/// line between them, or the texture has more colors than letters do.
fn inks(texels: &[[u8; 4]]) -> Result<([f32; 3], [f32; 3]), Refused> {
    let shown = || texels.iter().filter(|texel| texel[3] >= 128).map(|texel| [0, 1, 2].map(|c| texel[c] as f32 / 255.0));
    let apart = |a: [f32; 3], b: [f32; 3]| (0..3).map(|c| (a[c] - b[c]) * (a[c] - b[c])).sum::<f32>().sqrt();
    let count = shown().count().max(1) as f32;
    let mean = shown().fold([0.0; 3], |sum, color| [0, 1, 2].map(|c| sum[c] + color[c] / count));
    let furthest = |from: [f32; 3]| shown().fold((from, 0.0), |far, color| if apart(color, from) > far.1 { (color, apart(color, from)) } else { far });
    let (mut first, spread) = furthest(mean);
    if spread < 0.06 {
        return Ok((mean, [0.0; 3]));
    }
    let (mut second, _) = furthest(first);
    let light = |color: [f32; 3]| color[0] * 0.299 + color[1] * 0.587 + color[2] * 0.114;
    if light(second) < light(first) {
        std::mem::swap(&mut first, &mut second);
    }
    let lead = [0, 1, 2].map(|c| second[c] - first[c]);
    let off = shown().filter(|&color| {
        let along = along(color, first, lead);
        apart(color, [0, 1, 2].map(|c| first[c] + lead[c] * along)) > 0.15
    });
    let off = off.count() as f32 / count;
    if off > 0.05 {
        return Err(("colors", off));
    }
    Ok((first, lead))
}

/// how far from the first color towards the second a color lies, 0 to 1.
fn along(color: [f32; 3], first: [f32; 3], lead: [f32; 3]) -> f32 {
    let square = lead.iter().map(|v| v * v).sum::<f32>();
    ((0..3).map(|c| (color[c] - first[c]) * lead[c]).sum::<f32>() / square.max(1e-6)).clamp(0.0, 1.0)
}

/// a texture of writing drawn times as large from its letters' outlines, or
/// why not: it is no text, or the outlines would not do it justice.
///
/// its cover is its alpha, or for one without, how far its light is from
/// the background's. letters keep their colors, and those in two, as with a
/// border, have the lighter color's outline drawn too. known is whether it was
/// text before more was written on it, which may be too little yet to tell.
pub(crate) fn redraw(texels: &[[u8; 4]], width: usize, height: usize, times: usize, known: bool) -> Result<Vec<[u8; 4]>, Refused> {
    let field = |values: Vec<f32>| Field { values, width, height };
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let grey = |texel: &[u8; 4]| texel[0].abs_diff(texel[1]) <= 8 && texel[1].abs_diff(texel[2]) <= 8;
    if texels.iter().all(|texel| texel[3] == 255) {
        if !texels.iter().all(grey) {
            return Err(("opaque colors", 0.0));
        }
        let light = |texel: &[u8; 4]| texel[0] as f32 / 255.0;
        let dark_back = texels.iter().filter(|texel| light(texel) > 0.5).count() * 2 < texels.len();
        let cover = field(texels.iter().map(|texel| if dark_back { light(texel) } else { 1.0 - light(texel) }).collect());
        cover.is_text()?;
        if !known {
            cover.has_letters()?;
        }
        let shape = cover.drawn(times);
        cover.kept_by(&shape, times)?;
        return Ok(shape.values.iter().map(|&v| byte(if dark_back { v } else { 1.0 - v })).map(|v| [v, v, v, 255]).collect());
    }

    let cover = field(texels.iter().map(|texel| texel[3] as f32 / 255.0).collect());
    // a border makes strokes thick, or has a soft edge, and is no reason to
    // refuse the letters in it
    let bordered = match cover.is_text() {
        Err(refused) if !matches!(refused.0, "thick" | "soft") => return Err(refused),
        whole => whole.err(),
    };
    let (first, lead) = inks(texels).map_err(|refused| bordered.unwrap_or(refused))?;
    let one = lead == [0.0; 3];
    // how far towards the second color each texel is
    let tones: Vec<f32> = texels.iter().map(|texel| along([0, 1, 2].map(|c| texel[c] as f32 / 255.0), first, lead)).collect();
    let shown = || tones.iter().zip(texels).filter(|(_, texel)| texel[3] >= 128).map(|(&tone, _)| tone);
    // a border is dark all around, however little of the letters is of one
    // tone when they are thin
    let two_tones = !one && (shown().filter(|&tone| !(0.25..=0.75).contains(&tone)).count() * 4 >= shown().count() * 3 || cover.rimmed(&tones));
    // the tone letters have in their middles counts as all of it
    let light = if two_tones { field(tones.clone()).peaks() } else { 1.0 };
    let inner = two_tones.then(|| field(tones.iter().zip(&cover.values).map(|(tone, cover)| (tone / light).min(1.0) * cover).collect()));
    if let Some(refused) = bordered {
        let inner = inner.as_ref().ok_or(refused)?;
        inner.is_text()?;
        cover.keeps_to(inner)?;
    }
    // with a border, the letters are what is inside it
    if !known {
        inner.as_ref().unwrap_or(&cover).has_letters()?;
    }
    // a second color that is nowhere solid is a shadow, which stays soft
    // under the letters drawn over it
    // what the letters' own tone is around each texel, from those all in them
    let shades = inner.as_ref().filter(|_| light < 0.97).map(|inner| {
        let shade = |i: usize| {
            let (x, y) = ((i % width) as isize, (i / width) as isize);
            let (mut sum, mut weight) = (light * 0.01, 0.01);
            for (x, y) in (0..25).map(|i| (x + i % 5 - 2, y + i / 5 - 2)).filter(|&(x, y)| x >= 0 && y >= 0 && x < width as isize && y < height as isize) {
                let at = y as usize * width + x as usize;
                if inner.values[at] > 0.9 {
                    (sum, weight) = (sum + tones[at], weight + 1.0);
                }
            }
            sum / weight
        };
        field((0..texels.len()).map(shade).collect())
    });
    let place = |i: usize| (i as f32 + 0.5) / times as f32 - 0.5;
    let shade = |i: usize| shades.as_ref().map_or(1.0, |shades| shades.between(place(i % (width * times)), place(i / (width * times))).clamp(0.0, 1.0));
    let dark = || tones.iter().zip(&cover.values).filter(|(tone, cover)| **tone < 0.25 && **cover > 0.2);
    if let Some(inner) = inner.as_ref().filter(|_| dark().filter(|(_, cover)| **cover >= 0.75).count() * 5 < dark().count()) {
        let letters = inner.drawn(times);
        inner.kept_by(&letters, times)?;
        let shadow = field(tones.iter().zip(&cover.values).map(|(tone, cover)| (1.0 - tone / light).max(0.0) * cover).collect());
        let out = letters.values.iter().enumerate().map(|(i, &over)| {
            let under = (1.0 - over) * shadow.between(place(i % letters.width), place(i / letters.width)).clamp(0.0, 1.0);
            let alpha = over + under;
            let [r, g, b] = [0, 1, 2].map(|c| byte(first[c] + lead[c] * shade(i) * (over / alpha.max(1.0 / 255.0))));
            [r, g, b, byte(alpha)]
        });
        return Ok(out.collect());
    }
    let shape = cover.drawn(times);
    cover.kept_by(&shape, times)?;
    let inner = match inner {
        Some(inner) => {
            let drawn = inner.drawn(times);
            inner.kept_by(&drawn, times)?;
            Some(drawn)
        }
        None => None,
    };
    if one {
        let [r, g, b] = first.map(byte);
        return Ok(shape.values.iter().map(|&alpha| [r, g, b, byte(alpha)]).collect());
    }
    // otherwise the colors go on as they were, from the texels that show
    let tone = field(tones.iter().zip(&cover.values).map(|(tone, cover)| tone * cover).collect());
    let mean = shown().sum::<f32>() / shown().count().max(1) as f32;
    let out = (0..shape.values.len()).map(|i| {
        let alpha = shape.values[i];
        let t = match &inner {
            Some(inner) if inner.values[i] > 0.0 => (inner.values[i] / alpha.max(1.0 / 255.0)).min(1.0) * shade(i),
            Some(_) => 0.0,
            None => {
                let (x, y) = (place(i % shape.width), place(i / shape.width));
                let weight = cover.between(x, y);
                if weight > 0.1 { (tone.between(x, y) / weight).clamp(0.0, 1.0) } else { mean }
            }
        };
        let [r, g, b] = [0, 1, 2].map(|c| byte(first[c] + lead[c] * t));
        [r, g, b, byte(alpha)]
    });
    Ok(out.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a sheet of 32 by 32 covered by what the distance from each shape is
    /// below half its width.
    fn sheet(distance: impl Fn(f32, f32) -> f32) -> Vec<[u8; 4]> {
        (0..32 * 32)
            .map(|i| {
                let cover: f32 = (0..16).map(|s| {
                    let (x, y) = ((i % 32) as f32 + (s % 4) as f32 / 4.0 + 0.125, (i / 32) as f32 + (s / 4) as f32 / 4.0 + 0.125);
                    (distance(x, y) <= 0.0) as u32 as f32
                }).sum();
                [0, 0, 0, (cover / 16.0 * 255.0) as u8]
            })
            .collect()
    }

    fn weight(texels: &[[u8; 4]]) -> f32 {
        texels.iter().map(|texel| texel[3] as f32 / 255.0).sum()
    }

    /// a ring and a slanted stroke two texels wide.
    fn letters(x: f32, y: f32) -> f32 {
        let ring = ((x - 9.0).hypot(y - 9.0) - 5.0).abs() - 1.0;
        let along = ((x - 18.0) * 6.0 + (y - 18.0) * 10.0) / 136.0;
        let along = along.clamp(0.0, 1.0);
        ring.min((x - 18.0 - 6.0 * along).hypot(y - 18.0 - 10.0 * along) - 1.0)
    }

    /// the ring and the stroke, and a corner.
    fn letters3(x: f32, y: f32) -> f32 {
        let corner = ((x - 24.0).abs() - 1.0).max((y - 8.0).abs() - 5.0).min(((y - 12.0).abs() - 1.0).max((x - 26.0).abs() - 3.0));
        letters(x, y).min(corner)
    }

    #[test]
    fn strokes_keep_their_weight_and_holes_stay_open() {
        let texels = sheet(letters3);
        let out = redraw(&texels, 32, 32, 8, false).expect("text");
        let ratio = weight(&out) / 64.0 / weight(&texels);
        assert!((0.95..1.05).contains(&ratio), "{ratio}");
        let at = |x: usize, y: usize| out[y * 8 * 256 + x * 8][3];
        assert_eq!((at(9, 9), at(9, 4), at(0, 0)), (0, 255, 0));
        // crisp: hardly any texel is neither in nor out
        assert!(out.iter().filter(|texel| (16..240).contains(&texel[3])).count() * 8 < out.iter().filter(|texel| texel[3] >= 240).count());
    }

    /// two bars with one clear column between, as letters in cells a texel
    /// apart: nothing of one reaches the other's side.
    #[test]
    fn nothing_bleeds_between_cells() {
        let bar = |from: f32, to: f32| move |x: f32, y: f32| (from - x).max(x - to).max(6.0 - y).max(y - 26.0);
        let (left, right) = (bar(13.0, 15.0), bar(16.0, 18.0));
        let far = |x: f32, y: f32| bar(26.0, 28.0)(x, y).max(14.0 - y);
        let low = |x: f32, y: f32| (4.0 - x).max(x - 6.0).max(9.0 - y).max(y - 22.0);
        let beside = |x: f32, y: f32| far(x, y).min(low(x, y));
        let out = redraw(&sheet(|x, y| left(x, y).min(right(x, y)).min(beside(x, y))), 32, 32, 8, false).expect("text");
        let middle = 15 * 8 + 4;
        assert!((0..256).all(|y| out[y * 256 + middle][3] == 0));
        // the left one alone comes out as it did beside the other
        let alone = redraw(&sheet(|x, y| left(x, y).min(beside(x, y))), 32, 32, 8, false).expect("text");
        // in every row as much of it as alone, to a fifth of a texel
        let inked = |texels: &[[u8; 4]], y: usize| texels[y * 256..][..middle].iter().map(|texel| texel[3] as f32 / 255.0).sum::<f32>() / 8.0;
        for y in 0..256 {
            assert!((inked(&out, y) - inked(&alone, y)).abs() < 0.2, "row {y}: {} against {}", inked(&out, y), inked(&alone, y));
        }
    }

    /// stems between texels come out straight, square and as wide as each
    /// other, and a bowl round, inside and out.
    #[test]
    fn stems_are_straight_and_bowls_round() {
        let stem = |from: f32, top: f32| move |x: f32, y: f32| (from - x).max(x - from - 2.3).max(top - y).max(y - 28.0);
        let bowl = |x: f32, y: f32| ((x - 9.6).hypot(y - 10.3) - 5.0).abs() - 1.1;
        let out = redraw(&sheet(|x, y| stem(19.4, 3.0)(x, y).min(stem(26.7, 3.0)(x, y)).min(stem(4.5, 21.0)(x, y)).min(bowl(x, y))), 32, 32, 8, false).expect("text");
        let cover = |x: usize, y: usize| out[y * 256 + x][3] as f32 / 255.0;
        for y in 29..220 {
            for (from, to, left) in [(144, 200, 19.4), (200, 256, 26.7)] {
                let wide = (from..to).map(|x| cover(x, y)).sum::<f32>() / 8.0;
                assert!((wide - 2.3).abs() < 0.13, "row {y}: {wide} wide");
                let edge = (from..to).find(|&x| cover(x, y) > 0.5).unwrap_or(0) as f32 / 8.0;
                assert!((edge - left).abs() < 0.2, "row {y}: from {edge}");
            }
        }
        // the corners filled to half a texel, and nothing past them
        for (x, y) in [(19.9, 3.5), (21.2, 3.5), (27.2, 27.5), (28.5, 27.5)] {
            assert!(cover((x * 8.0) as usize, (y * 8.0) as usize) > 0.9, "corner at {x} {y}");
        }
        assert!((0..256).all(|x| cover(x, 2 * 8 + 4) == 0.0 && cover(x, 28 * 8 + 4) == 0.0));
        for degrees in (0..360).step_by(5) {
            let (sin, cos) = (degrees as f32).to_radians().sin_cos();
            let at = |far: f32| cover(((9.6 + far * cos) * 8.0) as usize, ((10.3 + far * sin) * 8.0) as usize);
            assert!(at(3.55) < 0.5 && at(4.3) > 0.5 && at(5.7) > 0.5 && at(6.45) < 0.5, "at {degrees} degrees");
        }
    }

    /// stripes, checks, dots, grids, halftone, waves and bricks, at sizes,
    /// angles and widths, in cover and in the light of an opaque one.
    #[test]
    fn backgrounds_that_tile_are_left_alone() {
        let wrap = |v: f32, period: f32| (v.rem_euclid(period) - period / 2.0).abs();
        let mut taken = Vec::new();
        for size in [16, 32, 64, 128, 256] {
            for period in [4.0f32, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0] {
                for wide in [0.1f32, 0.2, 0.3, 0.45] {
                    let half = period * wide / 2.0;
                    let mut patterns: Vec<(String, Box<dyn Fn(f32, f32) -> f32>)> = vec![
                        ("checks".into(), Box::new(move |x, y| (((x / period) as usize + (y / period) as usize) % 2) as f32 - 0.5)),
                        ("dots".into(), Box::new(move |x, y| wrap(x, period).hypot(wrap(y, period)) - period * wide)),
                        ("rings".into(), Box::new(move |x, y| (wrap(x, period).hypot(wrap(y, period)) - period * 0.3).abs() - half.min(1.2))),
                        ("halftone".into(), Box::new(move |x, y| wrap(x, period).hypot(wrap(y, period)) - period * wide * (0.3 + x / size as f32))),
                        ("grid".into(), Box::new(move |x, y| wrap(x, period).min(wrap(y, period)) - half)),
                        ("waves".into(), Box::new(move |x, y| wrap(y + 3.0 * (x / 5.0).sin(), period) - half)),
                        ("brick".into(), Box::new(move |x, y| {
                            let shift = ((y / period) as usize % 2) as f32 * period;
                            (period / 2.0 - wrap(y, period)).min(period - wrap(x + shift, period * 2.0)) - half
                        })),
                    ];
                    for degrees in [0.0f32, 15.0, 30.0, 45.0, 60.0, 90.0, 135.0] {
                        let (sin, cos) = degrees.to_radians().sin_cos();
                        patterns.push((format!("stripes {degrees}"), Box::new(move |x, y| wrap(x * sin + y * cos, period) - half)));
                    }
                    for (name, distance) in &patterns {
                        let cover: Vec<u8> = (0..size * size)
                            .map(|i| {
                                let inside = (0..16).filter(|s| distance((i % size) as f32 + (s % 4) as f32 / 4.0 + 0.125, (i / size) as f32 + (s / 4) as f32 / 4.0 + 0.125) <= 0.0).count();
                                (inside * 255 / 16) as u8
                            })
                            .collect();
                        let alpha: Vec<[u8; 4]> = cover.iter().map(|&a| [255, 255, 255, a]).collect();
                        let opaque: Vec<[u8; 4]> = cover.iter().map(|&a| [a, a, a, 255]).collect();
                        for (kind, texels) in [("alpha", alpha), ("opaque", opaque)] {
                            if redraw(&texels, size, size, 2, false).is_ok() {
                                taken.push(format!("{kind} {name} {size} {period} {wide}"));
                            }
                        }
                    }
                }
            }
        }
        assert!(taken.is_empty(), "{} taken: {taken:#?}", taken.len());
    }

    /// one picture, a soft shadow, and more colors than letters have.
    #[test]
    fn icons_soft_shadows_and_pictures_are_left_alone() {
        let star = |x: f32, y: f32| {
            let (x, y) = (x - 16.0, y - 16.0);
            x.hypot(y) - 9.0 - 4.0 * (5.0 * y.atan2(x)).cos()
        };
        let ring = |x: f32, y: f32| ((x - 16.0).hypot(y - 16.0) - 9.0).abs() - 1.5;
        let arrow = |x: f32, y: f32| ((y - 16.0).abs() - 1.5).max((x - 16.0).abs() - 10.0).min((x + (y - 16.0).abs() - 27.0).abs() - 1.5);
        for shape in [star, ring, arrow] {
            assert!(redraw(&sheet(shape), 32, 32, 4, false).is_err());
        }
        let shadow: Vec<[u8; 4]> = (0..64 * 64).map(|i| [0, 0, 0, (128.0 - ((i % 16) as f32 - 7.5).hypot((i / 64 % 16) as f32 - 7.5) * 16.0).max(0.0) as u8]).collect();
        assert!(redraw(&shadow, 64, 64, 4, false).is_err());
        // letters' shapes in a different color each
        let mut colored = sheet(letters3);
        colored.iter_mut().enumerate().for_each(|(i, texel)| texel[..3].copy_from_slice(&[[255, 0, 0], [0, 255, 0], [0, 0, 255]][(i % 32 / 11).min(2)]));
        assert_eq!(redraw(&colored, 32, 32, 4, false).unwrap_err().0, "colors");
    }

    /// letters of one color keep it, and a shadow under them stays soft.
    #[test]
    fn colored_letters_keep_their_colors() {
        let mut red = sheet(letters3);
        red.iter_mut().for_each(|texel| texel[..3].copy_from_slice(&[230, 60, 40]));
        let out = redraw(&red, 32, 32, 8, false).expect("text");
        assert!(out.iter().all(|texel| texel[..3] == [230, 60, 40]));
        assert!(out.iter().any(|texel| texel[3] == 255));
    }

    #[test]
    fn smoke_shadows_gradients_dither_and_filled_shapes_are_no_text() {
        let grey = |f: fn(usize, usize) -> u8| (0..32 * 32).map(|i| [0, 0, 0, f(i % 32, i / 32)]).collect::<Vec<_>>();
        for texels in [
            grey(|x, y| (255.0 - (x as f32 - 15.5).hypot(y as f32 - 15.5) * 24.0).max(0.0) as u8),
            grey(|x, _| (x * 8) as u8),
            grey(|x, y| if (x + y) % 2 == 0 && x < 20 { 255 } else { 0 }),
            sheet(|x, y| (x - 16.0).hypot(y - 16.0) - 11.0),
            grey(|_, _| 0),
        ] {
            assert!(redraw(&texels, 32, 32, 4, false).is_err());
        }
        // nor an opaque one with colors
        let mut colored: Vec<[u8; 4]> = sheet(letters3).iter().map(|texel| [texel[3], 0, 0, 255]).collect();
        colored[0][1] = 0;
        assert!(redraw(&colored, 32, 32, 4, false).is_err());
    }

    #[test]
    fn small_lettering_is_left_soft() {
        // the same letters at little over half the size
        let texels = sheet(|x, y| letters3(x * 1.8 - 8.0, y * 1.8 - 8.0) / 1.8);
        assert!(matches!(redraw(&texels, 32, 32, 8, false), Err(("small", _))));
    }

    /// letters of a tone in a border, or on a plate, as far around them.
    fn bordered(wide: f32, tone: f32, plate: bool) -> Vec<[u8; 4]> {
        let around = sheet(move |x, y| if plate { (x - 16.0).abs().max((y - 16.0).abs()) - 15.0 } else { letters3(x, y) - wide });
        let lit = |(cover, letter): (&[u8; 4], [u8; 4])| {
            let light = (letter[3] as f32 / cover[3].max(1) as f32 * tone * 255.0).min(255.0) as u8;
            [light, light, light, cover[3]]
        };
        around.iter().zip(sheet(letters3)).map(lit).collect()
    }

    /// a border thick enough to join the letters is no reason to refuse them,
    /// which keep the tone they have. on a button they are left alone.
    #[test]
    fn letters_in_a_thick_border_are_text_and_on_a_plate_are_not() {
        for tone in [1.0, 0.85] {
            let texels = bordered(4.0, tone, false);
            let cover = Field { values: texels.iter().map(|texel| texel[3] as f32 / 255.0).collect(), width: 32, height: 32 };
            assert_eq!(cover.is_text().unwrap_err().0, "thick");
            let out = redraw(&texels, 32, 32, 8, false).expect("text");
            let lit = out.iter().filter(|texel| texel[0] as f32 > tone * 240.0).count() as f32 / 64.0;
            let letters = texels.iter().map(|texel| texel[0] as f32 / 255.0 / tone * texel[3] as f32 / 255.0).sum::<f32>();
            assert!((lit / letters - 1.0).abs() < 0.12, "{lit} of {letters} at {tone}");
            assert!(out.iter().all(|texel| texel[0] as f32 <= tone * 255.0 + 6.0));
        }
        assert!(redraw(&bordered(0.0, 1.0, true), 32, 32, 8, false).is_err());
    }

    /// a letter comes out the same wherever it stands and whatever by it, and
    /// one that was text stays so while it is too little to tell.
    #[test]
    fn letters_come_out_the_same_beside_others() {
        let both = sheet(letters3);
        // the ring alone, five texels further down
        let ring: Vec<[u8; 4]> = (0..32 * 32).map(|i| if i % 32 < 16 && (5..21).contains(&(i / 32)) { both[i - 5 * 32] } else { [0; 4] }).collect();
        assert_eq!(redraw(&ring, 32, 32, 8, false).unwrap_err().0, "islands");
        let (both, ring) = (redraw(&both, 32, 32, 8, false).expect("text"), redraw(&ring, 32, 32, 8, true).expect("known"));
        let differs = |x: usize, y: usize| both[y * 256 + x][3].abs_diff(ring[(y + 40) * 256 + x][3]) > 1;
        assert!((0..128).all(|y| (0..128).all(|x| !differs(x, y))));
    }

    /// edges blurred over more than a texel come out as sharp as others.
    #[test]
    fn blurred_edges_are_drawn_sharp() {
        let stem = |from: f32| move |x: f32, y: f32| (from - x).max(x - from - 4.0).max(5.0 - y).max(y - 27.0);
        let sharp = sheet(|x, y| stem(3.0)(x, y).min(stem(13.0)(x, y)).min(stem(23.0)(x, y)));
        let mean = |i: usize| [0, 1, 1, 2].map(|by| sharp[(i + by).clamp(1, 32 * 32) - 1][3] as u32).iter().sum::<u32>() / 4;
        let blurred: Vec<[u8; 4]> = (0..32 * 32).map(|i| [0, 0, 0, mean(i) as u8]).collect();
        let out = redraw(&blurred, 32, 32, 8, true).expect("text");
        let row = &out[16 * 8 * 256..][..256];
        for from in [3, 13, 23] {
            let wide = row[(from - 2) * 8..(from + 6) * 8].iter().map(|texel| texel[3] as f32 / 255.0).sum::<f32>() / 8.0;
            assert!((wide - 4.0).abs() < 0.3, "{wide}");
        }
        assert!(row.iter().filter(|texel| (16..240).contains(&texel[3])).count() <= 12);
    }

    #[test]
    fn a_border_and_its_letter_both_stay() {
        // white within two texels of the ring's middle line, black a texel around
        let ring = |wide: f32| {
            sheet(move |x, y| {
                let bar = |at: f32| ((x - at).abs() - wide / 2.0).max((y - 16.0).abs() - 5.0 - wide / 2.0);
                (((x - 16.0).hypot(y - 16.0) - 8.0).abs() - wide).min(bar(2.5)).min(bar(29.5))
            })
        };
        let texels: Vec<[u8; 4]> = ring(2.5)
            .iter()
            .zip(ring(1.25))
            .map(|(outer, inner)| {
                let light = (inner[3] as u32 * 255 / outer[3].max(1) as u32).min(255) as u8;
                [light, light, light, outer[3]]
            })
            .collect();
        let out = redraw(&texels, 32, 32, 8, false).expect("text");
        let at = |x: usize| out[16 * 8 * 256 + x * 8];
        assert_eq!((at(8)[0], at(8)[3]), (255, 255), "the letter");
        assert!(at(6)[0] < 40 && at(6)[3] > 240, "its border {:?}", at(6));
        assert_eq!(at(16)[3], 0);
    }
}
