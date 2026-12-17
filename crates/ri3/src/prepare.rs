//! What ri3 gets ready before it needs the screen. When another ri3 is still running, that costs the user nothing: they
//! go on working until the new one has only the handover left to do.

use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::DeviceFd;

use crate::config::LoadedConfig;
use crate::text::Text;
use crate::{BackendKind, Options};

pub struct Prepared {
    pub config: LoadedConfig,
    /// With the fonts loaded.
    pub text: Text,
    /// Keeps the graphics driver loaded until ri3 has its own renderer.
    _renderer: Option<GlesRenderer>,
}

impl Prepared {
    /// `early`: there is time for what would otherwise be done on the way.
    pub fn new(options: &Options, early: bool) -> Prepared {
        let text = Text::default();
        let config = match (&options.agent, &options.config) {
            (Some(_), None) => crate::config::load_agent(),
            _ => crate::config::load(options.config.as_deref()),
        };
        text.deco_height(config.config.font.as_deref());
        let renderer = (early && options.backend == BackendKind::Udev).then(load_driver);
        let renderer = renderer.and_then(|result| result.inspect_err(|err| tracing::debug!(err, "driver not loaded early")).ok());
        Prepared { config, text, _renderer: renderer }
    }
}

/// Loads the graphics driver, which takes longer than using it, and compiles the shaders, which it remembers.
fn load_driver() -> Result<GlesRenderer, String> {
    let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into());
    let node = crate::backend::udev::find_primary_gpu(&seat)?;
    let path = node.dev_path().ok_or("the GPU has no file")?;
    // Drawing needs no rights to the monitors, so this does not get in the way of the ri3 that has them.
    let file = std::fs::File::options().read(true).write(true).open(path).map_err(|err| err.to_string())?;
    let gbm = GbmDevice::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).map_err(|err| err.to_string())?;
    // Safety: the device outlives the display, which holds it.
    let display = unsafe { EGLDisplay::new(gbm) }.map_err(|err| err.to_string())?;
    let context = EGLContext::new(&display).map_err(|err| err.to_string())?;
    // Safety: the context is used by nothing else.
    unsafe { GlesRenderer::new(context) }.map_err(|err| err.to_string())
}
