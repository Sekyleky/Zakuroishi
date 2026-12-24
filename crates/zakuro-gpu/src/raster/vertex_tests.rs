//! the vertex work on the CPU, over a frame's worth of draws like titles'.

use super::tests::{float24, target_registers};
use super::*;

/// a frame's draws: count of them, of 20 to 2000 vertices, from three
/// arrays to six, of floats, shorts and bytes, lists and strips, half of
/// them skinned, most narrowed, and with some clipped.
fn frame_of_draws(count: usize) -> Vec<(Arc<Seen>, Arrays)> {
    const FULL: u32 = 0x1B;
    const END: u32 = 0x22 << 26;
    let descriptor = |mask: u32, a: u32, b: u32, c: u32| mask | a << 5 | b << 14 | c << 23;
    let op = |opcode: u32, destination: u32, index: u32, wide: u32, narrow: u32, descriptor: u32| {
        opcode << 26 | destination << 21 | index << 19 | wide << 12 | narrow << 7 | descriptor
    };
    let mad = |destination: u32, a: u32, wide: u32, c: u32, descriptor: u32| 0b111 << 29 | destination << 24 | a << 17 | wide << 10 | c << 5 | descriptor;
    let [add, dp3, dp4, mul, rsq, mova, mov] = [0, 1, 2, 8, 0xF, 0x12, 0x13];
    // one component each, then all from .x, all from .y, w from .w, the
    // second source's .x and .y, xy for the address registers
    let descriptors = [
        descriptor(8, FULL, FULL, FULL),
        descriptor(4, FULL, FULL, FULL),
        descriptor(2, FULL, FULL, FULL),
        descriptor(1, FULL, FULL, FULL),
        descriptor(14, FULL, FULL, FULL),
        descriptor(15, FULL, FULL, FULL),
        descriptor(15, 0x00, FULL, FULL),
        descriptor(15, 0x55, FULL, FULL),
        descriptor(1, 0xFF, FULL, FULL),
        descriptor(15, FULL, 0x00, FULL),
        descriptor(15, FULL, 0x55, FULL),
        descriptor(12, FULL, FULL, FULL),
        descriptor(14, FULL, FULL, 0x00),
    ];
    // the model's rows from c0, the constants in c7 to c9, the view's from
    // c10, the projection's from c20, the coordinates' from c30, the bones'
    // from c40
    let program = |skinned: bool| {
        let uniform = |c: u32| 0x20 + c;
        let mut program = vec![op(mul, 0x10, 0, uniform(7), 0x00, 6), op(mov, 0x10, 0, uniform(8), 0, 8), op(mul, 0x13, 0, uniform(7), 0x01, 7)];
        if skinned {
            program.extend([op(mova, 0, 0, 0x04, 0, 11), op(mul, 0x19, 0, uniform(7), 0x05, 7)]);
            for bone in 0..2 {
                program.extend((0..3).map(|row| op(dp4, 0x1A, 1 + bone, uniform(40 + row), 0x10, row)));
                program.extend((0..3).map(|row| op(dp3, 0x1B, 1 + bone, uniform(40 + row), 0x13, row)));
                program.extend(match bone {
                    0 => vec![op(mul, 0x11, 0, 0x1A, 0x19, 9), op(mul, 0x14, 0, 0x1B, 0x19, 9)],
                    _ => vec![
                        op(mul, 0x1A, 0, 0x1A, 0x19, 10),
                        op(add, 0x11, 0, 0x1A, 0x11, 5),
                        op(mul, 0x1B, 0, 0x1B, 0x19, 10),
                        op(add, 0x14, 0, 0x1B, 0x14, 5),
                    ],
                });
            }
        } else {
            program.extend((0..3).map(|row| op(dp4, 0x11, 0, uniform(row), 0x10, row)));
            program.extend((0..3).map(|row| op(dp3, 0x14, 0, uniform(row), 0x13, row)));
        }
        program.push(op(mov, 0x11, 0, uniform(8), 0, 8));
        program.extend((0..3).map(|row| op(dp4, 0x12, 0, uniform(10 + row), 0x11, row)));
        program.push(op(mov, 0x12, 0, uniform(8), 0, 8));
        program.extend((0..4).map(|row| op(dp4, 0x00, 0, uniform(20 + row), 0x12, row)));
        // the normal in the view, made one long, and the quaternion half
        // way to it
        program.extend((0..3).map(|row| op(dp3, 0x15, 0, uniform(10 + row), 0x14, row)));
        program.extend([op(dp3, 0x16, 0, 0x15, 0x15, 5), op(rsq, 0x16, 0, 0x16, 0, 5), op(mul, 0x15, 0, 0x15, 0x16, 5)]);
        program.extend([op(add, 0x16, 0, uniform(8), 0x15, 5), op(mov, 0x01, 0, 0x15, 0, 5), op(mul, 0x01, 0, uniform(8), 0x16, 3)]);
        program.extend([op(mul, 0x12 + 5, 0, uniform(9), 0x02, 5), mad(0x02, 0x15, uniform(8), 0x17, 5)]);
        program.extend((0..2).map(|row| op(dp4, 0x03, 0, uniform(30 + row), 0x03, row)));
        program.extend([op(mov, 0x04, 0, 0x12, 0, 5), END]);
        program
    };
    let units = [false, true].map(|skinned| {
        let mut unit = ShaderUnit::new();
        unit.descriptors[..descriptors.len()].copy_from_slice(&descriptors);
        let program = program(skinned);
        unit.program[..program.len()].copy_from_slice(&program);
        let row = |i: usize, off: f32| std::array::from_fn(|k| if k == i { 1.0 } else { off * (k + i) as f32 });
        for (at, rows) in [(0, 3), (10, 3), (20, 4), (30, 2)] {
            for i in 0..rows {
                unit.float_uniforms[at + i] = row(i, 0.01);
            }
        }
        for i in 0..54 {
            unit.float_uniforms[40 + i] = row(i % 3, 0.0005 * (i / 3) as f32);
        }
        // seen from in front, z from the near end to the far one
        unit.float_uniforms[12] = [0.0, 0.0, 1.0, -3.0];
        unit.float_uniforms[22] = [0.0, 0.0, 0.5, 0.0];
        unit.float_uniforms[23] = [0.0, 0.0, -1.0, 0.0];
        unit.float_uniforms[7] = [1.0, 1.0 / 127.0, 0.5, 1.0];
        unit.float_uniforms[8] = [0.5, 0.5, 0.5, 1.0];
        unit.float_uniforms[9] = [1.0 / 255.0; 4];
        unit.prepare();
        unit
    });
    let mut seed = 77u32;
    let mut random = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 8
    };
    let draw = |draw: usize| {
        let skinned = draw % 2 == 1;
        let vertices = (20.0 * 100f32.powf((random() & 0xFFFF) as f32 / 65535.0)) as u32;
        let mut unit = units[skinned as usize].clone();
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(120.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(200.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 240 | 399 << 12 | 1 << 24;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4;
        registers[REG_FACE_CULLING] = 1 + random() % 2;
        registers[REG_SHADER_OUTPUT_TOTAL] = 5;
        let outputs = [0x0302_0100, 0x0706_0504, 0x0B0A_0908, 0x1F1F_0D0C, 0x1F14_1312];
        registers[REG_SHADER_OUTPUT_MAP..REG_SHADER_OUTPUT_MAP + 5].copy_from_slice(&outputs);
        registers[REG_VS_OUTPUT_MASK] = 0b11111;
        // the position in floats or shorts, the normal, the color, the
        // coordinates, the bones' first uniforms and their weights
        let formats = [if draw % 3 == 0 { (2, 3) } else { (3, 3) }, (0, 3), (1, 4), (2, 2), (1, 2), (1, 2)];
        let count = if skinned { 6 } else { 3 + draw / 2 % 2 };
        let packed = formats.iter().enumerate().fold(0u64, |packed, (i, &(ty, count))| packed | (((count - 1) << 2 | ty) as u64) << (i * 4));
        registers[REG_ATTRIBUTE_FORMAT_LOW] = packed as u32;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = (packed >> 32) as u32;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = count as u32 - 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x54_3210;
        let width = 4 + random() % 28;
        let used = vertices.div_ceil(width).max(2) * width;
        let mut arrays = Vec::new();
        for (i, &(ty, components)) in formats.iter().enumerate().take(count) {
            let size = component_size(ty) * components;
            registers[REG_ATTRIBUTE_LOADER + i * 3 + 1] = i as u32;
            registers[REG_ATTRIBUTE_LOADER + i * 3 + 2] = size << 16 | 1 << 28;
            let mut array = Vec::with_capacity((used * size) as usize);
            for v in 0..used {
                let across = |at: u32, of: u32| at as f32 / of as f32 * 5.0 - 2.5;
                let place = [across(v % width, width), across(v / width, used / width), (random() % 100) as f32 * 0.032 - 1.4];
                for component in 0..components as usize {
                    match (i, ty) {
                        (0, 3) => array.extend(place[component].to_le_bytes()),
                        (0, _) => array.extend(((place[component] * 100.0) as i16).to_le_bytes()),
                        (3, _) => array.extend((random() as i16).to_le_bytes()),
                        (4, _) => array.push((random() % 18 * 3) as u8),
                        (5, _) => array.push([80, 47][component]),
                        _ => array.push(random() as u8),
                    }
                }
            }
            arrays.push(array);
        }
        if draw % 3 == 0 {
            unit.float_uniforms[7][0] = 0.01;
        }
        if draw % 10 == 4 {
            // near enough to reach behind the viewer
            unit.float_uniforms[12][3] = -1.0;
        }
        // a strip a row, joined by triangles without a size, or lists of
        // squares
        let strip = draw % 4 == 3;
        registers[REG_PRIMITIVE_CONFIG] = (strip as u32) << 8;
        let mut indices = Vec::new();
        for first in (0..used - width).step_by(width as usize) {
            if strip {
                indices.push(first);
                indices.extend((first..first + width).flat_map(|v| [v, v + width]));
                indices.push(first + 2 * width - 1);
            } else {
                indices.extend((first..first + width - 1).flat_map(|v| [v, v + 1, v + width, v + 1, v + width + 1, v + width]));
            }
        }
        let plan = InputPlan::new(&registers, &VertexLayout::read(&registers), &[shader::ZERO; 16]);
        let seen = Seen {
            vertex_shader: unit.for_draw(),
            geometry_shader: None,
            fixed_attributes: [shader::ZERO; 16],
            view: Some(if draw % 5 == 0 { (1.0, 1.0) } else { (0.75, 1.0) }),
            registers: registers.into(),
        };
        let count = indices.len() as u32;
        let indices = Some((indices.iter().flat_map(|&i| (i as u16).to_le_bytes()).collect(), true));
        (Arc::new(seen), Arrays { plan, indices, first: 0, count, low: 0, arrays })
    };
    (0..count).map(draw).collect()
}

/// how long the vertex work of a frame's draws takes on one thread. a
/// measurement, run on its own with --release --ignored --nocapture.
#[test]
#[ignore]
fn vertex_frame_speed() {
    let draws = frame_of_draws(300);
    let vertices: usize = draws.iter().map(|(_, arrays)| arrays.arrays[0].len() / arrays.plan.loaders[0].stride as usize).sum();
    let mut prepared: Vec<_> = draws.iter().filter_map(|(seen, arrays)| prepare(seen, Fetched::Arrays(Box::new(arrays.clone())))).collect();
    let sum = |of: fn(&Placement) -> usize| prepared.iter().map(|p| of(&p.placement)).sum::<usize>();
    eprintln!(
        "vertex_frame_speed: {vertices} vertices, {} triangles, {} drawn, {} clipped away, {} culled",
        sum(|p| p.triangles),
        sum(|p| p.indices.len() / 3),
        sum(|p| p.clipped_away as usize),
        sum(|p| p.culled as usize)
    );
    prepared.clear();
    let mut times: Vec<_> = (0..201)
        .map(|_| {
            let jobs: Vec<_> = draws.iter().map(|(seen, arrays)| (seen, Fetched::Arrays(Box::new(arrays.clone())))).collect();
            let start = std::time::Instant::now();
            for (seen, fetched) in jobs {
                std::hint::black_box(prepare(seen, fetched));
            }
            start.elapsed()
        })
        .collect();
    times.sort();
    eprintln!("vertex_frame_speed: {:?} a frame, median of 201, {:?} the tenth best", times[100], times[10]);
}

/// how long a walk through a frame's draws takes that has 20 us of its own
/// to do for each, and how much of it it waits, the pool doing the vertex
/// work. a measurement, run on its own as vertex_frame_speed is, with
/// RAYON_NUM_THREADS=3 as a phone has it.
#[test]
#[ignore]
fn vertex_wait_speed() {
    let draws = frame_of_draws(300);
    let mut times: Vec<_> = (0..201)
        .map(|_| {
            let mut ahead: std::collections::VecDeque<_> = draws.iter().map(|(seen, arrays)| Some(Handed::new(seen.clone(), None, Fetched::Arrays(Box::new(arrays.clone()))))).collect();
            let start = std::time::Instant::now();
            let mut taking = std::time::Duration::ZERO;
            while let Some(handed) = ahead.pop_front().flatten() {
                let own = std::time::Instant::now();
                while own.elapsed().as_micros() < 20 {
                    std::hint::spin_loop();
                }
                let own = std::time::Instant::now();
                std::hint::black_box(handed.take(&ahead));
                taking += own.elapsed();
            }
            (start.elapsed(), taking)
        })
        .collect();
    times.sort();
    eprintln!("vertex_wait_speed: {:?} a frame, {:?} of it taking the vertex work, median of 201", times[100].0, times[100].1);
}

/// a walk that reaches a draw another thread is at does the draws ahead
/// that no thread started on meanwhile, and gets the draw once it is done.
#[test]
fn a_walk_that_waits_does_the_draws_ahead() {
    let [first, second] = <[_; 2]>::try_from(frame_of_draws(2)).ok().expect("two draws").map(|(seen, arrays)| {
        let state = Mutex::new(Work::Waiting(Fetched::Arrays(Box::new(arrays))));
        Handed { seen, writes: None, job: Arc::new(Job { state, done: Condvar::new() }) }
    });
    let Work::Waiting(fetched) = std::mem::replace(&mut *first.job.state.lock().unwrap(), Work::Running) else { unreachable!() };
    let (seen, job, after) = (first.seen.clone(), first.job.clone(), second.job.clone());
    let other = std::thread::spawn(move || {
        // done only after the draw ahead, which only the walk can do
        while !matches!(*after.state.lock().unwrap(), Work::Done(_)) {
            std::thread::yield_now();
        }
        *job.state.lock().unwrap() = Work::Done(prepare(&seen, fetched));
        job.done.notify_all();
    });
    let ahead = VecDeque::from([None, Some(second)]);
    assert!(first.take(&ahead).flatten().is_some());
    other.join().unwrap();
}

/// a draw's vertex work a vertex at a time, what prepare has to give.
fn prepare_one_by_one(seen: &Seen, fetched: Fetched) -> Option<(Vec<Vertex>, Placement)> {
    let registers = &seen.registers[..];
    let viewport = viewport(registers)?;
    let (inputs, order) = match fetched {
        Fetched::Inputs(inputs, order) => (inputs, order),
        Fetched::Arrays(arrays) => {
            // each vertex named once, in the order they come
            let index = |i: u32| match &arrays.indices {
                Some((bytes, true)) => u16::from_le_bytes([bytes[2 * i as usize], bytes[2 * i as usize + 1]]) as u32,
                Some((bytes, false)) => bytes[i as usize] as u32,
                None => arrays.first + i,
            };
            let mut unique = Vec::new();
            let mut order = Vec::new();
            for vertex in (0..arrays.count).map(index) {
                let place = unique.iter().position(|&named| named == vertex).unwrap_or_else(|| {
                    unique.push(vertex);
                    unique.len() - 1
                });
                order.push(place as u32);
            }
            let mut inputs = Vec::new();
            arrays.plan.decode(&arrays.arrays, arrays.low, &unique, &mut inputs);
            (inputs, arrays.indices.is_some().then_some(order))
        }
    };
    let outputs = inputs.iter().map(|&input| {
        let mut state = shader::ShaderState::new();
        state.input = input;
        shader::run(&seen.vertex_shader, &mut state);
        state.output
    });
    let (map, mask) = (read_output_map(registers), registers[REG_VS_OUTPUT_MASK]);
    let (shaded, order): (Vec<Vertex>, _) = match &seen.geometry_shader {
        Some(unit) => {
            let outputs: Vec<_> = outputs.map(|outputs| pack_outputs(&outputs, mask)).collect();
            let count = order.as_ref().map_or(outputs.len(), Vec::len);
            let outputs = (0..count).map(|i| outputs[order.as_ref().map_or(i, |order| order[i] as usize)]);
            (geometry_stage(registers, unit, &map, outputs, usize::MAX), None)
        }
        None => {
            let plan = VertexPlan::new(&map, mask);
            (outputs.map(|outputs| plan.vertex(&outputs)).collect(), order)
        }
    };
    let placement = place_one_by_one(registers, &shaded, order.as_deref(), viewport, seen.view);
    Some((shaded, placement))
}

/// place a vertex and a triangle at a time, what place has to give.
fn place_one_by_one(registers: &[u32], shaded: &[Vertex], order: Option<&[u32]>, viewport: (f32, f32, f32, f32), kept: Option<View>) -> Placement {
    let narrowed: Vec<Vertex>;
    let shaded = match narrows(registers, viewport, kept) {
        Some((x, y)) => {
            narrowed = shaded.iter().map(|&v| if v.clip[3] == 1.0 { v } else { Vertex { clip: [v.clip[0] * x, v.clip[1] * y, v.clip[2], v.clip[3]], ..v } }).collect();
            &narrowed[..]
        }
        None => shaded,
    };
    // GPUREG_PRIMITIVE_CONFIG bits [9:8], 0 = triangle list, 1 = strip,
    // 2 = fan, 3 = whatever the geometry shader emitted, which is a list.
    let topology = (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3;
    // GPUREG_FACECULLING_CONFIG, 0 keeps everything, 1 keeps triangles
    // wound clockwise and 2 counter-clockwise, as seen with y pointing up.
    let cull_mode = registers[REG_FACE_CULLING] & 0x3;
    // which of the vertices made each vertex of the draw is
    let at = |i: usize| order.map_or(i, |order| order[i] as usize);
    let triangle_indices = assemble(topology, order.map_or(shaded.len(), <[u32]>::len));
    // on a buffer upside down the window's rows run from its top, and the
    // triangles that turns over cull as they would the right way up
    let flip = upside_down(registers).then(|| buffer_size(registers, viewport).1 as f32);
    let to_window = |vertex: &Vertex| {
        to_screen(vertex, viewport).map(|screen| match flip {
            Some(height) => Screen { y: height - screen.y, ..screen },
            None => screen,
        })
    };

    let triangles = triangle_indices.len();
    let mut clipped_away = 0u32;
    let mut culled = 0u32;
    const OUTSIDE: u32 = u32::MAX;
    let mut placed: Vec<Screen> = Vec::with_capacity(shaded.len());
    let slots: Vec<u32> = shaded
        .iter()
        .map(|vertex| match inside(vertex).then(|| to_window(vertex)).flatten() {
            Some(screen) => {
                placed.push(screen);
                placed.len() as u32 - 1
            }
            None => OUTSIDE,
        })
        .collect();
    let mut indices: Vec<u32> = Vec::with_capacity(triangles * 3);
    let culls = |p: &Screen, q: &Screen, r: &Screen| {
        let counter_clockwise = (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x) > 0.0;
        cull_mode != 0 && (counter_clockwise != flip.is_some()) == (cull_mode == 1)
    };
    let (mut polygon, mut spare, mut screen) = (Vec::new(), Vec::new(), Vec::new());
    for (ia, ib, ic) in triangle_indices {
        let (a, b, c) = (at(ia), at(ib), at(ic));
        let [sa, sb, sc] = [slots[a], slots[b], slots[c]];
        if sa != OUTSIDE && sb != OUTSIDE && sc != OUTSIDE {
            if culls(&placed[sa as usize], &placed[sb as usize], &placed[sc as usize]) {
                culled += 1;
            } else {
                indices.extend([sa, sb, sc]);
            }
            continue;
        }
        clip_triangle([shaded[a], shaded[b], shaded[c]], &mut polygon, &mut spare);
        screen.clear();
        screen.extend(polygon.iter().filter_map(to_window));
        if screen.len() < 3 || screen.len() != polygon.len() {
            clipped_away += 1;
            continue;
        }
        if culls(&screen[0], &screen[1], &screen[2]) {
            culled += 1;
            continue;
        }
        let first = placed.len() as u32;
        placed.extend_from_slice(&screen);
        for i in 1..screen.len() as u32 - 1 {
            indices.extend([first, first + i, first + i + 1]);
        }
    }
    Placement { placed, indices, triangles, clipped_away, culled }
}

/// numbers the same every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }

    /// a coordinate about the volume's, now and then on a side of it, or no
    /// number.
    fn float(&mut self) -> f32 {
        match self.below(60) {
            0 => 0.0,
            1 => -0.0,
            2 => 1.0,
            3 => -1.0,
            4 => f32::INFINITY,
            5 => f32::NAN,
            6 => 1e-9,
            7 => -1.000001,
            _ => (self.next() as f32 / u32::MAX as f32 * 2.0 - 0.5) * 2.0 - 1.0,
        }
    }
}

/// a draw of arrays laid out anyhow, of any types, with vertices named
/// anyhow, in lists, strips and fans, through a shader that moves its
/// inputs to its outputs and works a little with them, a geometry shader
/// after it at times.
fn random_draw(random: &mut Random) -> (Seen, Arrays) {
    const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
    let op = |opcode: u32, destination: u32, wide: u32, narrow: u32, descriptor: u32| opcode << 26 | destination << 21 | wide << 12 | narrow << 7 | descriptor;
    let (add, dp4, mul, mov, end) = (0, 2, 8, 0x13, 0x22 << 26);
    let mut unit = ShaderUnit::new();
    for (i, descriptor) in unit.descriptors.iter_mut().enumerate() {
        *descriptor = [0xF, 1 << (i % 4)][(i >= 4) as usize] | IDENTITY;
    }
    // the position from the first inputs, z brought into the volume
    let mut program = vec![op(mul, 0x10, 0x20, 0, 0), op(add, 0x00, 0x21, 0x10, 0)];
    // one of 300, for the compiled code of other tests not to be let go of
    let mut pick = Random(0x9E37_79B9 * (1 + random.below(300) as u64));
    for output in 1..6 {
        program.push(match pick.below(4) {
            0 => op(mov, output, pick.below(8), 0, 0),
            1 => op(add, output, 0x22 + pick.below(4), pick.below(8), 0),
            2 => op(mul, output, 0x22 + pick.below(4), pick.below(8), 4 + pick.below(8)),
            _ => op(dp4, output, 0x22 + pick.below(4), pick.below(8), pick.below(8)),
        });
    }
    program.push(end);
    unit.program[..program.len()].copy_from_slice(&program);
    let w = [0.0, 1.0][random.below(2) as usize];
    unit.float_uniforms[0] = [1.0, 1.0, 0.5, w];
    unit.float_uniforms[1] = [0.0, 0.0, -0.25, 1.0 - w];
    for uniform in &mut unit.float_uniforms[2..6] {
        *uniform = std::array::from_fn(|_| random.float());
    }
    unit.prepare();

    let mut registers = target_registers();
    registers[REG_VIEWPORT_WIDTH] = float24([4.0, 120.0][random.below(2) as usize]);
    registers[REG_VIEWPORT_HEIGHT] = float24([4.0, 200.0][random.below(2) as usize]);
    registers[REG_VIEWPORT_XY] = random.below(20) | random.below(20) << 16;
    registers[REG_FRAMEBUFFER_DIMENSIONS] = 240 | 399 << 12 | random.below(2) << 24;
    registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | random.below(2) | 4 << 4;
    registers[REG_FACE_CULLING] = random.below(4);
    registers[REG_PRIMITIVE_CONFIG] = random.below(4) << 8;
    registers[REG_SHADER_OUTPUT_TOTAL] = 1 + random.below(7);
    registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
    for word in &mut registers[REG_SHADER_OUTPUT_MAP + 1..=REG_SHADER_OUTPUT_MAP_END] {
        *word = u32::from_le_bytes(std::array::from_fn(|_| if random.one_in(5) { 0x1F } else { 4 + random.below(20) as u8 }));
    }
    registers[REG_VS_OUTPUT_MASK] = [0, 0x3F, 0b110111][random.below(3) as usize];
    let geometry = random.one_in(6);
    if geometry {
        // a vertex an invocation, or three, giving the triangle back
        registers[REG_GEOSTAGE_CONFIG] = 2;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_VS_OUTPUT_TOTAL] = 1;
        registers[REG_GS_BLOCK + SHADER_INPUT_CONFIG] = 5;
        registers[REG_GS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x54_3210;
        registers[REG_GS_BLOCK + SHADER_OUTPUT_MASK] = 0b11;
        registers[REG_PRIMITIVE_CONFIG] = 3 << 8;
    }
    let geometry_shader = geometry.then(|| {
        let setemit = |vertex: u32, primitive: bool| 0x2B << 26 | vertex << 24 | (primitive as u32) << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mut program = Vec::new();
        for vertex in 0..3 {
            program.extend([setemit(vertex, vertex == 2), op(mov, 0, vertex * 2, 0, 0), op(mov, 1, vertex * 2 + 1, 0, 0), 0x2A << 26]);
        }
        program.push(end);
        unit.program[..program.len()].copy_from_slice(&program);
        unit.prepare();
        unit
    });

    // the arrays, one or more attributes and padding in each, the fixed
    // attributes in between
    let attributes = 1 + random.below(8);
    let mut fixed_attributes = [shader::ZERO; 16];
    fixed_attributes.iter_mut().flatten().for_each(|value| *value = random.float());
    let mut formats = 0u64;
    for attribute in 0..attributes {
        // the position in floats mostly
        let (ty, count) = if attribute == 0 && !random.one_in(4) { (3, 2 + random.below(3)) } else { (random.below(4), 1 + random.below(4)) };
        formats |= (((count - 1) << 2 | ty) as u64) << (attribute * 4);
    }
    let mut given: Vec<u32> = (0..attributes).filter(|&attribute| attribute == 0 || !random.one_in(6)).collect();
    let fixed = (0..attributes).filter(|attribute| !given.contains(attribute) && !random.one_in(3)).fold(0, |mask, attribute| mask | 1 << attribute);
    registers[REG_ATTRIBUTE_FORMAT_LOW] = formats as u32;
    registers[REG_ATTRIBUTE_FORMAT_HIGH] = (formats >> 32) as u32 & 0xFFFF | fixed << 16;
    registers[REG_VS_NUM_INPUT_ATTRIBUTES] = attributes - 1;
    registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = if random.one_in(3) { 0x7654_3210 ^ random.below(8) << 28 } else { 0x7654_3210 };
    let mut loader = 0;
    while !given.is_empty() {
        let mut components = 0u32;
        let mut count = 0;
        for attribute in given.drain(..(1 + random.below(3) as usize).min(given.len())) {
            components |= attribute << (count * 4);
            count += 1;
            if random.one_in(4) {
                components |= (12 + random.below(2)) << (count * 4);
                count += 1;
            }
        }
        registers[REG_ATTRIBUTE_LOADER + loader * 3 + 1] = components;
        registers[REG_ATTRIBUTE_LOADER + loader * 3 + 2] = count << 28;
        loader += 1;
    }
    let sizes: Vec<(usize, u32)> = VertexLayout::read(&registers).loaders.iter().map(|loader| (loader.index, loader.size)).collect();
    for (index, size) in sizes {
        registers[REG_ATTRIBUTE_LOADER + index * 3 + 2] |= (size + random.below(3) * 4) << 16;
    }
    let plan = InputPlan::new(&registers, &VertexLayout::read(&registers), &fixed_attributes);

    let (low, span, count) = (random.below(50), 1 + random.below(60), 1 + random.below(100));
    let (indices, first, high) = match random.below(3) {
        0 => (None, low, low + count - 1),
        kind => {
            // the first and the last of them named, and any between
            let indices: Vec<u32> = (0..count + 2).map(|i| [low, low + span - 1].get(i as usize).copied().unwrap_or_else(|| low + random.below(span))).collect();
            let bytes = match kind {
                1 => indices.iter().map(|&i| i as u8).collect(),
                _ => indices.iter().flat_map(|&i| (i as u16).to_le_bytes()).collect(),
            };
            (Some((bytes, kind == 2)), 0, low + span - 1)
        }
    };
    let count = if indices.is_some() { count + 2 } else { count };
    // floats where the vertices have some, any bytes are anything else
    let arrays = plan
        .loaders
        .iter()
        .map(|loader| {
            let len = ((high - low) * loader.stride + loader.size) as usize;
            let mut bytes: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
            for vertex in 0..=(high - low) {
                for field in loader.fields.iter().filter(|field| field.ty == 3) {
                    for component in 0..field.count {
                        let at = (vertex * loader.stride + field.offset + component * 4) as usize;
                        bytes[at..at + 4].copy_from_slice(&random.float().to_le_bytes());
                    }
                }
            }
            bytes
        })
        .collect();
    let view = Some([(1.0, 1.0), (0.75, 1.0), (0.6, 0.8)][random.below(3) as usize]);
    let seen = Seen { registers: registers.into(), vertex_shader: unit, geometry_shader, fixed_attributes, view };
    (seen, Arrays { plan, indices, first, count, low, arrays })
}

/// draws of every kind come out of prepare as they do a vertex and a
/// triangle at a time: the same vertices, on the screen the same, the same
/// triangles in the same order.
#[test]
fn draws_are_prepared_as_one_vertex_at_a_time() {
    let bits = |values: &[f32]| values.iter().map(|v| if v.is_nan() { u32::MAX } else { v.to_bits() }).collect::<Vec<_>>();
    let screen = |v: &Screen| {
        let texcoords = v.texcoords_over_w.as_flattened();
        bits(&[&[v.x, v.y, v.z, v.inv_w][..], &v.color_over_w, texcoords, &v.quaternion_over_w, &v.view_over_w, &[v.texcoord0_w_over_w]].concat())
    };
    let mut random = Random(11);
    let (mut drawn, mut clipped, mut culled) = (0, 0, 0);
    let draws = (0..3000).map(|_| random_draw(&mut random)).collect::<Vec<_>>();
    let of_a_frame = frame_of_draws(12).into_iter().map(|(seen, arrays)| (Arc::into_inner(seen).expect("ours"), arrays));
    for (case, (seen, arrays)) in draws.into_iter().chain(of_a_frame).enumerate() {
        let (shaded, expected) = prepare_one_by_one(&seen, Fetched::Arrays(Box::new(arrays.clone()))).expect("a viewport");
        let got = prepare(&seen, Fetched::Arrays(Box::new(arrays))).expect("a viewport");
        assert_eq!(got.shaded.count, shaded.len(), "draw {case}");
        for (i, vertex) in shaded.iter().enumerate() {
            assert_eq!(bits(&got.shaded.vertex(i).values()), bits(&vertex.values()), "draw {case}, vertex {i}");
        }
        let got = &got.placement;
        assert_eq!((got.triangles, got.clipped_away, got.culled), (expected.triangles, expected.clipped_away, expected.culled), "draw {case}");
        assert_eq!(got.indices, expected.indices, "draw {case}");
        assert_eq!(got.placed.len(), expected.placed.len(), "draw {case}");
        for (i, (got, expected)) in got.placed.iter().zip(&expected.placed).enumerate() {
            assert_eq!(screen(got), screen(expected), "draw {case}, placed {i}");
        }
        drawn += got.indices.len() / 3;
        clipped += got.clipped_away;
        culled += got.culled;
    }
    assert!(drawn > 10_000 && clipped > 1000 && culled > 1000, "too little of a kind to tell: {drawn} drawn, {clipped} clipped, {culled} culled");
}
