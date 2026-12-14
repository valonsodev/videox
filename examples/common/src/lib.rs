use anyhow::Result;
use videox_wgpu::wgpu30::{Output, wgpu as w};

pub fn output(adapter: &w::Adapter) -> Result<Output> {
    let desc = w::DeviceDescriptor::default();
    if std::env::var_os("VIDEO_SOFTWARE").is_none() {
        match Output::negotiate(adapter, &desc) {
            Ok(o) => return Ok(o),
            Err(e) => eprintln!("falling back to RGBA upload: {e}"),
        }
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&desc))?;
    Ok(Output::attach(&device, &queue))
}

pub fn url() -> String {
    std::env::args()
        .nth(1)
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/main10.mkv").into())
}

struct Log;
impl log::Log for Log {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{}: {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

pub fn init_logging() {
    let _ = log::set_logger(&Log);
    log::set_max_level(log::LevelFilter::Warn);
}
