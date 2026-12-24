//! ambient occlusion, an option titles know nothing of: corners and contacts
//! of the top screen's 3D scene darken, once a frame, after the scene and
//! before what is drawn flat over it.
//!
//! a scene is the draws in perspective that test depth in a viewport the top
//! screen's shape, into one color and one depth buffer. it ends at the first
//! draw into the same colors that is none of those, at a fill of its depth,
//! where a draw reads it as a texture or where a display transfer takes it.
//! wherever that is not certain the frame goes without: a depth buffer that
//! was not cleared since its last scene, by a fill or by a draw that writes
//! it whatever it holds, which could darken a picture twice, two depth maps in
//! one scene, a w-buffer.

use super::*;

/// samples around each pixel in the high byte and the strength in percent,
/// 0 for off.
static WANTED: AtomicU32 = AtomicU32::new(0);

/// see raster::set_ambient_occlusion.
pub(in crate::raster) fn set_ambient_occlusion(samples: u32, strength: u32) {
    WANTED.store(samples.min(32) << 8 | strength.min(100), Ordering::Relaxed);
}

const SPIRV: &[u8] = include_bytes!("../../../shaders/occlusion.comp.spv");
/// the push constants, words.
const WORDS: usize = 14;
/// the fog table's bytes.
const HAZE: u64 = (fog::ENTRIES * 8) as u64;

/// the scene being drawn into a color buffer.
struct Scene {
    /// the color and the depth buffer, their address, width and height.
    color: (u32, u32, u32),
    depth: (u32, u32, u32),
    /// a depth's nearness is it times the first plus the second.
    nearness: [f32; 2],
    /// which way it keeps the nearer surface.
    compare: u32,
    /// the pixels it is drawn in, left, bottom, right and top, and those as
    /// rows of memory.
    area: [i32; 4],
    rows: (u32, u32),
    fog: Option<Fog>,
    /// it has its occlusion or goes without, until the frame's end.
    done: bool,
}

/// the fog a scene's draws mixed in.
struct Fog {
    color: u32,
    /// the table is read from the far end.
    flip: bool,
    table: [[f32; 2]; fog::ENTRIES],
}

impl Fog {
    fn of(draw: &Draw) -> Option<Fog> {
        draw.fog.then(|| Fog {
            color: draw.registers[fog::REG_COLOR],
            flip: draw.registers[fog::REG_MODE] & 1 << 16 != 0,
            table: *draw.fog_table.entries(),
        })
    }
}

pub(super) struct Occlusion {
    samples: u32,
    strength: f32,
    compute: Option<Compute>,
    /// how open each point is, for the largest buffer so far.
    open: Option<(Image, u32, u32)>,
    scenes: Vec<Scene>,
    /// memory filled, or depth drawn over, and not drawn a scene's depth into
    /// since, as address and length.
    filled: Vec<(u32, u32)>,
    /// transfers since a scene last had it.
    idle: u32,
    /// views and images batches up to the one named may still read.
    retired: Vec<(u64, vk::ImageView, Option<Image>)>,
    /// how many times it ran and the scene transferred last, for the tests.
    ran: u32,
    #[cfg(test)]
    last: Option<Scene>,
}

impl Occlusion {
    /// when the option is on and the GPU samples the depth format.
    pub(super) fn wanted(instance: &ash::Instance, device: vk::PhysicalDevice, depth_format: vk::Format) -> Option<Occlusion> {
        let wanted = WANTED.load(Ordering::Relaxed);
        (wanted >> 8 != 0 && wanted & 0xFF != 0).then(|| Occlusion::new(wanted >> 8, wanted & 0xFF)).filter(|_| {
            // SAFETY: the physical device came from this instance
            let features = unsafe { instance.get_physical_device_format_properties(device, depth_format) }.optimal_tiling_features;
            features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
        })
    }

    pub(super) fn new(samples: u32, strength: u32) -> Occlusion {
        Occlusion {
            samples,
            strength: strength as f32 / 100.0,
            compute: None,
            open: None,
            scenes: Vec::new(),
            filled: Vec::new(),
            idle: 0,
            retired: Vec::new(),
            ran: 0,
            #[cfg(test)]
            last: None,
        }
    }

    /// memory holds nothing of an earlier picture's depth any more.
    fn cleared(&mut self, addr: u32, len: u32) {
        self.filled.retain(|&entry| entry != (addr, len));
        if self.filled.len() >= 32 {
            self.filled.remove(0);
        }
        self.filled.push((addr, len));
    }

    /// memory is not what it was, no scene goes on.
    pub(super) fn forget(&mut self) {
        self.scenes.clear();
        self.filled.clear();
    }
}

/// the depth map and the compare of a scenery draw as what makes nearness of
/// a depth, 1 near and 0 far, none where they do not tell.
fn nearness(map: DepthMap, compare: u32) -> Option<[f32; 2]> {
    if map.w_buffer || !map.scale.is_finite() || map.scale.abs() < 1e-3 {
        return None;
    }
    // z over w runs from -1 to 0, and the draws keep the nearer surface
    let greater = match compare {
        4 | 5 => false,
        6 | 7 => true,
        _ => return None,
    };
    let (factor, step) = (1.0 / map.scale, map.offset / map.scale);
    Some(match greater == (map.scale < 0.0) {
        true => [-factor, step],
        false => [factor, 1.0 - step],
    })
}

/// whether a draw is in perspective, going by its first vertex, which the
/// GPU's vertex shader tells flat draws by too: their w is 1.
fn in_perspective<M: GpuMemory>(memory: &mut M, geometry: &Geometry) -> bool {
    let shading = match geometry {
        Geometry::Placed { vertices, .. } => return vertices.first().is_some_and(|vertex| vertex.inv_w != 1.0),
        Geometry::Shaded(shading) => shading,
    };
    let mut state = crate::shader::ShaderState::new();
    match shading.inputs {
        Inputs::Decoded(decoded) => match decoded.first() {
            Some(input) => state.input = *input,
            None => return false,
        },
        Inputs::Raw(raw) => {
            state.input = raw.defaults;
            for (register, field) in raw.fields.iter().enumerate() {
                let Some(field) = field else { continue };
                let size = super::super::component_size(field.ty);
                for i in 0..field.count.min(4) {
                    let mut bytes = [0; 4];
                    memory.read(raw.arrays[field.array].0 + field.offset + i * size, &mut bytes[..size as usize]);
                    state.input[register][i as usize] = super::super::component(&bytes, field.ty);
                }
            }
        }
    }
    crate::shader::run(shading.unit, &mut state);
    let w = shading.semantics[3];
    w < MISSING.min(ZERO) && state.output[w as usize / 4][w as usize % 4] != 1.0
}

impl Hardware {
    /// what the images of scenes are used for besides, when the option is on.
    pub(super) fn occlusion_usage(&self, kind: Kind) -> vk::ImageUsageFlags {
        match kind {
            Kind::Depth(_) if self.occlusion.is_some() => vk::ImageUsageFlags::SAMPLED,
            _ => vk::ImageUsageFlags::empty(),
        }
    }

    /// a draw is about to be recorded, into rows of the buffers of a height
    /// raised by that many: a scene begins, goes on or ends with it.
    pub(super) fn occlude_before<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw, (height, raise): (u32, i32), rows: (u32, u32)) {
        // the draw in between is part of what its own draw was
        if self.pass == Pass::Twin {
            return;
        }
        let Some(mut occlusion) = self.occlusion.take() else { return };
        // a scene the draw reads is done, what it makes of it goes on from
        // the finished one
        for drawn in draw.textures.iter().flatten().filter_map(|bound| bound.drawn) {
            self.finish_scenes(&mut occlusion, |scene| scene.color.0 != draw.target && within(drawn.addr, scene.color, 4));
        }
        let color = (draw.target, draw.width, height);
        let compare = draw.registers[REG_DEPTH_COLOR_MASK] >> 4 & 7;
        let scenery = draw.depth.is_some()
            && super::super::viewport(draw.registers).is_some_and(|viewport| super::super::narrows_by(0.5, 1.0, draw.registers, viewport).is_some())
            && in_perspective(memory, &draw.geometry);
        let at = occlusion.scenes.iter().position(|scene| scene.color == color);
        let writes_color = draw.registers[REG_COLOR_BUFFER_WRITE] != 0 && draw.registers[REG_DEPTH_COLOR_MASK] >> 8 & 0xF != 0;
        match (at, draw.depth.filter(|_| scenery)) {
            (Some(at), _) if occlusion.scenes[at].done => {}
            // a scene goes on
            (Some(at), Some((addr, _))) => {
                let scene = &mut occlusion.scenes[at];
                // some test the other way for a few draws, as Super Mario 3D
                // Land does, the depths mean what they did
                let same = match nearness(draw.depth_map, compare).and(nearness(draw.depth_map, scene.compare)) {
                    Some([factor, step]) => (factor / scene.nearness[0] - 1.0).abs() < 0.01 && (step - scene.nearness[1]).abs() < 0.02,
                    // those that only draw where others did
                    None => !draw.depth_map.w_buffer,
                };
                scene.done |= addr != scene.depth.0 || !same;
                scene.fog = scene.fog.take().or_else(|| Fog::of(draw));
            }
            // one ends, but for draws that change no colors
            (Some(_), None) if writes_color => self.finish_scenes(&mut occlusion, |scene| scene.color == color),
            // one begins, over depth cleared since the last
            (None, Some((addr, bytes))) => {
                let row = draw.width * bytes;
                let (start, end) = (addr + rows.0 * row, addr + rows.1 * row);
                let cleared = occlusion.filled.iter().any(|&(addr, len)| addr <= start && end <= addr + len);
                if let Some(nearness) = nearness(draw.depth_map, compare).filter(|_| cleared) {
                    occlusion.filled.retain(|&(addr, len)| addr + len <= start || end <= addr);
                    let [left, bottom, right, top] = draw.scissor;
                    occlusion.scenes.push(Scene {
                        color,
                        depth: (addr, draw.width, height),
                        nearness,
                        compare,
                        area: [left.max(0), bottom.max(0) + raise, right.min(draw.width as i32), top.min(draw.height as i32) + raise],
                        rows,
                        fog: Fog::of(draw),
                        done: false,
                    });
                }
            }
            // titles also start their depth afresh by drawing over it, a quad
            // as Ocarina of Time 3D does or the sky as Mario Kart 7, which
            // passes always, and so is never scenery
            (None, None) => {
                let mask = draw.registers[REG_DEPTH_COLOR_MASK];
                if let Some((addr, bytes)) = draw.depth.filter(|_| compare == 1 && mask & 1 != 0 && mask >> 12 & 1 != 0) {
                    let row = draw.width * bytes;
                    occlusion.cleared(addr + rows.0 * row, (rows.1 - rows.0) * row);
                }
            }
            _ => {}
        }
        self.occlusion = Some(occlusion);
    }

    /// memory was filled, the images over it not yet: scenes whose depth it
    /// was are done, those whose colors it was are gone.
    pub(super) fn occlude_filled(&mut self, addr: u32, len: u32) {
        let Some(mut occlusion) = self.occlusion.take() else { return };
        let over = |(start, width, height): (u32, u32, u32), bytes: u32| start < addr.saturating_add(len) && addr < start + width * height * bytes;
        // at the bytes a pixel takes at least, neighbours are left alone
        occlusion.scenes.retain(|scene| !over(scene.color, 2));
        self.finish_scenes(&mut occlusion, |scene| over(scene.depth, 2));
        occlusion.cleared(addr, len);
        self.occlusion = Some(occlusion);
    }

    /// a display transfer takes a color buffer: its scene is done, and the
    /// next draw into it begins another frame.
    pub(super) fn occlude_transferred(&mut self, input: u32) {
        let Some(mut occlusion) = self.occlusion.take() else { return };
        self.finish_scenes(&mut occlusion, |scene| within(input, scene.color, 4));
        occlusion.idle = occlusion.idle.saturating_add(1);
        if occlusion.idle == 600 {
            log::info!("ambient occlusion is on, but the last 600 transfers found no 3D scene to darken");
        }
        #[cfg(test)]
        if let Some(at) = occlusion.scenes.iter().position(|scene| within(input, scene.color, 4)) {
            occlusion.last = Some(occlusion.scenes.remove(at));
        }
        occlusion.scenes.retain(|scene| !within(input, scene.color, 4));
        self.occlusion = Some(occlusion);
    }

    fn finish_scenes(&mut self, occlusion: &mut Occlusion, which: impl Fn(&Scene) -> bool) {
        for at in 0..occlusion.scenes.len() {
            if !occlusion.scenes[at].done && which(&occlusion.scenes[at]) {
                occlusion.scenes[at].done = true;
                if let Err(error) = self.occlude(occlusion, at) {
                    log::error!("the GPU could not darken a scene's corners, {error}");
                }
            }
        }
    }

    /// multiplies a scene's colors by how open its points are, and its twin's.
    fn occlude(&mut self, occlusion: &mut Occlusion, at: usize) -> Result<(), String> {
        let scene = &occlusion.scenes[at];
        let find = |(addr, width, height): (u32, u32, u32), depth: bool| {
            self.surfaces
                .iter()
                .position(|s| (s.addr, s.width, s.height) == (addr, width, height) && s.tiled && matches!(s.kind, Kind::Depth(_)) == depth)
        };
        let (Some(color), Some(depth)) = (find(scene.color, false), find(scene.depth, true)) else { return Ok(()) };
        // came down to memory meanwhile, or something was put over them
        if [color, depth].iter().any(|&i| self.surfaces[i].dirty.is_none() || self.surfaces[i].stale.is_some()) {
            return Ok(());
        }
        let scale2 = self.scale2;
        let n = |size: i32| scaled(size as u32, scale2) as i32;
        let [left, bottom, right, top] = scene.area;
        let area = [n(left), n(bottom), n(right - left), n(top - bottom)];
        if area[2] <= 0 || area[3] <= 0 {
            return Ok(());
        }
        // half the pixels each way where there are more than the console's
        let step = if scale2 > 2 { 2 } else { 1 };
        let mut words = [0u32; WORDS];
        for (word, value) in words.iter_mut().zip(area) {
            *word = value as u32;
        }
        words[4..7].copy_from_slice(&[scene.nearness[0], scene.nearness[1], occlusion.strength].map(f32::to_bits));
        words[7] = occlusion.samples;
        let mut haze = [0u8; HAZE as usize];
        if let Some(fog) = &scene.fog {
            let [r, g, b, _] = fog.color.to_le_bytes().map(|c| (c as f32 / 255.0).to_bits());
            words[8..12].copy_from_slice(&[r, g, b, if fog.flip { 2f32 } else { 1f32 }.to_bits()]);
            for (out, value) in haze.as_chunks_mut::<4>().0.iter_mut().zip(fog.table.as_flattened()) {
                *out = value.to_le_bytes();
            }
        }
        words[12] = step;
        let rows = scene.rows;

        self.begin()?;
        self.end_rendering();
        let oldest = self.in_flight.front().and_then(|frame| frame.pending).unwrap_or(self.batch);
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut occlusion.retired).into_iter().partition(|&(batch, ..)| batch < oldest);
        occlusion.retired = kept;
        self.destroy_retired(gone);
        if occlusion.compute.is_none() {
            use vk::DescriptorType as Type;
            let bindings = [Type::SAMPLED_IMAGE, Type::STORAGE_IMAGE, Type::STORAGE_IMAGE, Type::STORAGE_BUFFER];
            occlusion.compute = Some(self.compute(SPIRV, &bindings, WORDS as u32 * 4)?);
        }
        let points = ((area[2] as u32).div_ceil(step), (area[3] as u32).div_ceil(step));
        if occlusion.open.as_ref().is_none_or(|&(_, width, height)| width < points.0 || height < points.1) {
            let image = self.image(points.0, points.1, COLOR_FORMAT, vk::ImageUsageFlags::STORAGE, vk::ImageAspectFlags::COLOR)?;
            if let Some((old, ..)) = occlusion.open.replace((image, points.0, points.1)) {
                occlusion.retired.push((self.batch, vk::ImageView::null(), Some(old)));
            }
        }
        let (Some(compute), Some((open, ..))) = (&occlusion.compute, &occlusion.open) else { return Ok(()) };
        let (layout, pipeline, open) = (compute.layout, compute.pipeline, open.view);

        let offset = self.stage(HAZE, self.storage_alignment)?;
        self.ring(offset, HAZE).copy_from_slice(&haze);
        let haze = [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(offset).range(HAZE)];

        self.mark(Work::Occlusion, false);
        let twinned = self.surfaces[color].twinned;
        for twin in [false, true].into_iter().take(1 + twinned as usize) {
            let surface = &self.surfaces[depth];
            let image = surface.twin.as_ref().filter(|_| twin && surface.twinned).unwrap_or(&surface.image).image;
            let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::DEPTH).level_count(1).layer_count(1);
            let info = vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(self.depth_format).subresource_range(range);
            // SAFETY: a view of the depth alone, of an image made to be
            // sampled, kept until the batch is done
            let depths = unsafe { self.device.create_image_view(&info, None) }.map_err(vk_error("create an image view"))?;
            occlusion.retired.push((self.batch, depths, None));
            let views = [depths, open, self.surface_view(color, twin)];
            let infos = views.map(|view| [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)]);
            let writes: [_; 4] = std::array::from_fn(|binding| {
                let write = vk::WriteDescriptorSet::default().dst_binding(binding as u32);
                match binding {
                    0 => write.descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&infos[0]),
                    1 | 2 => write.descriptor_type(vk::DescriptorType::STORAGE_IMAGE).image_info(&infos[binding]),
                    _ => write.descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&haze),
                }
            });
            for (smoothing, size) in [(0, points), (1, (area[2] as u32, area[3] as u32))] {
                words[13] = smoothing;
                let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
                self.unfenced = true;
                self.barrier();
                // SAFETY: recording, outside rendering, on images in the
                // general layout made for what the shader does with them
                unsafe {
                    self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
                    self.push.cmd_push_descriptor_set(self.commands, vk::PipelineBindPoint::COMPUTE, layout, 0, &writes);
                    self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
                    self.device.cmd_dispatch(self.commands, size.0.div_ceil(8), size.1.div_ceil(8), 1);
                }
            }
        }
        self.unfenced = true;
        self.uploads = true;
        self.surfaces[color].drew(rows);
        if twinned {
            self.surfaces[color].twin_changed();
        }
        occlusion.ran += 1;
        occlusion.idle = 0;
        Ok(())
    }

    /// turns it on or off before anything is drawn, as the option does.
    #[cfg(test)]
    pub(in crate::raster) fn set_occlusion(&mut self, samples: u32, strength: u32) {
        self.occlusion = (samples != 0).then(|| Occlusion::new(samples, strength));
    }

    /// how many scenes had it.
    #[cfg(test)]
    pub(in crate::raster) fn occluded(&self) -> u32 {
        self.occlusion.as_ref().map_or(0, |occlusion| occlusion.ran)
    }

    /// what the GPU takes to do the last scene over that many times.
    #[cfg(test)]
    pub(in crate::raster) fn occlusion_time(&mut self, times: u32) -> std::time::Duration {
        self.submit().unwrap();
        self.wait().unwrap();
        let start = std::time::Instant::now();
        if let Some(mut occlusion) = self.occlusion.take() {
            let last = occlusion.last.take();
            occlusion.scenes.extend(last);
            for _ in 0..times {
                self.surfaces.iter_mut().for_each(|surface| surface.changed());
                self.occlude(&mut occlusion, 0).unwrap();
            }
            self.occlusion = Some(occlusion);
        }
        self.submit().unwrap();
        self.wait().unwrap();
        start.elapsed()
    }

    fn destroy_retired(&self, retired: Vec<(u64, vk::ImageView, Option<Image>)>) {
        for (_, view, image) in retired {
            // SAFETY: the batches that read them are done
            unsafe { self.device.destroy_image_view(view, None) };
            if let Some(image) = image {
                self.destroy_image(&image);
            }
        }
    }

    /// lets go of all of it, the GPU being done.
    pub(super) fn drop_occlusion(&mut self) {
        let Some(occlusion) = self.occlusion.take() else { return };
        self.destroy_retired(occlusion.retired);
        if let Some((image, ..)) = &occlusion.open {
            self.destroy_image(image);
        }
        if let Some(compute) = &occlusion.compute {
            // SAFETY: the GPU is idle
            unsafe {
                self.device.destroy_pipeline(compute.pipeline, None);
                self.device.destroy_pipeline_layout(compute.layout, None);
                self.device.destroy_descriptor_set_layout(compute.set_layout, None);
                self.device.destroy_shader_module(compute.shader, None);
            }
        }
    }
}

/// whether an address is in a buffer of pixels of at most that many bytes.
fn within(addr: u32, (start, width, height): (u32, u32, u32), bytes: u32) -> bool {
    addr >= start && addr - start < width * height * bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bytes(Vec<u8>);

    impl GpuMemory for Bytes {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            out.copy_from_slice(&self.0[addr as usize..addr as usize + out.len()]);
        }
        fn write(&mut self, _: u32, _: &[u8]) {}
        fn translate(&self, paddr: u32) -> u32 {
            paddr
        }
    }

    /// a draw the GPU shades is told from a flat one by its first vertex,
    /// whether the CPU decoded it or its arrays are still in memory.
    #[test]
    fn the_first_vertex_tells_perspective() {
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        unit.program[..2].copy_from_slice(&[0x13 << 26 | 2 << 21 | 1 << 12, 0x22 << 26]);
        unit.prepare();
        let mut semantics = [MISSING; 24];
        semantics[..4].copy_from_slice(&[8, 9, 10, 11]);
        // three shorts from the third byte on, w coming from the default
        let mut memory = Bytes(vec![0; 64]);
        memory.0[10..18].copy_from_slice(&[1, 0, 2, 0, 3, 0, 1, 0]);
        for (count, w, expected) in [(3, 1.0, false), (3, 5.0, true), (4, 5.0, false)] {
            let mut raw = RawInputs { arrays: vec![(8, 32)], ..Default::default() };
            raw.fields[1] = Some(RawField { array: 0, stride: 8, offset: 2, ty: 2, count });
            raw.defaults[1] = [0.0, 0.0, 0.0, w];
            let mut decoded = [[[0.0; 4]; INPUT_REGISTERS]];
            decoded[0][1] = [1.0, 2.0, 3.0, if count == 4 { 1.0 } else { w }];
            for inputs in [Inputs::Raw(&raw), Inputs::Decoded(&decoded)] {
                let primitives = Primitives::Triangles(&[0, 0, 0]);
                let shading = Shading { unit: &unit, inputs, primitives, semantics, viewport: (0.0, 0.0, 240.0, 400.0), narrows: None, cull: 0 };
                assert_eq!(in_perspective(&mut memory, &Geometry::Shaded(&shading)), expected, "{count} {w}");
            }
        }
    }

    /// near is 1 and far 0 for either way titles lay their depth out.
    #[test]
    fn nearness_follows_the_depth_map() {
        let at = |map: DepthMap, compare, z_over_w: f32| nearness(map, compare).map(|[factor, step]| (z_over_w * map.scale + map.offset) * factor + step);
        let map = |scale, offset| DepthMap { scale, offset, w_buffer: false };
        for (scale, offset, compare) in [(-1.0, 0.0, 6), (1.0, 1.0, 4), (-0.5, 0.25, 7)] {
            assert_eq!((at(map(scale, offset), compare, -1.0), at(map(scale, offset), compare, 0.0)), (Some(1.0), Some(0.0)), "near is -w");
        }
        assert_eq!((at(map(-1.0, 0.0), 4, -1.0), at(map(-1.0, 0.0), 4, 0.0)), (Some(0.0), Some(1.0)), "far is -w");
        assert_eq!(nearness(map(-1.0, 0.0), 2), None, "equal tells nothing");
        assert_eq!(nearness(DepthMap { w_buffer: true, ..map(-1.0, 0.0) }, 6), None);
    }

    /// what telling a draw's perspective costs the CPU, which every scenery
    /// draw pays while it is on.
    #[test]
    #[ignore = "a measurement"]
    fn perspective_speed() {
        // a matrix's four rows and a color, as most of a title's draws have
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let row = |i: u32| 0x02 << 26 | 0x10 << 21 | (0x20 + i) << 12;
        unit.program[..10].copy_from_slice(&[row(0), row(1), row(2), row(3), row(4), row(5), row(6), row(7), 0x13 << 26, 0x22 << 26]);
        unit.prepare();
        let decoded = [[[1.0; 4]; INPUT_REGISTERS]];
        let shading = Shading { unit: &unit, inputs: Inputs::Decoded(&decoded), primitives: Primitives::Triangles(&[0, 0, 0]), semantics: [3; 24], viewport: (0.0, 0.0, 240.0, 400.0), narrows: None, cull: 0 };
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            std::hint::black_box(in_perspective(&mut Bytes(Vec::new()), &Geometry::Shaded(&shading)));
        }
        eprintln!("{:.0} ns a draw", start.elapsed().as_nanos() as f64 / 100_000.0);
    }
}
