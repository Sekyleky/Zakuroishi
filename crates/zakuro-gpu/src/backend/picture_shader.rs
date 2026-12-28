use std::io::Read;
use std::path::Path;

pub const LIMIT: u64 = 64 * 1024;

const STACK: usize = 64 * 1024 * 1024;

const PRELUDE: &str = "#version 450
layout(location = 0) in vec2 zk_uv;
layout(location = 0) out vec4 zk_colour;
layout(set = 0, binding = 0) uniform texture2D zk_image;
layout(set = 0, binding = 1) uniform sampler zk_sampler;
layout(push_constant) uniform ZkCrop { vec4 vertex_words; vec4 area; vec4 bounds; int mode; int fx; float strength; } zk_crop;
vec3 screen_at(vec2 uv) {
    vec2 at = zk_crop.area.xy + uv * zk_crop.area.zw;
    return textureLod(sampler2D(zk_image, zk_sampler), clamp(at, zk_crop.bounds.xy, zk_crop.bounds.zw), 0.0).rgb;
}
";

const EPILOGUE: &str = "
void main() {
    vec2 size = vec2(textureSize(sampler2D(zk_image, zk_sampler), 0)) * zk_crop.area.zw;
    zk_colour = vec4(clamp(picture(zk_uv, 1.0 / max(size, vec2(1.0)), zk_crop.strength), 0.0, 1.0), 1.0);
}
";

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'))
}

pub fn load(folder: &Path, name: &str) -> Result<Vec<u32>, String> {
    if !valid_name(name) {
        return Err(format!("\"{name}\" is not a shader file name"));
    }
    let mut source = String::new();
    std::fs::File::open(folder.join(name))
        .and_then(|file| file.take(LIMIT + 1).read_to_string(&mut source))
        .map_err(|error| format!("{name}: {error}"))?;
    if source.len() as u64 > LIMIT {
        return Err(format!("{name}: larger than {} KiB", LIMIT / 1024));
    }
    compile(&source).map_err(|error| format!("{name}: {error}"))
}

pub fn compile(code: &str) -> Result<Vec<u32>, String> {
    use naga::back::spv;
    use naga::front::glsl;
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    if code.len() as u64 > LIMIT {
        return Err(format!("larger than {} KiB", LIMIT / 1024));
    }
    let source = format!("{PRELUDE}{code}{EPILOGUE}");
    let at = |span: naga::Span| {
        let line = span.location(&source).line_number as usize;
        let first = PRELUDE.lines().count();
        match line.checked_sub(first) {
            Some(line) if line >= 1 && line <= code.lines().count() => format!("line {line}: "),
            _ => String::new(),
        }
    };
    let run = || -> Result<Vec<u32>, String> {
        let module = glsl::Frontend::default()
            .parse(&glsl::Options::from(naga::ShaderStage::Fragment), &source)
            .map_err(|errors| match errors.errors.first() {
                Some(error) => format!("{}{}", at(error.meta), error.kind),
                None => "does not compile".to_owned(),
            })?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
            .validate(&module)
            .map_err(|error| {
                let mut message = error.to_string();
                let mut cause = std::error::Error::source(&error);
                while let Some(inner) = cause {
                    message = format!("{message}: {inner}");
                    cause = inner.source();
                }
                let line = error.spans().next().map(|(span, _)| at(*span)).unwrap_or_default();
                format!("{line}{message}")
            })?;
        let options = spv::Options {
            lang_version: (1, 0),
            flags: spv::WriterFlags::empty(),
            force_loop_bounding: false,
            binding_map: spv::BindingMap::from([(
                naga::ResourceBinding { group: 0, binding: 1 },
                spv::BindingInfo { descriptor_set: 0, binding: 0, binding_array_size: None },
            )]),
            ..spv::Options::default()
        };
        let pipeline = spv::PipelineOptions { shader_stage: naga::ShaderStage::Fragment, entry_point: "main".into() };
        spv::write_vec(&module, &info, &options, Some(&pipeline)).map_err(|error| error.to_string())
    };
    // the parser recurses: a small stack overflows and aborts the app
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("picture shader compile".into())
            .stack_size(STACK)
            .spawn_scoped(scope, run)
            .ok()
            .and_then(|thread| thread.join().ok())
            .unwrap_or_else(|| Err("the compiler failed on it".to_owned()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEPIA: &str = "vec3 picture(vec2 uv, vec2 texel, float strength) {
    vec3 c = screen_at(uv);
    vec3 sepia = vec3(dot(c, vec3(0.393, 0.769, 0.189)),
                      dot(c, vec3(0.349, 0.686, 0.168)),
                      dot(c, vec3(0.272, 0.534, 0.131)));
    return mix(c, sepia, strength);
}
";

    #[test]
    fn a_picture_function_compiles_to_spirv() {
        let words = compile(SEPIA).unwrap();
        assert_eq!(words[0], 0x0723_0203, "the SPIR-V magic number");
        let (mut bindings, mut offsets) = (Vec::new(), Vec::new());
        let mut at = 5;
        while at < words.len() {
            let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
            match (op, words.get(at + 2)) {
                (71, Some(33)) => bindings.push(words[at + 3]),
                (71, Some(34)) => assert_eq!(words[at + 3], 0, "descriptor set"),
                (72, _) if words[at + 3] == 35 => offsets.push(words[at + 4]),
                _ => {}
            }
            at += count.max(1);
        }
        assert_eq!(bindings, [0, 0]);
        assert!(offsets.starts_with(&[0, 16, 32, 48, 52, 56]), "{offsets:?}");
        let blur = "vec3 picture(vec2 uv, vec2 texel, float strength) {
    vec3 sum = vec3(0.0);
    for (int i = -1; i <= 1; i++) {
        sum += screen_at(uv + vec2(float(i), 0.0) * texel);
    }
    return mix(screen_at(uv), sum / 3.0, strength);
}
";
        assert!(compile(blur).is_ok());
    }

    #[test]
    fn a_broken_shader_is_an_error_with_its_line() {
        let error = compile("vec3 picture(vec2 uv, vec2 texel, float strength) {\n    return nothing(uv);\n}\n").unwrap_err();
        assert!(error.starts_with("line 2: "), "{error}");
        assert!(compile("this is not GLSL").is_err());
        assert!(compile("vec3 other(vec2 uv) { return vec3(uv, 0.0); }").is_err());
        assert!(compile("float picture(vec2 uv, vec2 texel, float strength) { return 1.0; }").is_err());
        assert!(compile("").is_err());
    }

    #[test]
    fn oversized_or_misnamed_files_are_refused() {
        let big = format!("{SEPIA}{}", "//".repeat(LIMIT as usize));
        assert!(compile(&big).unwrap_err().contains("KiB"));
        let folder = std::env::temp_dir().join(format!("zakuro-picture-shaders-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("sepia.glsl"), SEPIA).unwrap();
        std::fs::write(folder.join("big.glsl"), &big).unwrap();
        assert!(load(&folder, "sepia.glsl").is_ok());
        assert!(load(&folder, "big.glsl").unwrap_err().starts_with("big.glsl: larger than 64 KiB"));
        assert!(load(&folder, "missing.glsl").unwrap_err().starts_with("missing.glsl: "));
        for name in ["", "../sepia.glsl", "a/b.glsl", "a\\b.glsl", ".hidden", "x:y", &"a".repeat(65)] {
            assert!(!valid_name(name), "{name}");
            assert!(load(&folder, name).is_err(), "{name}");
        }
        assert!(valid_name("My shader-2_v1.glsl"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn deeply_nested_files_do_not_overflow_the_stack() {
        let wrap = |body: String| format!("vec3 picture(vec2 uv, vec2 texel, float strength) {{ return vec3({body}); }}");
        let n = 30000;
        let _ = compile(&wrap("(".repeat(n) + "1.0" + &")".repeat(n)));
        let _ = compile(&format!("vec3 picture(vec2 uv, vec2 texel, float strength) {{ {} return vec3(1.0); {} }}", "{".repeat(n), "}".repeat(n)));
        let _ = compile(&wrap("1.0+".repeat(15000) + "1.0"));
        let _ = compile(&wrap("-".repeat(30000) + "1.0"));
    }
}
