//! the sound queue and time stretcher, shared with the Android frontend,
//! which includes this file by path (no cpal here).

use std::{collections::VecDeque, sync::Mutex};

/// how much sound to keep waiting, in the console's samples, about 125 ms.
/// more rides out uneven frames, less answers sooner.
const TARGET: usize = 4096;
/// how much a queue that ran dry waits for before it plays again.
const RESUME: usize = TARGET / 4;
/// the queue stretches sound only once it is down to this, about 63 ms.
/// every stretch splices the sound, so smaller shortfalls are left to DRIFT.
const STRETCH_BELOW: usize = TARGET / 2;
/// how much faster or slower than the rates say playback may go to keep
/// the queue near its target, too little to hear.
const DRIFT: f64 = 0.005;
/// how fast the trim below learns a steady difference between the rates,
/// per frame queued and per TARGET off.
const TRIM_GAIN: f64 = 3e-5;
/// samples over which a join is blended, about 3 ms, so that it does not click.
const JOIN: usize = 128;

/// the console's samples waiting to be played.
pub(crate) struct Queue {
    pub(crate) samples: VecDeque<[f32; 2]>,
    /// how far the output is between the first two samples.
    fraction: f64,
    /// console samples per output sample.
    pub(crate) step: f64,
    /// ran dry, and waits to fill up before it plays again.
    starved: bool,
    /// the last sample played, which fades out when the queue runs dry
    /// instead of stopping short.
    last: [f32; 2],
    /// times the queue ran dry.
    pub(crate) underruns: u64,
    /// how much a queue that ran dry waits for before it plays again.
    refill: usize,
    /// a steady difference between the rates, learned from how far the queue
    /// sits off its target: a game paced by a 60.00 Hz display runs 0.3% fast,
    /// and DRIFT alone would balance that only 60% of TARGET over.
    trim: f64,
    /// output samples still to blend in, after waiting to fill, from the level
    /// the fade out had reached.
    joining: usize,
    from: [f32; 2],
}

impl Queue {
    /// an empty queue, waiting to fill a little before it plays, step being
    /// console samples per output sample.
    pub(crate) fn new(step: f64) -> Queue {
        Queue { samples: VecDeque::new(), fraction: 0.0, step, starved: true, last: [0.0; 2], underruns: 0, refill: RESUME, trim: 0.0, joining: 0, from: [0.0; 2] }
    }

    /// the next output sample, between two of the console's.
    pub(crate) fn next(&mut self) -> [f32; 2] {
        if !self.starved && self.samples.len() < 2 {
            self.starved = true;
            self.underruns += 1;
        }
        if self.starved {
            if self.samples.len() < self.refill {
                self.last = self.last.map(|v| v * 0.995);
                return self.last;
            }
            self.starved = false;
            self.refill = RESUME;
            (self.joining, self.from) = (JOIN, self.last);
        }
        let (a, b) = (self.samples[0], self.samples[1]);
        let t = self.fraction as f32;
        let mut out = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        if self.joining > 0 {
            let gain = 1.0 - self.joining as f32 / JOIN as f32;
            out = blend(self.from, out, gain);
            self.joining -= 1;
        }
        self.last = out;
        // a longer queue plays a little faster, a shorter one slower
        let error = (self.samples.len() as f64 - TARGET as f64) / TARGET as f64;
        self.fraction += self.step * (1.0 + error.clamp(-1.0, 1.0) * DRIFT + self.trim);
        while self.fraction >= 1.0 && self.samples.len() > 1 {
            self.samples.pop_front();
            self.fraction -= 1.0;
        }
        out
    }

    /// stops it while the game is stopped, without counting that as running
    /// dry, and has it fill all the way up before it plays again, so the
    /// first frames after do not run it dry either.
    pub(crate) fn hold(&mut self) {
        self.starved = true;
        self.refill = TARGET;
        self.underruns = 0;
    }

    /// drops the oldest of what is queued past the target, blending what
    /// would have played next into what is left.
    fn catch_up(&mut self) {
        let excess = self.samples.len().saturating_sub(TARGET);
        if excess == 0 {
            return;
        }
        // from the far end, so nothing is read after it was written
        for i in (0..JOIN.min(self.samples.len() - excess)).rev() {
            self.samples[excess + i] = blend(self.samples[i], self.samples[excess + i], i as f32 / JOIN as f32);
        }
        self.samples.drain(..excess);
    }

    /// drops what is queued, holding as above, fading out from what played
    /// last.
    pub(crate) fn clear(&mut self) {
        self.samples.clear();
        self.fraction = 0.0;
        self.hold();
    }
}

/// from a to b, gain 0 to 1.
fn blend(a: [f32; 2], b: [f32; 2], gain: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * gain, a[1] + (b[1] - a[1]) * gain]
}

/// the pieces of sound stretching moves around, about 16 ms, and how far
/// apart they go out, half of that.
const GRAIN: usize = 512;
const HOP: usize = GRAIN / 2;
/// how far a piece may shift, about 4 ms, to line up with the one before.
const SEARCH: usize = 128;
/// sound gets at most twice as long as the game's speed asks, which itself
/// asks for four times at most.
const MOST_STRETCH: f64 = 2.0;
const MOST_SLOWED: f64 = 4.0;

/// how much longer sound made at speed percent must get to fill the time it
/// plays in.
fn slowed(speed: i32) -> f64 {
    if speed <= 0 { 1.0 } else { (100.0 / f64::from(speed)).clamp(1.0, MOST_SLOWED) }
}

/// time stretching, sound made longer without its pitch changing, for when
/// the emulation falls behind and the queue would run dry. overlapping
/// pieces of it go out further apart than they came in, each shifted to
/// line up with the one before, which is WSOLA.
pub(crate) struct Stretch {
    /// what came in and has not gone out yet.
    input: Vec<[f32; 2]>,
    /// where in input the next piece is due.
    position: f64,
    /// where the last piece came from, none before the first.
    last: Option<usize>,
    /// the last piece's second half, which the next one's first adds to.
    tail: Vec<[f32; 2]>,
    /// how much longer sound comes out, eased toward what the queue asks.
    factor: f64,
    /// the speed the last sound was made at, in percent.
    speed: i32,
    window: Vec<f32>,
}

impl Stretch {
    pub(crate) fn new() -> Stretch {
        // a periodic Hann window, whose halves add up to one
        let window = (0..GRAIN).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / GRAIN as f32).cos()).collect();
        Stretch { input: Vec::new(), position: 0.0, last: None, tail: vec![[0.0; 2]; HOP], factor: 1.0, speed: 100, window }
    }

    /// forgets what came in, to start over on other sound.
    pub(crate) fn clear(&mut self) {
        self.input.clear();
        self.position = 0.0;
        self.last = None;
        self.tail.fill([0.0; 2]);
        self.factor = 1.0;
    }

    /// stretches samples by about factor, passing out what is ready.
    fn process(&mut self, samples: &[[f32; 2]], factor: f64, out: &mut Vec<[f32; 2]>) {
        self.input.extend_from_slice(samples);
        self.factor += (factor - self.factor) * 0.2;
        // close to not stretching any more, it stops
        if factor == 1.0 && self.factor < 1.001 {
            self.factor = 1.0;
        }
        loop {
            // not stretching, each piece follows on from the last, with no
            // search and so no splice
            if let Some(last) = self.last.filter(|_| self.factor == 1.0) {
                self.position = (last + HOP) as f64;
            }
            let due = self.position as usize;
            let natural = self.last.map_or(due, |last| last + HOP);
            if due + SEARCH + GRAIN > self.input.len() || natural + GRAIN > self.input.len() {
                break;
            }
            // the piece around where it is due that most looks like the
            // last one's continuation, which is where it is due when
            // nothing is stretched
            let start = if natural == due {
                due
            } else {
                best_match(&self.input, due.saturating_sub(SEARCH), due + SEARCH, natural)
            };
            let piece = &self.input[start..start + GRAIN];
            let (first, second) = piece.split_at(HOP);
            let (rising, falling) = self.window.split_at(HOP);
            for ((tail, sample), w) in self.tail.iter_mut().zip(first).zip(rising) {
                out.push([tail[0] + sample[0] * w, tail[1] + sample[1] * w]);
            }
            for ((tail, sample), w) in self.tail.iter_mut().zip(second).zip(falling) {
                *tail = [sample[0] * w, sample[1] * w];
            }
            self.last = Some(start);
            self.position += HOP as f64 / self.factor;
        }
        // what no piece can reach any more goes
        let used = (self.position as usize).min(self.last.unwrap_or(0)).saturating_sub(SEARCH);
        if used > 0 {
            self.input.drain(..used);
            self.position -= used as f64;
            self.last = self.last.map(|last| last - used);
        }
    }
}

/// candidates the search scores side by side.
const LANES: usize = 8;

/// where from low to high the piece that most looks like the one at natural
/// starts, a tie going to the one nearest natural. LANES candidates are
/// scored side by side, each adding up in the same order as by itself, which
/// the compiler can do with vectors.
fn best_match(input: &[[f32; 2]], low: usize, high: usize, natural: usize) -> usize {
    let mono = |s: &[f32; 2]| s[0] + s[1];
    let mut template = [0.0f32; HOP];
    for (out, s) in template.iter_mut().zip(&input[natural..natural + HOP]) {
        *out = mono(s);
    }
    // zeros past the end, for the last group's lanes that are no candidate
    let mut around = [0.0f32; 2 * SEARCH + HOP + LANES];
    for (out, s) in around.iter_mut().zip(&input[low..high + HOP]) {
        *out = mono(s);
    }
    (0..=high - low)
        .step_by(LANES)
        .flat_map(|first| {
            let (mut dot, mut energy) = ([0.0f32; LANES], [1e-9f32; LANES]);
            for (i, &b) in template.iter().enumerate() {
                let a: &[f32; LANES] = around[first + i..first + i + LANES].try_into().unwrap();
                for k in 0..LANES {
                    dot[k] += a[k] * b;
                    energy[k] += a[k] * a[k];
                }
            }
            std::array::from_fn::<_, LANES, _>(|k| (dot[k] / energy[k].sqrt(), low + first + k))
        })
        .take(high - low + 1)
        .max_by(|(a, x), (b, y)| a.total_cmp(b).then(natural.abs_diff(*y).cmp(&natural.abs_diff(*x))))
        .map_or(low, |(_, candidate)| candidate)
}

/// adds what the console played to the queue, stretched by how far the
/// queue has run down.
pub(crate) fn enqueue(queue: &mut Queue, stretch: &mut Stretch, samples: &[[f32; 2]]) {
    let stretched = stretched_for(queue.samples.len(), stretch, samples);
    append(queue, stretched, stretch.speed);
}

/// enqueue on a queue the output also locks, which it does not hold while
/// stretching, so the output never waits on the search. the sound was made at
/// speed percent, 0 as fast as it can; a new speed starts with the queue near
/// its target: what fast-forward piled up would lag for long.
#[allow(dead_code)] // the desktop's push uses enqueue
pub(crate) fn enqueue_shared(queue: &Mutex<Queue>, stretch: &mut Stretch, samples: &[[f32; 2]], speed: i32) {
    let changed = std::mem::replace(&mut stretch.speed, speed) != speed;
    let queued = queue.lock().map(|mut queue| {
        if changed {
            queue.catch_up();
        }
        queue.samples.len()
    });
    let Ok(queued) = queued else { return };
    if changed {
        stretch.factor = slowed(speed);
    }
    let stretched = stretched_for(queued, stretch, samples);
    if let Ok(mut queue) = queue.lock() {
        append(&mut queue, stretched, speed);
    }
}

/// samples, stretched as a queue holding queued samples asks.
fn stretched_for(queued: usize, stretch: &mut Stretch, samples: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let short = STRETCH_BELOW.saturating_sub(queued) as f64 / STRETCH_BELOW as f64;
    let factor = slowed(stretch.speed) * (1.0 + short).min(MOST_STRETCH);
    let mut stretched = Vec::with_capacity((samples.len() as f64 * factor.max(2.0)) as usize);
    stretch.process(samples, factor, &mut stretched);
    stretched
}

fn append(queue: &mut Queue, stretched: Vec<[f32; 2]>, speed: i32) {
    queue.samples.extend(stretched);
    // at another speed how far off it is says nothing about the rates
    if !queue.starved && speed == 100 {
        let error = (queue.samples.len() as f64 - TARGET as f64) / TARGET as f64;
        queue.trim = (queue.trim + error.clamp(-1.0, 1.0) * TRIM_GAIN).clamp(-DRIFT, DRIFT);
    }
    // far ahead, after a stall on the output side, it drops the oldest
    // rather than lag behind the picture
    if queue.samples.len() > TARGET * 4 {
        queue.catch_up();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(samples: usize, step: f64) -> Queue {
        Queue {
            samples: (0..samples).map(|i| [i as f32, -(i as f32)]).collect(),
            fraction: 0.0,
            step,
            starved: false,
            last: [0.0; 2],
            underruns: 0,
            refill: RESUME,
            trim: 0.0,
            joining: 0,
            from: [0.0; 2],
        }
    }

    /// the biggest step from one output sample to the next, from level on.
    fn biggest_step(queue: &mut Queue, mut level: f32, count: usize) -> f32 {
        let mut most = 0.0f32;
        for _ in 0..count {
            let next = queue.next()[0];
            most = most.max((next - level).abs());
            level = next;
        }
        most
    }

    /// after running dry it comes back in from where the fade out was.
    #[test]
    fn coming_back_after_running_dry_does_not_click() {
        for faded_for in [0, 100, 2000] {
            let mut queue = queue(0, 1.0);
            queue.last = [0.5, 0.5];
            for _ in 0..faded_for {
                queue.next();
            }
            queue.starved = true;
            let level = queue.last[0];
            queue.samples.extend([[-0.5; 2]; TARGET]);
            assert!(biggest_step(&mut queue, level, 1000) < 0.01, "after {faded_for} samples of fading");
            assert_eq!(queue.last, [-0.5; 2], "and is all the way back");
        }
    }

    /// dropping half a wave more than whole ones would jump from a crest to a
    /// trough without the blend.
    #[test]
    fn catching_up_does_not_click() {
        for excess in [1, 64, 1227, TARGET * 3 + 1227] {
            let mut queue = queue(0, 1.0);
            queue.samples.extend(tone(TARGET + excess));
            // to a crest, where a cut is heard most
            for _ in 0..19 {
                queue.next();
            }
            let level = queue.last[0];
            queue.samples.extend(tone(19));
            queue.catch_up();
            assert_eq!(queue.samples.len(), TARGET);
            let most = biggest_step(&mut queue, level, 1000);
            // the tone itself steps up to 0.043
            assert!(most < 0.06, "{most} dropping {excess}");
        }
    }

    /// held, as when the output is stopped under a menu, the queue keeps what it
    /// had; cleared, as on a state load, it fades out and fills up to the target.
    #[test]
    fn a_cleared_queue_fades_out_and_fills_all_the_way() {
        let mut queue = queue(0, 1.0);
        queue.samples.extend([[0.5; 2]; TARGET]);
        queue.next();
        queue.clear();
        queue.samples.extend([[-0.5; 2]; TARGET - 1]);
        assert!(biggest_step(&mut queue, 0.5, 100) < 0.01, "fading, not playing");
        assert_eq!(queue.samples.len(), TARGET - 1);
        let level = queue.last[0];
        queue.samples.push_back([-0.5; 2]);
        assert!(biggest_step(&mut queue, level, 200) < 0.01);
        assert_eq!((queue.last, queue.underruns), ([-0.5; 2], 0));
    }

    /// a tone at 440 Hz, the console's rate.
    fn tone(count: usize) -> Vec<[f32; 2]> {
        (0..count)
            .map(|i| {
                let v = (std::f32::consts::TAU * 440.0 * i as f32 / 32728.0).sin() * 0.5;
                [v, v]
            })
            .collect()
    }

    /// how many times a sound crosses zero going up, which tells its pitch.
    fn rises(samples: &[[f32; 2]]) -> usize {
        samples.windows(2).filter(|w| w[0][0] < 0.0 && w[1][0] >= 0.0).count()
    }

    #[test]
    fn unstretched_sound_comes_out_as_it_went_in() {
        let input = tone(20_000);
        let mut stretch = Stretch::new();
        let mut out = Vec::new();
        for chunk in input.chunks(546) {
            stretch.process(chunk, 1.0, &mut out);
        }
        // past the first piece fading in, every sample is the one that came in
        assert!(out.len() > 18_000);
        for (a, b) in out[HOP..].iter().zip(&input[HOP..]) {
            assert!((a[0] - b[0]).abs() < 1e-4);
        }
    }

    /// a sound that repeats nowhere, with a stretch of silence in the
    /// middle, so where any piece of it came from is clear.
    fn noise_with_a_pause(count: usize) -> Vec<[f32; 2]> {
        let mut x = 1u32;
        (0..count)
            .map(|i| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = if (30_000..33_000).contains(&i) { 0.0 } else { (x >> 8) as f32 / (1 << 24) as f32 - 0.5 };
                [v, v]
            })
            .collect()
    }

    /// a queue a little short of its target is left to DRIFT, its sound goes
    /// in as it came, with no splice.
    #[test]
    fn a_queue_a_little_short_is_not_stretched() {
        let mut queue = queue(TARGET - 1000, 1.0);
        let mut stretch = Stretch::new();
        let input = noise_with_a_pause(20_000);
        let mut out = Vec::new();
        for chunk in input.chunks(546) {
            let before = queue.samples.len();
            enqueue(&mut queue, &mut stretch, chunk);
            out.extend(queue.samples.range(before..).copied());
            // the output plays as much as came in
            queue.samples.drain(..chunk.len());
        }
        assert!(out.len() > 19_000);
        for (a, b) in out[HOP..].iter().zip(&input[HOP..]) {
            assert!((a[0] - b[0]).abs() < 1e-4);
        }
    }

    /// once the queue is full again the stretcher stops, and the sound
    /// follows on as it came in, silence included, with no splice.
    #[test]
    fn stretching_stops_cleanly() {
        let input = noise_with_a_pause(60_000);
        let mut stretch = Stretch::new();
        let mut out = Vec::new();
        for (i, chunk) in input.chunks(546).enumerate() {
            stretch.process(chunk, if i < 20 { 1.5 } else { 1.0 }, &mut out);
        }
        assert_eq!(stretch.factor, 1.0);
        // where the last of it came from, found in noise, which matches in
        // one place only
        let end = &out[out.len() - 10_000..];
        let from = (0..input.len() - end.len())
            .find(|&at| end.iter().zip(&input[at..]).take(64).all(|(a, b)| (a[0] - b[0]).abs() < 1e-4))
            .expect("the end is somewhere in the input");
        // and the input in a row back from there, through the end of the pause
        let tail = &out[out.len() - 28_000..];
        let start = from - 18_000;
        assert!(start < 33_000, "it covers the pause");
        for (a, b) in tail.iter().zip(&input[start..]) {
            assert!((a[0] - b[0]).abs() < 1e-4, "spliced");
        }
    }

    #[test]
    fn stretched_sound_is_longer_at_the_same_pitch() {
        let input = tone(32_728);
        let mut stretch = Stretch::new();
        let mut out = Vec::new();
        for chunk in input.chunks(546) {
            stretch.process(chunk, 1.5, &mut out);
        }
        let ratio = out.len() as f64 / input.len() as f64;
        assert!(ratio > 1.35 && ratio < 1.55, "stretched by {ratio}");
        // the same number of cycles a second
        let pitch = rises(&out) as f64 / out.len() as f64 * 32728.0;
        assert!((pitch - 440.0).abs() < 10.0, "pitch {pitch}");
    }

    /// the search picks what scoring one candidate at a time picks, in noise
    /// and in silence, where all tie.
    #[test]
    fn the_search_matches_one_candidate_at_a_time() {
        let input = noise_with_a_pause(40_000);
        for due in (SEARCH..input.len() - SEARCH - GRAIN).step_by(97) {
            for (low, natural) in [(due - SEARCH, due + 31), (due - SEARCH, due - 70), (0, due)] {
                let high = low + 2 * SEARCH;
                let mono = |s: [f32; 2]| s[0] + s[1];
                let score = |candidate: usize| {
                    let (mut dot, mut energy) = (0.0f32, 1e-9f32);
                    for (a, &b) in input[candidate..candidate + HOP].iter().zip(&input[natural..natural + HOP]) {
                        dot += mono(*a) * mono(b);
                        energy += mono(*a) * mono(*a);
                    }
                    dot / energy.sqrt()
                };
                let wanted = (low..=high)
                    .map(|candidate| (score(candidate), candidate))
                    .max_by(|(a, x), (b, y)| a.total_cmp(b).then(natural.abs_diff(*y).cmp(&natural.abs_diff(*x))))
                    .map(|(_, candidate)| candidate);
                assert_eq!(Some(best_match(&input, low, high, natural)), wanted, "due {due}, natural {natural}");
            }
        }
    }

    /// cargo test --release -p zakuro-android stretch_timing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn stretch_timing() {
        let input = noise_with_a_pause(32_728 * 10);
        let mut out = Vec::with_capacity(input.len() * 2);
        let mut stretch = Stretch::new();
        let start = std::time::Instant::now();
        for chunk in input.chunks(546) {
            stretch.process(chunk, 1.5, &mut out);
        }
        std::hint::black_box(&out);
        eprintln!("stretching 10 s of sound took {:?}", start.elapsed());
    }

    #[test]
    fn output_falls_between_the_consoles_samples() {
        let mut queue = queue(TARGET, 0.5);
        assert_eq!(queue.next(), [0.0, 0.0]);
        assert_eq!(queue.next(), [0.5, -0.5]);
        assert_eq!(queue.next(), [1.0, -1.0]);
    }

    /// the output sample once the sound is all the way back in.
    fn joined(queue: &mut Queue) -> [f32; 2] {
        for _ in 0..JOIN {
            queue.next();
        }
        queue.next()
    }

    #[test]
    fn a_queue_that_ran_dry_fades_and_waits_to_fill_up() {
        let mut queue = queue(1, 1.0);
        queue.last = [0.5, 0.5];
        let faded = queue.next();
        assert!(queue.starved);
        assert_eq!(queue.underruns, 1);
        assert!(faded[0] < 0.5 && faded[0] > 0.4, "it fades out rather than stopping short");
        queue.samples.extend((0..RESUME).map(|_| [1.0, 1.0]));
        assert_eq!(queue.next(), faded, "it comes back in from where the fade out was");
        assert!(queue.samples.len() >= RESUME, "with nothing skipped");
    }

    /// stopped while the game is, it does not count running dry, and plays
    /// again only once it is full.
    #[test]
    fn a_held_queue_waits_to_fill_up_and_counts_nothing() {
        let mut queue = queue(0, 1.0);
        queue.last = [0.5, 0.5];
        queue.hold();
        assert!(queue.next()[0] < 0.5);
        assert_eq!(queue.underruns, 0);
        queue.samples.extend((0..RESUME).map(|_| [1.0, 1.0]));
        assert!(queue.next()[0] < 0.5, "what is enough after running dry is not after a hold");
        queue.samples.extend((0..TARGET).map(|_| [1.0, 1.0]));
        assert_eq!(joined(&mut queue), [1.0, 1.0]);
        assert_eq!(queue.underruns, 0);
        // running dry later is counted, and waits for the usual amount
        queue.samples.clear();
        queue.next();
        assert_eq!(queue.underruns, 1);
        queue.samples.extend((0..RESUME).map(|_| [1.0, 1.0]));
        assert_eq!(joined(&mut queue), [1.0, 1.0]);
    }

    /// a game starting or stopping drops what the last one queued, and the
    /// new sound plays once there is enough of it.
    #[test]
    fn a_cleared_queue_plays_none_of_the_old_sound() {
        let mut queue = queue(TARGET, 1.0);
        queue.clear();
        queue.next();
        queue.samples.extend((0..TARGET).map(|_| [-1.0, -1.0]));
        assert_eq!(joined(&mut queue), [-1.0, -1.0]);
        assert_eq!(queue.underruns, 0);
    }

    /// how far behind the picture the sound is, in ms, after each second of
    /// a minute where the console makes exactly as much sound as the output
    /// plays, but a frame now and then comes late and the next ones catch up,
    /// as when the emulation hitches.
    fn latency_with_hitches() -> Vec<f64> {
        const CONSOLE: f64 = 32728.498;
        const OUTPUT: f64 = 48000.0;
        let mut queue = queue(0, CONSOLE / OUTPUT);
        let mut stretch = Stretch::new();
        let mut seconds = Vec::new();
        let tone = tone(40_000);
        let mut at = 0;
        let mut late: Vec<[f32; 2]> = Vec::new();
        for frame in 0..3600usize {
            // a frame's worth of sound, held back every 45th frame for three
            // frames' time
            let count = (CONSOLE * (frame + 1) as f64 / 60.0) as usize - (CONSOLE * frame as f64 / 60.0) as usize;
            let mut chunk: Vec<[f32; 2]> = (0..count).map(|i| tone[(at + i) % tone.len()]).collect();
            at += count;
            if frame % 45 == 0 {
                late.append(&mut chunk);
            } else if frame % 45 == 3 {
                late.append(&mut chunk);
                enqueue(&mut queue, &mut stretch, &late);
                late.clear();
            } else if late.is_empty() {
                enqueue(&mut queue, &mut stretch, &chunk);
            } else {
                late.append(&mut chunk);
            }
            for _ in 0..(OUTPUT / 60.0) as usize {
                queue.next();
            }
            if frame % 60 == 59 {
                seconds.push(queue.samples.len() as f64 / CONSOLE * 1000.0);
            }
        }
        seconds
    }

    #[test]
    fn hitches_do_not_put_the_sound_further_and_further_behind() {
        let seconds = latency_with_hitches();
        let first = seconds[5];
        let last = *seconds.last().unwrap();
        let most = seconds.iter().cloned().fold(0.0, f64::max);
        eprintln!("latency by second {:?}", seconds.iter().map(|ms| ms.round() as i64).collect::<Vec<_>>());
        assert!(last < first + 30.0, "behind by {first:.0} ms after 5 s and {last:.0} ms after a minute");
        assert!(most < 160.0, "up to {most:.0} ms behind");
    }

    /// a game paced by a 60.00 Hz display makes 0.3% more sound than the
    /// output plays; the queue still settles near its target, not 60% over.
    #[test]
    fn a_game_running_a_little_fast_stays_near_the_target() {
        const CONSOLE: f64 = 32728.498;
        const OUTPUT: f64 = 48000.0;
        let mut queue = queue(TARGET, CONSOLE / OUTPUT);
        let mut stretch = Stretch::new();
        let tone = tone(40_000);
        let (mut made, mut at, mut seconds) = (0.0, 0, Vec::new());
        for frame in 0..60 * 180usize {
            made += CONSOLE * 1.003 / 60.0;
            let count = made as usize - at;
            let chunk: Vec<[f32; 2]> = (0..count).map(|i| tone[(at + i) % tone.len()]).collect();
            at += count;
            enqueue(&mut queue, &mut stretch, &chunk);
            for _ in 0..(OUTPUT / 60.0) as usize {
                queue.next();
            }
            if frame % 600 == 599 {
                seconds.push((queue.samples.len() as f64 / CONSOLE * 1000.0).round() as i64);
            }
        }
        eprintln!("latency every 10 s {seconds:?}");
        assert!(seconds[3..].iter().all(|&ms| ms < 170), "{seconds:?}");
        assert!(*seconds.last().unwrap() < 140, "{seconds:?}");
        assert_eq!(queue.underruns, 0);
    }

    /// runs a game at a speed in percent for so many of the output's 60ths of
    /// a second, its sound coming a whole frame at a time.
    fn play(queue: &Mutex<Queue>, stretch: &mut Stretch, speed: i32, ticks: usize) {
        let tone = tone(546);
        for tick in 0..ticks as i32 {
            for _ in 0..(tick + 1) * speed / 100 - tick * speed / 100 {
                enqueue_shared(queue, stretch, &tone, speed);
            }
            let mut queue = queue.lock().unwrap();
            for _ in 0..800 {
                queue.next();
            }
        }
    }

    /// wherever fast-forward is let go, the sound is back with the picture
    /// within a second.
    #[test]
    fn sound_catches_up_after_fast_forward() {
        for speed in [150, 200, 400] {
            for ticks in (60..200).step_by(9) {
                let shared = Mutex::new(Queue::new(546.0 / 800.0));
                let mut stretch = Stretch::new();
                play(&shared, &mut stretch, 100, 300);
                play(&shared, &mut stretch, speed, ticks);
                play(&shared, &mut stretch, 100, 60);
                let queue = shared.lock().unwrap();
                assert!(queue.samples.len() < TARGET * 5 / 4, "{} queued a second after {ticks} ticks at {speed}%", queue.samples.len());
                assert_eq!(queue.underruns, 0, "{ticks} ticks at {speed}%");
            }
        }
    }

    /// slow motion makes half or a quarter of the sound the output plays, and
    /// the stretcher all of the rest.
    #[test]
    fn slow_motion_does_not_run_the_sound_dry() {
        for speed in [90, 75, 50, 33, 25] {
            let shared = Mutex::new(Queue::new(546.0 / 800.0));
            let mut stretch = Stretch::new();
            play(&shared, &mut stretch, 100, 300);
            play(&shared, &mut stretch, speed, 60 * 20);
            {
                let queue = shared.lock().unwrap();
                assert_eq!(queue.underruns, 0, "at {speed}%");
                // the last frame's sound, stretched, comes on top at once
                let most = TARGET * 5 / 4 + 546 * 100 / speed as usize;
                assert!(queue.samples.len() < most, "{} queued at {speed}%", queue.samples.len());
            }
            play(&shared, &mut stretch, 100, 60);
            let queue = shared.lock().unwrap();
            assert_eq!(queue.underruns, 0, "after {speed}%");
            assert!(queue.samples.len() < TARGET * 5 / 4, "{} queued a second after {speed}%", queue.samples.len());
        }
    }

    /// with nothing playing meanwhile, both ways queue the same.
    #[test]
    fn a_shared_queue_gets_what_enqueue_gives() {
        let (mut alone, shared) = (queue(0, 1.0), Mutex::new(queue(0, 1.0)));
        let (mut a, mut b) = (Stretch::new(), Stretch::new());
        for chunk in noise_with_a_pause(20_000).chunks(546) {
            enqueue(&mut alone, &mut a, chunk);
            enqueue_shared(&shared, &mut b, chunk, 100);
        }
        let shared = shared.lock().unwrap();
        assert_eq!(alone.samples, shared.samples);
        assert_eq!(alone.trim, shared.trim);
    }

    /// the longest the output waited for the queue while sound was stretched.
    /// cargo test --release -p zakuro-android output_wait_timing -- --ignored --nocapture
    #[test]
    #[ignore]
    fn output_wait_timing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let shared = Mutex::new(queue(0, 1.0));
        let done = AtomicBool::new(false);
        let input = noise_with_a_pause(32_728 * 2);
        std::thread::scope(|scope| {
            let output = scope.spawn(|| {
                let mut worst = std::time::Duration::ZERO;
                while !done.load(Ordering::Relaxed) {
                    let start = std::time::Instant::now();
                    let mut queue = shared.lock().unwrap();
                    worst = worst.max(start.elapsed());
                    // empty it, so every push stretches
                    queue.samples.clear();
                    drop(queue);
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                worst
            });
            let mut stretch = Stretch::new();
            for chunk in input.chunks(546) {
                enqueue_shared(&shared, &mut stretch, chunk, 100);
            }
            done.store(true, Ordering::Relaxed);
            eprintln!("the output waited at most {:?}", output.join().unwrap());
        });
    }

    #[test]
    fn a_long_queue_plays_a_little_faster() {
        let mut long = queue(TARGET * 2, 1.0);
        let mut short = queue(TARGET, 1.0);
        for _ in 0..1000 {
            long.next();
            short.next();
        }
        assert!(TARGET * 2 - long.samples.len() > 1000, "the long queue went through more than it played");
        assert!(TARGET - short.samples.len() < 1000, "the short queue went through less than it played");
    }
}
