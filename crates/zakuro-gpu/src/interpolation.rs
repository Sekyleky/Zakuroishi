use std::collections::HashMap;

use crate::registers::*;
use crate::shader::{ShaderUnit, Vec4, FLOAT_UNIFORMS};

pub(crate) type Uniforms = [Vec4; FLOAT_UNIFORMS];

const JUMP: f32 = 0.5;
const JUMP_PART: f32 = 0.25;

fn steps(before: f32, now: f32) -> bool {
    let round = |value: f32| (value * 64.0).fract() == 0.0;
    round(before) && round(now)
}

const NEAREST: usize = 32;

const RESTLESS: u8 = 4;

#[derive(Default)]
struct Drawn {
    uniforms: Vec<Uniforms>,
    moves: Vec<Uniforms>,
    restless: Vec<u8>,
    taken: Vec<bool>,
}

fn nearest(drawn: &Drawn, place: usize, now: &Uniforms, placing: u128) -> Option<usize> {
    let distance = |before: &Uniforms| {
        let mut total = 0.0f32;
        let mut uniforms = placing;
        while uniforms != 0 {
            let uniform = uniforms.trailing_zeros() as usize;
            uniforms &= uniforms - 1;
            total += before[uniform].iter().zip(&now[uniform]).map(|(before, now)| (before - now).abs()).sum::<f32>();
        }
        if total.is_nan() { f32::INFINITY } else { total }
    };
    let count = drawn.uniforms.len();
    let around = match count <= NEAREST {
        true => 0..count,
        false => place.saturating_sub(NEAREST / 2)..(place + NEAREST / 2).min(count),
    };
    let own = (place < count && !drawn.taken[place]).then(|| (place, distance(&drawn.uniforms[place])));
    if own.is_some_and(|(_, distance)| distance == 0.0) {
        return own.map(|(place, _)| place);
    }
    let others = around.filter(|&i| i != place && !drawn.taken[i]).map(|i| (i, distance(&drawn.uniforms[i])));
    own.into_iter().chain(others).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

#[derive(Default)]
pub(crate) struct Interpolation {
    before: HashMap<u64, Drawn>,
    now: HashMap<u64, Drawn>,
    spare: Option<Box<Uniforms>>,
    placing: HashMap<(u64, u32, u16, u16), (u128, u128)>,
    draws: u32,
    matched: u32,
    moved: u32,
    jumped: u32,
    jumping: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub draws: u32,
    pub matched: u32,
    pub moved: u32,
    pub jumped: u32,
    pub jumping: u32,
}

impl Matches {
    pub fn smooth(&self) -> bool {
        self.moved > 0 && self.matched * 2 >= self.draws && self.jumped * 4 <= self.matched
    }
}

impl Interpolation {
    pub(crate) fn draw(&mut self, registers: &[u32], vertex: &ShaderUnit, geometry: Option<&ShaderUnit>, between: bool) -> Option<Box<Uniforms>> {
        self.draws += 1;
        let key = key(registers, vertex, geometry);
        let drawn = self.now.entry(key).or_default();
        drawn.uniforms.push(*vertex.float_uniforms);
        drawn.moves.push([[0.0; 4]; FLOAT_UNIFORMS]);
        drawn.restless.push(0);
        let place = drawn.uniforms.len() - 1;
        if !between {
            return None;
        }
        if geometry.is_some() {
            self.matched += self.before.get(&key).is_some_and(|before| place < before.uniforms.len()) as u32;
            return None;
        }
        let (outputs, coordinates) = crate::raster::placing_outputs(registers);
        let (placing, shared) = *self
            .placing
            .entry((vertex.fingerprint(), vertex.entry_point, outputs, coordinates))
            .or_insert_with(|| vertex.uniforms_feeding(outputs, coordinates));
        let drawn = self.before.get_mut(&key)?;
        let now = self.now.get_mut(&key)?;
        let found = nearest(drawn, place, &now.uniforms[place], placing | shared)?;
        drawn.taken[found] = true;
        let (before, moved_before, restless) = (&drawn.uniforms[found], &drawn.moves[found], drawn.restless[found]);
        let (now, moved_now, still_restless) = (&now.uniforms[place], &mut now.moves[place], &mut now.restless[place]);
        *still_restless = restless.saturating_sub(1);
        for ((moved, now), before) in moved_now.iter_mut().zip(now).zip(before) {
            *moved = std::array::from_fn(|i| now[i] - before[i]);
        }
        self.matched += 1;
        let placed = |uniform: usize| (placing | shared) & (1 << uniform) != 0;
        let shared = |uniform: usize| shared & (1 << uniform) != 0;
        let moves = |uniform: usize, before: f32, now: f32| placed(uniform) && before != now && !(shared(uniform) && steps(before, now));
        let changes = |uniform: usize, before: &Vec4, now: &Vec4| (0..4).any(|i| moves(uniform, before[i], now[i]));
        if !before.iter().zip(now.iter()).enumerate().any(|(uniform, (before, now))| changes(uniform, before, now)) {
            return None;
        }
        let mut between = self.spare.take().unwrap_or_else(|| Box::new([[0.0; 4]; FLOAT_UNIFORMS]));
        let mut jumped = false;
        let jumps = |before: f32, now: f32, moved_before: f32| {
            let change = (now - before - moved_before).abs();
            !(change <= JUMP || change <= JUMP_PART * before.abs().max(now.abs()))
        };
        let mut lerped = false;
        let block_moves = before.iter().zip(now.iter()).zip(moved_before.iter()).enumerate().any(|(uniform, ((before, now), moved_before))| {
            let moving: [bool; 4] = std::array::from_fn(|i| moves(uniform, before[i], now[i]));
            shared(uniform) && moving.contains(&true) && !(0..4).any(|i| moving[i] && jumps(before[i], now[i], moved_before[i]))
        });
        let mut torn = false;
        let uniforms = between.iter_mut().zip(before.iter()).zip(now.iter()).zip(moved_before.iter());
        for (uniform, (((out, before), now), moved_before)) in uniforms.enumerate() {
            let moving: [bool; 4] = std::array::from_fn(|i| moves(uniform, before[i], now[i]));
            let jumping: [bool; 4] = std::array::from_fn(|i| moving[i] && jumps(before[i], now[i], moved_before[i]));
            if jumping.contains(&true) {
                if !shared(uniform) {
                    jumped = true;
                    break;
                }
                if !block_moves {
                    *out = *now;
                    continue;
                }
                torn = true;
            }
            *out = std::array::from_fn(|i| if moving[i] { before[i] + (now[i] - before[i]) * 0.5 } else { now[i] });
            lerped |= moving.contains(&true);
        }
        if torn && !jumped {
            match restless {
                0 => self.jumped += 1,
                _ => self.jumping += 1,
            }
            *still_restless = RESTLESS;
        }
        if !jumped && !lerped {
            self.spare = Some(between);
            return None;
        }
        if jumped {
            match restless {
                0 => self.jumped += 1,
                _ => self.jumping += 1,
            }
            *still_restless = RESTLESS;
            self.spare = Some(between);
            return None;
        }
        self.moved += 1;
        Some(between)
    }

    pub(crate) fn give_back(&mut self, uniforms: Box<Uniforms>) {
        self.spare = Some(uniforms);
    }

    pub(crate) fn frame_done(&mut self) -> Matches {
        let matches = Matches { draws: self.draws, matched: self.matched, moved: self.moved, jumped: self.jumped, jumping: self.jumping };
        let mut older = std::mem::replace(&mut self.before, std::mem::take(&mut self.now));
        for drawn in self.before.values_mut() {
            drawn.taken.clear();
            drawn.taken.resize(drawn.uniforms.len(), false);
        }
        older.retain(|_, drawn| {
            let kept = !drawn.uniforms.is_empty();
            drawn.uniforms.clear();
            drawn.moves.clear();
            drawn.restless.clear();
            kept
        });
        self.now = older;
        (self.draws, self.matched, self.moved, self.jumped, self.jumping) = (0, 0, 0, 0, 0);
        matches
    }
}

fn key(registers: &[u32], vertex: &ShaderUnit, geometry: Option<&ShaderUnit>) -> u64 {
    let mix = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95);
    let mut hash = mix(mix(0x9E37_79B9_7F4A_7C15, vertex.fingerprint()), vertex.entry_point as u64);
    if let Some(geometry) = geometry {
        hash = mix(mix(mix(hash, 1), geometry.fingerprint()), geometry.entry_point as u64);
    }
    let arrays = REG_ATTRIBUTE_BASE..=REG_INDEX_ARRAY;
    let others = [
        REG_VERTEX_COUNT,
        REG_VERTEX_OFFSET,
        REG_PRIMITIVE_CONFIG,
        REG_GEOSTAGE_CONFIG,
        REG_COLOR_BUFFER_ADDRESS,
        REG_DEPTH_BUFFER_ADDRESS,
        REG_TEXTURE0_ADDRESS,
    ];
    for register in arrays.chain(others) {
        hash = mix(hash, registers[register] as u64);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registers(vertices: u32) -> Vec<u32> {
        let mut registers = vec![0; 0x300];
        registers[REG_VERTEX_COUNT] = vertices;
        registers
    }

    fn unit(x: f32) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
        unit.float_uniforms[1] = [0.0, 1.0, 0.0, 2.0];
        unit
    }

    #[test]
    fn draws_match_the_frame_before_in_order() {
        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw(&registers(3), &unit(0.0), None, true).is_none(), "nothing before");
        assert!(interpolation.draw(&registers(3), &unit(4.0), None, true).is_none());
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true).is_none());
        let first = interpolation.frame_done();
        assert_eq!(first, Matches { draws: 3, matched: 0, moved: 0, jumped: 0, jumping: 0 });
        assert!(!first.smooth());

        let between = interpolation.draw(&registers(3), &unit(0.5), None, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.25]);
        assert_eq!(between[1], [0.0, 1.0, 0.0, 2.0]);
        interpolation.give_back(between);
        let between = interpolation.draw(&registers(3), &unit(4.2), None, true).expect("the second matches the second");
        assert!((between[0][3] - 4.1).abs() < 1e-6);
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true).is_none(), "stayed");
        assert!(interpolation.draw(&registers(9), &unit(1.0), None, true).is_none(), "new");
        let second = interpolation.frame_done();
        assert_eq!(second, Matches { draws: 4, matched: 3, moved: 2, jumped: 0, jumping: 0 });
        assert!(second.smooth());
    }

    #[test]
    fn a_shared_uniform_that_jumps_stays_as_the_frame_has_it() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12) | 1;
        program.program[2] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[3] = 0x22 << 26;
        program.descriptors[0] = 0x8 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.descriptors[1] = 0x4 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, shared: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[20] = [shared, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        for (x, shared) in [(0.0, 0.3), (0.1, 5.0)] {
            if let Some(between) = interpolation.draw(&registers, &at(x, shared), None, true) {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        let between = interpolation.draw(&registers, &at(0.2, -5.0), None, true).expect("its place moved");
        assert!((between[0][3] - 0.15).abs() < 1e-6);
        assert_eq!(between[20][0], -5.0, "the shared one as the frame has it");
        interpolation.give_back(between);
        assert_eq!(interpolation.frame_done().jumped, 0);
        assert!(interpolation.draw(&registers, &at(0.2, 6.0), None, true).is_none(), "only the shared one changed, and jumped");
    }

    #[test]
    fn going_on_as_before_moves_however_fast() {
        let mut interpolation = Interpolation::default();
        let mut moved = Vec::new();
        for x in [-16.3, -5.7, 5.1, 16.2, 27.5] {
            let between = interpolation.draw(&registers(3), &unit(x), None, true);
            moved.push(between.is_some());
            if let Some(between) = between {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        assert_eq!(moved, [false, false, true, true, true], "nothing before, then the first move jumps");
    }

    #[test]
    fn a_shared_row_that_jumps_moves_with_its_block() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |t: f32, turn: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[20] = [0.9, 0.1 * t, -0.3, 10.1 + 1.3 * t];
            unit.float_uniforms[21] = [0.1 * t, 0.95, 0.2, 5.0];
            unit.float_uniforms[22] = [0.3, -0.2, turn, 7.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        for (t, turn) in [(0.0, 0.8), (1.0, 0.75)] {
            if let Some(between) = interpolation.draw(&registers, &at(t, turn), None, true) {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        let between = interpolation.draw(&registers, &at(2.0, -0.6), None, true).expect("the bone moved");
        assert!((between[20][3] - 12.05).abs() < 1e-5, "the steady rows halfway");
        assert!((between[22][2] - 0.075).abs() < 1e-6, "the row that jumped halfway too, not as the frame has it");
        interpolation.give_back(between);
        assert_eq!(interpolation.frame_done().jumped, 1, "and it counts as a jump");
    }

    #[test]
    fn draws_that_keep_jumping_count_apart() {
        let mut interpolation = Interpolation::default();
        let mut frame = |batch: f32, model: f32| {
            let batch = interpolation.draw(&registers(3), &unit(batch), None, true);
            let model = interpolation.draw(&registers(4), &unit(model), None, true);
            for between in [batch, model].into_iter().flatten() {
                interpolation.give_back(between);
            }
            interpolation.frame_done()
        };
        frame(0.0, 0.0);
        frame(5.0, 0.1);
        assert_eq!(frame(-5.0, 0.2), Matches { draws: 2, matched: 2, moved: 1, jumped: 0, jumping: 1 });
        let matches = frame(5.0, 0.3);
        assert!(matches.smooth() && matches.jumping == 1);
        assert_eq!(frame(-5.0, 9.0).jumped, 1, "the model jumped after moving");
        let mut interpolation = Interpolation::default();
        let jumps: Vec<(u32, u32)> = [0.0, 0.0, 5.0, 5.0, 10.0, 10.0, 15.0]
            .into_iter()
            .map(|x| {
                if let Some(between) = interpolation.draw(&registers(3), &unit(x), None, true) {
                    interpolation.give_back(between);
                }
                let matches = interpolation.frame_done();
                (matches.jumped, matches.jumping)
            })
            .collect();
        assert_eq!(jumps, [(0, 0), (0, 0), (1, 0), (0, 0), (0, 1), (0, 0), (0, 1)]);
    }

    #[test]
    fn draws_drawn_the_other_way_round_match_the_nearest() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(-3.7), None, true);
        interpolation.draw(&registers(3), &unit(3.7), None, true);
        interpolation.frame_done();
        let right = interpolation.draw(&registers(3), &unit(3.8), None, true).expect("the right eye");
        assert!((right[0][3] - 3.75).abs() < 1e-6);
        interpolation.give_back(right);
        let left = interpolation.draw(&registers(3), &unit(-3.6), None, true).expect("the left eye");
        assert!((left[0][3] + 3.65).abs() < 1e-6);
        interpolation.give_back(left);
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 2, moved: 2, jumped: 0, jumping: 0 });
    }

    #[test]
    fn jumps_are_not_drawn_in_between() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(100.0), None, true);
        interpolation.draw(&registers(4), &unit(0.0), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers(3), &unit(120.0), None, true).expect("a fifth of its distance");
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(4), &unit(1.0), None, true).is_none(), "a flag flipped");
        let matches = interpolation.frame_done();
        assert_eq!(matches, Matches { draws: 2, matched: 2, moved: 1, jumped: 1, jumping: 0 });
        assert!(!matches.smooth());
        interpolation.draw(&registers(3), &unit(200.0), None, true);
        assert_eq!(interpolation.frame_done().jumped, 1, "five sixths of its distance");
    }

    #[test]
    fn geometry_shaders_are_drawn_as_they_are() {
        let mut interpolation = Interpolation::default();
        let geometry = unit(0.0);
        interpolation.draw(&registers(3), &unit(0.0), Some(&geometry), true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers(3), &unit(0.2), None, true).is_none(), "no geometry stage");
        assert!(interpolation.draw(&registers(3), &unit(0.2), Some(&geometry), true).is_none());
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 1, moved: 0, jumped: 0, jumping: 0 });
    }

    #[test]
    fn only_what_places_the_vertices_moves() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (0x21 << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, sprite: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[1] = [sprite, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.0, 0.25), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4, 0.5), None, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.2]);
        assert_eq!(between[1], [0.5, 0.0, 0.0, 0.0], "the next sprite, not half of each");
        interpolation.give_back(between);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.4, 0.75), None, true).is_none(), "only the sprite changed");
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.6, 9.0), None, true).is_some(), "the sprite's jump does not count");
    }

    #[test]
    fn shared_uniforms_move_but_for_round_steps() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[20] = [1.0, 0.0, 0.0, x];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.25), None, true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.5), None, true).is_none(), "a step between round values");
        interpolation.frame_done();
        interpolation.draw(&registers, &at(0.3), None, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4), None, true).expect("a move");
        assert!((between[20][3] - 0.35).abs() < 1e-6);
    }
}
