//! The DSP thread: IQ chunks in, per-channel receiver events + stats out,
//! each digital channel's discriminator audio to its DSD-neo over UDP.
//!
//! One thread runs every channel's receiver on each chunk ([`MultiReceiver`]:
//! one conversion and clip count per chunk, then N mixers and decimator chains).

use std::net::UdpSocket;

use rfwatch_dsp::{MultiReceiver, ReceiverConfig, RxEvent, RxStats};
use tokio::sync::mpsc;

use crate::source::Chunk;
use crate::timefmt::now_unix;

/// Samples per UDP datagram to the decoder (20 ms at 48 kHz, as DSD-neo recommends).
const DATAGRAM_SAMPLES: usize = 960;

#[derive(Debug)]
pub enum PipeMsg {
    /// Channel index, its events, and the Unix time of stream second 0.
    Rx(usize, Vec<RxEvent>, f64),
    /// Every channel's stats (in config order; `samples`/`clipped` are the stream's).
    Stats(Vec<RxStats>, f64),
    Eof,
}

/// Run until the chunk channel closes. Blocking: call from a dedicated thread.
/// `pcm_ports[i]` is channel `i`'s decoder audio port (`None` = no decoder).
pub fn run(
    rx_cfgs: &[ReceiverConfig],
    pcm_ports: &[Option<u16>],
    mut chunks: mpsc::Receiver<Chunk>,
    out: &mpsc::UnboundedSender<PipeMsg>,
) {
    let udp = pcm_ports
        .iter()
        .any(Option::is_some)
        .then(|| UdpSocket::bind("127.0.0.1:0").ok())
        .flatten();
    let mut receiver = MultiReceiver::new(rx_cfgs);
    let mut t0 = now_unix();
    let mut pcm: Vec<Vec<i16>> = vec![Vec::new(); rx_cfgs.len()];
    let mut last_stats = 0.0f64;
    while let Some(c) = chunks.blocking_recv() {
        match c {
            Chunk::Reset(t) => {
                receiver = MultiReceiver::new(rx_cfgs);
                t0 = t;
                pcm.iter_mut().for_each(Vec::clear);
            }
            Chunk::Eof => {
                let _ = out.send(PipeMsg::Stats(receiver.all_stats(), t0));
                let _ = out.send(PipeMsg::Eof);
            }
            Chunk::Data { format, bytes } => {
                let outputs = receiver.process(format, &bytes);
                for (i, o) in outputs.into_iter().enumerate() {
                    if let (Some(sock), Some(Some(port))) = (&udp, pcm_ports.get(i)) {
                        let buf = &mut pcm[i];
                        buf.extend_from_slice(&o.audio);
                        let whole = buf.len() / DATAGRAM_SAMPLES * DATAGRAM_SAMPLES;
                        for frame in buf[..whole].chunks(DATAGRAM_SAMPLES) {
                            let bytes: Vec<u8> =
                                frame.iter().flat_map(|s| s.to_le_bytes()).collect();
                            // Loopback UDP; a decoder that isn't listening yet just misses audio.
                            let _ = sock.send_to(&bytes, ("127.0.0.1", *port));
                        }
                        buf.drain(..whole);
                    }
                    if !o.events.is_empty() && out.send(PipeMsg::Rx(i, o.events, t0)).is_err() {
                        return;
                    }
                }
                let s = receiver.all_stats();
                let stream_s = s.first().map_or(0.0, |s| s.stream_s);
                if stream_s - last_stats >= 0.25 || stream_s < last_stats {
                    last_stats = stream_s;
                    if out.send(PipeMsg::Stats(s, t0)).is_err() {
                        return;
                    }
                }
            }
        }
    }
}
