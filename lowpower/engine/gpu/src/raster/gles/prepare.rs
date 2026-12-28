use super::*;

pub(super) struct Precache {
    dir: std::path::PathBuf,
    listed: HashMap<String, Vec<String>>,
    folded: std::collections::HashSet<String>,
    units: HashMap<String, Option<ShaderUnit>>,
    stages: HashMap<String, Option<u64>>,
    lines: std::collections::VecDeque<String>,
    stamp: Option<std::path::PathBuf>,
    count: usize,
    started: std::time::Instant,
}

impl Precache {
    fn new(dir: std::path::PathBuf, text: &str, vertices: &str, stamp: Option<std::path::PathBuf>) -> Precache {
        let listed = vertices
            .lines()
            .skip(1)
            .filter_map(|line| {
                let fields: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
                Some((format!("{}:{}", fields.first()?, fields.get(1)?), fields))
            })
            .collect();
        let lines: std::collections::VecDeque<String> = text.lines().skip(1).map(str::to_owned).collect();
        let folded = lines.iter().filter_map(|line| switched(line.split_whitespace().next()?)).filter(|(_, switches)| switches.is_some()).map(|(program, _)| program.to_owned()).collect();
        Precache { dir, listed, folded, units: HashMap::new(), stages: HashMap::new(), lines, stamp, count: 0, started: std::time::Instant::now() }
    }
}

fn switched(field: &str) -> Option<(&str, Option<u16>)> {
    match field.rsplit_once(":s") {
        Some((field, switches)) => Some((field, Some(u16::from_str_radix(switches, 16).ok()?))),
        None => Some((field, None)),
    }
}

fn setup<'a>(mut fields: impl Iterator<Item = &'a str>) -> Option<([u32; FRAGMENT_CONSTANTS], bool, Vec<u32>)> {
    let flags = u32::from_str_radix(fields.next()?, 16).ok()?;
    let mut r = [0u32; 0x300];
    for (register, value) in fields.filter_map(|field| field.split_once('=')) {
        if let (Ok(register @ 0..0x300), Ok(value)) = (usize::from_str_radix(register, 16), u32::from_str_radix(value, 16)) {
            r[register] = value;
        }
    }
    let mut packed = Vec::new();
    if flags & 1 << 17 != 0 {
        crate::lighting::Lighting::read(&r)?.pack(&mut packed);
    }
    let (writes_depth, sources) = (flags & 1 << 16 != 0, std::array::from_fn(|unit| flags & 1 << (8 + unit) != 0));
    let (constants, lighting) = fragment_constants(&r, flags & 7, flags >> 4 & 7, sources, flags >> 12 & 3, writes_depth, (flags & 1 << 17 != 0).then_some(&packed[..]));
    Some((constants, writes_depth, lighting))
}

impl Gles {
    pub(super) fn preload(&mut self) {
        let Some(path) = manifest_path() else { return };
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        if text.lines().next() != Some(MANIFEST_HEADER) {
            log::info!("{} is from another version, starting it over", path.display());
            let _ = std::fs::remove_file(&path);
            let _ = pipelines_path().map(std::fs::remove_file);
            let _ = vertex_path(&path, 0).parent().map(std::fs::remove_dir_all);
            return;
        }
        let started = std::time::Instant::now();
        self.preloading = true;
        let queue = self.compiler.is_some();
        let (mut translating, mut programs) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        let mut units: HashMap<u64, Option<ShaderUnit>> = HashMap::new();
        let mut count = 0;
        let (mut kept, mut repeated, mut capped) = (vec![MANIFEST_HEADER], 0, false);
        let pipelines = if vulkan() { pipelines_path().and_then(|path| std::fs::read_to_string(path).ok()).filter(|text| text.lines().next() == Some(PIPELINES_HEADER)) } else { None };
        let mut by_line: HashMap<u64, Vec<&str>> = HashMap::new();
        for pipeline in pipelines.iter().flat_map(|text| text.lines().skip(1)) {
            if let Some(name) = pipeline.split_once('\t').and_then(|(_, name)| u64::from_str_radix(name, 16).ok()) {
                by_line.entry(name).or_default().push(pipeline);
            }
        }
        let mut waiting = Vec::new();
        for line in text.lines().skip(1) {
            let prepared = self.programs.len() + self.compiler.as_ref().map_or(0, |compiler| compiler.pending.len());
            if !capped && self.program_cap != 0 && prepared >= self.program_cap * 4 / 5 {
                capped = true;
                self.precaching = queue && programs::low_ram();
                log::info!("{prepared} programs prepared, the most this driver keeps, the rest {}", if self.precaching { "only saved" } else { "build as they're drawn" });
            }
            kept.push(line);
            let mut fields = line.split_whitespace();
            let vertex = match fields.next() {
                Some("0") => 0,
                Some(field) => {
                    let Some((field, switches)) = switched(field) else { continue };
                    let switches = switches.filter(|_| !switches_kept());
                    let Ok(parts) = field.split(':').map(|part| u64::from_str_radix(part, 16)).collect::<Result<Vec<u64>, _>>() else { continue };
                    let Some((&[fingerprint, entry], rest)) = parts.split_first_chunk::<2>() else { continue };
                    let Some(semantics) = rest.get(..SEMANTICS).filter(|_| rest.len() <= SEMANTICS + 1) else { continue };
                    let Ok(semantics) = <[u32; SEMANTICS]>::try_from(semantics.iter().map(|&value| value as u32).collect::<Vec<u32>>()) else { continue };
                    let unit = units.entry(fingerprint).or_insert_with(|| {
                        let bytes = std::fs::read(vertex_path(&path, fingerprint)).ok().filter(|bytes| bytes.len() == (PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4)?;
                        let mut unit = ShaderUnit::new();
                        for (word, chunk) in unit.program.iter_mut().chain(unit.descriptors.iter_mut()).zip(bytes.as_chunks::<4>().0) {
                            *word = u32::from_le_bytes(*chunk);
                        }
                        unit.prepare();
                        Some(unit)
                    });
                    let Some(unit) = unit else { continue };
                    unit.entry_point = entry as u32;
                    let began = std::time::Instant::now();
                    let stage = self.vertex_stage(unit, semantics, switches);
                    translating += began.elapsed();
                    let Ok(hash) = stage else { continue };
                    hash
                }
                None => continue,
            };
            let Some((mut constants, writes_depth, mut lighting)) = setup(fields) else { continue };
            if !self.noted.insert((constants, writes_depth, lighting.clone(), vertex)) {
                kept.pop();
                repeated += 1;
                continue;
            }
            if capped && !self.precaching {
                continue;
            }
            if self.generic {
                constants = generic_constants(&constants);
                lighting.clear();
            }
            let began = std::time::Instant::now();
            match self.program(&constants, writes_depth, &lighting, vertex, !queue, None) {
                Ok(_) => count += 1,
                Err(error) => log::warn!("could not prepare a shader from {}, {error}", path.display()),
            }
            programs += began.elapsed();
            if vulkan() {
                let (key, name) = ((constants, writes_depth, lighting, vertex), fnv(&[line]));
                waiting.extend(by_line.remove(&name).into_iter().flatten().map(|pipeline| (key.clone(), Some(pipeline.to_owned()))));
                self.lines.insert(key, name);
            }
        }
        #[cfg(feature = "vulkan")]
        if let Some(text) = &pipelines {
            self.worker.run_keeping(|| vk(|vk| vk.kept_before(text.lines().skip(1))));
            if !waiting.is_empty() {
                PIPELINES_LEFT.store(waiting.len(), std::sync::atomic::Ordering::Relaxed);
                self.kept_pipelines = Some((waiting, 0, std::time::Instant::now()));
            }
        }
        (self.preloading, self.precaching) = (false, false);
        if repeated > 0 {
            let fresh = path.with_extension("txt.new");
            let written = std::fs::write(&fresh, kept.iter().map(|line| format!("{line}\n")).collect::<String>()).and_then(|()| std::fs::rename(&fresh, &path));
            match written {
                Ok(()) => log::info!("{repeated} shaders listed twice in {} left out", path.display()),
                Err(error) => log::warn!("could not leave out the {repeated} shaders listed twice in {}, {error}", path.display()),
            }
        }
        log::info!(
            "{count} shaders from {} to prepare, handed out in {:.1} s: {:.1} s translating vertex programs, {:.1} s handing out programs",
            path.display(),
            started.elapsed().as_secs_f64(),
            translating.as_secs_f64(),
            programs.as_secs_f64(),
        );
    }

    pub(super) fn preload_vertex_list(&mut self) {
        let Some(list) = std::env::var_os("ZAKURO_VERTEX_LIST").map(std::path::PathBuf::from).filter(|_| self.generic) else { return };
        let Ok(text) = std::fs::read_to_string(&list) else { return };
        if text.lines().next() != Some("pocket-native vertex 1") {
            return;
        }
        let started = std::time::Instant::now();
        let dir = list.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let queue = self.compiler.is_some();
        let mut units: HashMap<String, Option<ShaderUnit>> = HashMap::new();
        let (mut shaders, mut count) = (0, 0);
        self.preloading = true;
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let Some((vertex, lit)) = self.listed_vertex(&dir, &mut units, &fields, None) else { continue };
            shaders += 1;
            for writes_depth in [false, true] {
                for unbordered in [0, 0x400] {
                    for lighting in if lit { &[0, 1][..] } else { &[0][..] } {
                        let lighting = *lighting;
                        let mut constants = [0u32; FRAGMENT_CONSTANTS];
                        constants[25] = unbordered;
                        constants[26] = lighting;
                        constants[28] = if writes_depth { WRITES_DEPTH } else { 0 };
                        if self.program(&generic_constants(&constants), writes_depth, &[], vertex, !queue, None).is_ok() {
                            count += 1;
                        }
                    }
                }
            }
        }
        self.preloading = false;
        log::info!("{count} generic programs for {shaders} vertex shaders from {} to prepare, handed out in {:.1} s", list.display(), started.elapsed().as_secs_f64());
    }

    pub(super) fn preload_precache(&mut self) {
        let prewarm = std::env::var_os("ZAKURO_SHADER_MANIFEST").is_some();
        let Some(list) = std::env::var_os("ZAKURO_VERTEX_LIST").map(std::path::PathBuf::from).filter(|_| prewarm && !self.generic) else { return };
        let dir = list.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        let (Ok(text), Ok(vertices)) = (std::fs::read_to_string(dir.join("precache.txt")), std::fs::read_to_string(&list)) else { return };
        if text.lines().next() != Some("pocket-native precache 1") || vertices.lines().next() != Some("pocket-native vertex 1") {
            return;
        }
        let stamp = program_cache_path(&self.name, "precache", &text).map(|path| path.with_extension("precached"));
        if stamp.as_ref().is_some_and(|path| path.exists()) {
            log::info!("the precache list was built at an earlier start, its shaders load as the game needs them");
            return;
        }
        let precache = Precache::new(dir, &text, &vertices, stamp);
        PRECACHE_LEFT.store(precache.lines.len(), std::sync::atomic::Ordering::Relaxed);
        self.precache = Some(precache);
    }

    #[cfg(feature = "vulkan")]
    pub(super) fn make_kept_pipelines(&mut self, budget: std::time::Duration) {
        let Some((mut waiting, mut made, started)) = self.kept_pipelines.take() else { return };
        if SKIP.load(std::sync::atomic::Ordering::Relaxed) || self.pictures > 0 {
            log::info!("{made} pipelines made before the game, {} left for its draws", waiting.len());
            if waiting.iter().any(|(_, pipeline)| pipeline.is_none()) {
                self.precache_stamp = None;
            }
            PIPELINES_LEFT.store(0, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let began = std::time::Instant::now();
        self.take_compiled(false);
        self.preloading = true;
        let warm = |this: &mut Self, warming: &mut Vec<(ProgramKey, glow::Program)>| {
            let warming = std::mem::take(warming);
            if warming.is_empty() {
                return 0;
            }
            let programs: Vec<glow::Program> = warming.iter().map(|&(_, program)| program).collect();
            let made = this.worker.run_keeping(|| vk(|vk| vk.warm(&programs))).unwrap_or_else(|error| {
                log::warn!("could not make pipelines before the game, {error}");
                0
            });
            for (key, program) in warming {
                this.programs.remove(&key);
                this.program_used.remove(&program);
                this.fingerprints.1.remove(&program);
                this.spirv_ready.insert(key);
            }
            this.fragment = None;
            this.stamped = None;
            made
        };
        let mut warming = Vec::new();
        let mut at = 0;
        while at < waiting.len() && began.elapsed() < budget {
            if self.compiler.as_ref().is_some_and(|compiler| compiler.pending.contains(&waiting[at].0)) {
                at += 1;
                continue;
            }
            let (key, pipeline) = waiting.swap_remove(at);
            let program = match self.program(&key.0, key.1, &key.2, key.3, true, None) {
                Ok(Some(program)) => program,
                _ => continue,
            };
            let Some(pipeline) = pipeline else {
                warming.push((key, program));
                if warming.len() >= 2 * vk::warmers() {
                    made += warm(self, &mut warming);
                }
                continue;
            };
            match self.worker.run_keeping(|| vk(|vk| vk.make_kept(program, &pipeline))) {
                Ok(()) => made += 1,
                Err(error) => log::warn!("could not make a pipeline before the game, {error}"),
            }
        }
        made += warm(self, &mut warming);
        self.preloading = false;
        PIPELINES_LEFT.store(waiting.len(), std::sync::atomic::Ordering::Relaxed);
        if waiting.is_empty() {
            log::info!("{made} pipelines made before the game in {:.1} s", started.elapsed().as_secs_f64());
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            unsafe {
                libc::malloc_trim(0);
            }
            return;
        }
        self.kept_pipelines = Some((waiting, made, started));
    }

    pub(super) fn precache_some(&mut self, budget: std::time::Duration) {
        let Some(mut precache) = self.precache.take() else { return };
        if SKIP.load(std::sync::atomic::Ordering::Relaxed) {
            log::info!("precaching skipped with {} of the list's shaders not handed out", precache.lines.len());
            PRECACHE_LEFT.store(0, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        let began = std::time::Instant::now();
        let queue = self.compiler.is_some();
        (self.preloading, self.precaching) = (true, true);
        while began.elapsed() < budget {
            let Some(line) = precache.lines.pop_front() else { break };
            PRECACHE_LEFT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            let mut fields = line.split_whitespace();
            let Some(at) = fields.next() else { continue };
            let stage = match precache.stages.get(at) {
                _ if at == "0" => Some(0),
                Some(&stage) => stage,
                None => {
                    let stage = self.precache_stage(&mut precache, at);
                    precache.stages.insert(at.to_owned(), stage);
                    stage
                }
            };
            let rest = fields.clone().collect::<Vec<_>>().join(" ");
            let fewer = || _ = PREPARING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            let (Some(vertex), Some((constants, writes_depth, lighting))) = (stage, setup(fields)) else {
                fewer();
                continue;
            };
            let key = (constants, writes_depth, lighting, vertex);
            if self.programs.contains_key(&key) || self.precached.contains_key(&key) || self.compiler.as_ref().is_some_and(|compiler| compiler.pending.contains(&key)) {
                fewer();
                continue;
            }
            match self.program(&key.0, key.1, &key.2, key.3, !queue, None) {
                Ok(_) => {
                    precache.count += 1;
                    #[cfg(feature = "vulkan")]
                    if vulkan() {
                        PREPARING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        PIPELINES_LEFT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        self.kept_pipelines.get_or_insert_with(|| (Vec::new(), 0, std::time::Instant::now())).0.push((key.clone(), None));
                    }
                    self.precached.insert(key, rest);
                }
                Err(error) => log::warn!("could not prepare a shader from {}, {error}", precache.dir.join("precache.txt").display()),
            }
        }
        (self.preloading, self.precaching) = (false, false);
        if !precache.lines.is_empty() {
            self.precache = Some(precache);
            return;
        }
        log::info!("{} precached shaders from {} handed out in {:.1} s", precache.count, precache.dir.join("precache.txt").display(), precache.started.elapsed().as_secs_f64());
        if queue {
            self.precache_stamp = precache.stamp;
        } else if let Some(path) = precache.stamp {
            let _ = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, ""));
        }
    }

    fn precache_stage(&mut self, precache: &mut Precache, at: &str) -> Option<u64> {
        let (at, switches) = switched(at)?;
        let kept = switches_kept();
        let switches = switches.filter(|_| !kept);
        if switches.is_none() && !kept && precache.folded.contains(at) {
            return None;
        }
        let parts: Vec<&str> = at.split(':').collect();
        let stage = if let [file, entry, semantics @ ..] = &parts[..] {
            let semantics: Option<Vec<u32>> = semantics.iter().map(|value| u32::from_str_radix(value, 16).ok()).collect();
            match (u32::from_str_radix(entry, 16), semantics.and_then(|semantics| <[u32; SEMANTICS]>::try_from(semantics).ok())) {
                (Ok(entry), Some(semantics)) => Self::listed_unit(&precache.dir, &mut precache.units, file).and_then(|unit| {
                    unit.entry_point = entry;
                    self.vertex_stage(unit, semantics, switches).ok()
                }),
                _ => None,
            }
        } else {
            None
        };
        stage.or_else(|| {
            let found = precache.listed.get(at).map(|fields| fields.iter().map(String::as_str).collect::<Vec<&str>>());
            found.and_then(|fields| self.listed_vertex(&precache.dir, &mut precache.units, &fields, switches)).map(|(vertex, _)| vertex)
        })
    }

    fn listed_unit<'a>(dir: &std::path::Path, units: &'a mut HashMap<String, Option<ShaderUnit>>, file: &str) -> Option<&'a mut ShaderUnit> {
        units
            .entry(file.to_owned())
            .or_insert_with(|| {
                let bytes = std::fs::read(dir.join(format!("{file}.pica"))).ok().filter(|bytes| bytes.len() == (PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4)?;
                let mut unit = ShaderUnit::new();
                for (word, chunk) in unit.program.iter_mut().chain(unit.descriptors.iter_mut()).zip(bytes.as_chunks::<4>().0) {
                    *word = u32::from_le_bytes(*chunk);
                }
                unit.prepare();
                Some(unit)
            })
            .as_mut()
    }

    fn listed_vertex(&mut self, dir: &std::path::Path, units: &mut HashMap<String, Option<ShaderUnit>>, fields: &[&str], switches: Option<u16>) -> Option<(u64, bool)> {
        let [file, entry, mask, total, map @ ..] = fields else { return None };
        let hex = |field: &str| u32::from_str_radix(field, 16).ok();
        let (Some(entry), Some(mask), Ok(total)) = (hex(entry), hex(mask), total.parse::<u32>()) else { return None };
        if map.len() != 7 {
            return None;
        }
        let unit = Self::listed_unit(dir, units, file)?;
        unit.entry_point = entry;
        let mut registers = [0u32; 0x300];
        registers[crate::registers::REG_SHADER_OUTPUT_TOTAL] = total;
        registers[crate::registers::REG_VS_OUTPUT_MASK] = mask;
        for (register, word) in map.iter().enumerate() {
            registers[crate::registers::REG_SHADER_OUTPUT_MAP + register] = hex(word).unwrap_or(0x1F1F_1F1F);
        }
        let vertex = self.vertex_stage(unit, crate::raster::output_semantics(&registers), switches).ok()?;
        let lit = map.iter().filter_map(|word| hex(word)).any(|word| word.to_le_bytes().iter().any(|&semantic| (4..=7).contains(&(semantic & 0x1F))));
        Some((vertex, lit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vertex_program_s_switches_come_last() {
        assert_eq!(switched("3:1c:s5"), Some(("3:1c", Some(5))));
        assert_eq!(switched("3:1c:0:1:s1f"), Some(("3:1c:0:1", Some(0x1F))));
        assert_eq!(switched("3:1c"), Some(("3:1c", None)));
        assert_eq!(switched("3:1c:sz"), None);
    }

    fn finish_compiling(gles: &mut Gles) {
        while gles.compiler.as_ref().is_some_and(|compiler| !compiler.pending.is_empty()) {
            gles.take_compiled(true);
        }
    }

    #[test]
    fn a_start_cut_short_leaves_no_stamp_and_the_next_builds_the_rest() {
        const LISTED: usize = 24;
        let dir = std::env::temp_dir().join(format!("zakuro-cut-start-{}", std::process::id()));
        let lists = dir.join("vertex");
        std::fs::create_dir_all(&lists).unwrap();
        std::fs::write(lists.join("vertex.txt"), "pocket-native vertex 1\n").unwrap();
        let lines = (0..LISTED).map(|n| format!("0 0 c2={:x}\n", n % 6 | n / 6 << 16)).collect::<String>();
        std::fs::write(lists.join("precache.txt"), format!("pocket-native precache 1\n{lines}")).unwrap();
        let (manifest, list, cache) = (dir.join("shaders.txt"), lists.join("vertex.txt"), dir.join("cache"));
        let alone = crate::runs_in_its_own_process(
            "raster::gles::prepare::tests::a_start_cut_short_leaves_no_stamp_and_the_next_builds_the_rest",
            &[("ZAKURO_SHADER_MANIFEST", manifest.as_os_str()), ("ZAKURO_VERTEX_LIST", list.as_os_str()), ("XDG_CACHE_HOME", cache.as_os_str())],
        );
        if !alone {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let saved = |kind: &str| {
            let files = std::fs::read_dir(cache_dir().unwrap().join("gles")).into_iter().flatten().flatten();
            files.filter(|file| file.path().extension().is_some_and(|extension| extension == kind)).count()
        };
        let start = || match Gles::new() {
            Ok(gles) => Some(gles),
            Err(error) => {
                crate::skipped(format!("no OpenGL ES here: {error}"));
                None
            }
        };
        let Some(mut cut) = start() else { return };
        assert!(preparing().1 >= LISTED);
        while cut.precache.as_ref().is_some_and(|precache| precache.lines.len() > LISTED / 2) {
            cut.precache_some(std::time::Duration::from_micros(1));
        }
        skip_preparing();
        cut.precache_some(std::time::Duration::from_secs(600));
        finish_compiling(&mut cut);
        assert!(cut.precache.is_none());
        assert_eq!((preparing().1, saved("precached")), (0, 0));
        let from_the_cut_start = saved("bin");
        cut.stop();

        SKIP.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut whole = start().unwrap();
        whole.precache_some(std::time::Duration::from_secs(600));
        finish_compiling(&mut whole);
        assert_eq!((preparing().1, saved("precached")), (0, 1));
        assert!(saved("bin") >= from_the_cut_start + LISTED / 2);

        take_compile_work();
        let (constants, writes_depth, lighting) = setup("0 c2=7".split(' ')).unwrap();
        assert!(whole.program(&constants, writes_depth, &lighting, 0, true, None).unwrap().is_some());
        let [programs, waited, waited_ns, stand_in_draws] = take_compile_work();
        assert_eq!((programs, waited, stand_in_draws), (0, 1, 0));
        assert!(waited_ns > 0);
        assert!(whole.program(&constants, writes_depth, &lighting, 0, true, None).unwrap().is_some());
        assert_eq!(take_compile_work(), [0; 4], "a program already built is no wait");
        whole.stop();

        let mut again = start().unwrap();
        assert!(again.precache.is_none(), "a list built once is not handed out again");
        again.stop();
    }

    #[test]
    fn the_precache_builds_the_vertex_programs_draws_take() {
        let mut gles = match Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        let dir = std::env::temp_dir().join(format!("pn-precache-switches-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let units: Vec<ShaderUnit> = (0..3)
            .map(|n| {
                let mut unit = ShaderUnit::new();
                for k in 0..4u32 {
                    let at = 3 * k as usize;
                    unit.program[at] = 0x27 << 26 | k << 22 | (at as u32 + 2) << 10 | 1;
                    unit.program[at + 1] = 0x13 << 26 | k << 12;
                    unit.program[at + 2] = 0x13 << 26 | (k + 4 + 4 * (n == 1) as u32) << 12;
                }
                unit.program[12] = 0x22 << 26;
                unit.program[13 + n] = 0x21 << 26;
                unit.descriptors[0] = 0xF | 0x1B << 5;
                let bytes: Vec<u8> = unit.program.iter().chain(unit.descriptors.iter()).flat_map(|word| word.to_le_bytes()).collect();
                std::fs::write(dir.join(format!("{n}.pica")), bytes).unwrap();
                unit.prepare();
                unit
            })
            .collect();
        let map = ["3020100"].into_iter().chain(["1f1f1f1f"; 6]).collect::<Vec<_>>().join(" ");
        let vertices = (0..3).map(|n| format!("{n} 0 1 1 {map}\n")).collect::<String>();
        let mut registers = [0u32; 0x300];
        registers[crate::registers::REG_SHADER_OUTPUT_TOTAL] = 1;
        registers[crate::registers::REG_VS_OUTPUT_MASK] = 1;
        registers[crate::registers::REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        for register in 1..7 {
            registers[crate::registers::REG_SHADER_OUTPUT_MAP + register] = 0x1F1F_1F1F;
        }
        let semantics = crate::raster::output_semantics(&registers);
        let mut text = "pocket-native precache 1\n0:0 0\n0:0:s1 0\n0:0:s2 0\n1:0 0\n2:0 0\n".to_owned();
        text.extend((0..8).map(|set| format!("2:0:s{set:x} 0\n")));
        gles.precache = Some(Precache::new(dir.clone(), &text, &format!("pocket-native vertex 1\n{vertices}"), None));
        gles.precache_some(std::time::Duration::from_secs(600));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gles.precache.is_none());
        let program = |n: usize| (units[n].fingerprint(), 0, semantics);
        assert!(!gles.translated.contains_key(&(program(0), None)));
        assert!(gles.translated.contains_key(&(program(1), None)));
        assert!(!gles.translated.contains_key(&(program(2), None)));
        let listed = [1, 2].map(|set| gles.translated[&(program(0), Some(set))].expect("translated"));
        let drawn = |gles: &mut Gles, n: usize, bools: u16| {
            let mut unit = units[n].clone();
            unit.bool_uniforms = bools;
            gles.drawn_vertex_stage(&unit, semantics).expect("translated")
        };
        assert_eq!([1, 2].map(|bools| drawn(&mut gles, 0, bools)), listed);
        let folded: std::collections::HashSet<u64> = (0..8).map(|bools| drawn(&mut gles, 0, bools)).collect();
        assert_eq!(folded.len(), 8);
        let whole = gles.vertex_stage(&units[0], semantics, None).expect("translated");
        assert!((8..16).all(|bools| drawn(&mut gles, 0, bools) == whole));
        let whole = gles.translated[&(program(1), None)].expect("translated");
        assert!((0..4).all(|bools| drawn(&mut gles, 1, bools) == whole));
        let more = |at: usize, bools: u16| {
            let mut unit = ShaderUnit::new();
            unit.program = units[1].program.clone();
            unit.descriptors = units[1].descriptors.clone();
            unit.program[at] = 0x21 << 26;
            unit.bool_uniforms = bools;
            unit.prepare();
            unit
        };
        assert_ne!(more(20, 0).fingerprint(), units[1].fingerprint());
        assert!((0..4).all(|bools| gles.drawn_vertex_stage(&more(20, bools), semantics) == Ok(whole)));
        gles.precached.clear();
        assert_ne!(gles.drawn_vertex_stage(&more(21, 1), semantics), Ok(whole));
        gles.generic = true;
        assert_eq!(gles.drawn_vertex_stage(&more(22, 1), semantics), Ok(whole));
        gles.generic = false;
        assert_eq!(drawn(&mut gles, 2, 3), gles.translated[&(program(2), Some(3))].expect("translated"));
        let whole = gles.vertex_stage(&units[2], semantics, None).expect("translated");
        assert!((8..12).all(|bools| drawn(&mut gles, 2, bools) == whole));
    }
}
