//! The DSP thread: IQ chunks in, receiver events + stats out, discriminator
//! audio to DSD-neo over UDP.

use std::net::UdpSocket;

use rfwatch_dsp::{Receiver, ReceiverConfig, RxEvent, RxStats};
use tokio::sync::mpsc;

use crate::source::Chunk;
use crate::timefmt::now_unix;

/// Samples per UDP datagram to the decoder (20 ms at 48 kHz, as DSD-neo recommends).
const DATAGRAM_SAMPLES: usize = 960;

#[derive(Debug)]
pub enum PipeMsg {
    /// Events with the Unix time of stream second 0.
    Rx(Vec<RxEvent>, f64),
    Stats(RxStats, f64),
    Eof,
}

/// Run until the chunk channel closes. Blocking: call from a dedicated thread.
pub fn run(
    rx_cfg: &ReceiverConfig,
    pcm_port: Option<u16>,
    mut chunks: mpsc::Receiver<Chunk>,
    out: &mpsc::UnboundedSender<PipeMsg>,
) {
    let udp = pcm_port.and_then(|_| UdpSocket::bind("127.0.0.1:0").ok());
    let mut receiver = Receiver::new(rx_cfg);
    let mut t0 = now_unix();
    let mut pcm: Vec<i16> = Vec::new();
    let mut last_stats = 0.0f64;
    while let Some(c) = chunks.blocking_recv() {
        match c {
            Chunk::Reset(t) => {
                receiver = Receiver::new(rx_cfg);
                t0 = t;
                pcm.clear();
            }
            Chunk::Eof => {
                let _ = out.send(PipeMsg::Stats(receiver.stats(), t0));
                let _ = out.send(PipeMsg::Eof);
            }
            Chunk::Data { format, bytes } => {
                let o = receiver.process(format, &bytes);
                if let (Some(sock), Some(port)) = (&udp, pcm_port) {
                    pcm.extend_from_slice(&o.audio);
                    let whole = pcm.len() / DATAGRAM_SAMPLES * DATAGRAM_SAMPLES;
                    for frame in pcm[..whole].chunks(DATAGRAM_SAMPLES) {
                        let bytes: Vec<u8> = frame.iter().flat_map(|s| s.to_le_bytes()).collect();
                        // Loopback UDP; a decoder that isn't listening yet just misses audio.
                        let _ = sock.send_to(&bytes, ("127.0.0.1", port));
                    }
                    pcm.drain(..whole);
                }
                if !o.events.is_empty() && out.send(PipeMsg::Rx(o.events, t0)).is_err() {
                    return;
                }
                let s = receiver.stats();
                if s.stream_s - last_stats >= 0.25 || s.stream_s < last_stats {
                    last_stats = s.stream_s;
                    if out.send(PipeMsg::Stats(s, t0)).is_err() {
                        return;
                    }
                }
            }
        }
    }
}
