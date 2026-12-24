#![windows_subsystem = "windows"]

use windows::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64;

/// Makes Windows resolve this program's own imports from System32 only, so a
/// stray `d3d11.dll` or `version.dll` in the mod folder is never picked up.
/// The linker finds this block by its name.
#[used]
#[unsafe(no_mangle)]
static _load_config_used: LoadConfig = LoadConfig(IMAGE_LOAD_CONFIG_DIRECTORY64 {
    Size: size_of::<IMAGE_LOAD_CONFIG_DIRECTORY64>() as u32,
    DependentLoadFlags: LOAD_LIBRARY_SEARCH_SYSTEM32,
    // SAFETY: a plain C struct of integers, for which all-zero means "unset".
    ..unsafe { std::mem::zeroed() }
});

#[repr(C, align(16))]
struct LoadConfig(IMAGE_LOAD_CONFIG_DIRECTORY64);

const LOAD_LIBRARY_SEARCH_SYSTEM32: u16 = 0x800;

fn main() {
    convergence_coop_launcher::ui::run();
}
