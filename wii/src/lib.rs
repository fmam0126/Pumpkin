//! Console and storage setup before entering Pumpkin's dedicated server.

use ogc_rs::{console::Console, utils::Buf32, video};
use pumpkin_config::{LoadConfiguration, PumpkinConfig};
use std::{
    error::Error,
    fs,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr},
    num::NonZero,
    time::Duration,
};

unsafe extern "C" {
    fn wii_mount() -> i32;
    fn wii_network() -> i32;
    fn wii_console(bytes: *const u8, len: usize);
    fn wii_stop_requested() -> bool;
}

struct ConsoleOutput;

impl Write for ConsoleOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: the console consumes exactly this slice before returning.
        unsafe { wii_console(buf.as_ptr(), buf.len()) };
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn init_display() -> Result<(), ogc_rs::OgcError> {
    video::init();
    let mode = video::get_preferred_mode();
    video::configure(&mode);
    let mut fb = Buf32::new(video::get_framebuffer_size(&mode));
    video::clear_framebuffer(&mode, &mut fb, video::YuyvColor::Black as u32);
    video::set_next_framebuffer(&fb);
    // The VI owns this buffer for the lifetime of the process.
    std::mem::forget(fb);
    video::set_black(false);
    video::flush();
    video::wait_vsync();
    video::wait_vsync();
    Console::init_stdout(
        16,
        16,
        i32::from(mode.fb_width) - 32,
        i32::from(mode.xfb_height) - 32,
    )
}

fn configuration() -> Result<PumpkinConfig, Box<dyn Error>> {
    let dir = std::env::current_dir()?;
    let path = dir.join(PumpkinConfig::get_path());
    let existing = path.try_exists()?;
    let mut config = if existing {
        PumpkinConfig::load(&dir)
    } else {
        PumpkinConfig::default()
    };
    config.basic.allow_end = false;
    config.basic.allow_nether = false;
    config.basic.allow_chat_reports = false;
    config.basic.use_favicon = false;
    let advanced = &mut config.advanced;
    advanced.logging.color = false;
    advanced.commands.use_console = false;
    advanced.plugins.enabled = false;
    advanced.world.chunk_io_threads = 1;
    advanced.update_checker.enabled = false;
    config.telemetry.enabled = false;
    let net = &mut advanced.networking;
    net.management.enabled = false;
    net.query.enabled = false;
    net.lan_broadcast.enabled = false;
    net.bedrock.enabled = false;
    net.bedrock.online_mode = false;
    let java = &mut net.java;
    // An imported desktop config or a fallback after a load error must
    // never expose an unauthenticated server to the network by default.
    if !existing || java.online_mode || java.authentication.enabled || java.encryption {
        java.address = SocketAddr::from((Ipv4Addr::LOCALHOST, java.address.port()));
    }
    java.enabled = true;
    java.online_mode = false;
    java.authentication.enabled = false;
    java.encryption = false;
    java.view_distance = NonZero::new(2).ok_or("invalid view distance")?;
    java.simulation_distance = java.view_distance;
    if !existing {
        java.max_players = 1;
        // Save CPU time and compressor buffers on the one-player server.
        java.compression.enabled = false;
        fs::write(path, toml::to_string(&config)?)?;
    }
    Ok(config)
}

fn run() -> Result<(), Box<dyn Error>> {
    // SAFETY: initialization runs once on the boot thread, before creating workers.
    let mount = unsafe { wii_mount() };
    if mount != 0 {
        return Err(format!("Cannot mount writable sd:/pumpkin ({mount})").into());
    }
    tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_writer(|| ConsoleOutput)
        .init();
    tracing::info!("Using sd:/pumpkin");
    let config = configuration()?;
    // SAFETY: network initialization follows IOS startup and precedes socket use.
    let status = unsafe { wii_network() };
    if status < 0 {
        return Err(format!("Wii network initialization failed ({status})").into());
    }
    if !config.advanced.networking.java.address.ip().is_loopback() {
        tracing::warn!("Offline login. Use a trusted network only.");
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build_global()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        tokio::spawn(async {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                // SAFETY: this reads a flag set by the libogc reset callback.
                if unsafe { wii_stop_requested() } {
                    pumpkin_core::stop_server();
                    return;
                }
            }
        });
        pumpkin::dedicated_server::run(config).await;
    });
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn pumpkin_main() {
    if init_display().is_err() {
        return;
    }
    std::panic::set_hook(Box::new(|panic| {
        let _ = writeln!(ConsoleOutput, "{panic}");
    }));
    if let Err(error) = run() {
        let _ = writeln!(ConsoleOutput, "{error}");
    }
}
