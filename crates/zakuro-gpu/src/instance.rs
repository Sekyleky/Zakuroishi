use ash::vk;
use std::ffi::{c_char, CStr};

#[cfg(target_os = "macos")]
const MACOS_LIBRARIES: [&str; 4] = [
    "/opt/homebrew/lib/libvulkan.1.dylib",
    "/usr/local/lib/libvulkan.1.dylib",
    "/opt/homebrew/lib/libMoltenVK.dylib",
    "/usr/local/lib/libMoltenVK.dylib",
];

#[cfg(target_os = "macos")]
fn bundled() -> Option<std::path::PathBuf> {
    let program = std::env::current_exe().ok()?;
    Some(program.parent()?.parent()?.join("Frameworks/libMoltenVK.dylib"))
}

pub(crate) fn entry() -> Result<ash::Entry, ash::LoadingError> {
    #[cfg(target_os = "macos")]
    if let Some(path) = bundled().filter(|path| path.is_file()) {
        if let Ok(entry) = unsafe { ash::Entry::load_from(path) } {
            return Ok(entry);
        }
    }
    let error = match unsafe { ash::Entry::load() } {
        Ok(entry) => return Ok(entry),
        Err(error) => error,
    };
    #[cfg(target_os = "macos")]
    for path in MACOS_LIBRARIES {
        if let Ok(entry) = unsafe { ash::Entry::load_from(path) } {
            return Ok(entry);
        }
    }
    Err(error)
}

pub(crate) fn new(entry: &ash::Entry, application: &vk::ApplicationInfo, extensions: &[*const c_char]) -> ash::prelude::VkResult<ash::Instance> {
    let available = unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
    let portable = available.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::khr::portability_enumeration::NAME));
    let mut extensions = extensions.to_vec();
    let mut flags = vk::InstanceCreateFlags::empty();
    if portable {
        extensions.push(ash::khr::portability_enumeration::NAME.as_ptr());
        flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
    }
    let info = vk::InstanceCreateInfo::default().application_info(application).enabled_extension_names(&extensions).flags(flags);
    unsafe { entry.create_instance(&info, None) }
}

pub(crate) fn portability_subset(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<&'static CStr> {
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    available
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(ash::khr::portability_subset::NAME))
        .then_some(ash::khr::portability_subset::NAME)
}

pub(crate) fn display_timing(instance: &ash::Instance, physical: vk::PhysicalDevice) -> Option<&'static CStr> {
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    available
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(ash::google::display_timing::NAME))
        .then_some(ash::google::display_timing::NAME)
}
