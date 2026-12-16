//! Start Pumpkin with the PS3 screen as its tracing sink.

mod console;
mod platform;

use console::{ConsoleOutput, Display};
use ps3::sys::syscalls;
use pumpkin_config::{LoadConfiguration, PumpkinConfig};
use std::{
    error::Error,
    fs,
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    num::NonZero,
    thread,
};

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
    if !java.enabled
        || net.proxy.enabled
        || java.online_mode
        || java.authentication.enabled
        || java.encryption
    {
        java.address = SocketAddr::from((Ipv4Addr::LOCALHOST, java.address.port()));
    }
    net.proxy.enabled = false;
    java.enabled = true;
    java.online_mode = false;
    java.authentication.enabled = false;
    java.encryption = false;
    java.view_distance = NonZero::new(2).unwrap_or(NonZero::<u8>::MIN);
    java.simulation_distance = java.view_distance;
    if !existing {
        java.max_players = 1;
        // Save CPU time and compressor buffers on the one-player server.
        java.compression.enabled = false;
        fs::write(path, toml::to_string(&config)?)?;
    }
    Ok(config)
}

fn run() -> Result<i32, Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_writer(|| ConsoleOutput)
        .init();
    tracing::info!("Using {}", platform::ROOT);
    fs::create_dir_all(platform::ROOT)?;
    platform::recover_save()?;
    let config = configuration()?;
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
    Ok(runtime.block_on(pumpkin::dedicated_server::run(config)))
}

fn boot() -> Result<i32, Box<dyn Error>> {
    platform::init_thread()?;
    let mut display = Display::new()?;
    std::panic::set_hook(Box::new(|panic| {
        let _ = writeln!(ConsoleOutput, "{panic}");
    }));
    let server = thread::Builder::new()
        .name("Pumpkin".into())
        .spawn(|| match run() {
            Ok(code) => code,
            Err(error) => {
                tracing::error!("{error}");
                1
            }
        })?;
    let mut stopping = false;
    while !server.is_finished() {
        if !stopping && display.exit_requested() {
            stopping = true;
            pumpkin_core::stop_server();
        }
        if let Err(error) = display.present() {
            pumpkin_core::stop_server();
            server.join().map_err(|_| "Server thread failed")?;
            return Err(error.into());
        }
        syscalls::sys_timer_usleep(80_000);
    }
    let code = server.join().map_err(|_| "Server thread failed")?;
    display.present()?;
    if !stopping && code != 0 {
        while !display.exit_requested() {
            display.present()?;
            syscalls::sys_timer_usleep(80_000);
        }
    }
    Ok(code)
}

#[ps3::main]
fn main() -> i32 {
    match boot() {
        Ok(code) => code,
        Err(error) => {
            ps3::println!("Pumpkin: {error}");
            1
        }
    }
}
