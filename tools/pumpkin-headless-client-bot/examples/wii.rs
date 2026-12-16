//! Join the dedicated server already running in Dolphin. No local server is started.
#[allow(dead_code)]
#[path = "../src/bot.rs"]
mod bot;

use bot::HeadlessBot;
use pumpkin_data::packet::CURRENT_MC_VERSION;
use pumpkin_protocol::{
    PacketDecodeError, ServerPacket,
    java::{
        client::play::{CChunkBatchEnd, CChunkData, CKeepAlive, CPlayerPosition, CUpdateTime},
        server::play::{SChunkBatch, SKeepAlive},
    },
    packet::MultiVersionJavaPacket,
};
use std::net::{Ipv4Addr, SocketAddr};
use tokio::time::{Duration, timeout};

#[expect(clippy::print_stdout, reason = "Report progress to the test runner")]
async fn probe() -> Result<(), String> {
    let check_keep_alive = std::env::args().any(|arg| arg == "--keep-alive");
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 25565));
    let mut client = HeadlessBot::connect_and_join(addr, "WiiTest").await?;
    println!("Joined {addr} at {:?}", client.position);
    // connect_and_join reads through the first position sync, which Pumpkin
    // sends after the center chunk. Acknowledge that initial batch so the
    // server can send the surrounding chunks.
    let ack = SChunkBatch {
        chunks_per_tick: 1.0,
    };
    client.send_packet(&ack).await?;
    let mut chunks = 0;
    let mut terrain_ready = false;
    // The SD check compares the actual saved position on successive boots.
    let mut destination = client.position;
    destination.x += 1.0;
    let mut time_updates = 0;
    let mut keep_alives = 0;
    loop {
        let packet = client.next_packet().await?;
        if packet.id == CKeepAlive::to_id(CURRENT_MC_VERSION) {
            let keep_alive = SKeepAlive::read(&mut &packet.payload[..], &CURRENT_MC_VERSION)
                .map_err(|err| format!("Invalid keepalive: {err}"))?;
            client.send_packet(&keep_alive).await?;
            keep_alives += 1;
            println!("Answered keep-alive {keep_alives}");
        } else if packet.id == CPlayerPosition::to_id(CURRENT_MC_VERSION) {
            let sync = CPlayerPosition::read(&mut &packet.payload[..], &CURRENT_MC_VERSION)
                .map_err(|err| format!("Invalid position sync: {err}"))?;
            return Err(format!("Unexpected teleport to {:?}", sync.position));
        } else if packet.id == CChunkData::to_id(CURRENT_MC_VERSION) {
            if packet.payload.len() <= 8 {
                return Err("Chunk packet had no data".into());
            }
            chunks += 1;
            println!("Received chunk {chunks} ({} bytes)", packet.payload.len());
        } else if packet.id == CChunkBatchEnd::to_id(CURRENT_MC_VERSION) {
            client.send_packet(&ack).await?;
            terrain_ready = chunks > 0;
        } else if terrain_ready && packet.id == CUpdateTime::to_id(CURRENT_MC_VERSION) {
            // Cached terrain may already be queued during login. Let a full
            // server clock interval elapse before moving, then report the
            // same absolute position periodically like a stationary client.
            time_updates += 1;
            if time_updates >= 4 && (!check_keep_alive || keep_alives >= 2) {
                println!("Requested move to {destination:?} and received clock updates");
                break;
            }
            if time_updates >= 2 {
                client.move_to(destination, true).await?;
            }
        }
    }
    // Half-close the TCP connection and drain in-flight frames so the peer
    // sees a normal disconnect even while it is still sending chunks.
    drop(client.writer);
    loop {
        match client.reader.get_raw_packet().await {
            Ok(_) => {}
            Err(PacketDecodeError::ConnectionClosed) => return Ok(()),
            Err(err) => return Err(format!("Disconnect failed: {err}")),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), String> {
    timeout(Duration::from_secs(120), probe())
        .await
        .map_err(|_| "Timed out during the Dolphin player check".to_owned())?
}
